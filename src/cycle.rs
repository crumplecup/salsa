//! Cycle handling
//!
//! Salsa's default cycle handling is quite simple: if we encounter a cycle (that is, if we attempt
//! to execute a query that is already on the active query stack), we panic.
//!
//! By setting `cycle_fn` and `cycle_initial` arguments to `salsa::tracked`, queries can opt-in to
//! fixed-point iteration instead.
//!
//! We call the query which triggers the cycle (that is, the query that is already on the stack
//! when it is called again) the "cycle head". The cycle head is responsible for managing iteration
//! of the cycle. When a cycle is encountered, if the cycle head has `cycle_fn` and `cycle_initial`
//! set, it will call the `cycle_initial` function to generate an "empty" or "initial" value for
//! fixed-point iteration, which will be returned to its caller. Then each query in the cycle will
//! compute a value normally, but every computed value will track the head(s) of the cycles it is
//! part of. Every query's "cycle heads" are the union of all the cycle heads of all the queries it
//! depends on. A memoized query result with cycle heads is called a "provisional value".
//!
//! For example, if `qa` calls `qb`, and `qb` calls `qc`, and `qc` calls `qa`, then `qa` will call
//! its `cycle_initial` function to get an initial value, and return that as its result to `qc`,
//! marked with `qa` as cycle head. `qc` will compute its own provisional result based on that, and
//! return to `qb` a result also marked with `qa` as cycle head. `qb` will similarly compute and
//! return a provisional value back to `qa`.
//!
//! When a query observes that it has just computed a result which contains itself as a cycle head,
//! it recognizes that it is responsible for resolving this cycle and calls its `cycle_fn` to
//! decide what value to use. The `cycle_fn` function is passed the provisional value just computed
//! for that query and the count of iterations so far, and returns the value to use for this
//! iteration. This can be the computed value itself, or a different value (e.g., a fallback value).
//!
//! If the cycle head ever observes that the value returned by `cycle_fn` is the same as the
//! provisional value from the previous iteration, this cycle has converged. The cycle head will
//! mark that value as final (by removing itself as cycle head) and return it.
//!
//! Other queries in the cycle will still have provisional values recorded, but those values should
//! now also be considered final! We don't eagerly walk the entire cycle to mark them final.
//! Instead, we wait until the next time that provisional value is read, and then we check if all
//! of its cycle heads have a final result, in which case it, too, can be marked final. (This is
//! implemented in `shallow_verify_memo` and `validate_provisional`.)
//!
//! In nested cycle cases, the inner cycles are iterated as part of the outer cycle iteration. This helps
//! to significantly reduce the number of iterations needed to reach a fixpoint. For nested cycles,
//! the inner cycles head will transfer their lock ownership to the outer cycle. This ensures
//! that, over time, the outer cycle will hold all necessary locks to complete the fixpoint iteration.
//! Without this, different threads would compete for the locks of inner cycle heads, leading to potential
//! hangs (but not deadlocks).

use std::iter::FusedIterator;
use thin_vec::{ThinVec, thin_vec};

use crate::Id;
use crate::hash::FxIndexMap;
use crate::key::DatabaseKeyIndex;
use crate::sync::atomic::{AtomicBool, AtomicU16, Ordering};

/// The maximum number of times we'll fixpoint-iterate before panicking.
///
/// Should only be relevant in case of a badly configured cycle recovery.
pub const MAX_ITERATIONS: u8 = 200;

/// Cycle recovery strategy: Is this query capable of recovering from
/// a cycle that results from executing the function? If so, how?
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CycleRecoveryStrategy {
    /// Cannot recover from cycles: panic.
    ///
    /// This is the default.
    Panic,

    /// Recovers from cycles by fixpoint iterating and/or falling
    /// back to a sentinel value.
    ///
    /// This choice is computed by the query's `cycle_recovery`
    /// function and initial value.
    Fixpoint,

    /// Recovers from cycles by inserting a fallback value for all
    /// queries that have a fallback, and ignoring any other query
    /// in the cycle (as if they were not computed).
    FallbackImmediate,
}

/// The key of a query of a function: what a cycle head is of.
pub(crate) type FunctionKey = DatabaseKeyIndex<crate::zalsa::Function>;

/// The identity of a cycle head: where its query is in the database, and the struct that it is the query of. It is made from a query that
/// says of itself where it is ([`HeadKey::of`]) and from another head, and by nothing else, so a head is always of a function query of
/// this database, and that is a fact of its type and not of a number that was looked at.
pub struct HeadKey<Db: crate::storage_layout::HasJars> {
    slot: crate::storage_layout::SlotOf<Db>,
    id: Id<crate::table::column::Many>,
}

impl<Db: crate::storage_layout::HasJars> Clone for HeadKey<Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: crate::storage_layout::HasJars> Copy for HeadKey<Db> {}

impl<Db: crate::storage_layout::HasJars> HeadKey<Db> {
    /// The head that is the query `C` of the struct `tag`.
    #[inline(always)]
    pub(crate) fn of<C>(tag: Id<C::StructShape>) -> Self
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        Self {
            slot: C::slot(),
            id: tag.many(),
        }
    }

    /// Where the query of the head is in the database.
    #[inline(always)]
    pub(crate) fn slot(self) -> crate::storage_layout::SlotOf<Db> {
        self.slot
    }

    /// The struct that the head is the query of, as the key says it.
    #[inline(always)]
    pub(crate) fn id(self) -> Id<crate::table::column::Many> {
        self.id
    }

    /// The key of the head, as the numbers say it: what it is compared to, and what is shown of it.
    #[inline]
    pub(crate) fn key(self) -> FunctionKey {
        DatabaseKeyIndex::of_function(
            crate::zalsa::IngredientIndex::of_function_slot(
                <Db::Jars as crate::storage_layout::Jars<Db>>::index_of(self.slot),
            ),
            self.id,
        )
    }
}

/// A "cycle head" is the query at which we encounter a cycle; that is, if A -> B -> C -> A, then A
/// would be the cycle head. It returns an "initial value" when the cycle is encountered (if
/// fixpoint iteration is enabled for that query), and then is responsible for re-iterating the
/// cycle until it converges.
pub struct CycleHead<Db: crate::storage_layout::HasJars> {
    /// The head: a head is always a function query of this database, and its type says so.
    head: HeadKey<Db>,
    pub(crate) iteration: AtomicIterationStamp,

    /// Marks a cycle head as removed within its `CycleHeads` container.
    ///
    /// Cycle heads are marked as removed when the memo from the last iteration (a provisional memo)
    /// is used as the initial value for the next iteration. It's necessary to remove all but its own
    /// head from the `CycleHeads` container, because the query might now depend on fewer cycles
    /// (in case of conditional dependencies). However, we can't actually remove the cycle head
    /// within `fetch_cold_cycle` because we only have a readonly memo. That's what `removed` is used for.
    removed: AtomicBool,
}

impl<Db: crate::storage_layout::HasJars> CycleHead<Db> {
    pub(crate) fn new(head: HeadKey<Db>, iteration: IterationStamp) -> Self {
        Self {
            head,
            iteration: AtomicIterationStamp(AtomicU16::new(iteration.0)),
            removed: AtomicBool::new(false),
        }
    }

    /// The head, as what a walk dispatches on.
    #[inline(always)]
    pub(crate) fn head(&self) -> HeadKey<Db> {
        self.head
    }

    /// The key of the head, as the numbers say it.
    #[inline]
    pub(crate) fn key(&self) -> FunctionKey {
        self.head.key()
    }
}

impl<Db: crate::storage_layout::HasJars> std::fmt::Debug for CycleHead<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CycleHead")
            .field("database_key_index", &self.key())
            .field("iteration", &self.iteration)
            .field("removed", &self.removed)
            .finish()
    }
}

impl<Db: crate::storage_layout::HasJars> Clone for CycleHead<Db> {
    fn clone(&self) -> Self {
        Self {
            head: self.head,
            iteration: self.iteration.load().into(),
            removed: self.removed.load(Ordering::Relaxed).into(),
        }
    }
}

/// A stamp combining the fixpoint iteration with the within-revision cancellation count.
///
/// The lower byte stores the fixpoint iteration and the upper byte stores the number of global
/// cancellations in the current revision. Including both ensures that provisional memos created
/// before a cancellation aren't reused afterwards. The cancellation count resets on a new revision.
///
/// Within a revision, stamps are ordered first by cancellation count and then by fixpoint
/// iteration. Stamps created after a cancellation compare greater than stamps created before it.
#[derive(Copy, Clone, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct IterationStamp(u16);

impl IterationStamp {
    const fn new(iteration: u8, cancellation_count: u8) -> Self {
        Self(u16::from_le_bytes([iteration, cancellation_count]))
    }

    pub(crate) const fn initial(cancellation_count: u8) -> Self {
        Self::new(0, cancellation_count)
    }

    pub(crate) const fn is_default(self) -> bool {
        self.0 == 0
    }

    pub(crate) const fn is_initial_iteration(self) -> bool {
        self.iteration() == 0
    }

    pub(crate) const fn increment_iteration(self) -> Option<Self> {
        let next = Self(self.0 + 1);
        if next.iteration() <= MAX_ITERATIONS {
            Some(next)
        } else {
            None
        }
    }

    pub(crate) const fn iteration_as_u32(self) -> u32 {
        self.iteration() as u32
    }

    pub(crate) const fn cancellation_count(self) -> u8 {
        self.0.to_le_bytes()[1]
    }

    pub(crate) const fn iteration(self) -> u8 {
        self.0.to_le_bytes()[0]
    }
}

impl std::fmt::Debug for IterationStamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IterationStamp")
            .field("iteration", &self.iteration())
            .field("cancellation", &self.cancellation_count())
            .finish()
    }
}

#[derive(Debug, Default)]
pub(crate) struct AtomicIterationStamp(AtomicU16);

impl AtomicIterationStamp {
    pub(crate) fn load(&self) -> IterationStamp {
        IterationStamp(self.0.load(Ordering::Relaxed))
    }

    pub(crate) fn load_mut(&mut self) -> IterationStamp {
        IterationStamp(*self.0.get_mut())
    }

    pub(crate) fn store_iteration(&self, iteration: IterationStamp) {
        debug_assert_eq!(
            self.load().cancellation_count(),
            iteration.cancellation_count()
        );
        self.0.store(iteration.0, Ordering::Release);
    }

    pub(crate) fn set_iteration(&mut self, iteration: IterationStamp) {
        debug_assert_eq!(
            self.load_mut().cancellation_count(),
            iteration.cancellation_count()
        );
        *self.0.get_mut() = iteration.0;
    }
}

impl From<IterationStamp> for AtomicIterationStamp {
    fn from(iteration: IterationStamp) -> Self {
        AtomicIterationStamp(iteration.0.into())
    }
}

/// The cycle heads that a provisional value depends on and their current iteration stamps.
/// Nested cycles can contribute more than one head.
///
/// Cycle heads are sorted by [`DatabaseKeyIndex`].
pub struct CycleHeads<Db: crate::storage_layout::HasJars>(ThinVec<CycleHead<Db>>);

impl<Db: crate::storage_layout::HasJars> Clone for CycleHeads<Db> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<Db: crate::storage_layout::HasJars> std::fmt::Debug for CycleHeads<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("CycleHeads").field(&self.0).finish()
    }
}

impl<Db: crate::storage_layout::HasJars> Default for CycleHeads<Db> {
    fn default() -> Self {
        Self(ThinVec::new())
    }
}

impl<Db: crate::storage_layout::HasJars + 'static> CycleHeads<Db> {
    /// No heads, to be borrowed.
    pub(crate) const EMPTY: &'static Self = &Self(ThinVec::new());
}

impl<Db: crate::storage_layout::HasJars> CycleHeads<Db> {
    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn iter(&self) -> CycleHeadsIterator<'_, Db> {
        CycleHeadsIterator {
            inner: self.0.iter(),
        }
    }

    /// The ids of the live heads, which the recovery function of a query is given: it names no database.
    pub(crate) fn ids(&self) -> Vec<Id> {
        self.iter().map(|head| head.key().key_index()).collect()
    }

    /// Iterates over all cycle heads that aren't equal to `own`.
    pub(crate) fn iter_not_eq(&self, own: FunctionKey) -> impl Iterator<Item = &CycleHead<Db>> {
        self.iter().filter(move |head| head.key() != own)
    }

    pub(crate) fn contains(&self, key: &FunctionKey) -> bool {
        self.position(*key)
            .is_ok_and(|i| !self.0[i].removed.load(Ordering::Relaxed))
    }

    /// Pairs each live head in `self` with the live head of the same key in `other`, if any.
    pub(crate) fn left_join<'a>(
        &'a self,
        other: &'a Self,
    ) -> impl Iterator<Item = (&'a CycleHead<Db>, Option<&'a CycleHead<Db>>)> {
        let mut right = other.0.as_slice();
        self.iter().map(move |left| {
            let key = Self::sort_key(left.key());
            while let Some((head, rest)) = right.split_first() {
                match Self::sort_key(head.key()).cmp(&key) {
                    std::cmp::Ordering::Less => right = rest,
                    std::cmp::Ordering::Equal => {
                        right = rest;
                        return (
                            left,
                            (!head.removed.load(Ordering::Relaxed)).then_some(head),
                        );
                    }
                    std::cmp::Ordering::Greater => break,
                }
            }
            (left, None)
        })
    }

    /// Yields the live heads in `self` that are absent from `other`.
    pub(crate) fn difference<'a>(
        &'a self,
        other: &'a Self,
    ) -> impl Iterator<Item = &'a CycleHead<Db>> {
        self.left_join(other)
            .filter_map(|(head, matched)| matched.is_none().then_some(head))
    }

    /// Removes all cycle heads except `except` by marking them as removed.
    ///
    /// Note that the heads aren't actually removed. They're only marked as removed and will be
    /// skipped when iterating. This is because we might not have a mutable reference.
    pub(crate) fn remove_all_except(&self, except: FunctionKey) {
        for head in self.0.iter() {
            if head.key() == except {
                continue;
            }

            head.removed.store(true, Ordering::Release);
        }
    }

    /// Updates the iteration count for the head `cycle_head_index` to `new_iteration`.
    ///
    /// Unlike [`update_iteration_count`], this method takes a `&mut self` reference. It should
    /// be preferred if possible, as it avoids atomic operations.
    pub(crate) fn update_iteration_count_mut(
        &mut self,
        cycle_head_index: FunctionKey,
        new_iteration: IterationStamp,
    ) {
        if let Ok(i) = self.position(cycle_head_index) {
            let cycle_head = &mut self.0[i];
            cycle_head.iteration.set_iteration(new_iteration);
        }
    }

    /// Updates the iteration for the head `cycle_head_index` to `new_iteration`.
    ///
    /// Unlike [`update_iteration_count_mut`], this method takes a `&self` reference.
    pub(crate) fn update_iteration_count(
        &self,
        cycle_head_index: FunctionKey,
        new_iteration: IterationStamp,
    ) {
        if let Ok(i) = self.position(cycle_head_index) {
            let cycle_head = &self.0[i];
            cycle_head.iteration.store_iteration(new_iteration);
        }
    }

    #[inline]
    pub(crate) fn extend(&mut self, other: &Self) {
        if other.is_empty() {
            return;
        }

        if self.is_empty() {
            // The stored length includes removed heads, but avoids a second pass to count live ones.
            self.0.reserve(other.0.len());
        }

        self.extend_sorted(other.iter().map(|h| (h.head(), h.iteration.load())));
    }

    /// Adds heads that were found to be missing, each with the iteration it is at: they come from the heads of other memos, so each
    /// is a head already.
    pub(crate) fn extend_missing(
        &mut self,
        missing: FxIndexMap<FunctionKey, (HeadKey<Db>, IterationStamp)>,
    ) {
        if missing.is_empty() {
            return;
        }
        self.extend_sorted(
            missing
                .sorted_unstable_by(|a, _, b, _| Self::sort_key(*a).cmp(&Self::sort_key(*b)))
                .map(|(_, found)| found),
        );
    }

    /// Extends the set with heads in strictly increasing key order.
    #[cold]
    fn extend_sorted(&mut self, heads: impl Iterator<Item = (HeadKey<Db>, IterationStamp)>) {
        if self.is_empty() {
            self.0
                .extend(heads.map(|(head, stamp)| CycleHead::new(head, stamp)));
            return;
        }

        let mut i = 0;
        for (head, stamp) in heads {
            let wanted = Self::sort_key(head.key());
            while i < self.0.len() && Self::sort_key(self.0[i].key()) < wanted {
                i += 1;
            }
            if i < self.0.len() && Self::sort_key(self.0[i].key()) == wanted {
                Self::merge_stamp(&mut self.0[i], stamp);
            } else {
                // If repeated shifts become costly, append new heads and sort the affected suffix once.
                self.0.insert(i, CycleHead::new(head, stamp));
            }
            i += 1;
        }
    }

    pub(crate) fn insert(&mut self, head: HeadKey<Db>, iteration: IterationStamp) -> bool {
        match self.position(head.key()) {
            Ok(i) => Self::merge_stamp(&mut self.0[i], iteration),
            Err(i) => {
                self.0.insert(i, CycleHead::new(head, iteration));
                true
            }
        }
    }

    #[inline]
    fn sort_key(key: FunctionKey) -> (u64, u32) {
        (key.key_index().as_bits(), key.ingredient_index().as_u32())
    }

    fn position(&self, key: FunctionKey) -> Result<usize, usize> {
        self.0
            .binary_search_by_key(&Self::sort_key(key), |h| Self::sort_key(h.key()))
    }

    fn merge_stamp(existing: &mut CycleHead<Db>, iteration: IterationStamp) -> bool {
        if *existing.removed.get_mut() {
            *existing.removed.get_mut() = false;
            existing.iteration = iteration.into();
            true
        } else {
            let existing_iteration = existing.iteration.load_mut();
            assert_eq!(
                existing_iteration,
                iteration,
                "Can't merge cycle heads {:?} with different iterations ({existing_iteration:?}, {iteration:?})",
                existing.key()
            );
            false
        }
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn allocation_size(&self) -> usize {
        std::mem::size_of_val(self.0.as_slice())
    }
}

#[cfg(feature = "persistence")]
impl<Db: crate::storage_layout::HasJars> serde::Serialize for CycleHeads<Db> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeSeq;

        #[derive(serde::Serialize)]
        struct Saved {
            database_key_index: FunctionKey,
        }

        let mut seq = serializer.serialize_seq(None)?;
        for e in self {
            seq.serialize_element(&Saved {
                database_key_index: e.key(),
            })?;
        }
        seq.end()
    }
}

#[cfg(feature = "persistence")]
impl<'de, Db: crate::storage_layout::HasJars> serde::Deserialize<'de> for CycleHeads<Db> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // A memo is saved only when it is final, and a final memo has no cycle heads, so what is saved is an empty sequence. A head that
        // is read would be a bare key that nothing has checked is of a function; it is refused here, once, instead of being believed
        // and failing where a head is used.
        #[derive(serde::Deserialize)]
        struct Saved {
            #[allow(dead_code)]
            database_key_index: DatabaseKeyIndex,
        }

        let saved: ThinVec<Saved> = serde::Deserialize::deserialize(deserializer)?;
        if saved.is_empty() {
            Ok(CycleHeads(ThinVec::new()))
        } else {
            Err(serde::de::Error::custom(
                "a saved memo has cycle heads, but only a final memo is saved, and a final memo has none",
            ))
        }
    }
}

impl<Db: crate::storage_layout::HasJars> IntoIterator for CycleHeads<Db> {
    type Item = CycleHead<Db>;
    type IntoIter = <ThinVec<Self::Item> as IntoIterator>::IntoIter;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

pub struct CycleHeadsIterator<'a, Db: crate::storage_layout::HasJars> {
    inner: std::slice::Iter<'a, CycleHead<Db>>,
}

impl<Db: crate::storage_layout::HasJars> Clone for CycleHeadsIterator<'_, Db> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

impl<'a, Db: crate::storage_layout::HasJars> Iterator for CycleHeadsIterator<'a, Db> {
    type Item = &'a CycleHead<Db>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            let next = self.inner.next()?;

            if next.removed.load(Ordering::Relaxed) {
                continue;
            }

            return Some(next);
        }
    }
}

impl<Db: crate::storage_layout::HasJars> FusedIterator for CycleHeadsIterator<'_, Db> {}

impl<'a, Db: crate::storage_layout::HasJars> std::iter::IntoIterator for &'a CycleHeads<Db> {
    type Item = &'a CycleHead<Db>;
    type IntoIter = CycleHeadsIterator<'a, Db>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<Db: crate::storage_layout::HasJars> From<CycleHead<Db>> for CycleHeads<Db> {
    fn from(value: CycleHead<Db>) -> Self {
        Self(thin_vec![value])
    }
}

#[derive(Clone)]
pub struct CycleHeadIdsIterator<'a> {
    inner: std::slice::Iter<'a, Id>,
}

impl Iterator for CycleHeadIdsIterator<'_> {
    type Item = crate::Id;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().copied()
    }
}

/// The context that the cycle recovery function receives when a query cycle occurs.
pub struct Cycle<'a> {
    pub(crate) head_ids: &'a [Id],
    pub(crate) id: Id,
    pub(crate) iteration: u32,
}

impl Cycle<'_> {
    /// An iterator that outputs the [`Id`]s of the current cycle heads.
    /// This always contains the [`Id`] of the current query but it can contain additional cycle head [`Id`]s
    /// if this query is nested in an outer cycle or if it has nested cycles.
    /// The order of these IDs is unspecified.
    pub fn head_ids(&self) -> CycleHeadIdsIterator<'_> {
        CycleHeadIdsIterator {
            inner: self.head_ids.iter(),
        }
    }

    /// The [`Id`] of the query that the current cycle recovery function is processing.
    pub fn id(&self) -> Id {
        self.id
    }

    /// The counter of the current fixed point iteration.
    pub fn iteration(&self) -> u32 {
        self.iteration
    }
}

#[cfg(all(test, feature = "persistence"))]
mod typed_head_tests {
    use super::*;
    use crate::zalsa::{Function, IngredientIndex};

    type TestDb = crate::DatabaseImpl<crate::storage_layout::Empty>;

    #[test]
    fn a_saved_empty_set_of_heads_is_read() {
        let heads: CycleHeads<TestDb> = serde_json::from_str("[]").unwrap();
        assert!(heads.is_empty());
        assert_eq!(serde_json::to_string(&heads).unwrap(), "[]");
    }

    #[test]
    fn a_saved_head_is_refused_because_a_final_memo_has_none() {
        let saved = r#"[{"database_key_index":[1,1]}]"#;
        let error = serde_json::from_str::<CycleHeads<TestDb>>(saved).unwrap_err();
        assert!(
            error.to_string().contains("only a final memo is saved"),
            "{error}"
        );
    }

    #[test]
    fn typing_a_key_by_its_function_costs_nothing() {
        assert_eq!(
            size_of::<IngredientIndex<Function>>(),
            size_of::<IngredientIndex>()
        );
        assert_eq!(size_of::<FunctionKey>(), size_of::<DatabaseKeyIndex>());
    }
}
