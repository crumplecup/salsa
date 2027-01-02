//! Flattening a query's dependencies down to what is persisted, once per query.
//!
//! A persisted memo's dependencies are rewritten before it is saved: the queries that
//! are not themselves persisted are replaced by the persisted inputs they read (see
//! `Ingredient::collect_minimum_serialized_edges`). Walking those queries afresh for every
//! persisted memo costs the number of persisted memos times the size of the graph each one
//! reaches, and a rust-analyzer-sized graph is millions of queries. The set of persisted
//! edges a query reaches does not depend on who asks, so it is worked out once and kept.
//!
//! The sets are bitsets over the edges seen so far, shared: two queries that reach the same
//! edges hold the same set, so a persisted memo can say "the edges of this set" instead of
//! listing them, and the file holds each distinct set once.
//!
//! Queries that call each other (rust-analyzer has large groups of them) all reach the same
//! persisted edges, so they are worked out together: a walk is Tarjan's strongly connected
//! components algorithm, and when the first query of a group finishes, every member of the
//! group is given its result. A query reached again while its group is still open is skipped:
//! the group's first query collects what it reaches. Without that, a group of K queries that
//! all call each other is walked along every path through it, K! times.

use crate::Database;
#[cfg(feature = "persistence")]
use crate::durability::Durability;
#[cfg(feature = "persistence")]
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
#[cfg(feature = "persistence")]
use crate::sync::Arc;
#[cfg(feature = "persistence")]
use crate::zalsa::MemoReader;
use crate::zalsa::Zalsa;
use crate::zalsa_local::QueryEdge;

/// Inputs of this durability or higher are summarized by one edge in a persisted memo (see
/// [`QueryEdge::watermark`]): they are the library's and the crate graph's, thousands for a
/// memo that reads a definition map, and they change together and rarely.
#[cfg(feature = "persistence")]
pub(crate) const WATERMARK_DURABILITY: Durability = Durability::HIGH;

/// Say, as an event, that a memo was found out of date because of the dependency `edge`: the
/// memo's query and key, and the input's field and key. One event for each memo, at the place it
/// is found, so that a log holds the answer to whatever is asked of it afterwards (the keys are
/// those of the structs, to be joined with a table of what they are). It says the revision it was found
/// in and the one the memo was last verified at: a memo not verified since a restore is one the restore
/// gave, found out of date before anything of this process made it so.
pub(crate) fn stale_event<Db: Database>(
    zalsa: &Zalsa<Db>,
    statistics: &mut crate::statistics::Statistics,
    edge: QueryEdge,
    memo: crate::key::DatabaseKeyIndex,
    verified_at: crate::Revision,
) {
    statistics.note_stale(zalsa, edge, memo);
    crate::tracing::diag!(DEBUG, target: "salsa::stale",
        memo = zalsa.ingredient_at(memo.ingredient_index()).debug_name(),
        memo_key = memo.key_index().as_bits(),
        changed = if edge.is_watermark() {
            "<watermark>"
        } else {
            zalsa.ingredient_at(edge.key().ingredient_index()).debug_name()
        },
        changed_key = edge.key().key_index().as_bits(),
        found_in = ?zalsa.current_revision(),
        verified_at = ?verified_at,
        "a memo is out of date"
    );
}

/// Say, as an event, that a memo was found out of date by its own state, with no dependency to name: it was flagged to run
/// again (a restore gives that flag to a memo the save wrote as to be run), it is provisional, it took part in a cycle, it was
/// assigned by another query, or it read something outside what is tracked. The reasons a memo is out of date that name a
/// dependency are said by [`stale_event`].
pub(crate) fn own_state_event<Db: Database>(
    zalsa: &Zalsa<Db>,
    memo: crate::key::DatabaseKeyIndex,
    reason: &'static str,
    verified_at: crate::Revision,
) {
    crate::tracing::diag!(DEBUG, target: "salsa::stale",
        memo = zalsa.ingredient_at(memo.ingredient_index()).debug_name(),
        memo_key = memo.key_index().as_bits(),
        reason,
        found_in = ?zalsa.current_revision(),
        verified_at = ?verified_at,
        "a memo is out of date by its own state"
    );
}

/// A set of persisted edges, as the runs of consecutive numbers the edges have in one
/// [`EdgeFlattener`]: `(first, how many)`, sorted, and neither overlapping nor adjacent, so a set has
/// one form and equal sets are equal runs. The edges of a crate's files are numbered one after another
/// as they are first reached, so a set is a few long runs, and it takes what it holds and not how
/// wide the universe it is among is: a set of one edge numbered a million is one run.
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[derive(Clone, PartialEq, Eq, Hash, Debug, Default)]
pub struct Runs(Box<[(u32, u32)]>);

#[cfg(feature = "persistence")]
impl Runs {
    /// The runs, in order.
    pub fn runs(&self) -> &[(u32, u32)] {
        &self.0
    }

    /// How many numbers are in the set.
    pub fn len(&self) -> u64 {
        self.0.iter().map(|(_, length)| u64::from(*length)).sum()
    }

    /// Whether the set has no numbers.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The numbers in the set, in order.
    pub fn numbers(&self) -> impl Iterator<Item = u32> + '_ {
        self.0
            .iter()
            .flat_map(|(first, length)| *first..*first + *length)
    }
}

/// A set shared by every query that reaches exactly these edges.
#[cfg(feature = "persistence")]
pub(crate) type LeafSet = Arc<Runs>;

/// What the queries a walk passes through say about the set it found: the latest revision any of
/// them changed at, and whether the walk can be trusted to have seen everything they read.
///
/// A persisted memo verified at revision `r` is still valid when none of this has changed since:
/// no input in its set (checked once for all the memos that share the set) and none of the queries
/// between it and the inputs (`changed` is not after `r`). A query between that is out of date
/// has an input in the set that changed, so it is not missed. A walk that met a query it cannot
/// read as a plain derived one (an untracked read, a value assigned by another query, no memo at
/// all where one was read) is not trusted, and the memo is verified by walking what it reads.
#[cfg(feature = "persistence")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Closure {
    pub(crate) changed: crate::Revision,
    pub(crate) trusted: bool,
}

#[cfg(feature = "persistence")]
impl Closure {
    /// The closure of nothing: it has changed at no revision and has met nothing wrong.
    pub(crate) fn nothing() -> Self {
        Self {
            changed: crate::Revision::start(),
            trusted: true,
        }
    }

    pub(crate) fn merge(&mut self, other: Self) {
        self.changed = self.changed.max(other.changed);
        self.trusted &= other.trusted;
    }
}

/// A set being built: the runs of the numbers put in it and of the sets joined to it, in no order and
/// possibly overlapping, put in order and merged when the set is asked for and now and then while it
/// grows, so that joining the same large set many times does not hold it many times.
/// How many runs a set that is being put together may hold, put in as they come, before they are put in order and merged (and then
/// whenever there are twice as many as there were then). The sets that a query reaches are mostly the same runs, so what is put in
/// is a few hundred runs that are a few dozen once merged, and putting them in order each time it doubles is most of what putting
/// them together costs: the pile is put in order once, at the end, unless it grows past this.
#[cfg(feature = "persistence")]
const NORMALIZE_ABOVE: usize = 4096;

#[cfg(feature = "persistence")]
#[doc(hidden)]
#[derive(Default)]
pub struct RunBuilder {
    runs: Vec<(u32, u32)>,
    /// Where each stretch of `runs` that is in order ends (the sets that were put in are each one, and the numbers put in one at a
    /// time between them are sorted into one), so that putting them in order is merging the stretches, which are mostly the same
    /// runs, and not sorting what is known to be nearly so.
    ends: Vec<usize>,
    /// How many runs there were when they were last put in order.
    ordered: usize,
}

/// Put `run` after the last of `runs` that is at `base` or later (what is before `base` is of another merge), joined to it if it
/// overlaps or follows it. `run` must not start before that one does.
#[cfg(feature = "persistence")]
#[inline]
fn push_joined(runs: &mut Vec<(u32, u32)>, base: usize, run: (u32, u32)) {
    let (first, length) = run;
    if runs.len() > base
        && let Some((before, span)) = runs.last_mut()
        && u64::from(first) <= u64::from(*before) + u64::from(*span)
    {
        let end = (u64::from(first) + u64::from(length)).max(u64::from(*before) + u64::from(*span));
        *span = u32::try_from(end - u64::from(*before)).expect("fewer than 2^32 edges");
        return;
    }
    runs.push(run);
}

/// `a` and `b`, which are each in order, as one that is, put on the end of `into`, with the runs that overlap or follow one another
/// joined.
///
/// It steps through the two by position and not by iterators with a peek: what it costs in a save followed how the iterators were
/// compiled (the same code, in a save of the members of `restore_sets`, was 493M instructions at one time and 714M at another), and a
/// compare and an increment are not something that can be compiled two ways.
#[cfg(feature = "persistence")]
#[inline(never)]
fn merge_joined(a: &[(u32, u32)], b: &[(u32, u32)], into: &mut Vec<(u32, u32)>) {
    let base = into.len();
    let (mut at, mut bt) = (0, 0);
    while let (Some(&x), Some(&y)) = (a.get(at), b.get(bt)) {
        if x <= y {
            at += 1;
            push_joined(into, base, x);
        } else {
            bt += 1;
            push_joined(into, base, y);
        }
    }
    for &run in &a[at..] {
        push_joined(into, base, run);
    }
    for &run in &b[bt..] {
        push_joined(into, base, run);
    }
}

#[cfg(feature = "persistence")]
impl RunBuilder {
    /// Put `number` in the set.
    pub fn set(&mut self, number: u32) {
        match self.runs.last_mut() {
            Some((first, length)) if *first + *length == number => *length += 1,
            _ => self.runs.push((number, 1)),
        }
    }

    /// Put every number of `other` in the set.
    pub fn or(&mut self, other: &Runs) {
        self.or_runs(&other.0);
    }

    /// Put every number of `runs`, which are in order, in the set.
    fn or_runs(&mut self, runs: &[(u32, u32)]) {
        self.end_stretch();
        self.runs.extend_from_slice(runs);
        self.ends.push(self.runs.len());
        if self.runs.len() > NORMALIZE_ABOVE && self.runs.len() > 2 * self.ordered {
            self.normalize();
        }
    }

    /// What was put in one number at a time since the last stretch ended is a stretch, put in order.
    fn end_stretch(&mut self) {
        let from = self.ends.last().copied().unwrap_or(0);
        if from < self.runs.len() {
            self.runs[from..].sort_unstable();
            self.ends.push(self.runs.len());
        }
    }

    /// The runs in order, overlapping and adjacent ones merged: the stretches are merged two by two, which is a few comparisons for
    /// each run, and what the sets share is joined as it is met, so there are fewer each time.
    fn normalize(&mut self) {
        self.end_stretch();
        let mut source = std::mem::take(&mut self.runs);
        let mut ends = std::mem::take(&mut self.ends);
        let mut into: Vec<(u32, u32)> = Vec::with_capacity(source.len());
        let mut next_ends = Vec::with_capacity(ends.len() / 2 + 1);
        // A stretch on its own (a set that was put in, or the numbers that were put in one at a time) may overlap and be adjacent.
        loop {
            into.clear();
            next_ends.clear();
            let mut from = 0;
            let mut pairs = ends.iter().copied();
            while let Some(first) = pairs.next() {
                // The last one of an odd number has no partner: its second half is empty.
                let second = pairs.next().unwrap_or(first);
                merge_joined(&source[from..first], &source[first..second], &mut into);
                from = second;
                next_ends.push(into.len());
            }
            std::mem::swap(&mut source, &mut into);
            std::mem::swap(&mut ends, &mut next_ends);
            if ends.len() <= 1 {
                break;
            }
        }
        self.ordered = source.len();
        self.ends.clear();
        if !source.is_empty() {
            self.ends.push(source.len());
        }
        self.runs = source;
    }

    /// The set of exactly the numbers put in.
    pub fn build(mut self) -> Runs {
        self.normalize();
        Runs(self.runs.into_boxed_slice())
    }
}

/// The persisted edges reached from each query that is not persisted, kept while the memos of one ingredient
/// are serialized, or of every ingredient but the fingerprints while a save lasts (what a query reaches
/// does not depend on which ingredient asks).
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct EdgeFlattener {
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) accumulator_graph: crate::function::accumulator_graph::AccumulatorGraph,
    /// The number of each persisted edge seen, and the edge of each number.
    numbers: FxHashMap<QueryEdge, u32>,
    edges: Vec<QueryEdge>,
    /// Every distinct set, so that equal sets are the same set.
    interned: FxHashSet<LeafSet>,
    /// The finished result for a query: exact, whoever asked, with what its closure says.
    done: FxHashMap<QueryEdge, (LeafSet, Closure)>,
    /// Whether a walk has met a query it expected a memo for and found none.
    pub(crate) met_no_memo: bool,
    /// What the queries reached through a dependency on a tracked struct say, until the memo or
    /// query that depended on it takes them into its own closure.
    pub(crate) carried: Closure,
    /// The ingredient whose memos are being flattened, which a fingerprint's own dependencies do
    /// not stop short of the query it fingerprints for.
    pub(crate) owner: Option<crate::IngredientIndex>,
    /// Whether what a walk says of the kinds of query it passed through is kept (`breadth`, `direct`, `direct_kinds`, `widest_mix`): it
    /// is for the event that a save reports, which is asked for, and costs a hash for each leaf that a query reads.
    diagnostics: bool,
    /// For each kind of query the walk passed through: how many were walked, the edges their sets
    /// reached added up, and the most any one reached. Which kinds make the memos that read them
    /// depend on a great deal, and whether it is all of them or one.
    breadth: FxHashMap<&'static str, (u32, u64, u32)>,
    /// For each kind of query the walk passed through: how many were walked, the leaf edges they
    /// read themselves (not through a query below them) added up, and the most any one read. A kind
    /// that reads a great many itself is one that goes through every file of a crate.
    direct: FxHashMap<&'static str, (u32, u64, u32)>,
    /// For each kind of query: which kinds of leaf (a file's text, a source root, a crate's data)
    /// it read itself, and how many in all.
    direct_kinds: FxHashMap<(&'static str, &'static str), u64>,
    /// For each kind of query: its widest query's size, and which kinds of leaf that one reached,
    /// most first. Says what a query that reaches a great deal reaches (every file's text, every
    /// crate's fingerprint), which the sizes alone do not.
    widest_mix: FxHashMap<&'static str, (u32, String)>,
    /// Queries walked whose group is still open, with the order they were first reached in.
    open: FxHashMap<QueryEdge, usize>,
    /// The open queries, in the order they were first reached.
    stack: Vec<QueryEdge>,
    /// The order the next query walked will be given.
    next: usize,
    /// The earliest open query reached from within the walk of the current query.
    lowlink: usize,
    /// Edges a hook adds, taken to be put in a set.
    scratch: FxIndexSet<QueryEdge>,
    /// The edges of the memo being flattened, kept from one memo to the next so that each is not grown from nothing.
    pub(crate) own: FxIndexSet<QueryEdge>,
    /// The set of each restored set a memo refers to, made once.
    #[cfg(feature = "persistence")]
    restored: FxHashMap<u32, LeafSet>,
    /// The restored sets that have been made as sets, in the order they were: which restored set (by its number) each is.
    restored_log: Vec<(u32, LeafSet)>,
    /// Where the time of `localize` and `localize_extending` went since it was last taken, in microseconds: finding the numbers the sets
    /// have, putting them in order, ranking them, and translating the sets.
    localize_micros: std::cell::Cell<[u64; 4]>,
    /// Bits for making a set from pieces that are not in order: all clear between uses, and as long as the edges there are need.
    scratch_bits: ScratchBits,
    /// The numbers of the edges of each list that restored sets are positions in.
    #[cfg(feature = "persistence")]
    universes: FxHashMap<u32, Arc<NumberedList>>,
    stats: FlattenStats,
}

/// What an [`EdgeFlattener`] holds, for the log.
#[cfg(feature = "persistence")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Footprint {
    /// The persisted edges numbered: a set is a set of positions among these.
    pub universe: u64,
    /// The distinct sets.
    pub sets: u64,
    /// The runs the distinct sets hold between them, each 8 bytes. A set held as the bits of its
    /// numbers took a word for every 64 up to its highest, however few it held.
    pub runs: u64,
    /// The most runs any one set holds.
    pub widest_runs: u64,
    /// The queries whose result is kept, each with a set and a closure.
    pub kept: u64,
}

/// The list of edges the sets are positions in, and the sets, each as runs of it.
#[cfg(feature = "persistence")]
pub(crate) type LocalSets = (Vec<QueryEdge>, Vec<Vec<(u32, u32)>>);

/// What a flattening did, for the log.
#[cfg(feature = "persistence")]
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct FlattenStats {
    /// Queries walked.
    pub(crate) walked: u64,
    /// Queries answered from what was kept.
    pub(crate) reused: u64,
    /// Queries that finished while the group they belong to was still open.
    pub(crate) incomplete: u64,
    /// Distinct sets made.
    pub(crate) sets: u64,
}

#[cfg(feature = "persistence")]
impl Default for EdgeFlattener {
    fn default() -> Self {
        Self {
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            accumulator_graph: Default::default(),
            numbers: FxHashMap::default(),
            edges: Vec::new(),
            interned: FxHashSet::default(),
            done: FxHashMap::default(),
            diagnostics: crate::tracing::diag_enabled!(INFO, target: "salsa::persistence"),
            met_no_memo: false,
            carried: Closure::nothing(),
            owner: None,
            breadth: FxHashMap::default(),
            direct: FxHashMap::default(),
            direct_kinds: FxHashMap::default(),
            widest_mix: FxHashMap::default(),
            open: FxHashMap::default(),
            stack: Vec::new(),
            next: 0,
            lowlink: usize::MAX,
            scratch: FxIndexSet::default(),
            own: FxIndexSet::default(),
            #[cfg(feature = "persistence")]
            restored: FxHashMap::default(),
            restored_log: Vec::new(),
            localize_micros: std::cell::Cell::new([0; 4]),
            scratch_bits: ScratchBits::default(),
            universes: FxHashMap::default(),
            stats: FlattenStats::default(),
        }
    }
}

/// The numbers of the edges of a list that restored sets are positions in, and how many positions from each one on
/// have numbers that follow one another: a run of a set is then a run or a few of numbers, and not a number for each edge.
#[cfg(feature = "persistence")]
struct NumberedList {
    numbers: Vec<u32>,
    together: Vec<u32>,
}

#[cfg(feature = "persistence")]
/// For each number, how many numbers from it on have places one after another in the list, as they are numbered (0 for one that
/// has no place, which `place` says by `u32::MAX`).
fn togetherness(place: &[u32]) -> Vec<u32> {
    let mut together = vec![0u32; place.len() + 1];
    for number in (0..place.len()).rev() {
        together[number] = match place[number] {
            u32::MAX => 0,
            here => {
                1 + if place.get(number + 1) == Some(&(here + 1)) {
                    together[number + 1]
                } else {
                    0
                }
            }
        };
    }
    together
}

/// The `count` numbers that have no place (`u32::MAX`), in order: nearly all of the numbers of a list that was saved before have
/// one, and the scan ends at the last that has not.
#[cfg(feature = "persistence")]
fn unplaced_numbers(position: &[u32], count: usize) -> Vec<u32> {
    let mut unplaced = Vec::with_capacity(count);
    for (number, &place) in position.iter().enumerate() {
        if place == u32::MAX {
            unplaced.push(number as u32);
            if unplaced.len() == count {
                break;
            }
        }
    }
    unplaced
}

/// Which of `unplaced` (in order) are in the run of `length` numbers from `first`, searched for from `cursor`: the runs of a set are
/// in order, so each is looked for after the one before.
#[cfg(feature = "persistence")]
fn unplaced_in_run<'a>(
    unplaced: &'a [u32],
    cursor: &mut usize,
    first: u32,
    length: u32,
) -> &'a [u32] {
    let from = *cursor + unplaced[*cursor..].partition_point(|&number| number < first);
    let to = from + unplaced[from..].partition_point(|&number| number < first + length);
    *cursor = to;
    &unplaced[from..to]
}

/// A run of this many numbers or fewer is looked at number by number, and a longer one is searched for the numbers that are not placed:
/// a look is a few instructions for each number and a search is a few hundred for the run, so a search is for a run that has more
/// than a score or so.
#[cfg(feature = "persistence")]
const SHORT_RUN: u32 = 24;

/// A run: the first number and how many there are.
#[cfg(feature = "persistence")]
type Run = (u32, u32);

/// The runs of the list that each run of numbers is at, for the runs that were translated already in this save: the sets of a crate's
/// queries are made of the same runs (the files of a crate), and the places of the numbers of a run are in no order that the run is
/// in, so each is translated once, and a set is the runs of the places of its runs put together.
#[cfg(feature = "persistence")]
#[derive(Default)]
struct Translated {
    by_run: FxHashMap<Run, Box<[Run]>>,
    /// How many runs of the list the translations hold.
    held: usize,
}

/// A run of this many numbers or fewer is translated with the others of its set, and not on its own: it is not worth a place in
/// what is kept.
#[cfg(feature = "persistence")]
const SHORT_NUMBER_RUN: u32 = 16;

/// How many runs of the list the translations are kept for: the most that is held (8 bytes each) is 64 MiB.
#[cfg(feature = "persistence")]
const HELD_TRANSLATED_RUNS: usize = 1 << 23;

#[cfg(feature = "persistence")]
/// The runs of the list that the numbers of `set` are at, in order. See [`ScratchBits::translate`].
fn runs_of_set(
    set: &LeafSet,
    place: &[u32],
    together: &[u32],
    bits: &mut ScratchBits,
    translated: &mut Translated,
) -> Vec<(u32, u32)> {
    let runs = set.runs();
    let (mut short, mut put_together) = (Vec::new(), RunBuilder::default());
    let mut long = 0;
    for &run in runs {
        if run.1 <= SHORT_NUMBER_RUN {
            short.push(run);
            continue;
        }
        long += 1;
        if let Some(places) = translated.by_run.get(&run) {
            put_together.or_runs(places);
            continue;
        }
        let places = bits.translate(&[run], place, together);
        put_together.or_runs(&places);
        if translated.held + places.len() <= HELD_TRANSLATED_RUNS {
            translated.held += places.len();
            translated.by_run.insert(run, places.into_boxed_slice());
        }
    }
    if long == 0 {
        return bits.translate(runs, place, together);
    }
    if !short.is_empty() {
        put_together.or_runs(&bits.translate(&short, place, together));
    }
    put_together.build().0.into_vec()
}

/// How many pieces a set may be in for them to be sorted: a set is a few runs of many numbers (the files of a crate), and where
/// the numbers of a run are listed one after another it is a piece of the list and no more, so sorting the few pieces is a few
/// hundred instructions where marking each word that the set fills is as many as the set has numbers over sixty-four, and
/// reading them back is as many as the words between its first number and its last. A set in more pieces is one whose numbers are
/// listed in another order than they were reached in, and sorting a piece for each of thousands of numbers is most of a save: those
/// are marked in the bits, which are read back in order and are not sorted.
#[cfg(feature = "persistence")]
const SORTED_PIECES: usize = 64;

/// A set of numbers as bits, to make runs of the numbers put in without sorting them: all clear between uses. The words that are
/// made something other than zero are listed, so that reading the runs back visits those when they are few among the words between
/// the first number and the last (a set of a few thousand edges among a million is that), and all of them when they are not.
#[cfg(feature = "persistence")]
#[derive(Default)]
struct ScratchBits {
    bits: Vec<u64>,
    /// The words that have a bit set, in the order they were first made so.
    made: Vec<u32>,
    /// The pieces of the set that is being translated, kept for the next so that they are not grown from nothing.
    pieces: Vec<(u32, u32)>,
}

#[cfg(feature = "persistence")]
impl ScratchBits {
    /// Room for the numbers below `length`.
    fn with_room(length: usize) -> Self {
        let mut bits = Self::default();
        bits.make_room(length);
        bits
    }

    /// The runs of the places that the numbers in `runs` (each a first number and how many follow it) are at, in order: `place` is
    /// the place of each number, and `together` how many numbers from it on are at places one after another, so that a run of
    /// numbers is a piece of places for as long as those are, and not a place for each of its numbers.
    ///
    /// The pieces are sorted where there are few (see [`SORTED_PIECES`]), and are marked in the bits, which are read back in order,
    /// where there are more. The bits must be clear, and are left so.
    fn translate(
        &mut self,
        runs: &[(u32, u32)],
        place: &[u32],
        together: &[u32],
    ) -> Vec<(u32, u32)> {
        let mut pieces = std::mem::take(&mut self.pieces);
        pieces.clear();
        // The pieces are put aside until there are more than are sorted.
        let mut aside = true;
        'aside: for &(first, length) in runs {
            let mut done = 0;
            while done < length {
                let number = (first + done) as usize;
                let take = together[number].min(length - done);
                pieces.push((place[number], take));
                done += take;
                if pieces.len() > SORTED_PIECES {
                    aside = false;
                    break 'aside;
                }
            }
        }
        let runs = if aside {
            pieces.sort_unstable();
            let mut runs: Vec<(u32, u32)> = Vec::with_capacity(pieces.len());
            for &(start, length) in &pieces {
                match runs.last_mut() {
                    Some((before, before_length)) if *before + *before_length == start => {
                        *before_length += length;
                    }
                    _ => runs.push((start, length)),
                }
            }
            runs
        } else {
            self.translate_by_bits(runs, place, together)
        };
        self.pieces = pieces;
        runs
    }

    /// The same runs, for a set in many pieces: each is marked in the bits, which are read back in order.
    #[inline(never)]
    fn translate_by_bits(
        &mut self,
        runs: &[(u32, u32)],
        place: &[u32],
        together: &[u32],
    ) -> Vec<(u32, u32)> {
        let mut low = usize::MAX;
        let mut high = 0;
        for &(first, length) in runs {
            let mut done = 0;
            while done < length {
                let number = (first + done) as usize;
                let take = together[number].min(length - done);
                let start = place[number] as usize;
                self.mark(start, take as usize);
                low = low.min(start);
                high = high.max(start + take as usize - 1);
                done += take;
            }
        }
        if low > high {
            return Vec::new();
        }
        self.take_runs(low, high)
    }

    fn make_room(&mut self, length: usize) {
        let words = length.div_ceil(64);
        if self.bits.len() < words {
            self.bits.resize(words, 0);
        }
    }

    #[inline(always)]
    fn or_word(&mut self, word: usize, mask: u64) {
        let before = self.bits[word];
        self.bits[word] = before | mask;
        if before == 0 {
            self.made.push(word as u32);
        }
    }

    /// Put `start..start + length` in.
    #[inline(always)]
    fn mark(&mut self, start: usize, length: usize) {
        if length == 1 {
            self.or_word(start / 64, 1 << (start % 64));
            return;
        }
        let end = start + length;
        let (first, last) = (start / 64, (end - 1) / 64);
        let head = !0u64 << (start % 64);
        let tail = !0u64 >> (63 - (end - 1) % 64);
        if first == last {
            self.or_word(first, head & tail);
        } else {
            self.or_word(first, head);
            for word in first + 1..last {
                self.or_word(word, !0);
            }
            self.or_word(last, tail);
        }
    }

    /// The runs of numbers put in, as `(first, length)` in order, between the numbers `low` and `high`; they are all taken out.
    fn take_runs(&mut self, low: usize, high: usize) -> Vec<(u32, u32)> {
        let mut runs = Vec::new();
        // Where the run that goes on into the next word began, and the word before.
        let mut open: Option<usize> = None;
        let mut previous = usize::MAX;
        let (first, last) = (low / 64, high / 64);
        if self.made.len() * 16 < last - first + 1 {
            self.made.sort_unstable();
            for index in 0..self.made.len() {
                let at = self.made[index] as usize;
                self.read_word(at, &mut open, &mut previous, &mut runs);
            }
        } else {
            for at in first..=last {
                if self.bits[at] != 0 {
                    self.read_word(at, &mut open, &mut previous, &mut runs);
                }
            }
        }
        self.made.clear();
        if let Some(start) = open {
            runs.push((start as u32, ((previous + 1) * 64 - start) as u32));
        }
        runs
    }

    /// Take the runs in the word `at`, which is not zero, onto `runs`; a run that goes on from or into another word is `open`.
    #[inline(always)]
    fn read_word(
        &mut self,
        at: usize,
        open: &mut Option<usize>,
        previous: &mut usize,
        runs: &mut Vec<(u32, u32)>,
    ) {
        if let Some(start) = *open {
            // A run that reached the end of the word before ends there, unless this word goes on from it.
            if previous.wrapping_add(1) != at {
                runs.push((start as u32, ((*previous + 1) * 64 - start) as u32));
                *open = None;
            }
        }
        *previous = at;
        let word = std::mem::take(&mut self.bits[at]);
        let base = at * 64;
        let mut position = 0usize;
        while position < 64 {
            let start = match *open {
                Some(start) => start,
                None => {
                    let rest = word >> position;
                    if rest == 0 {
                        break;
                    }
                    position += rest.trailing_zeros() as usize;
                    base + position
                }
            };
            *open = Some(start);
            position += (!(word >> position)).trailing_zeros() as usize;
            if position < 64 {
                runs.push((start as u32, (base + position - start) as u32));
                *open = None;
            }
        }
    }
}

#[cfg(feature = "persistence")]
impl EdgeFlattener {
    fn number(&mut self, edge: QueryEdge) -> u32 {
        if let Some(&number) = self.numbers.get(&edge) {
            return number;
        }
        let number = u32::try_from(self.edges.len()).expect("fewer than 2^32 persisted edges");
        self.numbers.insert(edge, number);
        self.edges.push(edge);
        number
    }

    /// The set of exactly the edges in `builder`, shared with any equal set made before.
    fn intern(&mut self, builder: RunBuilder) -> LeafSet {
        self.intern_runs(builder.build())
    }

    /// The set of exactly the edges in `bits`, shared with any equal set made before.
    fn intern_runs(&mut self, bits: Runs) -> LeafSet {
        if let Some(existing) = self.interned.get(&bits) {
            return Arc::clone(existing);
        }
        self.stats.sets += 1;
        let set = Arc::new(bits);
        self.interned.insert(Arc::clone(&set));
        set
    }

    /// The set of the edges of the restored set `number`: the set a memo that refers to it is saved
    /// as referring to, so a state saved again shares what the state restored shared.
    #[cfg(feature = "persistence")]
    pub(crate) fn restored_set(&mut self, id: RestoredSetId, shared: &RestoredSet) -> LeafSet {
        let number = id.number();
        if let Some(set) = self.restored.get(&number) {
            return Arc::clone(set);
        }
        let (list, _) = shared.universe();
        let numbered = match self.universes.get(&list) {
            Some(numbered) => Arc::clone(numbered),
            None => {
                let numbers: Vec<u32> = shared
                    .listed()
                    .iter()
                    .map(|&edge| self.number(edge))
                    .collect();
                let mut together = vec![1u32; numbers.len()];
                for position in (0..numbers.len().saturating_sub(1)).rev() {
                    if numbers[position + 1] == numbers[position] + 1 {
                        together[position] += together[position + 1];
                    }
                }
                let numbered = Arc::new(NumberedList { numbers, together });
                self.universes.insert(list, Arc::clone(&numbered));
                numbered
            }
        };
        // The runs of the list are runs of positions, and the numbers there are not in order: see `ScratchBits::translate`.
        self.scratch_bits.make_room(self.edges.len());
        let runs =
            self.scratch_bits
                .translate(shared.runs(), &numbered.numbers, &numbered.together);
        let set = self.intern_runs(Runs(runs.into_boxed_slice()));
        self.restored.insert(number, Arc::clone(&set));
        self.restored_log.push((number, Arc::clone(&set)));
        set
    }

    /// The restored sets that have been made as sets, in the order they were made: a set a memo that was restored refers to is one of
    /// them, and is the same set (see `intern`) as one that is made of the same edges.
    pub(crate) fn restored_made(&self) -> &[(u32, LeafSet)] {
        &self.restored_log
    }

    /// Add the time since `since` to the part `of` of `localize_micros`, and give the time now.
    #[cfg(feature = "persistence")]
    fn lap(&self, of: usize, since: std::time::Instant) -> std::time::Instant {
        let now = std::time::Instant::now();
        let mut micros = self.localize_micros.get();
        micros[of] += u64::try_from((now - since).as_micros()).unwrap_or(u64::MAX);
        self.localize_micros.set(micros);
        now
    }

    /// Where the time of localizing went since this was last asked, as a message.
    #[cfg(all(feature = "persistence", feature = "statistics"))]
    pub(crate) fn take_localize_micros(&self) -> String {
        let [members, order, rank, translate] = self.localize_micros.replace([0; 4]);
        format!(
            "members {} ms, order {} ms, rank {} ms, translate {} ms",
            members / 1000,
            order / 1000,
            rank / 1000,
            translate / 1000
        )
    }

    /// What an ingredient saves of `sets` when the flattener numbers edges for every ingredient of a
    /// save: the edges they hold, and each set as runs of positions in that list. A set's runs are
    /// positions among the edges the ingredient's sets hold and not among all the edges there are, so
    /// what is saved of an ingredient does not grow with the others. The list is in the order of the
    /// edges themselves (their ingredient, then their key) and not of the order they were first reached,
    /// which is the order other ingredients' walks happened to leave: an ingredient whose sets have not
    /// changed saves the same bytes however the others were walked.
    #[cfg(feature = "persistence")]
    pub(crate) fn localize(&self, sets: &[LeafSet]) -> LocalSets {
        let lap = std::time::Instant::now();
        let mut used = RunBuilder::default();
        for set in sets {
            used.or(set);
        }
        let used = used.build();
        let lap = self.lap(0, lap);
        let identity = |edge: QueryEdge| -> (u8, u32, u64) {
            if edge.is_watermark() {
                (1, 0, 0)
            } else {
                (
                    0,
                    edge.key().ingredient_index().as_u32(),
                    edge.key().key_index().as_bits(),
                )
            }
        };
        let mut members: Vec<((u8, u32, u64), u32)> = used
            .numbers()
            .map(|number| (identity(self.edges[number as usize]), number))
            .collect();
        members.sort_unstable();
        let lap = self.lap(1, lap);
        let universe: Vec<QueryEdge> = members
            .iter()
            .map(|(_, number)| self.edges[*number as usize])
            .collect();
        // The place in the list of each number that is in it (not every number is: a set is only some of the edges).
        let mut rank = vec![u32::MAX; self.edges.len()];
        for (position, (_, number)) in members.iter().enumerate() {
            rank[*number as usize] = position as u32;
        }
        // How many numbers from each one on are in the list one after another, as they are numbered: a run of a set is
        // then a run or a few of the list, and not a position for each of its numbers. The edges of a crate are numbered
        // as they are reached, and listed in the order of their keys, which are mostly the same order.
        let together = togetherness(&rank);
        let mut bits = ScratchBits::with_room(members.len());
        let mut translated = Translated::default();
        let lap = self.lap(2, lap);
        let table = sets
            .iter()
            .map(|set| runs_of_set(set, &rank, &together, &mut bits, &mut translated))
            .collect();
        self.lap(3, lap);
        (universe, table)
    }

    /// What an ingredient adds to the table it saved before when it has `sets` that table did not: the edges they hold that its
    /// list `base` does not, and each set as runs of positions in `base` followed by what is added. What was saved is left as it
    /// is, and what is saved now is only what is new, so that a small change writes a small piece and not the table again.
    ///
    /// The edges that are added are in the order of the edges themselves, as `localize` lists them. An edge of `base` that
    /// was never numbered here (a restored set that no memo reads now still numbers its edges: see `restored_set`) is not
    /// in a set, so a position is only ever made for an edge this has a number for.
    #[cfg(feature = "persistence")]
    pub(crate) fn localize_extending(
        &self,
        base: &[QueryEdge],
        sets: &[LeafSet],
    ) -> (Vec<QueryEdge>, Vec<Vec<(u32, u32)>>) {
        let lap = std::time::Instant::now();
        let mut position = vec![u32::MAX; self.edges.len()];
        let mut placed = 0usize;
        for (at, edge) in base.iter().enumerate() {
            if let Some(&number) = self.numbers.get(edge) {
                placed += usize::from(position[number as usize] == u32::MAX);
                position[number as usize] = at as u32;
            }
        }
        let identity = |edge: QueryEdge| -> (u8, u32, u64) {
            if edge.is_watermark() {
                (1, 0, 0)
            } else {
                (
                    0,
                    edge.key().ingredient_index().as_u32(),
                    edge.key().key_index().as_bits(),
                )
            }
        };
        let lap = self.lap(0, lap);
        // The numbers that `base` has no place for. A set is a few runs of many numbers and nearly all of them are in `base`, so
        // what is asked of a long run is which of the unplaced numbers it holds, which is two searches and not a look at each of
        // its numbers; a short run is looked at as it is. Where there are none (a save of what did not change) the sets are not
        // looked at.
        let mut added: Vec<((u8, u32, u64), u32)> = Vec::new();
        if placed < self.edges.len() {
            let mut unplaced: Option<Vec<u32>> = None;
            let mut seen = vec![false; self.edges.len()];
            let mut add = |number: u32| {
                if !std::mem::replace(&mut seen[number as usize], true) {
                    added.push((identity(self.edges[number as usize]), number));
                }
            };
            for set in sets {
                let mut cursor = 0;
                for &(first, length) in set.runs() {
                    if length <= SHORT_RUN {
                        for number in first..first + length {
                            if position[number as usize] == u32::MAX {
                                add(number);
                            }
                        }
                    } else {
                        let unplaced = unplaced.get_or_insert_with(|| {
                            unplaced_numbers(&position, self.edges.len() - placed)
                        });
                        for &number in unplaced_in_run(unplaced, &mut cursor, first, length) {
                            add(number);
                        }
                    }
                }
            }
        }
        added.sort_unstable();
        let lap = self.lap(1, lap);
        let extension: Vec<QueryEdge> = added
            .iter()
            .map(|(_, number)| self.edges[*number as usize])
            .collect();
        for (at, (_, number)) in added.iter().enumerate() {
            position[*number as usize] = (base.len() + at) as u32;
        }
        let together = togetherness(&position);
        let mut bits = ScratchBits::with_room(base.len() + extension.len());
        let mut translated = Translated::default();
        let lap = self.lap(2, lap);
        let table = sets
            .iter()
            .map(|set| runs_of_set(set, &position, &together, &mut bits, &mut translated))
            .collect();
        self.lap(3, lap);
        (extension, table)
    }

    /// The edges in `set`.
    pub(crate) fn edges_of<'a>(&'a self, set: &'a Runs) -> impl Iterator<Item = QueryEdge> + 'a {
        set.numbers().map(|number| self.edges[number as usize])
    }

    /// The kinds of query that read the most leaf edges themselves, most first, as `name=walked
    /// x average (most)`: a kind that reads many itself goes through every file, however few the
    /// kinds below it read.
    #[cfg(feature = "persistence")]
    pub(crate) fn direct(&self, count: usize) -> String {
        let mut all: Vec<_> = self.direct.iter().collect();
        all.sort_by_key(|(name, (_, total, most))| {
            (std::cmp::Reverse(*most), std::cmp::Reverse(*total), **name)
        });
        all.into_iter()
            .take(count)
            .map(|(name, (walked, total, most))| {
                let mut kinds: Vec<_> = self
                    .direct_kinds
                    .iter()
                    .filter(|((query, _), _)| query == name)
                    .map(|((_, kind), count)| (*count, *kind))
                    .collect();
                kinds.sort_by_key(|(count, kind)| (std::cmp::Reverse(*count), *kind));
                let kinds = kinds
                    .into_iter()
                    .take(3)
                    .map(|(count, kind)| format!("{kind}:{count}"))
                    .collect::<Vec<_>>()
                    .join(",");
                format!(
                    "{name}={walked}x{} ({most}) [{kinds}]",
                    total / u64::from(*walked).max(1)
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The kinds of query with the widest single query, widest first, as `name=walked x average
    /// (most) [what the widest reached]`: the widest are what everything reading them depends on a
    /// great deal through, and what they reached says whether it is every file's text.
    #[cfg(feature = "persistence")]
    pub(crate) fn breadth(&self, count: usize) -> String {
        let mut all: Vec<_> = self.breadth.iter().collect();
        all.sort_by_key(|(name, (_, _, most))| (std::cmp::Reverse(*most), **name));
        all.into_iter()
            .take(count)
            .map(|(name, (walked, total, most))| {
                let mix = self
                    .widest_mix
                    .get(name)
                    .map(|(_, mix)| mix.as_str())
                    .unwrap_or("");
                format!(
                    "{name}={walked}x{} ({most}) [{mix}]",
                    total / u64::from(*walked).max(1)
                )
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What the flattener holds: the edges numbered, the distinct sets and the words they take, and the
    /// queries whose result is kept. These are what a flattener costs in memory while it is alive, and
    /// what a set of runs in place of words would change.
    pub fn footprint(&self) -> Footprint {
        let (mut runs, mut widest_runs) = (0_u64, 0_u64);
        for set in &self.interned {
            let held = set.runs().len() as u64;
            runs += held;
            widest_runs = widest_runs.max(held);
        }
        Footprint {
            universe: self.edges.len() as u64,
            sets: self.interned.len() as u64,
            runs,
            widest_runs,
            kept: self.done.len() as u64,
        }
    }

    /// What this has done so far.
    #[cfg(feature = "persistence")]
    pub(crate) fn stats(&self) -> FlattenStats {
        self.stats
    }

    /// How many queries have a result kept.
    #[cfg(feature = "persistence")]
    pub(crate) fn kept(&self) -> u64 {
        self.done.len() as u64
    }
}

/// The leaf a dependency on `edge` is saved as in place of what the query reads, when `edge` is a
/// query whose value has a saved fingerprint (see `Database::register_cutoff`): the fingerprint of
/// the same argument. `None` when there is no fingerprint to depend on: the query has none, the
/// fingerprint has not been asked for this argument (it has no memo), or the memo being flattened
/// is the fingerprint itself, which has to go through the query it fingerprints.
#[cfg(feature = "persistence")]
pub(crate) fn cutoff_edge<Db: Database>(
    reader: &MemoReader<'_, Db>,
    owner: Option<crate::IngredientIndex>,
    edge: QueryEdge,
) -> Option<QueryEdge> {
    let zalsa = reader.storage();
    let fingerprint = zalsa.cutoff_of(edge.key().ingredient_index())?;
    if owner == Some(fingerprint) {
        return None;
    }
    let present = reader
        .get(crate::DatabaseKeyIndex::new(
            fingerprint,
            edge.key().key_index(),
        ))
        .is_some();
    present.then(|| {
        QueryEdge::input(crate::key::DatabaseKeyIndex::new(
            fingerprint,
            edge.key().key_index(),
        ))
    })
}

/// The persisted edges the function memo at `edge` reaches, or `None` if there is no memo
/// (or it is being walked: see the module's note on groups).
#[cfg(feature = "persistence")]
pub(crate) fn leaves_of<Db: Database>(
    reader: &MemoReader<'_, Db>,
    edge: QueryEdge,
    flattener: &mut EdgeFlattener,
) -> Option<(LeafSet, Closure)> {
    let zalsa = reader.storage();
    // What this query reaches does not depend on who asks: it is worked out once.
    if let Some((result, closure)) = flattener.done.get(&edge) {
        flattener.stats.reused += 1;
        return Some((Arc::clone(result), *closure));
    }

    // A query whose value has a saved fingerprint is reached as that fingerprint, however it is
    // reached: read by a memo, or through a tracked struct it made.
    if let Some(fingerprint) = cutoff_edge(reader, flattener.owner, edge) {
        let mut found = RunBuilder::default();
        found.set(flattener.number(fingerprint));
        let result = flattener.intern(found);
        let closure = Closure::nothing();
        flattener.done.insert(edge, (Arc::clone(&result), closure));
        return Some((result, closure));
    }

    // A query whose group is still open: its group's first query collects the rest.
    if let Some(&order) = flattener.open.get(&edge) {
        flattener.lowlink = flattener.lowlink.min(order);
        return None;
    }

    let ingredient = zalsa.ingredient_at(edge.key().ingredient_index());
    let memo = reader.get(edge.key());
    let Some(memo) = memo else {
        // A query read that has no memo now: the slot was reused, or the value dropped. What it
        // read cannot be seen, so a memo that reached it is not verified from what is seen.
        flattener.met_no_memo = true;
        return None;
    };

    let order = flattener.next;
    flattener.next += 1;
    flattener.open.insert(edge, order);
    flattener.stack.push(edge);
    flattener.stats.walked += 1;
    let outer = std::mem::replace(&mut flattener.lowlink, usize::MAX);

    let mut found = RunBuilder::default();
    let mut direct = 0u32;
    let mut direct_leaves: Vec<QueryEdge> = Vec::new();
    let mut closure = memo.header().closure(zalsa.reading());
    for dependency_edge in memo.header().origin(zalsa.reading()).edges() {
        let dependency_edge = match dependency_edge.dependency() {
            Dependency::Set(id) => {
                // The members of a restored set, as the edges they are. A set that this storage does not have is a read that cannot be seen.
                let Some(shared) = zalsa.restored_set(id) else {
                    flattener.met_no_memo = true;
                    continue;
                };
                for member in shared.edges() {
                    let number = flattener.number(member);
                    found.set(number);
                    direct += 1;
                    if flattener.diagnostics {
                        direct_leaves.push(member);
                    }
                }
                continue;
            }
            Dependency::Watermark => {
                let number = flattener.number(dependency_edge);
                found.set(number);
                direct += 1;
                if flattener.diagnostics {
                    direct_leaves.push(dependency_edge);
                }
                continue;
            }
            Dependency::Read(edge) => edge,
        };
        let dependency = zalsa.ingredient_at(dependency_edge.key().ingredient_index());

        if dependency.is_function() {
            if dependency.is_persistable() {
                // A persisted query is serialized itself: depend on it, and do not walk through
                // it (its own dependencies are covered by its own memo).
                let number = flattener.number(dependency_edge);
                found.set(number);
                direct += 1;
                if flattener.diagnostics {
                    direct_leaves.push(dependency_edge);
                }
            } else if let Some((set, below)) = leaves_of(reader, dependency_edge, flattener) {
                found.or(&set);
                closure.merge(below);
            }
            continue;
        }

        let mut added = std::mem::take(&mut flattener.scratch);
        if !dependency.collect_minimum_serialized_edges(
            reader,
            dependency_edge,
            &mut added,
            flattener,
        ) {
            // Nothing makes an edge to what a query cannot read, so this is a defect of the state that was read, or of salsa. What
            // cannot be flattened is not trusted: the memo is verified, as one that met no memo is.
            debug_assert!(
                false,
                "an edge to {dependency:?} that nothing can depend on"
            );
            flattener.scratch = added;
            closure.trusted = false;
            continue;
        }
        // Read, and then emptied: `drain(..)` of the set works out how to take out a part of its table, and this is all of it.
        for &leaf in &added {
            let number = flattener.number(leaf);
            found.set(number);
            direct += 1;
            if flattener.diagnostics {
                direct_leaves.push(leaf);
            }
        }
        added.clear();
        flattener.scratch = added;
        closure.merge(std::mem::replace(
            &mut flattener.carried,
            Closure::nothing(),
        ));
    }

    let result = flattener.intern(found);
    if flattener.diagnostics {
        let size = u32::try_from(result.len()).unwrap_or(u32::MAX);
        if flattener
            .widest_mix
            .get(ingredient.debug_name())
            .is_none_or(|(widest, _)| size > *widest)
        {
            let mut mix: FxHashMap<&'static str, u32> = FxHashMap::default();
            for number in result.numbers() {
                let leaf = flattener.edges[number as usize];
                let kind = if leaf.is_watermark() {
                    "<watermark>"
                } else if leaf.is_set() {
                    "<set>"
                } else {
                    zalsa
                        .ingredient_at(leaf.key().ingredient_index())
                        .debug_name()
                };
                *mix.entry(kind).or_default() += 1;
            }
            let mut mix: Vec<_> = mix.into_iter().collect();
            mix.sort_by_key(|(kind, count)| (std::cmp::Reverse(*count), *kind));
            let mix = mix
                .into_iter()
                .take(4)
                .map(|(kind, count)| format!("{kind}:{count}"))
                .collect::<Vec<_>>()
                .join(",");
            flattener
                .widest_mix
                .insert(ingredient.debug_name(), (size, mix));
        }
        let (walked, total, most) = flattener
            .breadth
            .entry(ingredient.debug_name())
            .or_default();
        *walked += 1;
        *total += u64::from(size);
        *most = (*most).max(size);
        for leaf in &direct_leaves {
            let kind = if leaf.is_watermark() {
                "<watermark>"
            } else if leaf.is_set() {
                "<set>"
            } else {
                zalsa
                    .ingredient_at(leaf.key().ingredient_index())
                    .debug_name()
            };
            *flattener
                .direct_kinds
                .entry((ingredient.debug_name(), kind))
                .or_default() += 1;
        }
        let (walked, total, most) = flattener.direct.entry(ingredient.debug_name()).or_default();
        *walked += 1;
        *total += u64::from(direct);
        *most = (*most).max(direct);
    }
    if flattener.lowlink >= order {
        // The first query of its group: everything the group reaches has been found, and
        // each member reaches exactly what the others do. The group's closure is the members' own
        // together with what they reached (a member's own query is in it too).
        let members: Vec<QueryEdge> = {
            let from = flattener
                .stack
                .iter()
                .rposition(|member| *member == edge)
                .unwrap_or(0);
            flattener.stack[from..].to_vec()
        };
        for member in members.iter().filter(|member| **member != edge) {
            let own = reader
                .get(member.key())
                .map(|memo| memo.header().closure(zalsa.reading()));
            match own {
                Some(own) => closure.merge(own),
                None => closure.trusted = false,
            }
        }
        while let Some(member) = flattener.stack.pop() {
            flattener.open.remove(&member);
            flattener
                .done
                .insert(member, (Arc::clone(&result), closure));
            if member == edge {
                break;
            }
        }
        flattener.lowlink = outer;
    } else {
        // A member of a group opened above it: its result is the group's, given when the
        // group's first query finishes.
        flattener.stats.incomplete += 1;
        flattener.lowlink = outer.min(flattener.lowlink);
    }
    Some((result, closure))
}

/// A registry index obtained from a validated local reference or its runtime edge.
#[cfg(feature = "persistence")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct RestoredSetId(u32);

#[cfg(feature = "persistence")]
impl RestoredSetId {
    pub(crate) const fn number(self) -> u32 {
        self.0
    }
}

/// What an edge of a memo is, said once: a dependency on a key that is read, the watermark that stands for every input of a durability, or
/// (in a memo that was restored) a set of edges that other memos share. The word of an edge says all three, the last two as an ingredient no
/// ingredient has, so that a reader that asked `is_watermark`, then `restored_set`, then went on to `key` could take the key of an edge that
/// has none. A reader that matches on this has the key only in the arm that is of one.
#[cfg(feature = "persistence")]
#[derive(Clone, Copy, Debug)]
pub(crate) enum Dependency {
    /// The input or output at this key.
    Read(QueryEdge),
    /// Every input of the watermark durability or higher.
    Watermark,
    /// Every edge of a restored set.
    Set(RestoredSetId),
}

#[cfg(feature = "persistence")]
impl QueryEdge {
    /// What this edge is: see [`Dependency`].
    #[inline]
    pub(crate) fn dependency(self) -> Dependency {
        if self.is_watermark() {
            return Dependency::Watermark;
        }
        if let Some(id) = self.restored_set() {
            return Dependency::Set(id);
        }
        Dependency::Read(self)
    }
}

impl QueryEdge {
    /// Recover a validated handle from an edge constructed by `QueryEdge::set`.
    /// Deserialization rejects raw set edges, so they cannot bypass validation.
    #[cfg(feature = "persistence")]
    pub(crate) fn restored_set(self) -> Option<RestoredSetId> {
        self.is_set().then(|| RestoredSetId(self.set_number()))
    }
}

/// A restored set: runs of positions in the list of edges its ingredient saved. It is as long as
/// the runs are, not as the set is, so the sets of a crate of a thousand files are a few numbers each.
#[cfg(feature = "persistence")]
pub(crate) struct RestoredSet {
    universe: Arc<[QueryEdge]>,
    // The first registry entry of this installation. Registry indices are never
    // reused, unlike the allocation address of a dropped universe.
    #[cfg(feature = "persistence")]
    universe_id: u32,
    runs: Box<[(u32, u32)]>,
}

#[cfg(feature = "persistence")]
impl RestoredSet {
    /// The next edge of the set that is not known from where `at` is, with its position in the list of edges its ingredient saved, which
    /// is shared by every set of the ingredient: what a verdict on an edge can be kept under. What is known is not looked at, and a
    /// position is asked about when it is reached, so a verdict given as the set is walked is seen by the rest of it. The walk holds
    /// nothing of `known` between the edges, which is changed as it goes.
    fn next_unknown(&self, at: &mut Walk, known: &Known) -> Option<(usize, QueryEdge)> {
        while let Some(&(first, length)) = self.runs.get(at.run) {
            let end = (first + length) as usize;
            if let Some(position) = known.next_unknown(at.next.max(first as usize), end) {
                at.next = position + 1;
                return Some((position, self.universe[position]));
            }
            at.run += 1;
            at.next = 0;
        }
        None
    }

    /// The list of edges that the sets of the ingredient are positions in.
    pub(crate) fn listed(&self) -> &[QueryEdge] {
        &self.universe
    }

    /// The runs of positions in the list that make up the set.
    pub(crate) fn runs(&self) -> &[(u32, u32)] {
        &self.runs
    }

    #[cfg(feature = "persistence")]
    /// Which list of edges the set is positions in, and how long it is.
    pub(crate) fn universe(&self) -> (u32, usize) {
        (self.universe_id, self.universe.len())
    }

    /// The edges of the set.
    pub(crate) fn edges(&self) -> impl DoubleEndedIterator<Item = QueryEdge> + '_ {
        self.runs.iter().flat_map(|(first, length)| {
            self.universe[*first as usize..(*first + *length) as usize]
                .iter()
                .copied()
        })
    }
}

/// The sets restored memos refer to, by number: every ingredient's, in the order restored.
///
/// A set is shared by every memo that reaches the same edges (in a crate of a thousand files, the
/// thousand file texts that every function of it depends on through its definition map). A
/// restored memo does not copy the set into an edge list of its own: it holds one edge that
/// refers to the set, so restoring costs a memo what it reads itself, and the set is checked once
/// for all of them (see [`set_changed_after`]).
///
/// They are the storage's own: a number is a position in its list of them (`Zalsa::restored_set`), so a number of one storage names nothing of
/// another, and what a storage does not have it does not say.
#[cfg(feature = "persistence")]
type SetsOfAStorage = Vec<Arc<RestoredSet>>;

/// The validated table installed for one ingredient. The fields are private so
/// callers cannot create a registry range without validating its sets first.
#[derive(Clone, Copy)]
#[cfg(feature = "persistence")]
pub(crate) struct SavedSets {
    base: u32,
    count: u32,
}

#[cfg(feature = "persistence")]
impl SavedSets {
    pub(crate) fn count(self) -> u32 {
        self.count
    }

    /// Where in the list of the sets of a storage the sets of this table are.
    pub(crate) fn range(self) -> std::ops::Range<usize> {
        self.base as usize..(self.base + self.count) as usize
    }

    /// The position in the table of the restored set that is called `number`, if it is one of these.
    pub(crate) fn local(self, number: u32) -> Option<u32> {
        number
            .checked_sub(self.base)
            .filter(|local| *local < self.count)
    }

    pub(crate) fn ids(self) -> impl Iterator<Item = RestoredSetId> {
        (0..self.count).map(move |local| RestoredSetId(self.base + local))
    }

    fn resolve(self, local: u32) -> Result<RestoredSetId, crate::DependencyRestoreError> {
        if local >= self.count {
            return Err(crate::DependencyRestoreError::InvalidReference {
                set: local,
                count: self.count,
            });
        }
        Ok(RestoredSetId(self.base + local))
    }

    /// Validate every range before publishing any set into the shared registry.
    pub(crate) fn install(
        universe: Vec<QueryEdge>,
        sets: Vec<Vec<(u32, u32)>>,
        owner: &mut SetsOfAStorage,
    ) -> Result<Self, crate::DependencyRestoreError> {
        use crate::DependencyRestoreError;
        QueryEdge::check_saved(&universe)?;
        for (set, runs) in sets.iter().enumerate() {
            let mut previous_end = 0;
            for (run, &(start, length)) in runs.iter().enumerate() {
                let end = start
                    .checked_add(length)
                    .filter(|&end| (end as usize) <= universe.len())
                    .ok_or(DependencyRestoreError::InvalidRange {
                        set,
                        run,
                        start,
                        length,
                        universe: universe.len(),
                    })?;
                if run > 0 && start < previous_end {
                    return Err(DependencyRestoreError::UnorderedRuns { set, run });
                }
                previous_end = end;
            }
        }
        let universe: Arc<[QueryEdge]> = Arc::from(universe);
        let base = u32::try_from(owner.len()).map_err(|_| DependencyRestoreError::TooManySets)?;
        let count = u32::try_from(sets.len()).map_err(|_| DependencyRestoreError::TooManySets)?;
        base.checked_add(count)
            .ok_or(DependencyRestoreError::TooManySets)?;
        owner.extend(sets.into_iter().map(|runs| {
            Arc::new(RestoredSet {
                universe: Arc::clone(&universe),
                universe_id: base,
                runs: runs.into_boxed_slice(),
            })
        }));
        Ok(Self { base, count })
    }
}

/// The edges of a memo restored from a state that shares its sets: an edge for each set, then the edges
/// the memo has besides. Every reference is validated against this ingredient's installed table before
/// this exists, so the edges are given without being collected anywhere first.
#[cfg(feature = "persistence")]
pub(crate) struct SavedEdges<'a> {
    base: u32,
    sets: std::slice::Iter<'a, u32>,
    edges: std::slice::Iter<'a, QueryEdge>,
}

#[cfg(feature = "persistence")]
impl Iterator for SavedEdges<'_> {
    type Item = QueryEdge;

    fn next(&mut self) -> Option<QueryEdge> {
        match self.sets.next() {
            // `base + local` is what `SavedSets::resolve` gives, and `local` was checked against the count.
            Some(&local) => Some(QueryEdge::set(RestoredSetId(self.base + local))),
            None => self.edges.next().copied(),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.sets.len() + self.edges.len();
        (len, Some(len))
    }
}

#[cfg(feature = "persistence")]
impl ExactSizeIterator for SavedEdges<'_> {}

/// Refer to the sets of the `table` that an ingredient installed, only those it has: where it installed none, there are none to refer to.
#[cfg(feature = "persistence")]
pub(crate) fn refer_to_saved<'a>(
    table: Option<SavedSets>,
    sets: &'a [u32],
    edges: &'a [QueryEdge],
) -> Result<SavedEdges<'a>, crate::DependencyRestoreError> {
    if !sets.is_empty() {
        let table = table.ok_or(crate::DependencyRestoreError::MissingSets)?;
        for &set in sets {
            table.resolve(set)?;
        }
    }
    Ok(SavedEdges {
        base: table.map_or(0, |table| table.base),
        sets: sets.iter(),
        edges: edges.iter(),
    })
}

/// Where a walk of the edges of a set is: the run, and the position in the list that is next.
#[cfg(feature = "persistence")]
#[derive(Default)]
struct Walk {
    run: usize,
    next: usize,
}

/// What one handle has found of the restored sets in one epoch of the storage (see `Zalsa::scratch_epoch`, which every access that
/// is exclusive ends, a new revision and a restore among them): a fact about the inputs as they are until then, and the handle's own,
/// so that nothing is shared and nothing is locked. A handle that is in a later epoch has none of it.
#[cfg(feature = "persistence")]
#[derive(Default)]
pub(crate) struct SetVerdicts {
    epoch: Option<u64>,
    /// For each set and revision a memo was verified at: the edge that changed after it, if one did.
    answers: FxHashMap<(u32, crate::Revision), Option<QueryEdge>>,
    /// For each list of edges a set is positions in, and the revision a memo was verified at: which of its edges have been found
    /// not to have changed after it. A set is a handful of runs of its ingredient's list, and its neighbours are runs of the same
    /// list that mostly overlap it, so what one found of an edge is what the next is told of it.
    known: FxHashMap<(u32, crate::Revision), Known>,
}

#[cfg(feature = "persistence")]
impl SetVerdicts {
    /// These verdicts, empty if they were found in another epoch than `epoch`.
    pub(crate) fn in_epoch(&mut self, epoch: u64) -> &mut Self {
        if self.epoch != Some(epoch) {
            self.answers.clear();
            self.known.clear();
            self.epoch = Some(epoch);
        }
        self
    }

    /// What is known of the list `list` for memos verified at `since`, taken: it is given back with [`Self::give_back`], and a check of
    /// a set that is made while it is out (verifying an edge can run a query that checks a set of its own) starts from what it finds.
    fn take_known(&mut self, list: u32, since: crate::Revision, length: usize) -> Known {
        self.known
            .remove(&(list, since))
            .unwrap_or_else(|| Known::new(length))
    }

    /// What was found of the list, put back: joined with what a check made meanwhile found, which is as true.
    fn give_back(&mut self, list: u32, since: crate::Revision, known: Known) {
        match self.known.get_mut(&(list, since)) {
            Some(found) => found.join(&known),
            None => {
                self.known.insert((list, since), known);
            }
        }
    }
}

/// Which positions of a list of edges have been found not to have changed, one bit each, so that what is known is stepped over
/// a word at a time: a check of a set costs the edges of it that are not known, and not its length.
#[cfg(feature = "persistence")]
pub(crate) struct Known(Vec<u64>);

#[cfg(feature = "persistence")]
impl Known {
    const WORD: usize = u64::BITS as usize;

    fn new(length: usize) -> Self {
        Self(vec![0; length.div_ceil(Self::WORD)])
    }

    fn mark(&mut self, position: usize) {
        self.0[position / Self::WORD] |= 1 << (position % Self::WORD);
    }

    /// What this knows and what `other` knows, of the same list.
    fn join(&mut self, other: &Known) {
        for (mine, theirs) in self.0.iter_mut().zip(&other.0) {
            *mine |= theirs;
        }
    }

    /// The first position from `from` and before `end` that is not known.
    fn next_unknown(&self, from: usize, end: usize) -> Option<usize> {
        let mut position = from;
        while position < end {
            let shift = position % Self::WORD;
            // What is shifted in is zeros, which count as unknown: they are past the word's last position.
            let word = self.0[position / Self::WORD] >> shift;
            let known = (!word).trailing_zeros() as usize;
            if known < Self::WORD - shift {
                let found = position + known;
                return (found < end).then_some(found);
            }
            position += Self::WORD - shift;
        }
        None
    }
}

/// Whether the leaf `edge` of a set is known not to have changed after `since`, from the input it
/// is, with no query run and no query walked. A leaf that is a persisted query is not known so
/// here: that is for walking what it reads.
#[cfg(feature = "persistence")]
pub(crate) fn edge_unchanged<Db: Database, T: crate::zalsa_local::Top<Db>>(
    db: &Db,
    zalsa_local: crate::zalsa_local::Asking<'_, '_, Db, T>,
    edge: QueryEdge,
    since: crate::Revision,
) -> bool {
    let zalsa = db.zalsa();
    if edge.is_watermark() {
        return zalsa.last_changed_revision(WATERMARK_DURABILITY) <= since;
    }
    if edge.is_set() || edge.kind() != crate::zalsa_local::QueryEdgeKind::Input {
        return false;
    }
    if zalsa.class_of(edge.key().ingredient_index()) == crate::leaf::Class::Query {
        return false;
    }
    matches!(
        edge.key().maybe_changed_after(db, zalsa_local, since),
        crate::function::VerifyResult::Unchanged { .. }
    )
}

/// What a check found of the edges, for one revision: which have been looked at, and of those which did not change after it.
#[cfg(feature = "persistence")]
#[derive(Default)]
struct Checked {
    known: Vec<u64>,
    unchanged: Vec<u64>,
}

/// What is known of the edges of a flattener, by the revision they are asked about: an edge is looked at once for each, however
/// many sets it is in, and a set that is asked about is read by the word.
#[cfg(feature = "persistence")]
#[derive(Default)]
pub(crate) struct UnchangedSince {
    by_revision: FxHashMap<crate::Revision, Checked>,
}

#[cfg(feature = "persistence")]
impl EdgeFlattener {
    /// Whether `check` is true of every edge in `set`, where `check` is a question about an edge and the revision `since` (whether it
    /// is unchanged after it, say): it is asked of an edge once for each revision, and a run of numbers whose answers are known is
    /// read sixty-four at a time. A set that has an edge that was not looked at and fails is not looked at past it.
    pub(crate) fn all_hold_since(
        &self,
        set: &Runs,
        since: crate::Revision,
        known: &mut UnchangedSince,
        mut check: impl FnMut(QueryEdge) -> bool,
    ) -> bool {
        let checked = known.by_revision.entry(since).or_default();
        let words = self.edges.len().div_ceil(64);
        if checked.known.len() < words {
            checked.known.resize(words, 0);
            checked.unchanged.resize(words, 0);
        }
        for &(first, length) in set.runs() {
            let (mut at, end) = (first as usize, (first + length) as usize);
            while at < end {
                let (word, from) = (at / 64, at % 64);
                let upto = (end - word * 64).min(64);
                let mask = (!0u64 << from) & (!0u64 >> (64 - upto));
                let mut unknown = mask & !checked.known[word];
                while unknown != 0 {
                    let bit = unknown.trailing_zeros() as usize;
                    unknown &= unknown - 1;
                    if check(self.edges[word * 64 + bit]) {
                        checked.unchanged[word] |= 1 << bit;
                    }
                }
                checked.known[word] |= mask;
                if mask & !checked.unchanged[word] != 0 {
                    return false;
                }
                at = word * 64 + upto;
            }
        }
        true
    }
}

#[cfg(feature = "persistence")]
/// The edge of the restored set `number` that changed after `since`, if one did.
///
/// Every memo of a crate refers to the same set, and was verified at the same revision, so the
/// answer is worked out once for all of them and kept until the database changes. Nothing is
/// kept across a change: the answer is a fact about the inputs as they are in one revision.
pub(crate) fn set_changed_after<
    Db: Database,
    W: crate::zalsa_local::Walks,
    T: crate::zalsa_local::Top<Db>,
>(
    db: &Db,
    mut zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
    id: RestoredSetId,
    since: crate::Revision,
) -> Option<QueryEdge> {
    let zalsa = db.zalsa();
    let number = id.number();
    let epoch = zalsa.scratch_epoch();
    zalsa_local.statistics_mut().note_set_check();
    if let Some(answer) = zalsa_local
        .set_verdicts(epoch)
        .answers
        .get(&(number, since))
    {
        return *answer;
    }
    zalsa_local.statistics_mut().note_set_computed();
    let set = Arc::clone(zalsa.restored_set(id)?);
    // What has been found of the edges of this set's list already, in this epoch, for memos verified at `since`: taken out while the set
    // is walked, since verifying an edge can run a query that checks a set of its own, which starts from what it finds.
    let (list, length) = set.universe();
    let mut known = zalsa_local
        .set_verdicts(epoch)
        .take_known(list, since, length);
    let mut changed = None;
    // Check external inputs before queries, then tracked fields. An input that
    // changed must stop verification before a consumer locks an old tracked
    // output: its native creator may have been flattened away, and must run
    // again before that output can be read. Queries still precede tracked fields
    // so persisted creators can update their outputs before field comparison.
    'passes: for pass in 0..3 {
        let mut at = Walk::default();
        while let Some((position, edge)) = set.next_unknown(&mut at, &known) {
            zalsa_local.statistics_mut().note_set_position_scanned();
            if edge.is_watermark() {
                if pass == 0 && zalsa.last_changed_revision(WATERMARK_DURABILITY) > since {
                    changed = Some(edge);
                    break 'passes;
                }
                continue;
            }
            // What the edge is was said once, by the ingredient it names.
            let class = zalsa.class_of(edge.key().ingredient_index());
            let is_query = class == crate::leaf::Class::Query;
            let edge_pass = if is_query {
                1
            } else if class.is_tracked() {
                2
            } else {
                0
            };
            if edge_pass != pass {
                continue;
            }
            // Sets do not retain execution order. In particular, a query can
            // precede the interned key edge that originally made its memo safe
            // to read. Validate that key before touching the query's memo table;
            // a reused slot invalidates the saved dependency instead.
            #[cfg(feature = "persistence")]
            if is_query
                && !zalsa
                    .owner_of_key(edge.key())
                    .key_is_there(edge.key().key_index())
            {
                changed = Some(edge);
                break 'passes;
            }
            if edge.kind() == crate::zalsa_local::QueryEdgeKind::Input
                && matches!(
                    edge.key()
                        .maybe_changed_after(db, zalsa_local.reborrow(), since),
                    crate::function::VerifyResult::Changed
                )
            {
                changed = Some(edge);
                break 'passes;
            }
            // Looked at in the pass that is for it, and not found to have changed: the next set that has it is not asked again.
            known.mark(position);
        }
    }
    let verdicts = zalsa_local.set_verdicts(epoch);
    verdicts.give_back(list, since, known);
    verdicts.answers.insert((number, since), changed);
    changed
}

/// Whether `edge` is a crate's `data` of the lowest durability. Crates the loader made are written
/// at a higher one (and, whether or not that is under the watermark, are edges of their own or
/// summarized), so these are the ones a tool added.
#[cfg(feature = "persistence")]
pub(crate) fn is_low_crate_data<Db: Database>(zalsa: &Zalsa<Db>, edge: QueryEdge) -> bool {
    if edge.is_summary() {
        return false;
    }
    let ingredient = zalsa.ingredient_at(edge.key().ingredient_index());
    ingredient.debug_name() == "data" && ingredient.is_lowest_durability(edge.key().key_index())
}

/// The chain of queries from the memo whose edges are `edges` down to the first crate `data`
/// input of the lowest durability it depends on, as text for an event.
#[cfg(feature = "persistence")]
pub(crate) fn explain_low_crate_data<Db: Database>(
    reader: &MemoReader<'_, Db>,
    edges: crate::zalsa_local::QueryEdges<'_>,
) -> Option<String> {
    fn walk<Db: Database>(
        reader: &MemoReader<'_, Db>,
        edges: crate::zalsa_local::QueryEdges<'_>,
        seen: &mut std::collections::HashSet<QueryEdge>,
        path: &mut Vec<String>,
    ) -> bool {
        let zalsa = reader.storage();
        for edge in edges {
            if edge.is_summary() || !seen.insert(edge) {
                continue;
            }
            let ingredient = zalsa.ingredient_at(edge.key().ingredient_index());
            let id = edge.key().key_index();
            if is_low_crate_data(zalsa, edge) {
                path.push(format!("{}(#{})", ingredient.debug_name(), id.as_bits()));
                return true;
            }
            let Some(memo) = reader.get(edge.key()) else {
                continue;
            };
            path.push(format!("{}(#{})", ingredient.debug_name(), id.as_bits()));
            if walk(
                reader,
                memo.header().origin(zalsa.reading()).edges(),
                seen,
                path,
            ) {
                return true;
            }
            path.pop();
        }
        false
    }
    let mut path = Vec::new();
    walk(
        reader,
        edges,
        &mut std::collections::HashSet::new(),
        &mut path,
    )
    .then(|| path.join(" -> "))
}

#[cfg(all(test, feature = "persistence"))]
mod restoration_tests {
    use super::*;

    #[test]
    fn the_sets_of_a_table_are_named_by_their_places_in_the_list_of_the_storage() {
        let mut owner = Vec::new();
        let first =
            SavedSets::install(Vec::new(), vec![Vec::new(), Vec::new()], &mut owner).unwrap();
        let second = SavedSets::install(Vec::new(), vec![Vec::new()], &mut owner).unwrap();
        assert_eq!(first.range(), 0..2);
        assert_eq!(second.range(), 2..3);
        // The sets of a table share the list of edges they are positions in, and another table's do not.
        assert_eq!(owner[0].universe().0, owner[1].universe().0);
        assert_ne!(owner[0].universe().0, owner[2].universe().0);
        assert_eq!(second.resolve(0).unwrap().number(), 2);
    }

    /// What `localize` was before it mapped runs to runs: a position for each edge of a set, sorted.
    fn localize_by_edge(
        flattener: &EdgeFlattener,
        sets: &[LeafSet],
    ) -> (Vec<QueryEdge>, Vec<Vec<(u32, u32)>>) {
        let (universe, _) = flattener.localize(&[]);
        assert!(universe.is_empty());
        let mut used = RunBuilder::default();
        for set in sets {
            used.or(set);
        }
        let used = used.build();
        let identity = |edge: QueryEdge| {
            (
                edge.key().ingredient_index().as_u32(),
                edge.key().key_index().as_bits(),
            )
        };
        let mut members: Vec<_> = used
            .numbers()
            .map(|number| (identity(flattener.edges[number as usize]), number))
            .collect();
        members.sort_unstable();
        let universe = members
            .iter()
            .map(|(_, number)| flattener.edges[*number as usize])
            .collect();
        let rank: std::collections::HashMap<u32, u32> = members
            .iter()
            .enumerate()
            .map(|(position, (_, number))| (*number, position as u32))
            .collect();
        let table = sets
            .iter()
            .map(|set| {
                let mut positions: Vec<u32> = set.numbers().map(|number| rank[&number]).collect();
                positions.sort_unstable();
                let mut runs: Vec<(u32, u32)> = Vec::new();
                for position in positions {
                    match runs.last_mut() {
                        Some((first, length)) if *first + *length == position => *length += 1,
                        _ => runs.push((position, 1)),
                    }
                }
                runs
            })
            .collect();
        (universe, table)
    }

    #[test]
    fn sets_are_localized_as_runs_the_way_they_are_as_edges() {
        use crate::{Id, IngredientIndex, key::DatabaseKeyIndex};
        let mut flattener = EdgeFlattener::default();
        // Numbered in an order that is, in places, the order of their keys and, in others, not.
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for number in 0..3000u32 {
            let (ingredient, key) = if next() % 5 == 0 {
                ((next() % 4) as u32, (next() % 100_000) as u32)
            } else {
                (number / 1000, number)
            };
            flattener.number(QueryEdge::input(DatabaseKeyIndex::new(
                IngredientIndex::new(ingredient),
                Id::from_bits(u64::from(key) + 1),
            )));
        }
        let sets: Vec<LeafSet> = (0..200)
            .map(|_| {
                let mut builder = RunBuilder::default();
                let mut at = 0;
                while at < flattener.edges.len() as u32 {
                    let length = (next() % 40) as u32 + 1;
                    if next() % 3 != 0 {
                        for number in at..(at + length).min(flattener.edges.len() as u32) {
                            builder.set(number);
                        }
                    }
                    at += length + (next() % 30) as u32;
                }
                flattener.intern(builder)
            })
            .collect();
        assert_eq!(
            flattener.localize(&sets),
            localize_by_edge(&flattener, &sets)
        );
    }

    #[test]
    fn a_restored_set_is_numbered_as_the_edges_it_has() {
        use crate::{Id, IngredientIndex, key::DatabaseKeyIndex};
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let edge = |key: u32| {
            QueryEdge::input(DatabaseKeyIndex::new(
                IngredientIndex::new(key % 3),
                Id::from_bits(u64::from(key) + 1),
            ))
        };
        let universe: Vec<QueryEdge> = (0..3000).map(edge).collect();
        let sets: Vec<Vec<(u32, u32)>> = (0..100)
            .map(|_| {
                let mut runs = Vec::new();
                let mut at = (next() % 20) as u32;
                while at < 3000 {
                    let length = ((next() % 60) as u32 + 1).min(3000 - at);
                    runs.push((at, length));
                    at += length + (next() % 40) as u32 + 1;
                }
                runs
            })
            .collect();
        let mut owner = Vec::new();
        let installed = SavedSets::install(universe, sets, &mut owner).unwrap();

        let mut flattener = EdgeFlattener::default();
        // Some of the edges have numbers already, in no order that the list has.
        for _ in 0..500 {
            flattener.number(edge((next() % 3000) as u32));
        }
        for id in installed.ids() {
            let set = flattener.restored_set(id, &owner[id.number() as usize]);
            let found: Vec<QueryEdge> = flattener.edges_of(&set).collect();
            let wanted: Vec<QueryEdge> = owner[id.number() as usize].edges().collect();
            let mut found_numbers: Vec<u32> =
                found.iter().map(|edge| flattener.numbers[edge]).collect();
            found_numbers.sort_unstable();
            let mut wanted_numbers: Vec<u32> =
                wanted.iter().map(|edge| flattener.numbers[edge]).collect();
            wanted_numbers.sort_unstable();
            assert_eq!(found_numbers, wanted_numbers);
            assert_eq!(found.len(), wanted.len(), "no edge is in the set twice");
            // It is the set that numbering the edges one at a time gives.
            let mut builder = RunBuilder::default();
            for number in &wanted_numbers {
                builder.set(*number);
            }
            assert_eq!(*set, builder.build());
        }
    }

    #[test]
    fn sets_added_to_a_table_are_positions_in_it_and_in_what_is_added() {
        use crate::{Id, IngredientIndex, key::DatabaseKeyIndex};
        let mut seed = 0x1234_5678_9abc_def1_u64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut flattener = EdgeFlattener::default();
        for number in 0..4000u32 {
            flattener.number(QueryEdge::input(DatabaseKeyIndex::new(
                IngredientIndex::new(number % 3),
                Id::from_bits((next() % 50_000) * 4 + u64::from(number) % 4 + 1),
            )));
        }
        let mut sets_of = |from: u32, to: u32, count: usize, flattener: &mut EdgeFlattener| {
            (0..count)
                .map(|_| {
                    let mut builder = RunBuilder::default();
                    let mut at = from + (next() % 30) as u32;
                    while at < to {
                        let length = ((next() % 50) as u32 + 1).min(to - at);
                        for number in at..at + length {
                            builder.set(number);
                        }
                        at += length + (next() % 40) as u32 + 1;
                    }
                    flattener.intern(builder)
                })
                .collect::<Vec<_>>()
        };
        // The sets of an earlier save, in edges 0..2500; and sets of this one, which reach edges the earlier ones did not.
        let edges = flattener.edges.len() as u32;
        let old = sets_of(0, edges * 5 / 8, 60, &mut flattener);
        let new = sets_of(edges * 9 / 20, edges, 25, &mut flattener);
        let (base, _) = flattener.localize(&old);
        let (extension, table) = flattener.localize_extending(&base, &new);
        assert!(
            !extension.is_empty(),
            "the new sets reach edges that are not in the table"
        );
        assert!(
            extension.iter().all(|edge| !base.contains(edge)),
            "only what is not in the table is added"
        );
        let listed: Vec<QueryEdge> = base.iter().chain(&extension).copied().collect();
        for (set, runs) in new.iter().zip(&table) {
            let mut wanted: Vec<QueryEdge> = flattener.edges_of(set).collect();
            let mut found: Vec<QueryEdge> = runs
                .iter()
                .flat_map(|&(first, length)| first..first + length)
                .map(|at| listed[at as usize])
                .collect();
            let key = |edge: &QueryEdge| {
                (
                    edge.key().ingredient_index().as_u32(),
                    edge.key().key_index().as_bits(),
                )
            };
            wanted.sort_by_key(key);
            found.sort_by_key(key);
            assert_eq!(found, wanted);
        }
    }

    #[test]
    fn known_positions_are_stepped_over_by_the_word_and_end_where_asked() {
        let mut known = Known::new(200);
        for position in (0..200).filter(|position| ![0, 63, 64, 130, 199].contains(position)) {
            known.mark(position);
        }
        assert_eq!(known.next_unknown(0, 200), Some(0));
        assert_eq!(known.next_unknown(1, 200), Some(63));
        assert_eq!(known.next_unknown(63, 200), Some(63));
        assert_eq!(known.next_unknown(64, 200), Some(64));
        assert_eq!(known.next_unknown(65, 200), Some(130));
        assert_eq!(known.next_unknown(131, 200), Some(199));
        // An unknown position at or past the end of the run is not the run's.
        assert_eq!(known.next_unknown(1, 63), None);
        assert_eq!(known.next_unknown(65, 130), None);
        assert_eq!(known.next_unknown(131, 199), None);
        assert_eq!(known.next_unknown(5, 5), None);
        // The last word is partly past the list: those positions are not known, and are not positions.
        assert_eq!(known.next_unknown(200, 200), None);
    }

    #[test]
    fn restore_ends_the_epoch_of_the_verdicts_even_at_the_same_revision_and_storage_address() {
        crate::in_execution(|| {
            let mut storage = Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
                crate::event::TraceEvents,
                crate::NoSpill,
            );
            let revision = storage.current_revision();
            let mut verdicts = SetVerdicts::default();
            {
                let found = verdicts.in_epoch(storage.scratch_epoch());
                found.answers.insert((0, revision), None);
                let mut known = Known::new(1);
                known.mark(0);
                found.known.insert((0, revision), known);
            }
            // Asked in the same epoch, what was found is there.
            assert_eq!(verdicts.in_epoch(storage.scratch_epoch()).answers.len(), 1);
            let staged = storage.stage_restore();
            assert_eq!(staged.current_revision(), revision);
            let address = std::ptr::from_ref(&storage);
            let before = storage.scratch_epoch();
            let (sealed, _) =
                crate::zalsa::Decoded::of(staged).seal(crate::runtime::Runtime::default());
            let _previous = storage.commit_restore(sealed);
            assert_eq!(std::ptr::from_ref(&storage), address);
            assert_ne!(storage.scratch_epoch(), before);
            // Asked in the epoch after the restore, none of it is.
            let found = verdicts.in_epoch(storage.scratch_epoch());
            assert!(found.answers.is_empty());
            assert!(found.known.is_empty());
        });
    }

    #[test]
    fn a_table_refers_only_to_its_own_sets_and_no_table_to_none() {
        let mut owner = Vec::new();
        let first = SavedSets::install(Vec::new(), vec![Vec::new()], &mut owner).unwrap();
        let second =
            SavedSets::install(Vec::new(), vec![Vec::new(), Vec::new()], &mut owner).unwrap();
        assert!(matches!(
            refer_to_saved(None, &[0], &[]),
            Err(crate::DependencyRestoreError::MissingSets)
        ));
        // The second table has a set the first has not, and each is referred to by its own number.
        assert!(refer_to_saved(Some(first), &[0], &[]).is_ok());
        assert!(matches!(
            refer_to_saved(Some(first), &[1], &[]),
            Err(crate::DependencyRestoreError::InvalidReference { .. })
        ));
        assert!(refer_to_saved(Some(second), &[1], &[]).is_ok());
        let edge = refer_to_saved(Some(first), &[0], &[])
            .unwrap()
            .next()
            .unwrap();
        assert_eq!(edge.set_number(), first.resolve(0).unwrap().number());
        assert_ne!(
            edge.set_number(),
            refer_to_saved(Some(second), &[0], &[])
                .unwrap()
                .next()
                .unwrap()
                .set_number()
        );
        assert_eq!(
            owner[edge.restored_set().unwrap().number() as usize]
                .edges()
                .count(),
            0
        );
    }

    #[test]
    fn invalid_tables_do_not_replace_the_current_validated_table() {
        let mut owner = Vec::new();
        let table = SavedSets::install(Vec::new(), vec![Vec::new()], &mut owner).unwrap();
        assert!(SavedSets::install(Vec::new(), vec![vec![(0, 1)]], &mut owner).is_err());
        assert_eq!(
            refer_to_saved(Some(table), &[0], &[])
                .unwrap()
                .next()
                .unwrap()
                .set_number(),
            table.resolve(0).unwrap().number()
        );
    }

    #[test]
    fn dependency_payloads_are_released_with_their_database_owner() {
        let mut live = Vec::new();
        let table = SavedSets::install(Vec::new(), vec![Vec::new()], &mut live).unwrap();
        let weak = Arc::downgrade(&live[0]);
        let mut staged = Vec::new();
        SavedSets::install(Vec::new(), vec![Vec::new()], &mut staged).unwrap();
        let discarded = Arc::downgrade(&staged[0]);
        drop(staged);
        assert!(discarded.upgrade().is_none());
        assert_eq!(
            live[table.resolve(0).unwrap().number() as usize]
                .edges()
                .count(),
            0
        );
        assert!(weak.upgrade().is_some());
        drop(live);
        assert!(weak.upgrade().is_none());
    }
}

#[cfg(all(test, feature = "persistence"))]
mod tests {
    use super::ScratchBits;

    /// The runs of the numbers in the order they are in, merged by the plain way.
    fn by_sorting(mut numbers: Vec<usize>) -> Vec<(u32, u32)> {
        numbers.sort_unstable();
        let mut runs: Vec<(u32, u32)> = Vec::new();
        for at in numbers {
            match runs.last_mut() {
                Some((first, length)) if (*first + *length) as usize == at => *length += 1,
                _ => runs.push((at as u32, 1)),
            }
        }
        runs
    }

    /// What `localize_extending` makes of sets and the list that an earlier save had: the list gains the edges the sets hold that it
    /// did not, in the order of the edges, and each set is the runs of positions of exactly its own edges in the two lists.
    #[cfg(feature = "persistence")]
    #[test]
    fn what_is_added_to_an_earlier_list_is_the_edges_it_lacked_and_each_set_is_as_it_was() {
        use super::{EdgeFlattener, LeafSet, QueryEdge, RunBuilder};
        use crate::Id;
        use crate::key::DatabaseKeyIndex;
        use crate::zalsa::IngredientIndex;

        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for edges in [1usize, 5, 64, 300, 2_000] {
            for round in 0..20 {
                let mut flattener = EdgeFlattener::default();
                let edge = |n: usize| {
                    let id = Id::from_bits(u64::from(n as u32 % 1_000) + 1);
                    QueryEdge::input(DatabaseKeyIndex::new(
                        IngredientIndex::new(n as u32 / 1_000),
                        id,
                    ))
                };
                let all: Vec<QueryEdge> = (0..edges).map(edge).collect();
                for &edge in &all {
                    flattener.number(edge);
                }
                // The earlier list: some of the edges (none, in the first round, and all of them in the second), in no order.
                let mut base: Vec<QueryEdge> = all
                    .iter()
                    .copied()
                    .filter(|_| match round {
                        0 => false,
                        1 => true,
                        _ => next(3) != 0,
                    })
                    .collect();
                for at in (1..base.len()).rev() {
                    base.swap(at, next(at + 1));
                }
                // Sets of runs of the numbers, as the edges of a crate are, some of them the same as another.
                let mut sets: Vec<LeafSet> = Vec::new();
                for _ in 0..next(12) + 1 {
                    let mut builder = RunBuilder::default();
                    for _ in 0..next(6) {
                        let first = next(edges);
                        for number in first..(first + next(40) + 1).min(edges) {
                            builder.set(number as u32);
                        }
                    }
                    let set = flattener.intern(builder);
                    sets.push(set);
                }
                let (added, table) = flattener.localize_extending(&base, &sets);

                let list: Vec<QueryEdge> = base.iter().chain(&added).copied().collect();
                assert_eq!(table.len(), sets.len());
                let mut wanted: Vec<QueryEdge> = Vec::new();
                for (set, runs) in sets.iter().zip(&table) {
                    let mut asked: Vec<QueryEdge> = flattener.edges_of(set).collect();
                    let mut given: Vec<QueryEdge> = runs
                        .iter()
                        .flat_map(|&(start, length)| {
                            list[start as usize..(start + length) as usize].to_vec()
                        })
                        .collect();
                    let order = |edge: &QueryEdge| {
                        (
                            edge.key().ingredient_index().as_u32(),
                            edge.key().key_index().as_bits(),
                        )
                    };
                    asked.sort_by_key(order);
                    given.sort_by_key(order);
                    assert_eq!(given, asked, "a set, {edges} edges, round {round}");
                    wanted.extend(asked);
                }
                // What was added is what the sets hold and the list lacked, once each.
                let key = |edge: &QueryEdge| {
                    (
                        edge.key().ingredient_index().as_u32(),
                        edge.key().key_index().as_bits(),
                    )
                };
                let mut lacked: Vec<QueryEdge> = wanted
                    .into_iter()
                    .filter(|edge| !base.contains(edge))
                    .collect();
                lacked.sort_by_key(key);
                lacked.dedup();
                let mut added_sorted = added.clone();
                added_sorted.sort_by_key(key);
                assert_eq!(added_sorted, lacked, "{edges} edges, round {round}");
            }
        }
    }

    /// What `localize_extending` found the edges that the list lacks by: a look at each number of each set.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_numbers(position: &[u32], sets: &[super::LeafSet]) -> usize {
        let mut added = Vec::new();
        let mut seen = vec![false; position.len()];
        for set in sets {
            for number in set.numbers() {
                if position[number as usize] == u32::MAX && !seen[number as usize] {
                    seen[number as usize] = true;
                    added.push(number);
                }
            }
        }
        std::hint::black_box(added).len()
    }

    /// What it finds them by now: the unplaced numbers, searched for by run (see `SHORT_RUN`).
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_runs(position: &[u32], sets: &[super::LeafSet], count: usize) -> usize {
        let mut added = Vec::new();
        let mut unplaced: Option<Vec<u32>> = None;
        let mut seen = vec![false; position.len()];
        let mut add = |number: u32| {
            if !std::mem::replace(&mut seen[number as usize], true) {
                added.push(number);
            }
        };
        for set in sets {
            let mut cursor = 0;
            for &(first, length) in set.runs() {
                if length <= super::SHORT_RUN {
                    for number in first..first + length {
                        if position[number as usize] == u32::MAX {
                            add(number);
                        }
                    }
                } else {
                    let unplaced =
                        unplaced.get_or_insert_with(|| super::unplaced_numbers(position, count));
                    for &number in super::unplaced_in_run(unplaced, &mut cursor, first, length) {
                        add(number);
                    }
                }
            }
        }
        std::hint::black_box(added).len()
    }

    /// For callgrind (`--toggle-collect='*phase_*'`): sets of `RUN`-number runs over two million edges that a list has all but a
    /// hundredth of, found by each way. Run with `--ignored --exact flatten::tests::unplaced_numbers_profile` and the length in
    /// `RUN_LENGTH`.
    #[cfg(feature = "persistence")]
    #[test]
    #[ignore = "meant for callgrind: see the docs of the test"]
    fn unplaced_numbers_profile() {
        use super::{EdgeFlattener, RunBuilder};
        let run: u32 = std::env::var("RUN_LENGTH")
            .ok()
            .and_then(|it| it.parse().ok())
            .unwrap_or(300);
        let edges = 2_000_000u32;
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        let position: Vec<u32> = (0..edges)
            .map(|number| if next(100) == 0 { u32::MAX } else { number })
            .collect();
        let mut flattener = EdgeFlattener::default();
        let sets: Vec<_> = (0..3_000)
            .map(|_| {
                let mut builder = RunBuilder::default();
                for _ in 0..40 {
                    let first = next(edges - run);
                    for number in first..first + run {
                        builder.set(number);
                    }
                }
                flattener.intern(builder)
            })
            .collect();
        let by_numbers = phase_by_numbers(&position, &sets);
        let count = position.iter().filter(|&&place| place == u32::MAX).count();
        let by_runs = phase_by_runs(&position, &sets, count);
        assert_eq!(by_numbers, by_runs);
    }

    /// A list of `count` edges' numbers as they are listed: the numbers in order, but for blocks of `block` of them that were put
    /// elsewhere, as the numbers of a workspace are mostly in the order of its keys.
    #[cfg(feature = "persistence")]
    fn placed_in_blocks(
        count: u32,
        block: u32,
        next: &mut impl FnMut(u32) -> u32,
    ) -> (Vec<u32>, Vec<u32>) {
        let blocks = count.div_ceil(block);
        let mut order: Vec<u32> = (0..blocks).collect();
        for at in (1..order.len()).rev() {
            if next(8) == 0 {
                order.swap(at, next(at as u32 + 1) as usize);
            }
        }
        let mut place = vec![0u32; count as usize];
        let mut at = 0;
        for &which in &order {
            for number in which * block..((which + 1) * block).min(count) {
                place[number as usize] = at;
                at += 1;
            }
        }
        let together = super::togetherness(&place);
        (place, together)
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn a_set_is_found_unchanged_as_each_of_its_edges_is_and_each_edge_is_asked_about_once_for_a_revision()
     {
        use super::{EdgeFlattener, QueryEdge, RunBuilder, UnchangedSince};
        use crate::key::DatabaseKeyIndex;
        use crate::zalsa::IngredientIndex;
        use crate::{Id, Revision};

        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for edges in [1usize, 63, 64, 65, 200, 3_000] {
            let mut flattener = EdgeFlattener::default();
            let all: Vec<QueryEdge> = (0..edges)
                .map(|n| {
                    let id = Id::from_bits(u64::from(n as u32 % 1_000) + 1);
                    QueryEdge::input(DatabaseKeyIndex::new(
                        IngredientIndex::new(n as u32 / 1_000),
                        id,
                    ))
                })
                .collect();
            for &edge in &all {
                flattener.number(edge);
            }
            // When each edge changed: late for a few, and long ago for most.
            let changed: Vec<usize> = (0..edges)
                .map(|_| if next(25) == 0 { 2 + next(4) } else { 0 })
                .collect();
            let index_of: std::collections::HashMap<QueryEdge, usize> =
                all.iter().enumerate().map(|(n, edge)| (*edge, n)).collect();
            let mut known = UnchangedSince::default();
            let mut asked = std::collections::HashSet::new();
            for _ in 0..300 {
                let mut builder = RunBuilder::default();
                for _ in 0..next(5) + 1 {
                    let first = next(edges);
                    for number in first..(first + next(150) + 1).min(edges) {
                        builder.set(number as u32);
                    }
                }
                let set = flattener.intern(builder);
                let since = Revision::from(1 + next(5));
                let wanted = flattener
                    .edges_of(&set)
                    .all(|edge| changed[index_of[&edge]] <= since.as_usize());
                let found = flattener.all_hold_since(&set, since, &mut known, |edge| {
                    assert!(
                        asked.insert((edge, since.as_usize())),
                        "an edge is asked about once for a revision"
                    );
                    changed[index_of[&edge]] <= since.as_usize()
                });
                assert_eq!(found, wanted, "{edges} edges");
            }
        }
    }

    /// For callgrind (`--toggle-collect='*phase_*'`): whether the edges of sets of a crate's queries are unchanged, asked of each
    /// number of each set, as it was, and by the words. The question is made to cost what an input's takes to ask, which is a few
    /// dozen instructions at the least. Run with `--ignored --exact flatten::tests::unchanged_profile`.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_each(flattener: &super::EdgeFlattener, sets: &[super::LeafSet]) -> usize {
        sets.iter()
            .filter(|set| flattener.edges_of(set).all(asked_of))
            .count()
    }

    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_words(flattener: &super::EdgeFlattener, sets: &[super::LeafSet]) -> usize {
        let mut known = super::UnchangedSince::default();
        sets.iter()
            .filter(|set| {
                flattener.all_hold_since(set, crate::Revision::start(), &mut known, |edge| {
                    asked_of(edge)
                })
            })
            .count()
    }

    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn asked_of(edge: super::QueryEdge) -> bool {
        let mut hash = std::hint::black_box(edge.key().key_index().as_bits());
        for _ in 0..8 {
            hash = hash.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (hash >> 29);
        }
        !hash.is_multiple_of(1_000_003)
    }

    #[cfg(feature = "persistence")]
    #[test]
    #[ignore = "meant for callgrind: see the docs of phase_by_each"]
    fn unchanged_profile() {
        use super::{EdgeFlattener, QueryEdge, RunBuilder};
        use crate::Id;
        use crate::key::DatabaseKeyIndex;
        use crate::zalsa::IngredientIndex;

        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        let count = 120_000u32;
        let mut flattener = EdgeFlattener::default();
        for n in 0..count {
            let id = Id::from_bits(u64::from(n % 1_000) + 1);
            flattener.number(QueryEdge::input(DatabaseKeyIndex::new(
                IngredientIndex::new(n / 1_000),
                id,
            )));
        }
        let sets: Vec<_> = (0..5_000)
            .map(|_| {
                let mut builder = RunBuilder::default();
                for (first, length) in some_runs(count, 28, &mut next) {
                    for number in first..first + length {
                        builder.set(number);
                    }
                }
                flattener.intern(builder)
            })
            .collect();
        assert_eq!(
            phase_by_each(&flattener, &sets),
            phase_by_words(&flattener, &sets)
        );
    }

    /// For callgrind (`--toggle-collect='*phase_*'`): the sets that the queries a query reads reach, put together as `leaves_of`
    /// does, a walked query's worth at a time (a score of sets of a score of runs, that share most of them). Run with
    /// `--ignored --exact flatten::tests::building_profile`.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_sorting_all(walks: &[Vec<&super::Runs>]) -> usize {
        // As it was: the whole of what is put in is sorted again each time it has doubled.
        walks
            .iter()
            .map(|children| {
                let mut runs: Vec<(u32, u32)> = Vec::new();
                let mut ordered = 0;
                for child in children {
                    runs.extend_from_slice(child.runs());
                    if runs.len() > 64 && runs.len() > 2 * ordered {
                        runs = merged_by_sorting(&runs);
                        ordered = runs.len();
                    }
                }
                merged_by_sorting(&runs).len()
            })
            .sum()
    }

    #[cfg(feature = "persistence")]
    fn merged_by_sorting(runs: &[(u32, u32)]) -> Vec<(u32, u32)> {
        let mut sorted = runs.to_vec();
        sorted.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(sorted.len());
        for &(first, length) in &sorted {
            match merged.last_mut() {
                Some((before, span)) if first <= *before + *span => {
                    *span = (first + length).max(*before + *span) - *before;
                }
                _ => merged.push((first, length)),
            }
        }
        merged
    }

    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_merging_the_new(walks: &[Vec<&super::Runs>]) -> usize {
        walks
            .iter()
            .map(|children| {
                let mut builder = super::RunBuilder::default();
                for child in children {
                    builder.or(child);
                }
                builder.build().runs().len()
            })
            .sum()
    }

    #[cfg(feature = "persistence")]
    #[test]
    #[ignore = "meant for callgrind: see the docs of phase_by_sorting_all"]
    fn building_profile() {
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        // A pool of sets: a few runs of a crate's own and most of the runs that the whole workspace shares.
        let shared: Vec<(u32, u32)> = (0..40)
            .map(|at| (at * 3_000 + next(500), 200 + next(1_500)))
            .collect();
        let pool: Vec<super::Runs> = (0..2_000)
            .map(|_| {
                let mut runs: Vec<(u32, u32)> =
                    shared.iter().copied().filter(|_| next(4) != 0).collect();
                for _ in 0..4 {
                    runs.push((130_000 + next(40_000), 1 + next(300)));
                }
                runs.sort_unstable();
                // Disjoint, as the runs of a set are.
                let mut disjoint: Vec<(u32, u32)> = Vec::new();
                for (first, length) in runs {
                    match disjoint.last_mut() {
                        Some((before, span)) if first <= *before + *span => {
                            *span = (first + length).max(*before + *span) - *before;
                        }
                        _ => disjoint.push((first, length)),
                    }
                }
                super::Runs(disjoint.into_boxed_slice())
            })
            .collect();
        let walks: Vec<Vec<&super::Runs>> = (0..3_000)
            .map(|_| {
                (0..1 + next(40))
                    .map(|_| &pool[next(2_000) as usize])
                    .collect()
            })
            .collect();
        assert_eq!(
            phase_by_sorting_all(&walks),
            phase_by_merging_the_new(&walks)
        );
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn what_is_put_in_a_builder_by_number_and_by_set_is_the_union_of_it_whatever_the_order() {
        use super::{RunBuilder, Runs};
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        // Few and many sets, over a small range (they overlap and follow one another) and a wide one (they do not), and, in the fourth,
        // so many that the pile is put in order along the way. It is the number of runs that does that and not their length, so they are
        // short: each number in them is put in one at a time.
        for (steps, range, width) in [
            (5, 60, 10),
            (40, 400, 30),
            (400, 100_000, 40),
            (3_000, 30_000, 5),
            (300, 80, 20),
        ] {
            for _ in 0..8 {
                let mut builder = RunBuilder::default();
                let mut wanted = std::collections::BTreeSet::new();
                for _ in 0..steps {
                    if next(3) == 0 {
                        let number = next(range);
                        builder.set(number);
                        wanted.insert(number);
                    } else {
                        let mut child = RunBuilder::default();
                        let mut first = next(range / 4 + 1);
                        for _ in 0..next(30) {
                            let length = 1 + next(width);
                            for number in first..first + length {
                                child.set(number);
                                wanted.insert(number);
                            }
                            first += length + next(width * 2) + 1;
                        }
                        builder.or(&child.build());
                    }
                }
                assert!(
                    steps < 3_000 || builder.ordered > 0,
                    "the pile was put in order along the way"
                );
                let got: Runs = builder.build();
                let numbers: Vec<u32> = got.numbers().collect();
                assert_eq!(numbers, wanted.iter().copied().collect::<Vec<_>>());
                assert!(
                    got.runs()
                        .windows(2)
                        .all(|pair| pair[0].0 + pair[0].1 < pair[1].0),
                    "the runs are in order and apart"
                );
            }
        }
    }

    /// A list in which the numbers of each group of `group` are listed in no order, over the places that the group has, and the groups
    /// are where they were put: what a run of numbers that is the files of a crate looks like to the list that is in the order of
    /// the keys.
    #[cfg(feature = "persistence")]
    fn placed_in_groups(
        count: u32,
        group: u32,
        next: &mut impl FnMut(u32) -> u32,
    ) -> (Vec<u32>, Vec<u32>) {
        let groups = count.div_ceil(group);
        let mut order: Vec<u32> = (0..groups).collect();
        for at in (1..order.len()).rev() {
            order.swap(at, next(at as u32 + 1) as usize);
        }
        let mut place = vec![0u32; count as usize];
        let mut at = 0;
        for &which in &order {
            let (from, to) = (which * group, ((which + 1) * group).min(count));
            let mut within: Vec<u32> = (at..at + (to - from)).collect();
            for index in (1..within.len()).rev() {
                within.swap(index, next(index as u32 + 1) as usize);
            }
            for (number, &here) in (from..to).zip(&within) {
                place[number as usize] = here;
            }
            at += to - from;
        }
        let together = super::togetherness(&place);
        (place, together)
    }

    /// Sets of some of the groups, as runs of numbers (groups that follow one another are one run).
    #[cfg(feature = "persistence")]
    fn sets_of_groups(
        count: u32,
        group: u32,
        sets: usize,
        next: &mut impl FnMut(u32) -> u32,
    ) -> Vec<crate::flatten::LeafSet> {
        (0..sets)
            .map(|_| {
                let mut builder = super::RunBuilder::default();
                for which in 0..count.div_ceil(group) {
                    if next(6) == 0 {
                        for number in which * group..((which + 1) * group).min(count) {
                            builder.set(number);
                        }
                    }
                }
                // A few numbers that are on their own.
                for _ in 0..next(4) {
                    builder.set(next(count));
                }
                std::sync::Arc::new(builder.build())
            })
            .collect()
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn the_places_of_a_set_are_the_same_with_the_places_of_its_runs_kept_as_without_them() {
        use super::{ScratchBits, Translated};
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        for (count, group) in [
            (2_000, 100),
            (6_000, 500),
            (3_000, 1),
            (900, 17),
            (40_000, 3_000),
        ] {
            let (place, together) = placed_in_groups(count, group, &mut next);
            let sets = sets_of_groups(count, group, 60, &mut next);
            let mut bits = ScratchBits::with_room(count as usize);
            let mut translated = Translated::default();
            for set in &sets {
                let got = super::runs_of_set(set, &place, &together, &mut bits, &mut translated);
                assert_eq!(
                    got,
                    naive_runs(&place, set.runs()),
                    "{count} in groups of {group}"
                );
                assert!(
                    bits.bits.iter().all(|word| *word == 0),
                    "the bits are cleared"
                );
            }
        }
    }

    /// For callgrind (`--toggle-collect='*phase_*'`): sets that are some of the groups of a crate's files, over a list in which the
    /// numbers of a group are in no order. Run with `--ignored --exact flatten::tests::grouped_translation_profile`.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_each_set(
        sets: &[crate::flatten::LeafSet],
        place: &[u32],
        together: &[u32],
    ) -> usize {
        let mut bits = super::ScratchBits::with_room(place.len());
        sets.iter()
            .map(|set| bits.translate(set.runs(), place, together).len())
            .sum()
    }

    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_each_run(
        sets: &[crate::flatten::LeafSet],
        place: &[u32],
        together: &[u32],
    ) -> usize {
        let mut bits = super::ScratchBits::with_room(place.len());
        let mut translated = super::Translated::default();
        sets.iter()
            .map(|set| super::runs_of_set(set, place, together, &mut bits, &mut translated).len())
            .sum()
    }

    #[cfg(feature = "persistence")]
    #[test]
    #[ignore = "meant for callgrind: see the docs of phase_by_each_set"]
    fn grouped_translation_profile() {
        let group: u32 = std::env::var("GROUP")
            .ok()
            .and_then(|it| it.parse().ok())
            .unwrap_or(500);
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        let count = 120_000;
        let (place, together) = placed_in_groups(count, group, &mut next);
        let sets = sets_of_groups(count, group, 3_000, &mut next);
        let by_set = phase_by_each_set(&sets, &place, &together);
        let by_run = phase_by_each_run(&sets, &place, &together);
        assert_eq!(by_set, by_run);
    }

    #[cfg(feature = "persistence")]
    fn naive_runs(place: &[u32], runs: &[(u32, u32)]) -> Vec<(u32, u32)> {
        by_sorting(
            runs.iter()
                .flat_map(|&(first, length)| first..first + length)
                .map(|number| place[number as usize] as usize)
                .collect(),
        )
    }

    #[cfg(feature = "persistence")]
    fn some_runs(count: u32, runs: u32, next: &mut impl FnMut(u32) -> u32) -> Vec<(u32, u32)> {
        let slot = count / runs;
        let mut some = Vec::new();
        for which in 0..runs {
            if next(3) == 0 {
                continue;
            }
            let first = which * slot + next((slot / 2).max(1));
            some.push((first, 1 + next((slot / 2).max(1)).min(count - first - 1)));
        }
        some
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn the_runs_of_the_places_of_a_set_are_those_of_the_places_of_each_number_by_either_way() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        // Few pieces (sorted), many (marked), and a set that is a single piece, over lists that are in order, in big blocks and in
        // blocks of a few.
        for (count, block, runs) in [
            (50_000, 50_000, 5),
            (50_000, 4_000, 12),
            (50_000, 300, 20),
            (50_000, 7, 30),
            (50_000, 1, 60),
            (3_000, 3, 4),
            (130, 1, 130),
        ] {
            let (place, together) = placed_in_blocks(count, block, &mut next);
            let mut bits = ScratchBits::with_room(count as usize);
            for _ in 0..40 {
                let runs = some_runs(count, runs, &mut next);
                let got = bits.translate(&runs, &place, &together);
                assert_eq!(
                    got,
                    naive_runs(&place, &runs),
                    "{count} in blocks of {block}"
                );
                assert!(
                    bits.bits.iter().all(|word| *word == 0) && bits.made.is_empty(),
                    "the bits are cleared"
                );
            }
        }
    }

    /// For callgrind (`--toggle-collect='*phase_*'`): the sets of a crate's queries, as `for_body` has them: tens of runs of hundreds
    /// of numbers, over a list in which blocks of a few hundred are not where they were reached. Run with
    /// `--ignored --exact flatten::tests::translation_profile`.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_bits(sets: &[Vec<(u32, u32)>], place: &[u32], together: &[u32]) -> usize {
        let mut bits = ScratchBits::with_room(place.len());
        let mut total = 0;
        for set in sets {
            // How a set was translated before pieces were sorted: all of it through the bits.
            let (mut low, mut high) = (usize::MAX, 0);
            for &(first, length) in set {
                let mut done = 0;
                while done < length {
                    let number = (first + done) as usize;
                    let take = together[number].min(length - done);
                    let start = place[number] as usize;
                    bits.mark(start, take as usize);
                    low = low.min(start);
                    high = high.max(start + take as usize - 1);
                    done += take;
                }
            }
            total += bits.take_runs(low, high).len();
        }
        total
    }

    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn phase_by_pieces(sets: &[Vec<(u32, u32)>], place: &[u32], together: &[u32]) -> usize {
        let mut bits = ScratchBits::with_room(place.len());
        sets.iter()
            .map(|set| bits.translate(set, place, together).len())
            .sum()
    }

    #[cfg(feature = "persistence")]
    #[test]
    #[ignore = "meant for callgrind: see the docs of phase_by_bits"]
    fn translation_profile() {
        let block: u32 = std::env::var("BLOCK")
            .ok()
            .and_then(|it| it.parse().ok())
            .unwrap_or(300);
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: u32| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % u64::from(below)) as u32
        };
        let count = 120_000;
        let (place, together) = placed_in_blocks(count, block, &mut next);
        let sets: Vec<Vec<(u32, u32)>> = (0..5_000)
            .map(|_| {
                let runs = some_runs(count, 28, &mut next);
                if runs.is_empty() { vec![(0, 1)] } else { runs }
            })
            .collect();
        let by_bits = phase_by_bits(&sets, &place, &together);
        let by_pieces = phase_by_pieces(&sets, &place, &together);
        assert_eq!(by_bits, by_pieces);
    }

    #[test]
    fn the_runs_read_from_the_bits_are_the_runs_of_the_numbers_marked() {
        // A small generator, so the cases are the same every time.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        for universe in [1usize, 2, 63, 64, 65, 127, 128, 129, 1_000, 5_000, 20_000] {
            for _ in 0..200 {
                let mut bits = ScratchBits::with_room(universe);
                let mut numbers = Vec::new();
                let (mut low, mut high) = (usize::MAX, 0);
                let mut taken = vec![false; universe];
                for _ in 0..next(12) + 1 {
                    let start = next(universe);
                    let length = (next(130) + 1).min(universe - start);
                    if (start..start + length).any(|at| taken[at]) {
                        continue;
                    }
                    taken[start..start + length].fill(true);
                    numbers.extend(start..start + length);
                    bits.mark(start, length);
                    low = low.min(start);
                    high = high.max(start + length - 1);
                }
                if numbers.is_empty() {
                    continue;
                }
                let runs = bits.take_runs(low, high);
                assert_eq!(runs, by_sorting(numbers), "universe {universe}");
                assert!(
                    bits.bits.iter().all(|word| *word == 0) && bits.made.is_empty(),
                    "the bits are cleared"
                );
            }
        }
    }
}
