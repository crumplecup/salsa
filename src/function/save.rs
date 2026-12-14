//! The stages of saving the memos of one ingredient, which look at a memo's header and what is true of it, and nothing of the
//! query's type: they are compiled once, and the save of each query is only what writes the value.
//!
//! A stage is a type that is made by the one before, so that a memo is not written before the memos are looked at and put in
//! order.

use super::memo::MemoHeader;
use super::persistence::{Flat, entry_key, flat_of};
use crate::IngredientIndex;
use crate::flatten::{EdgeFlattener, FlattenStats, LeafSet, Runs, SavedSets};
use crate::hash::FxHashMap;
use crate::key::DatabaseKeyIndex;
use crate::sync::Arc;
use crate::zalsa::{MemoReader, Zalsa};

/// What a save asks of a memo that is its value's, and not its header's.
#[derive(Clone, Copy)]
pub(super) struct Facts {
    /// The memo is what a restore made of the state, with the value as bytes.
    pub(super) from_state: bool,
    /// Its value was decoded from them.
    pub(super) holds_decoded: bool,
    /// The bytes it was restored as are what it would be saved as.
    pub(super) bytes_hold: bool,
    /// Its value is in memory.
    pub(super) in_memory: bool,
}

/// The memos of an ingredient being looked at, one at a time as they are met: what is kept of each is what the stages after it ask.
pub(super) struct Looking<'a> {
    zalsa: &'a Zalsa,
    reader: &'a MemoReader<'a>,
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
    headers: Vec<&'a MemoHeader>,
    clean: Vec<bool>,
    explain: bool,
    shown: u32,
}

impl<'a> Looking<'a> {
    pub(super) fn new(
        reader: &'a MemoReader<'a>,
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
    pub(super) fn look(&mut self, entry: DatabaseKeyIndex, header: &'a MemoHeader, facts: Facts) {
        let zalsa = self.zalsa;
        let keeping = self.keeping;
        self.count += 1;
        if self.counting_use {
            if facts.from_state {
                self.used[0] += 1;
                self.used[1] += u64::from(facts.holds_decoded);
                self.used[2] += u64::from(header.verified_at.load() == zalsa.current_revision());
            } else {
                self.used[3] += 1;
            }
        }
        // A memo as the state held it keeps its bytes whatever else changed: not flattened.
        let lap = std::time::Instant::now();
        let replay = header.accumulator_replay_for_save(self.reader, &mut self.flattener);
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
        let clean = keeping.is_some() && replay.is_none() && facts.bytes_hold;
        if !clean {
            let why = if keeping.is_none() {
                0
            } else if replay.is_some() {
                1
            } else if !facts.from_state {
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
        } else if facts.in_memory {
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
                        .lookup_ingredient(edge.key().ingredient_index())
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
                                .lookup_ingredient(edge.key().ingredient_index())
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
                && let Some(path) =
                    crate::flatten::explain_low_crate_data(self.reader, header.origin().edges())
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
    pub(super) fn finish(self) -> Looked {
        let after_looking = self.started.elapsed();
        let mut reads = crate::chunks::Reads::new(&self.names);
        for header in &self.headers {
            reads.next_entry();
            for edge in header.origin().edges() {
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
