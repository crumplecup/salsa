//! Process-wide statistics about what verification, restoration and saving did: how many memos were
//! deep-verified and why they were out of date, how many inputs were written, what was forgotten.
//!
//! Counting them is not free (some are kept in maps behind a lock), and it is on the hot paths of
//! fetching and verifying, so it is compiled only with the `statistics` feature. Without it, the
//! hooks below are empty and the readings are not there.

use crate::Database;
use crate::storage_layout::Jars;
use crate::durability::Durability;

#[cfg(feature = "statistics")]
static PERSISTED_EXECUTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Record that a persisted query was executed: what is saved of the database is no longer
/// what was restored.
#[inline]
pub(crate) fn note_persisted_execution() {
    #[cfg(feature = "statistics")]
    {
        PERSISTED_EXECUTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(feature = "statistics")]
static EDGES_EXPANDED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many dependency edges deserializing saved memos has given memos of their own, one copy per
/// memo of every set it refers to. A memo in a crate of `n` files has `n` of them, so the total
/// is the number of memos times the files they depend on: the cost of a restore that no byte of
/// the saved state accounts for.
#[cfg(feature = "statistics")]
pub fn edges_expanded() -> u64 {
    EDGES_EXPANDED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "statistics")]
static DEEP_VERIFICATIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "statistics")]
static EDGES_CHECKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many ingredients the per-ingredient counts below have a place for: more than a database has.
#[cfg(feature = "statistics")]
const INGREDIENTS_COUNTED: usize = 8192;

#[cfg(feature = "statistics")]
static DEEP_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];
#[cfg(feature = "statistics")]
static EDGES_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];

/// Record that a memo of `ingredient` was deep-verified, with the number of dependencies it has to check.
#[inline]
pub(crate) fn note_deep_verification(
    ingredient: crate::IngredientIndex,
    durability: Durability,
    edges: usize,
) {
    #[cfg(feature = "statistics")]
    {
        if let Some(count) = DEEP_BY_DURABILITY.get(durability.index()) {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        DEEP_VERIFICATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        EDGES_CHECKED.fetch_add(edges as u64, std::sync::atomic::Ordering::Relaxed);
        let at = ingredient.as_u32() as usize;
        if at < INGREDIENTS_COUNTED {
            DEEP_BY_INGREDIENT[at].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            EDGES_BY_INGREDIENT[at].fetch_add(edges as u64, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (ingredient, durability, edges);
}

#[cfg(feature = "statistics")]
static REVISIONS_STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Record that a revision has started: an input was written, something was forgotten, or the database was cancelled
/// so many times that its count came round.
#[inline]
pub(crate) fn note_revision() {
    #[cfg(feature = "statistics")]
    {
        REVISIONS_STARTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How many revisions this process has started. Two readings say how many a stretch of the run did: each one makes
/// every memo read after it be verified again, so a run that starts many in its stages walks the graph in each.
#[cfg(feature = "statistics")]
pub fn revisions_started() -> u64 {
    REVISIONS_STARTED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "statistics")]
static INPUT_WRITES: std::sync::Mutex<Option<std::collections::HashMap<&'static str, u64>>> =
    std::sync::Mutex::new(None);

/// Record that a field of the input `name` was written.
#[inline]
pub(crate) fn note_input_write(name: &'static str) {
    #[cfg(feature = "statistics")]
    {
        if let Ok(mut writes) = INPUT_WRITES.lock() {
            *writes
                .get_or_insert_with(Default::default)
                .entry(name)
                .or_default() += 1;
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = name;
}

/// How many writes each input has had in this process, by name: two readings say which inputs a stretch of the run
/// wrote.
#[cfg(feature = "statistics")]
pub fn input_writes() -> std::collections::HashMap<&'static str, u64> {
    INPUT_WRITES
        .lock()
        .ok()
        .and_then(|writes| writes.clone())
        .unwrap_or_default()
}

#[cfg(feature = "statistics")]
static DEEP_UNCHANGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "statistics")]
static DEEP_CHANGED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "statistics")]
static UNCHANGED_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];

/// Record what the walk of a memo's dependencies found: that none had changed, so that the memo is as it was and
/// nothing ran, or that one had.
#[inline]
pub(crate) fn note_deep_outcome(ingredient: crate::IngredientIndex, unchanged: bool) {
    #[cfg(feature = "statistics")]
    {
        if !unchanged {
            DEEP_CHANGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return;
        }
        DEEP_UNCHANGED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let at = ingredient.as_u32() as usize;
        if at < INGREDIENTS_COUNTED {
            UNCHANGED_BY_INGREDIENT[at].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (ingredient, unchanged);
}

/// How many deep verifications found nothing changed, and how many found a change. A walk that finds nothing is
/// the cost of a revision that did not reach the memo: the work that is not a query run.
#[cfg(feature = "statistics")]
pub fn deep_verification_outcomes() -> (u64, u64) {
    (
        DEEP_UNCHANGED.load(std::sync::atomic::Ordering::Relaxed),
        DEEP_CHANGED.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// How many walks found nothing changed, by the name of the query.
#[cfg(feature = "statistics")]
pub fn deep_unchanged_by_ingredient() -> std::collections::HashMap<&'static str, u64> {
    let names = NAMES.lock().map(|names| names.clone()).unwrap_or_default();
    let mut counted = std::collections::HashMap::new();
    for (at, name) in names.iter().enumerate().take(INGREDIENTS_COUNTED) {
        let memos = UNCHANGED_BY_INGREDIENT[at].load(std::sync::atomic::Ordering::Relaxed);
        if memos > 0 {
            *counted.entry(*name).or_default() += memos;
        }
    }
    counted
}

#[cfg(feature = "statistics")]
static DEEP_BY_DURABILITY: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// How many memos of each durability this process has deep-verified: low, medium, high, never changing. A memo of
/// a higher durability is verified at all only when an input of that durability was written after it was last
/// verified, and not when only low ones were.
#[cfg(feature = "statistics")]
pub fn deep_verifications_by_durability() -> [u64; 4] {
    std::array::from_fn(|at| DEEP_BY_DURABILITY[at].load(std::sync::atomic::Ordering::Relaxed))
}

#[cfg(feature = "statistics")]
static LAST_FORGOTTEN: std::sync::Mutex<Vec<(&'static str, u64)>> =
    std::sync::Mutex::new(Vec::new());

/// Remember what the forget that has just ended dropped, by the name of the query, most first.
#[cfg(feature = "persistence")]
#[inline]
pub(crate) fn note_forgotten(names: &[&'static str]) {
    #[cfg(feature = "statistics")]
    {
        let mut counted: std::collections::HashMap<&'static str, u64> =
            std::collections::HashMap::new();
        for name in names {
            *counted.entry(*name).or_default() += 1;
        }
        let mut sorted: Vec<(&'static str, u64)> = counted.into_iter().collect();
        sorted.sort_by_key(|(name, count)| (std::cmp::Reverse(*count), *name));
        if let Ok(mut last) = LAST_FORGOTTEN.lock() {
            *last = sorted;
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = names;
}

/// What the forget that ended last dropped, by the name of the query, most first.
#[cfg(feature = "statistics")]
pub fn last_forgotten() -> Vec<(&'static str, u64)> {
    LAST_FORGOTTEN
        .lock()
        .map(|last| last.clone())
        .unwrap_or_default()
}

#[cfg(feature = "statistics")]
static NAMES: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

/// Remember the name of the ingredient at `index`, so that a count by index can be said by name.
#[inline]
pub(crate) fn note_ingredient_name(index: crate::IngredientIndex, name: &'static str) {
    #[cfg(feature = "statistics")]
    {
        if let Ok(mut names) = NAMES.lock() {
            let at = index.as_u32() as usize;
            if names.len() <= at {
                names.resize(at + 1, "");
            }
            names[at] = name;
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (index, name);
}

/// How many memos of each query this process has deep-verified and how many dependencies those had, by the
/// name of the query: two readings say what a stretch of the run re-validated, by query.
#[cfg(feature = "statistics")]
pub fn deep_verifications_by_ingredient() -> std::collections::HashMap<&'static str, (u64, u64)> {
    let names = NAMES.lock().map(|names| names.clone()).unwrap_or_default();
    let mut counted = std::collections::HashMap::new();
    for (at, name) in names.iter().enumerate().take(INGREDIENTS_COUNTED) {
        let memos = DEEP_BY_INGREDIENT[at].load(std::sync::atomic::Ordering::Relaxed);
        if memos > 0 {
            let edges = EDGES_BY_INGREDIENT[at].load(std::sync::atomic::Ordering::Relaxed);
            let entry: &mut (u64, u64) = counted.entry(*name).or_default();
            entry.0 += memos;
            entry.1 += edges;
        }
    }
    counted
}

#[cfg(feature = "statistics")]
static FETCH_HITS_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];
#[cfg(feature = "statistics")]
static FETCH_COLD_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];
#[cfg(feature = "statistics")]
static EXECUTED_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];

/// What a fetch of a query's value did, counted by query.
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

/// How many ingredients the reader-by-read counts have a place for. A reader past it is not counted.
#[cfg(feature = "statistics")]
const READERS_COUNTED: usize = 2048;

/// Hits by the query that was running and the query that was read, one row per reader and the last for a
/// read made with no query running. The rows are in the static data and touched only as they are counted.
#[cfg(feature = "statistics")]
static HITS_BY_READER: [std::sync::atomic::AtomicU64; (READERS_COUNTED + 1) * READERS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; (READERS_COUNTED + 1) * READERS_COUNTED];

/// A fetch of the value of a query of `ingredient` found its memo current and returned it, while the query
/// that is running on the thread was `reader`, if any.
#[inline(always)]
pub(crate) fn note_fetch_hit(
    ingredient: crate::IngredientIndex,
    zalsa_local: &crate::zalsa_local::ZalsaLocal,
) {
    #[cfg(feature = "statistics")]
    {
        let read = ingredient.as_u32() as usize;
        if let Some(count) = FETCH_HITS_BY_INGREDIENT.get(read) {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        note_hit_site(ingredient);
        let reader = zalsa_local
            .active_query()
            .map_or(READERS_COUNTED, |(key, _)| {
                key.ingredient_index().as_u32() as usize
            });
        if reader <= READERS_COUNTED && read < READERS_COUNTED {
            HITS_BY_READER[reader * READERS_COUNTED + read]
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (ingredient, zalsa_local);
}

/// A fetch of the value of a query of `ingredient` did not find its memo current.
#[inline(always)]
pub(crate) fn note_fetch_cold(ingredient: crate::IngredientIndex) {
    #[cfg(feature = "statistics")]
    if let Some(count) = FETCH_COLD_BY_INGREDIENT.get(ingredient.as_u32() as usize) {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "statistics"))]
    let _ = ingredient;
}

/// A query of `ingredient` ran.
#[inline(always)]
pub(crate) fn note_execution(ingredient: crate::IngredientIndex) {
    #[cfg(feature = "statistics")]
    if let Some(count) = EXECUTED_BY_INGREDIENT.get(ingredient.as_u32() as usize) {
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "statistics"))]
    let _ = ingredient;
}

/// What the fetches of each query did in this process, by the name of the query: two readings say what
/// a stretch of the run did, by query. A hit is most of what a fetch is, and is what a session saves on.
#[cfg(feature = "statistics")]
pub fn fetches_by_ingredient() -> std::collections::HashMap<&'static str, FetchCounts> {
    let names = NAMES.lock().map(|names| names.clone()).unwrap_or_default();
    let mut counted = std::collections::HashMap::new();
    for (at, name) in names.iter().enumerate().take(INGREDIENTS_COUNTED) {
        let load = |counts: &[std::sync::atomic::AtomicU64]| {
            counts[at].load(std::sync::atomic::Ordering::Relaxed)
        };
        let seen = FetchCounts {
            hits: load(&FETCH_HITS_BY_INGREDIENT),
            cold: load(&FETCH_COLD_BY_INGREDIENT),
            executed: load(&EXECUTED_BY_INGREDIENT),
        };
        if seen != FetchCounts::default() {
            let entry: &mut FetchCounts = counted.entry(*name).or_default();
            entry.hits += seen.hits;
            entry.cold += seen.cold;
            entry.executed += seen.executed;
        }
    }
    counted
}

/// How many hits each query got from each query that was running when it did, by the names of both, and
/// from no query at all (`None`): which queries are the ones that read the same result over and over.
#[cfg(feature = "statistics")]
pub fn hits_by_reader() -> Vec<(Option<&'static str>, &'static str, u64)> {
    let names = NAMES.lock().map(|names| names.clone()).unwrap_or_default();
    let name = |at: usize| names.get(at).copied().unwrap_or("");
    let mut counted = std::collections::HashMap::<(Option<&'static str>, &'static str), u64>::new();
    for reader in 0..=READERS_COUNTED {
        for read in 0..READERS_COUNTED {
            let hits = HITS_BY_READER[reader * READERS_COUNTED + read]
                .load(std::sync::atomic::Ordering::Relaxed);
            if hits > 0 {
                let reader = (reader < READERS_COUNTED).then(|| name(reader));
                *counted.entry((reader, name(read))).or_default() += hits;
            }
        }
    }
    let mut counted: Vec<_> = counted.into_iter().map(|((r, q), n)| (r, q, n)).collect();
    counted.sort_by_key(|&(_, _, hits)| std::cmp::Reverse(hits));
    counted
}

#[cfg(feature = "statistics")]
static NEW_READS_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];
#[cfg(feature = "statistics")]
static REPEAT_READS_BY_INGREDIENT: [std::sync::atomic::AtomicU64; INGREDIENTS_COUNTED] =
    [const { std::sync::atomic::AtomicU64::new(0) }; INGREDIENTS_COUNTED];

/// A running query read a value of `ingredient`: `new` if it had not read that key yet in this run, so that
/// the read is a dependency it gained, and not if it is one it had, which tells it nothing.
#[inline(always)]
pub(crate) fn note_read_edge(ingredient: crate::IngredientIndex, new: bool) {
    #[cfg(feature = "statistics")]
    {
        let counts = if new {
            &NEW_READS_BY_INGREDIENT
        } else {
            &REPEAT_READS_BY_INGREDIENT
        };
        if let Some(count) = counts.get(ingredient.as_u32() as usize) {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (ingredient, new);
}

/// For each query, how many reads of it by a running query gave the reader a dependency it did not have
/// and how many repeated one it had, by name: the repeats are what a reader that held the value, and not
/// the fetch, would not pay for.
#[cfg(feature = "statistics")]
pub fn reads_by_ingredient() -> std::collections::HashMap<&'static str, (u64, u64)> {
    let names = NAMES.lock().map(|names| names.clone()).unwrap_or_default();
    let mut counted = std::collections::HashMap::new();
    for (at, name) in names.iter().enumerate().take(INGREDIENTS_COUNTED) {
        let new = NEW_READS_BY_INGREDIENT[at].load(std::sync::atomic::Ordering::Relaxed);
        let repeat = REPEAT_READS_BY_INGREDIENT[at].load(std::sync::atomic::Ordering::Relaxed);
        if new + repeat > 0 {
            let entry: &mut (u64, u64) = counted.entry(*name).or_default();
            entry.0 += new;
            entry.1 += repeat;
        }
    }
    counted
}

#[cfg(feature = "statistics")]
thread_local! {
    /// Where the tracked function that is being called was called from: set by the call, read by the fetch it makes.
    static CALLED_FROM: std::cell::Cell<Option<&'static std::panic::Location<'static>>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(feature = "statistics")]
static HITS_BY_SITE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(u32, &'static std::panic::Location<'static>), u64>>,
> = std::sync::LazyLock::new(Default::default);

/// A tracked function was called from `at`: the hits of the fetch it makes are counted for that place.
#[inline(always)]
pub fn note_site(at: &'static std::panic::Location<'static>) {
    #[cfg(feature = "statistics")]
    CALLED_FROM.with(|site| site.set(Some(at)));
    #[cfg(not(feature = "statistics"))]
    let _ = at;
}

#[cfg(feature = "statistics")]
fn note_hit_site(ingredient: crate::IngredientIndex) {
    if let Some(at) = CALLED_FROM.with(|site| site.get())
        && let Ok(mut sites) = HITS_BY_SITE.lock()
    {
        *sites.entry((ingredient.as_u32(), at)).or_default() += 1;
    }
}

/// How many hits each query got from each place it was called from, as the file and line, by the name of the query:
/// which line of the program reads the same result over and over. Only the calls that the macros say where they were
/// made from are counted, which is every tracked function and method, with the `statistics` feature on.
#[cfg(feature = "statistics")]
pub fn hits_by_site() -> Vec<(&'static str, &'static str, u32, u64)> {
    let names = NAMES.lock().map(|names| names.clone()).unwrap_or_default();
    let mut counted: Vec<_> = HITS_BY_SITE
        .lock()
        .map(|sites| {
            sites
                .iter()
                .map(|(&(read, at), &hits)| {
                    (
                        names.get(read as usize).copied().unwrap_or(""),
                        at.file(),
                        at.line(),
                        hits,
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    counted.sort_by_key(|&(_, _, _, hits)| std::cmp::Reverse(hits));
    counted
}

#[cfg(feature = "statistics")]
static STALE_BY_CAUSE: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<(&'static str, &'static str), u64>>,
> = std::sync::LazyLock::new(Default::default);

/// How many memos this process found out of date, by the query of the memo and the query or input whose change did it.
#[cfg(feature = "statistics")]
pub fn stale_by_cause() -> std::collections::HashMap<(&'static str, &'static str), u64> {
    STALE_BY_CAUSE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// How many memos this process has deep-verified (found out of date or not by walking their
/// dependencies) and how many dependencies those had: the time a restored run spends
/// re-validating what was saved, which no executed query accounts for.
#[cfg(feature = "statistics")]
pub fn deep_verifications() -> (u64, u64) {
    (
        DEEP_VERIFICATIONS.load(std::sync::atomic::Ordering::Relaxed),
        EDGES_CHECKED.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// How many persisted queries this process has executed (not restored, not reused), so that a
/// caller can tell whether anything has been computed that a saved state does not hold.
#[cfg(feature = "statistics")]
pub fn persisted_executions() -> u64 {
    PERSISTED_EXECUTIONS.load(std::sync::atomic::Ordering::Relaxed)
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

#[cfg(feature = "persistence")]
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

#[cfg(feature = "persistence")]
static LAST_SAVE_PHASES: std::sync::Mutex<Vec<(String, String)>> =
    std::sync::Mutex::new(Vec::new());

/// Where the time went when `ingredient` was last saved, in the order the save does it: the restored sets it refers to made as sets,
/// flattening its memos, putting the sets in the list of the table, writing the table, and writing the memos.
#[cfg(feature = "persistence")]
pub fn save_phases(ingredient: &str) -> Option<String> {
    LAST_SAVE_PHASES
        .lock()
        .ok()?
        .iter()
        .find(|(name, _)| name == ingredient)
        .map(|(_, phases)| phases.clone())
}

#[cfg(feature = "persistence")]
#[inline]
pub(crate) fn note_save_phases(ingredient: impl Into<String>, phases: String) {
    let ingredient = ingredient.into();
    if let Ok(mut all) = LAST_SAVE_PHASES.lock() {
        all.retain(|(name, _)| *name != ingredient);
        all.push((ingredient, phases));
    }
}

#[cfg(feature = "statistics")]
static SET_CHECKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "statistics")]
static SET_COMPUTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "statistics")]
static SET_MEMBERS_CHECKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times a memo's reference to a restored set was verified, how many of those had to
/// check the set's edges (the rest were answered from an earlier memo's check in the same
/// revision), and how many edges those checks looked at: what verifying restored memos costs now
/// that they share their sets.
#[cfg(feature = "statistics")]
pub fn set_verifications() -> (u64, u64, u64) {
    (
        SET_CHECKS.load(std::sync::atomic::Ordering::Relaxed),
        SET_COMPUTED.load(std::sync::atomic::Ordering::Relaxed),
        SET_MEMBERS_CHECKED.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Record that a memo of `memo`'s query was found out of date because of the dependency `edge`.
#[inline]
pub(crate) fn note_stale<Db: Database>(
    zalsa: &crate::zalsa::Zalsa<Db>,
    edge: crate::zalsa_local::QueryEdge,
    memo: crate::key::DatabaseKeyIndex,
) {
    #[cfg(feature = "statistics")]
    {
        // Counted by the query that was found out of date and the kind of input or query whose change did it: what a
        // run needs to say is which causes there were and how many each made.
        let memo_name = zalsa
            .ingredient_at(memo.ingredient_index())
            .debug_name();
        let changed_name = if edge.is_watermark() {
            "<watermark>"
        } else {
            zalsa
                .ingredient_at(edge.key().ingredient_index())
                .debug_name()
        };
        *STALE_BY_CAUSE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry((memo_name, changed_name))
            .or_default() += 1;
    }
    #[cfg(not(feature = "statistics"))]
    let _ = (zalsa, edge, memo);
}

/// Record that deserializing a memo gave it `edges` dependency edges of its own.
#[cfg(feature = "persistence")]
#[inline]
pub(crate) fn note_edges_expanded(edges: usize) {
    #[cfg(feature = "statistics")]
    {
        EDGES_EXPANDED.fetch_add(edges as u64, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "statistics"))]
    let _ = edges;
}

#[cfg(feature = "persistence")]
/// Record that a memo's reference to a restored set was verified.
#[inline]
pub(crate) fn note_set_check() {
    #[cfg(feature = "statistics")]
    {
        SET_CHECKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(feature = "persistence")]
/// Record that verifying a restored set had to check its edges.
#[inline]
pub(crate) fn note_set_computed() {
    #[cfg(feature = "statistics")]
    {
        SET_COMPUTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(all(feature = "statistics", feature = "persistence"))]
static SET_POSITIONS_SCANNED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many positions of the sets that were checked were stepped over or looked at, one by one: the cost of a check
/// that is not in the edges it verifies, but in finding the ones that are not already known.
#[cfg(all(feature = "statistics", feature = "persistence"))]
pub fn set_positions_scanned() -> u64 {
    SET_POSITIONS_SCANNED.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "persistence")]
/// Record that checking a restored set stepped to one of its positions.
#[inline]
pub(crate) fn note_set_position_scanned() {
    #[cfg(feature = "statistics")]
    {
        SET_POSITIONS_SCANNED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(feature = "persistence")]
/// Record that checking a restored set looked at one of its edges.
#[inline]
pub(crate) fn note_set_member_checked() {
    #[cfg(feature = "statistics")]
    {
        SET_MEMBERS_CHECKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
}
