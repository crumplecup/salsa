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

use crate::Database;
use crate::Revision;
use crate::flatten::Dependency;
use crate::function::{CertifyView, MemoHeader, Shown};
use crate::hash::FxHashMap;
use crate::key::DatabaseKeyIndex;
use crate::zalsa::{MemoInspection, Zalsa};
use crate::zalsa_local::{QueryEdge, QueryEdgeKind};
use std::time::Instant;

/// The proof that everything a memo read was shown unchanged since it was verified, which only the walk here makes.
pub(crate) struct Certified<'v, 'db, Db: Database>(&'v CertifyView<'db, Db>);

impl<'v, 'db, Db: Database> Certified<'v, 'db, Db> {
    pub(crate) fn view(&self) -> &'v CertifyView<'db, Db> {
        self.0
    }
}

impl<'db, Db: Database> Shown<'db, Db> for Certified<'_, 'db, Db> {
    fn header(self) -> &'db MemoHeader<Db> {
        self.0.memo_header()
    }
}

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

struct Pass<'z, Db: Database> {
    zalsa: &'z Zalsa<Db>,
    inspection: &'z MemoInspection<'z, Db>,
    now: Revision,
    kinds: Vec<Option<Kind>>,
    standing: FxHashMap<DatabaseKeyIndex, Standing>,
    /// For each restored set, the latest value revision and combined accumulator summary,
    /// or `None` if a member is not known.
    sets: FxHashMap<u32, Option<Valid>>,
    /// The same for each run of positions in the list of edges of an ingredient (which `(list, first, length)` says), so that a
    /// run that many sets have is combined once: the sets of the memos of a crate are the files of the crate and a few edges each.
    runs: FxHashMap<(u32, u32, u32), Option<Valid>>,
    /// For each list of edges of an ingredient, what each position's edge says when it has been asked, so that an edge is looked at
    /// once however many runs and sets it is in.
    positions: FxHashMap<u32, Vec<Option<Option<Valid>>>>,
    /// For what answers the same whatever revision is asked (an interned value): the answer, as the revision it changed in.
    answers: FxHashMap<DatabaseKeyIndex, Revision>,
    depth: usize,
    /// Whether the memos that are valid already, or by durability, were counted when they were first looked at (and are not counted
    /// again when what depends on them asks).
    quick_counted: bool,
    report: CertifyReport,
    /// Which queries were left for what, counted by ingredient index and kind of blocker, named when the report is made.
    left_for: FxHashMap<(crate::zalsa::IngredientIndex, Blocker), u64>,
    /// How many memos of each query were shown valid and marked.
    certified_for: FxHashMap<crate::zalsa::IngredientIndex, u64>,
}

/// Show every memo that can be shown valid without running anything, and mark it verified in the current revision.
pub(crate) fn certify<Db: Database>(zalsa: &mut Zalsa<Db>) -> CertifyReport {
    let started = Instant::now();
    let guard = zalsa.exclusive_memos();
    let inspection = guard.inspection();
    let zalsa = inspection.storage();
    let functions: Vec<_> = zalsa
        .ingredients()
        .filter(|ingredient| ingredient.is_function())
        .map(|ingredient| ingredient.ingredient_index())
        .collect();
    let mut pass = Pass {
        zalsa,
        inspection: &inspection,
        now: zalsa.current_revision(),
        kinds: vec![None; zalsa.ingredients().count()],
        standing: FxHashMap::default(),
        sets: FxHashMap::default(),
        runs: FxHashMap::default(),
        positions: FxHashMap::default(),
        answers: FxHashMap::default(),
        depth: 0,
        quick_counted: false,
        report: CertifyReport::default(),
        left_for: FxHashMap::default(),
        certified_for: FxHashMap::default(),
    };
    // Most memos are as verified as a pass could show them, and are not looked at again: those are counted where they are found, and
    // the others are settled, by what they read.
    let mut unsettled = Vec::new();
    for index in functions {
        let mut current = 0;
        let mut durable = 0;
        inspection.for_each_certify_view(index, |key, view| {
            if view.unshown == Some(Unshown::OutOfDate) {
                unsettled.push(key);
            } else if view.verified_at == pass.now {
                current += 1;
            } else if view.valid_by_durability {
                durable += 1;
            } else {
                unsettled.push(key);
            }
        });
        pass.report.already_current += current;
        pass.report.valid_by_durability += durable;
    }
    pass.quick_counted = true;
    for key in unsettled {
        pass.settle(key, zalsa.reading());
    }
    pass.report.memos = pass.report.already_current
        + pass.report.valid_by_durability
        + pass.report.certified
        + pass.report.left;
    pass.report.micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    pass.name_what_was_left();
    crate::tracing::diag!(INFO, target: "salsa::certify",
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

impl<Db: Database> Pass<'_, Db> {
    /// The revision the memo of `key` last changed in, if it is valid in the current revision, shown so here if it was not already.
    /// `None` if it is not a query, has no memo, or could not be shown valid.
    fn settle(
        &mut self,
        key: DatabaseKeyIndex,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<Valid> {
        match self.standing.get(&key) {
            Some(Standing::Valid(changed_at)) => return Some(*changed_at),
            Some(Standing::Left | Standing::Reading) => return None,
            None => {}
        }
        let view = self.inspection.certify_view(key)?;
        if view.unshown == Some(Unshown::OutOfDate) {
            return self.leave(key, Some(Blocker::Itself(Unshown::OutOfDate)));
        }
        let valid = Valid {
            changed_at: view.changed_at,
            #[cfg(feature = "accumulator")]
            accumulated: view.accumulated(reading),
        };
        if view.verified_at == self.now {
            if !self.quick_counted {
                self.report.already_current += 1;
            }
            self.standing.insert(key, Standing::Valid(valid));
            return Some(valid);
        }
        // Verification would not walk it: what a write that no input of its durability is can reach is not for a pass to look at either.
        if view.valid_by_durability {
            if !self.quick_counted {
                self.report.valid_by_durability += 1;
            }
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
            match self.change_of(edge, reading) {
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
        CertifyView::mark(
            Certified(&view),
            self.zalsa,
            key,
            #[cfg(feature = "accumulator")]
            inputs,
        );
        let valid = Valid {
            changed_at: view.changed_at,
            #[cfg(feature = "accumulator")]
            accumulated: view.accumulated(reading),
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
        match edge.dependency() {
            Dependency::Watermark => Blocker::Watermark,
            Dependency::Set(_) => Blocker::Set,
            Dependency::Read(edge) => Blocker::Ingredient(edge.key().ingredient_index(), changed),
        }
    }

    /// Say which queries were left for what, by their names, most first.
    fn name_what_was_left(&mut self) {
        let name_of =
            |index: crate::zalsa::IngredientIndex| self.zalsa.ingredient_at(index).debug_name();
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
        let ingredient = self.zalsa.ingredient_at(index);
        let kind = if ingredient.is_function() {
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
    fn change_of(
        &mut self,
        edge: QueryEdge,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<Valid> {
        let target = match edge.dependency() {
            // Inputs that rarely change are one edge: out of date if any input of that durability changed.
            Dependency::Watermark => {
                return Some(Valid::value(
                    self.zalsa
                        .last_changed_revision(crate::flatten::WATERMARK_DURABILITY),
                ));
            }
            // A restored memo's dependencies that other memos share are one edge, for the set.
            Dependency::Set(id) => return self.set_change(id, reading),
            Dependency::Read(edge) => edge.key(),
        };
        match self.kind_of(target.ingredient_index()) {
            // A query: it is brought up to date by being shown valid, and its own record says when it last changed.
            Kind::Query => self.settle(target, reading),
            // An interned value: valid, or its slot was reused, whatever revision is asked about. Asking is what keeps it alive in
            // this revision, as verification of a memo that reads it does.
            Kind::Interned => {
                if let Some(answer) = self.answers.get(&target) {
                    return Some(Valid::value(*answer));
                }
                let answer = if self.inspection.validate_interned(target) {
                    Revision::start()
                } else {
                    Revision::max()
                };
                self.answers.insert(target, answer);
                Some(Valid::value(answer))
            }
            // An input's field, a tracked struct's field, a keyed entry: its record says.
            Kind::Record => self
                .zalsa
                .ingredient_at(target.ingredient_index())
                .field_changed_at(target.key_index())
                .map(Valid::value),
        }
    }

    /// Combine value revisions and accumulator summaries for a restored set,
    /// or return `None` if a member is not known.
    fn set_change(
        &mut self,
        id: crate::flatten::RestoredSetId,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<Valid> {
        let number = id.number();
        if let Some(known) = self.sets.get(&number) {
            return *known;
        }
        let set = std::sync::Arc::clone(self.zalsa.restored_set(id)?);
        let (list, size) = set.universe();
        let mut latest = Valid::value(Revision::start());
        let mut known = true;
        for &(first, length) in set.runs() {
            match self.run_change(&set, list, size, first, length, reading) {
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

    /// What the `length` edges from position `first` of the list `list` say together, as `set_change` combines them.
    fn run_change(
        &mut self,
        set: &crate::flatten::RestoredSet,
        list: u32,
        size: usize,
        first: u32,
        length: u32,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<Valid> {
        let key = (list, first, length);
        if let Some(known) = self.runs.get(&key) {
            return *known;
        }
        let mut latest = Valid::value(Revision::start());
        let mut known = true;
        for position in first as usize..(first + length) as usize {
            let said = match self.positions.get(&list).and_then(|it| it.get(position)) {
                Some(Some(said)) => *said,
                _ => {
                    self.report.edges += 1;
                    let said = self.change_of(set.listed()[position], reading);
                    let positions = self
                        .positions
                        .entry(list)
                        .or_insert_with(|| vec![None; size]);
                    positions[position] = Some(said);
                    said
                }
            };
            match said {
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
        self.runs.insert(key, change);
        change
    }
}
