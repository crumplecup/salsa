//! The stages of saving the memos of one ingredient, which look at a memo's header and what is true of it, and nothing of the
//! query's type: they are compiled once, and the save of each query is only what writes the value.
//!
//! A stage is a type that is made by the one before, so that a memo is not written before the memos are looked at and put in
//! order.

use super::memo::MemoHeader;
use super::persistence::{Flat, entry_key, flat_of, kept_origin};
use crate::Database;
use crate::IngredientIndex;
use crate::flatten::{EdgeFlattener, FlattenStats, LeafSet, Runs, SavedSets};
use crate::hash::FxHashMap;
use crate::key::DatabaseKeyIndex;
use crate::sync::Arc;
use crate::zalsa::{MemoReader, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::zalsa_local::persistence::PersistentQueryOrigin;

/// What a save asks of a memo that is its value's, and not its header's.
#[derive(Clone, Copy)]
pub(super) enum Facts {
    /// The memo is not what a restore made of the state: it ran, or was spilled, or has no value.
    Made {
        /// Its value is in memory.
        in_memory: bool,
    },
    /// The memo is what a restore made of the state, with the value as bytes (so its value is in memory only if it was decoded from them).
    Restored {
        /// Its value was decoded from them.
        decoded: bool,
        /// The bytes it was restored as are what it would be saved as.
        bytes_hold: bool,
    },
}

impl Facts {
    /// Its value is in memory.
    fn in_memory(self) -> bool {
        match self {
            Self::Made { in_memory } => in_memory,
            Self::Restored { decoded, .. } => decoded,
        }
    }

    /// The bytes that the memo was restored as are what it would be saved as: only a restored memo has any.
    fn bytes_hold(self) -> bool {
        matches!(
            self,
            Self::Restored {
                bytes_hold: true,
                ..
            }
        )
    }
}

/// The memos of an ingredient being looked at, one at a time as they are met: what is kept of each is what the stages after it ask.
pub(super) struct Looking<'a, Db: Database> {
    zalsa: &'a Zalsa<Db>,
    reader: &'a MemoReader<'a, Db>,
    name: &'static str,
    ingredient: IngredientIndex,
    shares: bool,
    flattener: EdgeFlattener,
    started: std::time::Instant,
    before: FlattenStats,
    plan: Option<std::sync::Arc<Vec<crate::chunks::PlannedChunk>>>,
    keeping: Option<SavedSets>,
    numbers: FxHashMap<*const Runs, u32>,
    restored_count: usize,
    added: Vec<LeafSet>,
    made_seen: usize,
    after_restored_sets: std::time::Duration,
    tally_kinds: bool,
    by_kind: std::collections::BTreeMap<&'static str, u64>,
    own_edges: u64,
    count: usize,
    looking: [std::time::Duration; 2],
    accumulator_payload_replays: u64,
    accumulator_graph_replays: u64,
    counting_use: bool,
    used: [u64; 4],
    not_kept: [u64; 5],
    /// Of the memos, those as the state had them, and of the others, those that are in memory (they ran again, even when the value is what it was)
    /// and those that are not what a restore made of them for another reason, such as having been spilled.
    counts: [u64; 3],
    keys: Vec<String>,
    names: Vec<u64>,
    headers: Vec<&'a MemoHeader<Db>>,
    clean: Vec<bool>,
    explain: bool,
    shown: u32,
}

impl<'a, Db: Database> Looking<'a, Db> {
    pub(super) fn new(
        reader: &'a MemoReader<'a, Db>,
        name: &'static str,
        ingredient: IngredientIndex,
        restored_sets: Option<SavedSets>,
    ) -> Self {
        let zalsa = reader.storage();
        // What a query reaches does not depend on which ingredient asks, except for a fingerprint,
        // whose walk goes through the query it fingerprints: every other ingredient of the save shares
        // one flattener, and its numbering, and walks each query once.
        let shares = !zalsa.is_fingerprint(ingredient);
        let mut flattener = if shares {
            zalsa.take_save_flattener()
        } else {
            EdgeFlattener::default()
        };
        flattener.owner = if shares { None } else { Some(ingredient) };
        let started = std::time::Instant::now();
        let before = flattener.stats();

        // How the last state cut this ingredient, when it said. The memos it saved are written with set
        // numbers that are positions in its table of sets, so a table that starts with the sets it had,
        // in the order it had them, leaves those memos' bytes as they were.
        let plan = zalsa.chunk_plan_of(ingredient);
        let keeping = plan.as_ref().and(restored_sets);

        // The restored sets are not made as sets here: only those a memo that is saved again refers to are (and they are a
        // restored memo's, so are found as the memos are flattened), which is a few of them, and the table the last state had
        // is taken as it is.
        let restored_count = keeping.map_or(0, |sets| sets.count() as usize);
        Self {
            zalsa,
            reader,
            name,
            ingredient,
            shares,
            flattener,
            started,
            before,
            plan,
            keeping,
            numbers: FxHashMap::default(),
            restored_count,
            added: Vec::new(),
            made_seen: 0,
            after_restored_sets: started.elapsed(),
            // What the edges of the sets are, by ingredient: for a message only, and a visit of every edge of every set (billions, in a workspace),
            // so it is made when the message is asked for.
            tally_kinds: crate::tracing::diag_enabled!(INFO, target: "salsa::persistence"),
            by_kind: Default::default(),
            own_edges: 0,
            count: 0,
            looking: [std::time::Duration::ZERO; 2],
            accumulator_payload_replays: 0,
            accumulator_graph_replays: 0,
            // How much of what was restored is used before it is saved again: (restored and held, decoded, verified or run in
            // this revision, made since). What a memo costs to restore is paid for all of them, and what it saves for these.
            counting_use: crate::tracing::diag_enabled!(INFO, target: "salsa::restored_use"),
            used: [0; 4],
            // Why a memo is not kept as the last state had it, which is what makes the save encode it again: there are no
            // sets restored to keep its numbers by, it replays accumulated values, it is not the bytes a restore left (its value was
            // computed, or it is new), it was flagged out of date, or its bytes were written as of another revision.
            not_kept: [0; 5],
            counts: [0; 3],
            keys: Vec::new(),
            names: Vec::new(),
            headers: Vec::new(),
            clean: Vec::new(),
            // Asked for by the `salsa::explain` target: for the first few memos that depend on a
            // crate the tool added, the chain of queries that leads there. The memos of the lowest
            // keys are the ones made first.
            explain: crate::tracing::diag_enabled!(DEBUG, target: "salsa::explain"),
            shown: 0,
        }
    }

    /// Looks at the memo of `entry`, whose header is `header`: flattens the dependencies it is saved with, unless its bytes are as the
    /// state had them.
    pub(super) fn look(
        &mut self,
        entry: DatabaseKeyIndex,
        header: &'a MemoHeader<Db>,
        facts: Facts,
    ) {
        let zalsa = self.zalsa;
        let keeping = self.keeping;
        self.count += 1;
        if self.counting_use {
            match facts {
                Facts::Restored { decoded, .. } => {
                    self.used[0] += 1;
                    self.used[1] += u64::from(decoded);
                    self.used[2] +=
                        u64::from(header.verified_at.load() == zalsa.current_revision());
                }
                Facts::Made { .. } => self.used[3] += 1,
            }
        }
        // A memo as the state held it keeps its bytes whatever else changed: not flattened.
        let lap = std::time::Instant::now();
        let replay =
            header.accumulator_replay_for_save(self.reader, &mut self.flattener, zalsa.reading());
        self.looking[1] += lap.elapsed();
        if let Some(reason) = replay {
            match reason {
                super::memo::persistence::AccumulatorReplay::Payloads => {
                    self.accumulator_payload_replays += 1
                }
                super::memo::persistence::AccumulatorReplay::ContributorGraph => {
                    self.accumulator_graph_replays += 1
                }
            }
        }
        let clean = keeping.is_some() && replay.is_none() && facts.bytes_hold();
        if !clean {
            let why = if keeping.is_none() {
                0
            } else if replay.is_some() {
                1
            } else if matches!(facts, Facts::Made { .. }) {
                2
            } else if header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            {
                3
            } else {
                4
            };
            self.not_kept[why] += 1;
        }
        self.counts[if clean {
            0
        } else if facts.in_memory() {
            1
        } else {
            2
        }] += 1;
        self.keys.push(entry_key(
            entry.ingredient_index().as_u32(),
            entry.key_index().as_bits(),
        ));
        self.headers.push(header);
        self.clean.push(clean);
        self.names.push(entry.key_index().as_bits());
        if clean {
            return;
        }
        let lap = std::time::Instant::now();
        let flat = flat_of(zalsa, self.reader, header, &mut self.flattener);
        self.looking[0] += lap.elapsed();
        let (Flat::Derived(sets, own) | Flat::DerivedUntracked(sets, own)) = &flat else {
            return;
        };
        if let Some(saved) = keeping {
            for (number, set) in &self.flattener.restored_made()[self.made_seen..] {
                if let Some(local) = saved.local(*number) {
                    self.numbers.entry(Arc::as_ptr(set)).or_insert(local);
                }
            }
            self.made_seen = self.flattener.restored_made().len();
        }
        self.own_edges += own.len() as u64;
        if own.len() > 12 && crate::tracing::diag_enabled!(DEBUG, target: "salsa::own_edges") {
            let mut by: std::collections::BTreeMap<&'static str, u64> =
                std::collections::BTreeMap::new();
            for edge in own.iter() {
                let name = if edge.is_watermark() {
                    "<watermark>"
                } else {
                    zalsa
                        .ingredient_at(edge.key().ingredient_index())
                        .debug_name()
                };
                *by.entry(name).or_default() += 1;
            }
            crate::tracing::diag!(DEBUG, target: "salsa::own_edges", ingredient = self.name, edges = own.len() as u64, by = ?by, "what a saved memo keeps of its own, by ingredient");
        }
        for set in sets {
            let (restored_count, added, flattener) =
                (self.restored_count, &mut self.added, &self.flattener);
            let (tally_kinds, by_kind) = (self.tally_kinds, &mut self.by_kind);
            self.numbers.entry(Arc::as_ptr(set)).or_insert_with(|| {
                if tally_kinds {
                    for edge in flattener.edges_of(set) {
                        let name = if edge.is_watermark() {
                            "<watermark>"
                        } else {
                            zalsa
                                .ingredient_at(edge.key().ingredient_index())
                                .debug_name()
                        };
                        *by_kind.entry(name).or_default() += 1;
                    }
                }
                added.push(Arc::clone(set));
                u32::try_from(restored_count + added.len() - 1).expect("fewer than 2^32 sets")
            });
        }
        if self.explain {
            let reaches = sets
                .iter()
                .flat_map(|set| self.flattener.edges_of(set))
                .chain(own.iter().copied())
                .any(|edge| crate::flatten::is_low_crate_data(zalsa, edge));
            if reaches
                && let Some(path) = crate::flatten::explain_low_crate_data(
                    self.reader,
                    header.origin(zalsa.reading()).edges(),
                )
            {
                crate::tracing::diag!(DEBUG, target: "salsa::explain",
                    ingredient = self.name,
                    memo = format!("{}:{}", entry.ingredient_index().as_u32(), entry.key_index().as_bits()).as_str(),
                    path = path.as_str(),
                    "a memo depends on a crate the tool added through"
                );
                self.shown += 1;
                if self.shown >= 5 {
                    self.explain = false;
                }
            }
        }
    }

    /// Every memo has been looked at: they are put in the order they are saved in. Each is saved next to the memos it reads, so that a tool
    /// that cuts the entries into chunks as they come keeps together what is read together (see `chunks::dependency_order`). What a memo
    /// reads of other queries' memos is not part of that: only its own query's are entries of this map.
    pub(super) fn finish(self, reading: crate::reading::Reading<'_, Db>) -> Looked {
        let after_looking = self.started.elapsed();
        let mut reads = crate::chunks::Reads::new(&self.names);
        for header in &self.headers {
            reads.next_entry();
            for edge in header.origin(reading).edges() {
                if !edge.is_summary() && edge.key().ingredient_index() == self.ingredient {
                    reads.reads(edge.key().key_index().as_bits());
                }
            }
        }
        let order = crate::chunks::dependency_order(reads);
        let mut keys: Vec<Option<String>> = self.keys.into_iter().map(Some).collect();
        let mut clean = Vec::with_capacity(order.len());
        let mut ordered_keys = Vec::with_capacity(order.len());
        for &entry in &order {
            ordered_keys.push(keys[entry].take().expect("each entry is placed once"));
            clean.push(self.clean[entry]);
        }
        let after_memos = self.started.elapsed();
        let ordering = after_memos - after_looking;
        if self.counting_use {
            crate::tracing::diag!(INFO, target: "salsa::restored_use",
                ingredient = self.name,
                saved = self.count as u64,
                restored = self.used[0],
                decoded = self.used[1],
                verified = self.used[2],
                made = self.used[3],
                "what of the memos a state restored this run used"
            );
        }
        Looked {
            order,
            keys: ordered_keys,
            clean,
            shares: self.shares,
            flattener: self.flattener,
            started: self.started,
            before: self.before,
            plan: self.plan,
            keeping: self.keeping,
            numbers: self.numbers,
            restored_count: self.restored_count,
            added: self.added,
            made_seen: self.made_seen,
            after_restored_sets: self.after_restored_sets,
            by_kind: self.by_kind,
            own_edges: self.own_edges,
            count: self.count,
            looking: self.looking,
            accumulator_payload_replays: self.accumulator_payload_replays,
            accumulator_graph_replays: self.accumulator_graph_replays,
            not_kept: self.not_kept,
            counts: self.counts,
            after_memos,
            ordering,
        }
    }
}

impl Looked {
    /// The table of sets the memos refer to: the last state's, taken as it is, when no set is new and the memos that share its chunk are as
    /// they were, and else made again of all the sets there are.
    pub(super) fn tabled<Db: Database>(mut self, zalsa: &Zalsa<Db>, name: &'static str) -> Tabled {
        let Self {
            ref keys,
            ref clean,
            ref plan,
            keeping,
            ref mut numbers,
            restored_count,
            ref added,
            made_seen,
            ref mut flattener,
            count,
            not_kept,
            started,
            ..
        } = self;
        let mut table_why = "taken";
        let (mut sharing_memos, mut sharing_not_kept) = (0u64, 0u64);
        // The chunks of the last file that are its table of sets, and the memos the first has with it: `universe` and `sets`
        // at first, and each time sets were added since, a piece with the list of edges they added and the sets.
        let taken: Option<(Vec<usize>, usize)> = 'table: {
            let Some(plan) = plan.as_ref() else {
                table_why = "the last file did not have this ingredient cut";
                break 'table None;
            };
            let Some(restored) = keeping else {
                table_why = "the ingredient restored no sets";
                break 'table None;
            };
            if restored.count() == 0 && !added.is_empty() {
                table_why = "the last table had no sets to add to";
                break 'table None;
            }
            let chunks: Vec<usize> = plan
                .iter()
                .enumerate()
                .filter(|(_, chunk)| crate::chunks::is_table_key(&chunk.first_key))
                .map(|(index, _)| index)
                .collect();
            let Some(&first) = chunks.first() else {
                table_why = "the plan has no chunk of sets";
                break 'table None;
            };
            let chunk = &plan[first];
            if chunk.first_key != "universe" {
                table_why = "the table of the last file does not begin with the list of edges";
                break 'table None;
            }
            // What was added is a piece of a list of edges and the sets, and nothing else.
            if chunks[1..].iter().enumerate().any(|(piece, &index)| {
                plan[index].first_key != format!("universe+{}", piece + 1)
                    || plan[index].entries != 2
            }) {
                table_why = "a piece added to the table is not as it was made";
                break 'table None;
            }
            let Some(memos) = chunk
                .entries
                .checked_sub(2)
                .and_then(|memos| usize::try_from(memos).ok())
            else {
                table_why = "the chunk of sets is cut short";
                break 'table None;
            };
            let (Some(sharing_keys), Some(sharing_clean)) = (keys.get(..memos), clean.get(..memos))
            else {
                table_why = "the chunk of sets has more memos than there are";
                break 'table None;
            };
            sharing_memos = memos as u64;
            sharing_not_kept = sharing_clean.iter().filter(|clean| !**clean).count() as u64;
            if sharing_not_kept > 0 {
                table_why = "a memo in the chunk of the sets is not as it was";
                break 'table None;
            }
            if crate::chunks::key_digest(
                ["universe", "sets"]
                    .into_iter()
                    .chain(sharing_keys.iter().map(String::as_str)),
            ) != chunk.keys
            {
                table_why = "the memos in the chunk of the sets are not those the last file had";
                break 'table None;
            }
            Some((chunks, memos))
        };
        crate::tracing::diag!(INFO, target: "salsa::save_reuse",
            ingredient = name,
            memos = count as u64,
            kept = count as u64 - not_kept.iter().sum::<u64>(),
            not_kept_no_sets = not_kept[0],
            not_kept_replay = not_kept[1],
            not_kept_not_the_restored_bytes = not_kept[2],
            not_kept_out_of_date = not_kept[3],
            not_kept_bytes_of_another_revision = not_kept[4],
            restored_sets = keeping.map_or(0, |sets| u64::from(sets.count())),
            sets = (restored_count + added.len()) as u64,
            table = table_why,
            sets_added = added.len() as u64,
            memos_with_the_table = sharing_memos,
            of_them_not_kept = sharing_not_kept,
            "why a save of the memos of an ingredient encodes what it does"
        );
        // A table that is made again is made of all the sets there are: the restored ones, which are made as sets now, and the new.
        let table = match taken {
            // The sets there are now that the last table did not have are added to it, as a piece.
            Some((chunks, memos)) => TableOf::Taken {
                chunks,
                memos,
                appended: (!added.is_empty()).then(|| {
                    let base: Vec<QueryEdge> = keeping
                        .and_then(|sets| sets.ids().next())
                        .and_then(|id| zalsa.restored_set(id))
                        .map(|set| set.listed().to_vec())
                        .unwrap_or_default();
                    flattener.localize_extending(&base, added)
                }),
            },
            None => TableOf::Made({
                let mut distinct: Vec<LeafSet> = Vec::with_capacity(restored_count + added.len());
                if let Some(saved) = keeping {
                    distinct.extend(
                        saved
                            .ids()
                            .zip(zalsa.sets_of(saved))
                            .map(|(id, shared)| flattener.restored_set(id, shared)),
                    );
                    for (number, set) in &flattener.restored_made()[made_seen..] {
                        if let Some(local) = saved.local(*number) {
                            numbers.entry(Arc::as_ptr(set)).or_insert(local);
                        }
                    }
                }
                distinct.extend(added.iter().cloned());
                flattener.localize(&distinct)
            }),
        };
        let after_localize = started.elapsed();
        let set_edges: u64 = table
            .made()
            .iter()
            .flat_map(|(_, table)| table.iter().flatten())
            .map(|(_, length)| u64::from(*length))
            .sum();
        Tabled {
            looked: self,
            table,
            set_edges,
            after_localize,
        }
    }
}

/// The table of the sets that the memos refer to, as it is saved: made again, or the last file's.
pub(super) enum TableOf {
    /// Made again, of all the sets there are: the list of edges the sets are positions in, and the sets.
    Made(crate::flatten::LocalSets),
    /// The chunks of the last file that are its table, and how many memos share the first, taken as they are; and what was added to it
    /// since, if anything was: the list of edges it added, and the sets.
    Taken {
        chunks: Vec<usize>,
        memos: usize,
        appended: Option<crate::flatten::LocalSets>,
    },
}

impl TableOf {
    /// The chunks of the last file that are taken, and the memos that share the first.
    pub(super) fn taken(&self) -> Option<(&[usize], usize)> {
        match self {
            Self::Taken { chunks, memos, .. } => Some((chunks, *memos)),
            Self::Made(_) => None,
        }
    }

    /// The table, if it is made again.
    pub(super) fn made(&self) -> Option<&crate::flatten::LocalSets> {
        match self {
            Self::Made(table) => Some(table),
            Self::Taken { .. } => None,
        }
    }
}

/// The memos as they are saved, and the table of the sets they refer to.
pub(super) struct Tabled {
    pub(super) looked: Looked,
    pub(super) table: TableOf,
    pub(super) set_edges: u64,
    pub(super) after_localize: std::time::Duration,
}

/// The memos of an ingredient as they are saved: in the order they are saved in, each with the key it is saved under and whether its bytes
/// are as the last state had them.
pub(super) struct Looked {
    /// The position each memo was met at, in the order they are saved in.
    pub(super) order: Vec<usize>,
    pub(super) keys: Vec<String>,
    pub(super) clean: Vec<bool>,
    pub(super) shares: bool,
    pub(super) flattener: EdgeFlattener,
    pub(super) started: std::time::Instant,
    pub(super) before: FlattenStats,
    pub(super) plan: Option<std::sync::Arc<Vec<crate::chunks::PlannedChunk>>>,
    pub(super) keeping: Option<SavedSets>,
    pub(super) numbers: FxHashMap<*const Runs, u32>,
    pub(super) restored_count: usize,
    pub(super) added: Vec<LeafSet>,
    pub(super) made_seen: usize,
    pub(super) after_restored_sets: std::time::Duration,
    pub(super) by_kind: std::collections::BTreeMap<&'static str, u64>,
    pub(super) own_edges: u64,
    pub(super) count: usize,
    pub(super) looking: [std::time::Duration; 2],
    pub(super) accumulator_payload_replays: u64,
    pub(super) accumulator_graph_replays: u64,
    pub(super) not_kept: [u64; 5],
    pub(super) counts: [u64; 3],
    pub(super) after_memos: std::time::Duration,
    pub(super) ordering: std::time::Duration,
}

/// The origins memos are saved with: each memo as the last state had it keeps the numbers of the sets it refers to, and each of the others
/// is flattened, and refers to the sets as they are numbered in the table.
pub(super) struct Writer {
    numbers: FxHashMap<*const Runs, u32>,
    made_seen: usize,
    keeping: Option<SavedSets>,
    /// How long flattening the memos that are written took.
    pub(super) flattening: std::time::Duration,
}

impl Writer {
    pub(super) fn new(
        numbers: FxHashMap<*const Runs, u32>,
        made_seen: usize,
        keeping: Option<SavedSets>,
    ) -> Self {
        Self {
            numbers,
            made_seen,
            keeping,
            flattening: std::time::Duration::ZERO,
        }
    }

    /// The origin the memo whose header is `header` is saved with.
    pub(super) fn origin<Db: Database>(
        &mut self,
        zalsa: &Zalsa<Db>,
        reader: &MemoReader<'_, Db>,
        flattener: &mut EdgeFlattener,
        header: &MemoHeader<Db>,
        clean: bool,
    ) -> PersistentQueryOrigin {
        // A memo as the last state had it is written with the numbers of the sets it refers to, which are what its
        // edges say: it is not flattened, which would make each of those sets as a set to find them again.
        if clean
            && let Some(origin) = self
                .keeping
                .and_then(|saved| kept_origin(zalsa, header, saved))
        {
            return origin;
        }
        let lap = std::time::Instant::now();
        let flat = flat_of(zalsa, reader, header, flattener);
        self.flattening += lap.elapsed();
        // A memo that was restored and is written again with the ones near it refers to a set the last table had, which
        // is made as a set by this, if it was not before.
        if let Some(saved) = self.keeping {
            for (number, set) in &flattener.restored_made()[self.made_seen..] {
                if let Some(local) = saved.local(*number) {
                    self.numbers.entry(Arc::as_ptr(set)).or_insert(local);
                }
            }
            self.made_seen = flattener.restored_made().len();
        }
        let numbers = &self.numbers;
        let number = |set: &LeafSet| numbers[&Arc::as_ptr(set)];
        match flat {
            Flat::Assigned(key) => PersistentQueryOrigin::assigned(key),
            Flat::Derived(sets, own) => {
                PersistentQueryOrigin::shared_derived(sets.iter().map(number).collect(), own)
            }
            Flat::DerivedUntracked(sets, own) => PersistentQueryOrigin::shared_derived_untracked(
                sets.iter().map(number).collect(),
                own,
            ),
        }
    }
}

/// What the save of the memos does next, in the order they are saved in.
#[derive(Clone, Copy)]
pub(super) enum Step {
    /// Write the memo at this position.
    Write(usize),
    /// Write that the chunk of the last file at this position in its plan is used as it was, in place of the memos in it.
    Reuse(usize),
}

/// The steps a save takes, and how much of the last file it uses as it was.
pub(super) struct Steps {
    pub(super) list: Vec<Step>,
    pub(super) reused_chunks: u64,
    pub(super) reused_memos: u64,
}

/// The steps of a save of memos, each with the key it is saved under and whether its bytes are as the last state had them: a run of memos
/// that is a chunk of the last file's plan, all as it was and with the keys it had, is the chunk and not the memos.
pub(super) fn steps(
    plan: Option<&Vec<crate::chunks::PlannedChunk>>,
    table_taken: Option<(&[usize], usize)>,
    memos: &[(&str, bool)],
) -> Steps {
    let mut reused_chunks = table_taken.map_or(0, |(chunks, _)| chunks.len() as u64);
    let mut reused_memos = table_taken.map_or(0, |(_, memos)| memos as u64);
    let mut list = Vec::with_capacity(memos.len());
    if let Some(plan) = plan {
        let first: FxHashMap<&str, (usize, &crate::chunks::PlannedChunk)> = plan
            .iter()
            .enumerate()
            .map(|(index, chunk)| (chunk.first_key.as_str(), (index, chunk)))
            .collect();
        let mut at = table_taken.map_or(0, |(_, memos)| memos);
        while at < memos.len() {
            let (key, clean) = memos[at];
            if clean && let Some((index, chunk)) = first.get(key) {
                let end = at.saturating_add(usize::try_from(chunk.entries).unwrap_or(usize::MAX));
                if end <= memos.len()
                    && memos[at..end].iter().all(|memo| memo.1)
                    && crate::chunks::key_digest(memos[at..end].iter().map(|memo| memo.0))
                        == chunk.keys
                {
                    list.push(Step::Reuse(*index));
                    reused_chunks += 1;
                    reused_memos += chunk.entries;
                    at = end;
                    continue;
                }
            }
            list.push(Step::Write(at));
            at += 1;
        }
    } else {
        list.extend((0..memos.len()).map(Step::Write));
    }
    Steps {
        list,
        reused_chunks,
        reused_memos,
    }
}

/// What a kept result is saved with besides its value: what it read and held, the edges it is written with, and the ordered
/// contributors it keeps beside them.
pub(super) struct VariantParts {
    pub(super) said: Vec<(u32, u64, u64)>,
    pub(super) edges: Box<[QueryEdge]>,
    #[cfg(feature = "accumulator")]
    pub(super) contributors: Option<Arc<[QueryEdge]>>,
    /// Whether it replays accumulated values when it is restored.
    pub(super) replays: bool,
}

/// The parts of a kept result that are `read` and its header, and do not depend on its value or the query's type.
pub(super) fn variant_parts<Db: Database>(
    zalsa: &Zalsa<Db>,
    read: &crate::variants::Read<Db>,
    header: &MemoHeader<Db>,
) -> VariantParts {
    let said: Vec<(u32, u64, u64)> = read
        .values()
        .iter()
        .map(|(key, held)| {
            (
                key.ingredient_index().as_u32(),
                key.key_index().as_bits(),
                *held,
            )
        })
        .collect();
    // Keep ordered contribution links beside the compared
    // scalar reads. A native header has no old return value;
    // putting it in scalar validation would force reexecution.
    #[cfg(feature = "accumulator")]
    let contributors = read
        .contributor_edges(zalsa)
        .map(Arc::from)
        .or_else(|| {
            header
                .revisions
                .contributors(zalsa.reading())
                .map(Arc::from)
        })
        .or_else(|| {
            read.contribution_snapshot.as_ref().map(|_| {
                header
                    .revisions
                    .accumulator_origin(zalsa.reading())
                    .inputs()
                    .map(QueryEdge::input)
                    .collect()
            })
        });
    #[cfg(feature = "accumulator")]
    let has_contributors = contributors.is_some();
    #[cfg(not(feature = "accumulator"))]
    let has_contributors = false;
    let edges: Box<[QueryEdge]> = if zalsa.has_accumulators() && !has_contributors {
        header.origin(zalsa.reading()).edges().iter().collect()
    } else {
        read.values()
            .iter()
            .filter(|(key, _)| {
                !zalsa
                    .ingredient_at(key.ingredient_index())
                    .is_tracked_struct()
            })
            .map(|&(key, _)| QueryEdge::input(key))
            .collect()
    };
    VariantParts {
        said,
        edges,
        #[cfg(feature = "accumulator")]
        contributors,
        replays: header.accumulator_replay_for_variant(zalsa, read).is_some(),
    }
}

/// The list of edges the sets are positions in, and the sets: both, when they were made; else the chunks of the last state they are in, and what was added to those.
pub(super) fn write_table<M: serde::ser::SerializeMap>(
    map: &mut M,
    entries: &mut crate::blob::Writer,
    table: &TableOf,
    packing: crate::save_shape::Packing,
) -> Result<(), M::Error> {
    // As bytes of their own, as the memos are, unless the save was chosen to write lists.
    let packed =
        entries.form() == crate::blob::Form::Blobs && packing == crate::save_shape::Packing::Packed;
    match table {
        TableOf::Made((universe, table)) => {
            // As bytes of their own, as the memos are: read from them with the format, and not an element at a time
            // through the erasure of the restore.
            entries.entry(map, "universe", universe, serde::ser::Error::custom)?;
            entries.entry(
                map,
                "sets",
                &crate::set_table::Table {
                    sets: table,
                    packed,
                },
                serde::ser::Error::custom,
            )?;
        }
        TableOf::Taken {
            chunks, appended, ..
        } => {
            for index in chunks {
                map.serialize_entry(&format!("{}{index}", crate::chunks::REUSED_PREFIX), &())?;
            }
            if let Some((universe, table)) = appended {
                entries.entry(
                    map,
                    &format!("universe+{}", chunks.len()),
                    universe,
                    serde::ser::Error::custom,
                )?;
                entries.entry(
                    map,
                    &format!("sets+{}", chunks.len()),
                    &crate::set_table::Table {
                        sets: table,
                        packed,
                    },
                    serde::ser::Error::custom,
                )?;
            }
        }
    }
    Ok(())
}

/// The held structs, an entry for each key in the order of the keys.
pub(super) fn write_held<M: serde::ser::SerializeMap>(
    map: &mut M,
    held: &super::layers::HeldStructs,
) -> Result<(), M::Error> {
    let mut keys: Vec<crate::Id> = held.keys().copied().collect();
    crate::chunks::sort_ids(&mut keys);
    for id in keys {
        let of_key: Vec<(&crate::tracked_struct::Identity, u64)> = held[&id]
            .iter()
            .map(|(identity, made)| (identity, made.as_bits()))
            .collect();
        map.serialize_entry(
            &format!("{}{}", super::persistence::HELD, id.as_bits()),
            &of_key,
        )?;
    }
    Ok(())
}

/// A kept memo as writing the kept results sees it: its header, and its encoding as it is saved.
pub(super) trait VariantMemo<Db: Database>: super::delete::Headed<Db = Db> {
    fn encode(
        &self,
        zalsa: &Zalsa<Db>,
        errors: Option<&crate::save::SaveContext>,
        read: &crate::variants::Read<Db>,
        parts: VariantParts,
    ) -> Result<Vec<u8>, rmp_serde::encode::Error>;
}

/// One kept result as it is written: what it read and its memo if it is in memory, and the bytes it has saved, which are made when it has none.
pub(super) struct KeptRef<'a, Db: Database, V> {
    pub(super) held: Option<(&'a crate::variants::Read<Db>, &'a V)>,
    pub(super) saved: &'a mut Option<Arc<[u8]>>,
    pub(super) idle_since: Option<u64>,
}

/// Bytes written as a byte string.
struct AsBytes<'a>(&'a [u8]);

impl serde::Serialize for AsBytes<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

/// The kept results (see `crate::variants`), an entry for each key and in the order of the keys, so that they are cut and taken from the last state as the
/// memos are. Each result is the bytes it has, and is encoded only when it has none. Gives how many are kept in memory only.
pub(super) fn write_kept<M: serde::ser::SerializeMap, Db: Database, V: VariantMemo<Db>>(
    map: &mut M,
    errors: Option<&crate::save::SaveContext>,
    name: &'static str,
    zalsa: &Zalsa<Db>,
    kept: &mut [(crate::Id, Vec<KeptRef<'_, Db, V>>)],
) -> Result<u64, M::Error> {
    kept.sort_unstable_by_key(|(id, _)| id.as_bits());
    let mut native_only_variants = 0u64;
    for (id, of_key) in kept.iter_mut() {
        for result in of_key.iter_mut().filter(|result| result.saved.is_none()) {
            let Some((read, memo)) = result.held else {
                continue;
            };
            // These variants retain native payloads or unsaved producer identities.
            // Keep them usable in memory; a restart uses native replay.
            if !read.is_persistable() {
                native_only_variants += 1;
                continue;
            }
            let parts = variant_parts(zalsa, read, memo.header());
            let bytes = memo.encode(zalsa, errors, read, parts).map_err(|source| {
                crate::save::encode_error(
                    errors,
                    crate::SaveErrorKind::Variant { query: name },
                    source,
                )
            })?;
            crate::variants::ENCODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            *result.saved = Some(Arc::from(bytes));
        }
        let mut results: Vec<(Option<u64>, AsBytes<'_>)> = of_key
            .iter()
            .filter_map(|result| {
                result
                    .saved
                    .as_deref()
                    .map(|saved| (result.idle_since, AsBytes(saved)))
            })
            .collect();
        sort_by_bytes(&mut results);
        map.serialize_entry(
            &format!("{}{}", super::persistence::KEPT, id.as_bits()),
            &results,
        )?;
    }
    Ok(native_only_variants)
}

/// `results` in the order of their bytes: not compiled for each query.
#[inline(never)]
fn sort_by_bytes(results: &mut [(Option<u64>, AsBytes<'_>)]) {
    results.sort_unstable_by_key(|result| result.1.0);
}
