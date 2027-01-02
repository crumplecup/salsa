//! Statistics about what verification, restoration and saving did: how many memos were deep-verified and why they were out of
//! date, how many inputs were written, what was forgotten.
//!
//! What a handle counted is a value of the handle: [`Statistics`] is a field of the state that the handle's sessions run on, which is
//! exclusive to one of them at a time, so its counts are plain numbers that no other thread reads or writes. They are read with
//! [`Outside::statistics`](crate::Outside::statistics), and the counts of several handles are added with `+=`. What is counted
//! under the exclusive access that changes the database (the revisions started, the inputs written, what a forget dropped, the
//! edges a restore gave) is of the storage, and is read with the free functions that take a database.
//!
//! Counting them is not free, and it is on the hot paths of fetching and verifying, so it is compiled only with the `statistics`
//! feature. Without it, the counters are empty types, the hooks are empty and the readings are not there.

use crate::Database;
use crate::durability::Durability;
use crate::zalsa::IngredientIndex;

/// What one handle counted: what its sessions fetched, verified, ran and read, by query. Plain numbers, as the state they are in is
/// exclusive. Without the `statistics` feature it has nothing in it.
#[derive(Default, Clone)]
pub struct Statistics {
    #[cfg(feature = "statistics")]
    counts: Counts,
}

#[cfg(feature = "statistics")]
type ByIngredient = Vec<u64>;

#[cfg(feature = "statistics")]
#[derive(Default, Clone)]
struct Counts {
    persisted_executions: u64,
    deep_verifications: u64,
    edges_checked: u64,
    deep_by_ingredient: ByIngredient,
    edges_by_ingredient: ByIngredient,
    deep_unchanged: u64,
    deep_changed: u64,
    unchanged_by_ingredient: ByIngredient,
    deep_by_durability: [u64; 4],
    fetch_hits: ByIngredient,
    fetch_cold: ByIngredient,
    executed: ByIngredient,
    /// Hits by the query that was running (`NO_READER` when none was) and the query that was read.
    hits_by_reader: std::collections::HashMap<(u32, u32), u64>,
    new_reads: ByIngredient,
    repeat_reads: ByIngredient,
    hits_by_site: std::collections::HashMap<(u32, &'static std::panic::Location<'static>), u64>,
    stale_by_cause: std::collections::HashMap<(&'static str, &'static str), u64>,
    set_checks: u64,
    set_computed: u64,
    set_members_checked: u64,
    set_positions_scanned: u64,
    keyed_reads: u64,
}

/// The reader of a hit that was made with no query running.
#[cfg(feature = "statistics")]
const NO_READER: u32 = u32::MAX;

/// One more in the count at `at`, which grows as far as it is asked for.
#[cfg(feature = "statistics")]
#[inline(always)]
fn bump(counts: &mut ByIngredient, at: IngredientIndex, by: u64) {
    let at = at.as_u32() as usize;
    if counts.len() <= at {
        counts.resize(at + 1, 0);
    }
    counts[at] += by;
}

/// The counts of `other` added to those at the same places in `counts`.
#[cfg(feature = "statistics")]
fn add_all(counts: &mut ByIngredient, other: &ByIngredient) {
    if counts.len() < other.len() {
        counts.resize(other.len(), 0);
    }
    for (count, more) in counts.iter_mut().zip(other) {
        *count += more;
    }
}

#[cfg(feature = "statistics")]
fn add_maps<K: Eq + std::hash::Hash + Copy>(
    counts: &mut std::collections::HashMap<K, u64>,
    other: &std::collections::HashMap<K, u64>,
) {
    for (key, more) in other {
        *counts.entry(*key).or_default() += more;
    }
}

#[cfg(feature = "statistics")]
impl std::ops::AddAssign<&Statistics> for Statistics {
    /// What another handle counted, added to what this one did: for the host that reads a storage's handles as one.
    fn add_assign(&mut self, other: &Statistics) {
        let (counts, other) = (&mut self.counts, &other.counts);
        counts.persisted_executions += other.persisted_executions;
        counts.keyed_reads += other.keyed_reads;
        counts.deep_verifications += other.deep_verifications;
        counts.edges_checked += other.edges_checked;
        add_all(&mut counts.deep_by_ingredient, &other.deep_by_ingredient);
        add_all(&mut counts.edges_by_ingredient, &other.edges_by_ingredient);
        counts.deep_unchanged += other.deep_unchanged;
        counts.deep_changed += other.deep_changed;
        add_all(
            &mut counts.unchanged_by_ingredient,
            &other.unchanged_by_ingredient,
        );
        for (count, more) in counts
            .deep_by_durability
            .iter_mut()
            .zip(other.deep_by_durability)
        {
            *count += more;
        }
        add_all(&mut counts.fetch_hits, &other.fetch_hits);
        add_all(&mut counts.fetch_cold, &other.fetch_cold);
        add_all(&mut counts.executed, &other.executed);
        add_maps(&mut counts.hits_by_reader, &other.hits_by_reader);
        add_all(&mut counts.new_reads, &other.new_reads);
        add_all(&mut counts.repeat_reads, &other.repeat_reads);
        add_maps(&mut counts.hits_by_site, &other.hits_by_site);
        add_maps(&mut counts.stale_by_cause, &other.stale_by_cause);
        counts.set_checks += other.set_checks;
        counts.set_computed += other.set_computed;
        counts.set_members_checked += other.set_members_checked;
        counts.set_positions_scanned += other.set_positions_scanned;
    }
}

impl Statistics {
    /// A persisted query was executed: what is saved of the database is no longer what was restored.
    #[inline]
    pub(crate) fn note_persisted_execution(&mut self) {
        #[cfg(feature = "statistics")]
        {
            self.counts.persisted_executions += 1;
        }
    }

    /// A memo of `ingredient` was deep-verified, with the number of dependencies it has to check.
    #[inline]
    pub(crate) fn note_deep_verification(
        &mut self,
        ingredient: IngredientIndex,
        durability: Durability,
        edges: usize,
    ) {
        #[cfg(feature = "statistics")]
        {
            let counts = &mut self.counts;
            if let Some(count) = counts.deep_by_durability.get_mut(durability.index()) {
                *count += 1;
            }
            counts.deep_verifications += 1;
            counts.edges_checked += edges as u64;
            bump(&mut counts.deep_by_ingredient, ingredient, 1);
            bump(&mut counts.edges_by_ingredient, ingredient, edges as u64);
        }
        #[cfg(not(feature = "statistics"))]
        let _ = (ingredient, durability, edges);
    }

    /// What the walk of a memo's dependencies found: that none had changed, so that the memo is as it was and nothing ran, or that
    /// one had.
    #[inline]
    pub(crate) fn note_deep_outcome(&mut self, ingredient: IngredientIndex, unchanged: bool) {
        #[cfg(feature = "statistics")]
        {
            let counts = &mut self.counts;
            if unchanged {
                counts.deep_unchanged += 1;
                bump(&mut counts.unchanged_by_ingredient, ingredient, 1);
            } else {
                counts.deep_changed += 1;
            }
        }
        #[cfg(not(feature = "statistics"))]
        let _ = (ingredient, unchanged);
    }

    /// A fetch of the value of a query of `ingredient` found its memo current and returned it, made from `site` if the call said where
    /// it was made from, while the query that was running was `reader`, if any.
    #[cfg(feature = "statistics")]
    #[inline(always)]
    pub(crate) fn note_fetch_hit(
        &mut self,
        ingredient: IngredientIndex,
        site: Option<&'static std::panic::Location<'static>>,
        reader: Option<IngredientIndex>,
    ) {
        let counts = &mut self.counts;
        bump(&mut counts.fetch_hits, ingredient, 1);
        if let Some(at) = site {
            *counts
                .hits_by_site
                .entry((ingredient.as_u32(), at))
                .or_default() += 1;
        }
        let reader = reader.map_or(NO_READER, IngredientIndex::as_u32);
        *counts
            .hits_by_reader
            .entry((reader, ingredient.as_u32()))
            .or_default() += 1;
    }

    /// A fetch of the value of a query of `ingredient` did not find its memo current.
    #[inline(always)]
    pub(crate) fn note_fetch_cold(&mut self, ingredient: IngredientIndex) {
        #[cfg(feature = "statistics")]
        bump(&mut self.counts.fetch_cold, ingredient, 1);
        #[cfg(not(feature = "statistics"))]
        let _ = ingredient;
    }

    /// A query of `ingredient` ran.
    #[inline(always)]
    pub(crate) fn note_execution(&mut self, ingredient: IngredientIndex) {
        #[cfg(feature = "statistics")]
        bump(&mut self.counts.executed, ingredient, 1);
        #[cfg(not(feature = "statistics"))]
        let _ = ingredient;
    }

    /// A running query read a value of `ingredient`: `new` if it had not read that key yet in this run, so that the read is a
    /// dependency it gained, and not if it is one it had, which tells it nothing.
    #[inline(always)]
    pub(crate) fn note_read_edge(&mut self, ingredient: IngredientIndex, new: bool) {
        #[cfg(feature = "statistics")]
        {
            let counts = &mut self.counts;
            bump(
                if new {
                    &mut counts.new_reads
                } else {
                    &mut counts.repeat_reads
                },
                ingredient,
                1,
            );
        }
        #[cfg(not(feature = "statistics"))]
        let _ = (ingredient, new);
    }

    /// A memo of `memo`'s query was found out of date because of the dependency `edge`.
    #[inline]
    pub(crate) fn note_stale<Db: Database>(
        &mut self,
        zalsa: &crate::zalsa::Zalsa<Db>,
        edge: crate::zalsa_local::QueryEdge,
        memo: crate::key::DatabaseKeyIndex,
    ) {
        #[cfg(feature = "statistics")]
        {
            // Counted by the query that was found out of date and the kind of input or query whose change did it: what a
            // run needs to say is which causes there were and how many each made.
            let memo_name = zalsa.ingredient_at(memo.ingredient_index()).debug_name();
            let changed_name = if edge.is_watermark() {
                "<watermark>"
            } else {
                zalsa
                    .ingredient_at(edge.key().ingredient_index())
                    .debug_name()
            };
            *self
                .counts
                .stale_by_cause
                .entry((memo_name, changed_name))
                .or_default() += 1;
        }
        #[cfg(not(feature = "statistics"))]
        let _ = (zalsa, edge, memo);
    }

    /// A memo's reference to a restored set was verified.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn note_set_check(&mut self) {
        #[cfg(feature = "statistics")]
        {
            self.counts.set_checks += 1;
        }
    }

    /// Verifying a restored set had to check its edges.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn note_set_computed(&mut self) {
        #[cfg(feature = "statistics")]
        {
            self.counts.set_computed += 1;
        }
    }

    /// Checking a restored set stepped to one of its positions, and looked at one of its edges.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn note_set_position_scanned(&mut self) {
        #[cfg(feature = "statistics")]
        {
            self.counts.set_positions_scanned += 1;
            self.counts.set_members_checked += 1;
        }
    }
}

/// The names of the ingredients of a database, by the index that counts are kept under.
#[cfg(feature = "statistics")]
fn names_of<Db: Database>(db: &Db) -> Vec<&'static str> {
    use crate::storage_layout::Jars;
    let zalsa = db.zalsa();
    (0..<Db::Jars as Jars<Db>>::COUNT)
        .map(|at| zalsa.ingredient_at(IngredientIndex::at(at)).debug_name())
        .collect()
}

/// What the fetches of a query did, counted by query.
#[cfg(feature = "statistics")]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FetchCounts {
    /// Fetches that found the memo current and returned its value: the hit, which is most of them.
    pub hits: u64,
    /// Fetches that did not: the memo was missing, out of date, or had no value, and the fetch went
    /// on to verify it, restore it or run the query.
    pub cold: u64,
    /// Times the query ran.
    pub executed: u64,
}

#[cfg(feature = "persistence")]
impl Statistics {
    /// A keyed read was made (see [`crate::keyed::read`]).
    #[inline(always)]
    pub(crate) fn note_keyed_read(&mut self) {
        #[cfg(feature = "statistics")]
        {
            self.counts.keyed_reads += 1;
        }
    }
}

#[cfg(feature = "statistics")]
impl Statistics {
    /// How many keyed reads this handle made: what a region of a run says it did.
    #[cfg(feature = "persistence")]
    pub fn keyed_reads(&self) -> u64 {
        self.counts.keyed_reads
    }

    /// How many persisted queries this handle has executed (not restored, not reused), so that a caller can tell whether anything has
    /// been computed that a saved state does not hold.
    pub fn persisted_executions(&self) -> u64 {
        self.counts.persisted_executions
    }

    /// How many memos this handle has deep-verified (found out of date or not by walking their dependencies) and how many
    /// dependencies those had: the time a restored run spends re-validating what was saved, which no executed query accounts for.
    pub fn deep_verifications(&self) -> (u64, u64) {
        (self.counts.deep_verifications, self.counts.edges_checked)
    }

    /// How many deep verifications found nothing changed, and how many found a change. A walk that finds nothing is the cost of a
    /// revision that did not reach the memo: the work that is not a query run.
    pub fn deep_verification_outcomes(&self) -> (u64, u64) {
        (self.counts.deep_unchanged, self.counts.deep_changed)
    }

    /// How many memos of each durability this handle has deep-verified: low, medium, high, never changing. A memo of a higher
    /// durability is verified at all only when an input of that durability was written after it was last verified, and not when only
    /// low ones were.
    pub fn deep_verifications_by_durability(&self) -> [u64; 4] {
        self.counts.deep_by_durability
    }

    /// How many times a memo's reference to a restored set was verified, how many of those had to check the set's edges (the rest
    /// were answered from an earlier memo's check in the same revision), and how many edges those checks looked at: what verifying
    /// restored memos costs now that they share their sets.
    pub fn set_verifications(&self) -> (u64, u64, u64) {
        (
            self.counts.set_checks,
            self.counts.set_computed,
            self.counts.set_members_checked,
        )
    }

    /// How many positions of the sets that were checked were stepped over or looked at, one by one: the cost of a check that is not in
    /// the edges it verifies, but in finding the ones that are not already known.
    #[cfg(feature = "persistence")]
    pub fn set_positions_scanned(&self) -> u64 {
        self.counts.set_positions_scanned
    }

    /// How many memos were found out of date, by the query of the memo and the query or input whose change did it.
    pub fn stale_by_cause(&self) -> std::collections::HashMap<(&'static str, &'static str), u64> {
        self.counts.stale_by_cause.clone()
    }

    /// The counts by ingredient that are not nothing, under the name of the ingredient, added where a name is the name of several.
    fn named<T: Default>(
        names: &[&'static str],
        has: impl Fn(usize) -> Option<T>,
        add: impl Fn(&mut T, T),
    ) -> std::collections::HashMap<&'static str, T> {
        let mut counted = std::collections::HashMap::new();
        for (at, name) in names.iter().enumerate() {
            if let Some(count) = has(at) {
                add(counted.entry(*name).or_default(), count);
            }
        }
        counted
    }

    /// How many memos of each query this handle has deep-verified and how many dependencies those had, by the name of the query: two
    /// readings say what a stretch of the run re-validated, by query.
    pub fn deep_verifications_by_ingredient<Db: Database>(
        &self,
        db: &Db,
    ) -> std::collections::HashMap<&'static str, (u64, u64)> {
        let counts = &self.counts;
        Self::named(
            &names_of(db),
            |at| {
                let memos = counts.deep_by_ingredient.get(at).copied().unwrap_or(0);
                (memos > 0).then(|| {
                    (
                        memos,
                        counts.edges_by_ingredient.get(at).copied().unwrap_or(0),
                    )
                })
            },
            |total, (memos, edges)| {
                total.0 += memos;
                total.1 += edges;
            },
        )
    }

    /// How many walks found nothing changed, by the name of the query.
    pub fn deep_unchanged_by_ingredient<Db: Database>(
        &self,
        db: &Db,
    ) -> std::collections::HashMap<&'static str, u64> {
        let counts = &self.counts;
        Self::named(
            &names_of(db),
            |at| {
                let memos = counts.unchanged_by_ingredient.get(at).copied().unwrap_or(0);
                (memos > 0).then_some(memos)
            },
            |total, memos| *total += memos,
        )
    }

    /// What the fetches of each query did, by the name of the query: two readings say what a stretch of the run did, by query. A hit
    /// is most of what a fetch is, and is what a session saves on.
    pub fn fetches_by_ingredient<Db: Database>(
        &self,
        db: &Db,
    ) -> std::collections::HashMap<&'static str, FetchCounts> {
        let counts = &self.counts;
        Self::named(
            &names_of(db),
            |at| {
                let seen = FetchCounts {
                    hits: counts.fetch_hits.get(at).copied().unwrap_or(0),
                    cold: counts.fetch_cold.get(at).copied().unwrap_or(0),
                    executed: counts.executed.get(at).copied().unwrap_or(0),
                };
                (seen != FetchCounts::default()).then_some(seen)
            },
            |total, seen| {
                total.hits += seen.hits;
                total.cold += seen.cold;
                total.executed += seen.executed;
            },
        )
    }

    /// For each query, how many reads of it by a running query gave the reader a dependency it did not have and how many repeated one
    /// it had, by name: the repeats are what a reader that held the value, and not the fetch, would not pay for.
    pub fn reads_by_ingredient<Db: Database>(
        &self,
        db: &Db,
    ) -> std::collections::HashMap<&'static str, (u64, u64)> {
        let counts = &self.counts;
        Self::named(
            &names_of(db),
            |at| {
                let new = counts.new_reads.get(at).copied().unwrap_or(0);
                let repeat = counts.repeat_reads.get(at).copied().unwrap_or(0);
                (new + repeat > 0).then_some((new, repeat))
            },
            |total, (new, repeat)| {
                total.0 += new;
                total.1 += repeat;
            },
        )
    }

    /// How many hits each query got from each query that was running when it did, by the names of both, and from no query at all
    /// (`None`): which queries are the ones that read the same result over and over.
    pub fn hits_by_reader<Db: Database>(
        &self,
        db: &Db,
    ) -> Vec<(Option<&'static str>, &'static str, u64)> {
        let names = names_of(db);
        let name = |at: u32| names.get(at as usize).copied().unwrap_or("");
        let mut counted =
            std::collections::HashMap::<(Option<&'static str>, &'static str), u64>::new();
        for (&(reader, read), &hits) in &self.counts.hits_by_reader {
            let reader = (reader != NO_READER).then(|| name(reader));
            *counted.entry((reader, name(read))).or_default() += hits;
        }
        let mut counted: Vec<_> = counted.into_iter().map(|((r, q), n)| (r, q, n)).collect();
        counted.sort_by_key(|&(reader, query, hits)| (std::cmp::Reverse(hits), reader, query));
        counted
    }

    /// How many hits each query got from each place it was called from, as the file and line, by the name of the query: which line of
    /// the program reads the same result over and over. Only the calls that the macros say where they were made from are counted,
    /// which is every tracked function and method, with the `statistics` feature on.
    pub fn hits_by_site<Db: Database>(
        &self,
        db: &Db,
    ) -> Vec<(&'static str, &'static str, u32, u64)> {
        let names = names_of(db);
        let mut counted: Vec<_> = self
            .counts
            .hits_by_site
            .iter()
            .map(|(&(read, at), &hits)| {
                (
                    names.get(read as usize).copied().unwrap_or(""),
                    at.file(),
                    at.line(),
                    hits,
                )
            })
            .collect();
        counted
            .sort_by_key(|&(name, file, line, hits)| (std::cmp::Reverse(hits), name, file, line));
        counted
    }
}

/// What is counted under the exclusive access that changes a storage, which is a field of its runtime: plain numbers that are
/// written only where the runtime is borrowed exclusively, and read by any borrow after. Without the `statistics` feature it has
/// nothing in it.
#[derive(Default)]
pub(crate) struct Exclusive {
    #[cfg(feature = "statistics")]
    revisions_started: u64,
    #[cfg(feature = "statistics")]
    input_writes: std::collections::HashMap<&'static str, u64>,
    #[cfg(feature = "statistics")]
    last_forgotten: Vec<(&'static str, u64)>,
    #[cfg(feature = "statistics")]
    edges_expanded: u64,
}

impl Exclusive {
    /// A revision has started: an input was written, something was forgotten, or the database was cancelled so many times that its
    /// count came round.
    #[inline]
    pub(crate) fn note_revision(&mut self) {
        #[cfg(feature = "statistics")]
        {
            self.revisions_started += 1;
        }
    }

    /// A field of the input `name` was written.
    #[inline]
    pub(crate) fn note_input_write(&mut self, name: &'static str) {
        #[cfg(feature = "statistics")]
        {
            *self.input_writes.entry(name).or_default() += 1;
        }
        #[cfg(not(feature = "statistics"))]
        let _ = name;
    }

    /// What the forget that has just ended dropped, by the name of the query, most first.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn note_forgotten(&mut self, names: &[&'static str]) {
        #[cfg(feature = "statistics")]
        {
            let mut counted: std::collections::HashMap<&'static str, u64> =
                std::collections::HashMap::new();
            for name in names {
                *counted.entry(*name).or_default() += 1;
            }
            let mut sorted: Vec<(&'static str, u64)> = counted.into_iter().collect();
            sorted.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), *name));
            self.last_forgotten = sorted;
        }
        #[cfg(not(feature = "statistics"))]
        let _ = names;
    }

    /// Deserializing a memo gave it `edges` dependency edges of its own.
    #[cfg(all(feature = "persistence", feature = "statistics"))]
    #[inline]
    pub(crate) fn note_edges_expanded(&mut self, edges: usize) {
        self.edges_expanded += edges as u64;
    }
}

/// How many revisions this storage has started. Two readings say how many a stretch of the run did: each one makes every memo read
/// after it be verified again, so a run that starts many in its stages walks the graph in each.
#[cfg(feature = "statistics")]
pub fn revisions_started<Db: Database>(db: &Db) -> u64 {
    db.zalsa().runtime().counts().revisions_started
}

/// How many writes each input has had in this storage, by name: two readings say which inputs a stretch of the run wrote.
#[cfg(feature = "statistics")]
pub fn input_writes<Db: Database>(db: &Db) -> std::collections::HashMap<&'static str, u64> {
    db.zalsa().runtime().counts().input_writes.clone()
}

/// What the forget that ended last in this storage dropped, by the name of the query, most first.
#[cfg(feature = "statistics")]
pub fn last_forgotten<Db: Database>(db: &Db) -> Vec<(&'static str, u64)> {
    db.zalsa().runtime().counts().last_forgotten.clone()
}

/// How many dependency edges deserializing saved memos has given memos of their own, one copy per memo of every set it refers to. A
/// memo in a crate of `n` files has `n` of them, so the total is the number of memos times the files they depend on: the cost of a
/// restore that no byte of the saved state accounts for.
#[cfg(feature = "statistics")]
pub fn edges_expanded<Db: Database>(db: &Db) -> u64 {
    db.zalsa().runtime().counts().edges_expanded
}

#[cfg(feature = "statistics")]
static LAST_BREADTH: std::sync::Mutex<Vec<(&'static str, String)>> =
    std::sync::Mutex::new(Vec::new());

/// The kinds of query whose sets reached the most edges when `ingredient`'s memos were last
/// flattened for a save, as the flatten report says them (`name=walked x average (most)`): which
/// kinds of query make what reads them depend on a great deal.
#[cfg(feature = "statistics")]
pub fn flatten_breadth(ingredient: &str) -> Option<String> {
    LAST_BREADTH
        .lock()
        .ok()?
        .iter()
        .find(|(name, _)| *name == ingredient)
        .map(|(_, breadth)| breadth.clone())
}

#[cfg(all(feature = "persistence", feature = "statistics"))]
#[inline]
pub(crate) fn note_breadth(ingredient: &'static str, breadth: String) {
    #[cfg(feature = "statistics")]
    {
        if let Ok(mut all) = LAST_BREADTH.lock() {
            all.retain(|(name, _)| *name != ingredient);
            all.push((ingredient, breadth));
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (ingredient, breadth);
}

#[cfg(all(feature = "persistence", feature = "statistics"))]
static LAST_SAVE_PHASES: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// Where the time went when `ingredient` was last saved, in the order the save does it: the restored sets it refers to made as sets,
/// flattening its memos, putting the sets in the list of the table, writing the table, and writing the memos.
#[cfg(all(feature = "persistence", feature = "statistics"))]
pub fn save_phases(ingredient: &str) -> Option<String> {
    LAST_SAVE_PHASES
        .lock()
        .ok()?
        .iter()
        .find(|(name, _)| name == ingredient)
        .map(|(_, phases)| phases.clone())
}

#[cfg(all(feature = "persistence", feature = "statistics"))]
#[inline]
pub(crate) fn note_save_phases(ingredient: impl Into<String>, phases: String) {
    let ingredient = ingredient.into();
    if let Ok(mut all) = LAST_SAVE_PHASES.lock() {
        all.retain(|(name, _)| *name != ingredient);
        all.push((ingredient, phases));
    }
}
