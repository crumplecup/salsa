//! Bulk certification: showing, without running a query, which memos cannot be out of date, and saying so.
//!
//! Verifying a memo walks what it read, and a memo that a write could not have reached is walked all the same: a flip of a cfg writes
//! one input and makes salsa walk every memo made at or below its durability, to find that nearly none of them read it. The walk of one
//! memo is cheap, and there are a million of them.
//!
//! The rule of verification is that a memo is valid in this revision if nothing it read changed after the revision it was last verified
//! in, where what it read that is a query is first brought up to date. Certification applies that rule to every memo at once, from the
//! bottom, and runs nothing: a memo is shown valid when every input it read last changed no later than it was verified, and every query
//! it read is shown valid in turn and last changed no later either. Such a memo is marked verified now, as a shallow verification marks
//! one, with what it output validated. A memo that cannot be shown valid is left alone for verification to walk as it would have: it may
//! be valid all the same (what it read ran again to the value it had), or it may have to run again.
//!
//! So certification can only do what verification would have done, and verification of a certified memo is free. It decides nothing that
//! verification would not: the sources of a change are read from the same records verification reads (`field_changed_at` for inputs, tracked
//! fields and keyed entries, the memo's own `changed_at` for a query, the revision of the last write of a durability for a watermark, the
//! ingredient's own answer for an interned value), and a dependency of a kind that is none of them leaves its reader to verification.
//!
//! The effect is to shrink what a write costs from the memos that could have read the written input, which is all of them that
//! verification cannot rule out cheaply, to the memos that did: certify after the write, then verify, and verification walks only what
//! certification could not show unchanged. Call it again after running what is known to change (a query that reads the written input and
//! backdates), and what read that query is shown unchanged in turn.

use crate::Revision;
use crate::database::RawDatabase;
use crate::hash::FxHashMap;
use crate::key::DatabaseKeyIndex;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryEdgeKind};
use std::time::Instant;

#[cfg(feature = "accumulator")]
use crate::accumulator::accumulated_map::InputAccumulatedValues;

/// Both channels of a query's verification result. Accumulated values can change
/// even when the return value is backdated.
#[derive(Clone, Copy)]
struct Valid {
    changed_at: Revision,
    #[cfg(feature = "accumulator")]
    accumulated: InputAccumulatedValues,
}

impl Valid {
    fn value(changed_at: Revision) -> Self {
        Self {
            changed_at,
            #[cfg(feature = "accumulator")]
            accumulated: InputAccumulatedValues::Empty,
        }
    }
}

/// What a certification found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CertifyReport {
    /// How many memos there are.
    pub memos: u64,
    /// How many were already verified in the current revision.
    pub already_current: u64,
    /// How many no input of their durability has changed since they were verified: valid as a shallow verification finds them, and
    /// neither read nor marked here. What a write of a low durability costs the rest of the world is this, and nothing more.
    pub valid_by_durability: u64,
    /// How many were shown valid, and marked verified.
    pub certified: u64,
    /// How many could not be shown valid, and are left to verification.
    pub left: u64,
    /// How many dependencies (edges of memos and members of sets) were looked at.
    pub edges: u64,
    /// How many memos were left because what they read is nested too deeply to follow here.
    pub too_deep: u64,
    /// How long it took, in microseconds.
    pub micros: u64,
    /// Which queries were left, and what they were left for: the kind of dependency that could not be shown unchanged, with how many
    /// memos of that query it kept. The most first.
    pub left_for: Vec<(String, u64)>,
    /// Which queries were shown valid and marked, with how many memos of each: the most first. What a pass spends its time on.
    pub certified_for: Vec<(String, u64)>,
}

thread_local! {
    /// Whether this thread is scanning the database's structs while it holds the database exclusively.
    static EXCLUSIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the scan of structs under way on this thread holds the database exclusively, and so needs no lock and marks no value as used.
pub(crate) fn scanning_exclusively() -> bool {
    EXCLUSIVE.with(std::cell::Cell::get)
}

/// Says, until it is dropped, that this thread scans the database's structs with exclusive access.
struct Exclusive;

impl Exclusive {
    fn scan() -> Self {
        EXCLUSIVE.with(|flag| flag.set(true));
        Self
    }
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        EXCLUSIVE.with(|flag| flag.set(false));
    }
}

/// How deep a chain of queries reading queries is followed. A deeper one is left to verification, which has a stack for it.
const DEPTH: usize = 4_000;

/// How many kinds of leaving are named in a report.
const NAMED: usize = 40;

/// Where a memo stands.
#[derive(Clone, Copy)]
enum Standing {
    /// Valid in the current revision, with its value revision and accumulator summary.
    Valid(Valid),
    /// Not shown valid.
    Left,
    /// Being looked at: a query that reads itself is not shown valid.
    Reading,
}

/// What kind of thing the dependencies on an ingredient are, found once for the ingredient.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A query.
    Query,
    /// An interned value: valid, or its slot was reused, whatever revision is asked.
    Interned,
    /// Anything else, which says when it last changed if it is an input's field, a tracked struct's field or a keyed entry.
    Record,
}

/// Why a memo cannot be shown valid by what it read.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Unshown {
    /// Explicitly invalidated: only execution can make this memo current again.
    OutOfDate,
    /// Its value is provisional, or it was part of a cycle.
    Provisional,
    /// Its value was assigned by another query (`specify`).
    Specified,
    /// It read something untracked, so what it read is not all there is.
    Untracked,
}

/// What kept a memo from being shown valid.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Blocker {
    /// The memo itself cannot be shown valid by what it read: it is no more than that.
    Itself(Unshown),
    /// What it read is nested too deeply to follow here.
    TooDeep,
    Watermark,
    Set,
    /// A dependency on this ingredient, and whether it was known to have changed (and not only unknown).
    Ingredient(crate::zalsa::IngredientIndex, bool),
}

struct Pass<'z> {
    zalsa: &'z Zalsa,
    db: RawDatabase<'z>,
    now: Revision,
    kinds: Vec<Option<Kind>>,
    standing: FxHashMap<DatabaseKeyIndex, Standing>,
    /// For each restored set, the latest value revision and combined accumulator summary,
    /// or `None` if a member is not known.
    sets: FxHashMap<u32, Option<Valid>>,
    /// For what answers the same whatever revision is asked (an interned value): the answer, as the revision it changed in.
    answers: FxHashMap<DatabaseKeyIndex, Revision>,
    depth: usize,
    report: CertifyReport,
    /// Which queries were left for what, counted by ingredient index and kind of blocker, named when the report is made.
    left_for: FxHashMap<(crate::zalsa::IngredientIndex, Blocker), u64>,
    /// How many memos of each query were shown valid and marked.
    certified_for: FxHashMap<crate::zalsa::IngredientIndex, u64>,
}

/// Show every memo that can be shown valid without running anything, and mark it verified in the current revision.
///
/// # Safety
///
/// The caller has exclusive access to the database: no query runs, and nothing is written, while this does.
pub(crate) unsafe fn certify(zalsa: &Zalsa, db: RawDatabase<'_>) -> CertifyReport {
    let started = Instant::now();
    let functions: Vec<_> = zalsa
        .ingredients()
        .filter(|ingredient| ingredient.as_function().is_some())
        .map(|ingredient| ingredient.ingredient_index())
        .collect();
    let mut pass = Pass {
        zalsa,
        db,
        now: zalsa.current_revision(),
        kinds: vec![None; zalsa.ingredients().count()],
        standing: FxHashMap::default(),
        sets: FxHashMap::default(),
        answers: FxHashMap::default(),
        depth: 0,
        report: CertifyReport::default(),
        left_for: FxHashMap::default(),
        certified_for: FxHashMap::default(),
    };
    for index in functions {
        let ingredient = zalsa.lookup_ingredient(index);
        let Some(function) = ingredient.as_function() else {
            continue;
        };
        let keys = {
            let _exclusive = Exclusive::scan();
            function.certify_keys(zalsa)
        };
        for key in keys {
            pass.settle(DatabaseKeyIndex::new(index, key));
        }
    }
    pass.report.memos = pass.report.already_current
        + pass.report.valid_by_durability
        + pass.report.certified
        + pass.report.left;
    pass.report.micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    pass.name_what_was_left();
    ::tracing::info!(
        target: "salsa::certify",
        memos = pass.report.memos,
        already_current = pass.report.already_current,
        valid_by_durability = pass.report.valid_by_durability,
        certified = pass.report.certified,
        left = pass.report.left,
        edges = pass.report.edges,
        too_deep = pass.report.too_deep,
        micros = pass.report.micros,
        "memos shown valid without running a query"
    );
    pass.report
}

impl Pass<'_> {
    /// The revision the memo of `key` last changed in, if it is valid in the current revision, shown so here if it was not already.
    /// `None` if it is not a query, has no memo, or could not be shown valid.
    fn settle(&mut self, key: DatabaseKeyIndex) -> Option<Valid> {
        match self.standing.get(&key) {
            Some(Standing::Valid(changed_at)) => return Some(*changed_at),
            Some(Standing::Left | Standing::Reading) => return None,
            None => {}
        }
        let ingredient = self.zalsa.lookup_ingredient(key.ingredient_index());
        let function = ingredient.as_function()?;
        // SAFETY: The caller of `certify` has exclusive access to the database.
        // A key of the struct that has no memo of this query is not a memo: nothing is kept of it.
        let view = unsafe { function.certify_view(self.zalsa, key.key_index()) }?;
        if view.unshown == Some(Unshown::OutOfDate) {
            return self.leave(key, Some(Blocker::Itself(Unshown::OutOfDate)));
        }
        let valid = Valid {
            changed_at: view.changed_at,
            #[cfg(feature = "accumulator")]
            accumulated: view.accumulated(),
        };
        if view.verified_at == self.now {
            self.report.already_current += 1;
            self.standing.insert(key, Standing::Valid(valid));
            return Some(valid);
        }
        // Verification would not walk it: what a write that no input of its durability is can reach is not for a pass to look at either.
        if view.valid_by_durability {
            self.report.valid_by_durability += 1;
            self.standing.insert(key, Standing::Valid(valid));
            return Some(valid);
        }
        let Some(edges) = view.edges else {
            return self.leave(key, view.unshown.map(Blocker::Itself));
        };
        if self.depth >= DEPTH {
            self.report.too_deep += 1;
            return self.leave(key, Some(Blocker::TooDeep));
        }
        self.standing.insert(key, Standing::Reading);
        self.depth += 1;
        let mut blocked = None;
        #[cfg(feature = "accumulator")]
        let mut inputs = InputAccumulatedValues::Empty;
        for edge in edges {
            // What a memo output is not what it read.
            if edge.kind() == QueryEdgeKind::Output && !edge.is_summary() {
                continue;
            }
            self.report.edges += 1;
            match self.change_of(edge) {
                Some(valid) if valid.changed_at <= view.verified_at => {
                    #[cfg(feature = "accumulator")]
                    {
                        inputs |= valid.accumulated;
                    }
                }
                outcome => {
                    blocked = Some(self.blocker(edge, outcome.is_some()));
                    break;
                }
            }
        }
        self.depth -= 1;
        if let Some(blocker) = blocked {
            return self.leave(key, Some(blocker));
        }
        view.mark(
            self.zalsa,
            key,
            #[cfg(feature = "accumulator")]
            inputs,
        );
        let valid = Valid {
            changed_at: view.changed_at,
            #[cfg(feature = "accumulator")]
            accumulated: view.accumulated(),
        };
        self.report.certified += 1;
        *self
            .certified_for
            .entry(key.ingredient_index())
            .or_default() += 1;
        self.standing.insert(key, Standing::Valid(valid));
        Some(valid)
    }

    fn leave(&mut self, key: DatabaseKeyIndex, blocker: Option<Blocker>) -> Option<Valid> {
        self.report.left += 1;
        self.standing.insert(key, Standing::Left);
        if let Some(blocker) = blocker {
            *self
                .left_for
                .entry((key.ingredient_index(), blocker))
                .or_default() += 1;
        }
        None
    }

    fn blocker(&self, edge: QueryEdge, changed: bool) -> Blocker {
        if edge.is_watermark() {
            Blocker::Watermark
        } else if edge.is_set() {
            Blocker::Set
        } else {
            Blocker::Ingredient(edge.key().ingredient_index(), changed)
        }
    }

    /// Say which queries were left for what, by their names, most first.
    fn name_what_was_left(&mut self) {
        let name_of =
            |index: crate::zalsa::IngredientIndex| self.zalsa.lookup_ingredient(index).debug_name();
        let mut named: Vec<(String, u64)> = self
            .left_for
            .iter()
            .map(|((query, blocker), count)| {
                let blocker = match blocker {
                    Blocker::Itself(Unshown::OutOfDate) => "itself requires reexecution".to_owned(),
                    Blocker::Itself(Unshown::Provisional) => {
                        "itself provisional or in a cycle".to_owned()
                    }
                    Blocker::Itself(Unshown::Specified) => {
                        "itself assigned by another query".to_owned()
                    }
                    Blocker::Itself(Unshown::Untracked) => {
                        "itself read something untracked".to_owned()
                    }
                    Blocker::TooDeep => "what it read is nested too deeply".to_owned(),
                    Blocker::Watermark => "watermark changed".to_owned(),
                    Blocker::Set => "a set changed or is not known".to_owned(),
                    Blocker::Ingredient(index, changed) => {
                        format!(
                            "{} {}",
                            name_of(*index),
                            if *changed { "changed" } else { "not shown" }
                        )
                    }
                };
                (format!("{}: {blocker}", name_of(*query)), *count)
            })
            .collect();
        named.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        named.truncate(NAMED);
        self.report.left_for = named;
        let mut marked: Vec<(String, u64)> = self
            .certified_for
            .iter()
            .map(|(query, count)| (name_of(*query).to_owned(), *count))
            .collect();
        marked.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        marked.truncate(NAMED);
        self.report.certified_for = marked;
    }

    /// What kind of thing the dependencies on the ingredient at `index` are.
    fn kind_of(&mut self, index: crate::zalsa::IngredientIndex) -> Kind {
        let at = index.as_u32() as usize;
        if let Some(Some(kind)) = self.kinds.get(at) {
            return *kind;
        }
        let ingredient = self.zalsa.lookup_ingredient(index);
        let kind = if ingredient.as_function().is_some() {
            Kind::Query
        } else if ingredient.answers_without_a_revision() {
            Kind::Interned
        } else {
            Kind::Record
        };
        if at >= self.kinds.len() {
            self.kinds.resize(at + 1, None);
        }
        self.kinds[at] = Some(kind);
        kind
    }

    /// The value revision and accumulator summary for `edge`, as verification
    /// would find them, or `None` if that is not known here.
    fn change_of(&mut self, edge: QueryEdge) -> Option<Valid> {
        // Inputs that rarely change are one edge: out of date if any input of that durability changed.
        if edge.is_watermark() {
            return Some(Valid::value(
                self.zalsa
                    .last_changed_revision(crate::flatten::WATERMARK_DURABILITY),
            ));
        }
        // A restored memo's dependencies that other memos share are one edge, for the set.
        if let Some(id) = edge.restored_set() {
            return self.set_change(id);
        }
        let target = edge.key();
        match self.kind_of(target.ingredient_index()) {
            // A query: it is brought up to date by being shown valid, and its own record says when it last changed.
            Kind::Query => self.settle(target),
            // An interned value: valid, or its slot was reused, whatever revision is asked about. Asking is what keeps it alive in
            // this revision, as verification of a memo that reads it does.
            Kind::Interned => {
                if let Some(answer) = self.answers.get(&target) {
                    return Some(Valid::value(*answer));
                }
                let ingredient = self.zalsa.lookup_ingredient(target.ingredient_index());
                // SAFETY: The caller of `certify` has exclusive access, and `db` is the database of `ingredient`.
                let answer = match unsafe {
                    ingredient.maybe_changed_after(
                        self.zalsa,
                        self.db,
                        target.key_index(),
                        Revision::start(),
                    )
                } {
                    crate::function::VerifyResult::Changed => Revision::max(),
                    crate::function::VerifyResult::Unchanged { .. } => Revision::start(),
                };
                self.answers.insert(target, answer);
                Some(Valid::value(answer))
            }
            // An input's field, a tracked struct's field, a keyed entry: its record says.
            Kind::Record => self
                .zalsa
                .lookup_ingredient(target.ingredient_index())
                .field_changed_at(self.zalsa, target.key_index())
                .map(Valid::value),
        }
    }

    /// Combine value revisions and accumulator summaries for a restored set,
    /// or return `None` if a member is not known.
    fn set_change(&mut self, id: crate::flatten::RestoredSetId) -> Option<Valid> {
        let number = id.number();
        if let Some(known) = self.sets.get(&number) {
            return *known;
        }
        let set = crate::flatten::shared_set(id);
        let mut latest = Valid::value(Revision::start());
        let mut known = true;
        for member in set.edges() {
            self.report.edges += 1;
            match self.change_of(member) {
                Some(valid) => {
                    latest.changed_at = latest.changed_at.max(valid.changed_at);
                    #[cfg(feature = "accumulator")]
                    {
                        latest.accumulated |= valid.accumulated;
                    }
                }
                None => {
                    known = false;
                    break;
                }
            }
        }
        let change = known.then_some(latest);
        self.sets.insert(number, change);
        change
    }
}
