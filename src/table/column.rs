//! Typed columns: where the memos of one query are.
//!
//! A query owns a [`Column<M>`] of its own type of memo, and a column is addressed by the position of a struct slot that a
//! [`SlotGuard`] carries. Nothing in the column is erased: a memo is read, published, replaced and taken as the `M` it is, so there is
//! no type to recover and none to check. What has to act on every column of a struct without knowing `M` (tearing down a struct,
//! saying what a memo holds) goes through [`ErasedColumn`], which each column implements for itself.
//!
//! A column is a directory per struct ingredient that the query is of, keyed by the number of a page among the pages of that
//! ingredient ([`StructColumns::next_local`]), so a column costs memory for the pages of the structs it has memos in, and no other.

use std::marker::PhantomData;

use crate::IngredientIndex;
use crate::sync::Arc;
use crate::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use crate::table::memo::Memo;
use crate::table::{PAGE_LEN, SlotIndex};
use std::sync::OnceLock;

/// The position of a struct slot in the columns: what the page of the slot says (which ingredient it is of, and its number among
/// the pages of that ingredient), and the slot within the page.
///
/// Two words, of which the first holds both numbers of the page, so that a guard is passed and returned in registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlotPos {
    page: u64,
    slot: SlotIndex,
}

impl SlotPos {
    /// Made by the table from the page of a slot.
    pub(super) fn new(ingredient: IngredientIndex, local: u32, slot: SlotIndex) -> Self {
        Self {
            page: (u64::from(ingredient.as_u32()) << 32) | u64::from(local),
            slot,
        }
    }

    #[inline(always)]
    fn ingredient_number(self) -> u32 {
        (self.page >> 32) as u32
    }

    fn ingredient(self) -> IngredientIndex {
        IngredientIndex::new(self.ingredient_number())
    }

    #[inline(always)]
    fn local(self) -> u32 {
        self.page as u32
    }
}

/// The proof that the struct slot at a position is held for `'db`: it cannot be deleted or reused while the guard is, so a memo
/// that a column has at the position is the struct's, and stays where it is for `'db` (a memo is freed only under exclusive access
/// to the storage, which the borrow `'db` of the table excludes).
///
/// Made only by the table, after the slot's own protocol (the read lock of a tracked struct, the validation of an interned one).
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct SlotGuard<'db> {
    pos: SlotPos,
    db: PhantomData<&'db ()>,
}

impl SlotGuard<'_> {
    pub(super) fn new(pos: SlotPos) -> Self {
        Self {
            pos,
            db: PhantomData,
        }
    }
}

/// The proof that nothing else holds the struct slot at a position, for `'a`: no reference to a memo at the position is live or
/// can be made except through this guard. Made only by the table, from what says so ([`crate::table::SlotExclusion`], or the
/// exclusive borrow of the table).
#[derive(Debug)]
#[doc(hidden)]
pub struct SlotGuardMut<'a> {
    pos: SlotPos,
    exclusive: PhantomData<&'a mut ()>,
}

impl SlotGuardMut<'_> {
    pub(super) fn new(pos: SlotPos) -> Self {
        Self {
            pos,
            exclusive: PhantomData,
        }
    }
}

/// A column page: the memos of the slots of one page of a struct ingredient.
struct ColumnPage<M> {
    entries: [AtomicPtr<M>; PAGE_LEN],
}

impl<M> ColumnPage<M> {
    fn new() -> Box<Self> {
        Box::new(Self {
            entries: [const { AtomicPtr::new(std::ptr::null_mut()) }; PAGE_LEN],
        })
    }

    #[inline(always)]
    fn entry(&self, slot: SlotIndex) -> &AtomicPtr<M> {
        slot.entry_of(&self.entries)
    }
}

impl<M> Drop for ColumnPage<M> {
    fn drop(&mut self) {
        for entry in &mut self.entries {
            let memo = std::mem::replace(entry.get_mut(), std::ptr::null_mut());
            if !memo.is_null() {
                // SAFETY: A non-null entry is a `Box<M>` that was leaked when it was published, and this page owns it. Dropping the
                // page needs `&mut`, so no reader holds a reference to a memo of it.
                drop(unsafe { Box::from_raw(memo) });
            }
        }
    }
}

/// The pages of the column that are of one struct ingredient, by the number of the page among that ingredient's pages.
///
/// A page is made when the first memo of it is, and so are the pages before it, which are empty: a read is of a page that is
/// there or of none, and finds it by its number alone.
struct Dir<M> {
    pages: boxcar::Vec<Box<ColumnPage<M>>>,
}

impl<M> Default for Dir<M> {
    fn default() -> Self {
        Self {
            pages: boxcar::Vec::new(),
        }
    }
}

impl<M> Dir<M> {
    #[inline(always)]
    fn page(&self, local: u32) -> Option<&ColumnPage<M>> {
        self.pages.get(local as usize).map(|page| &**page)
    }

    /// The page, made if there is none: the pages up to it exist, made empty. Another thread making one at the same time
    /// leaves a page that no key is of yet, which is empty and found by its number as the others are.
    #[cold]
    fn page_or_create(&self, pos: SlotPos) -> &ColumnPage<M> {
        loop {
            if let Some(page) = self.pages.get(pos.local() as usize) {
                return page;
            }
            self.pages.push(ColumnPage::new());
        }
    }
}

/// Where a column's directories are: one for a query of a single struct, one for each of the structs of an enum of them.
// The one-struct case is by far the most common and is read on every fetch: it is kept inline, which is what the size is.
#[allow(clippy::large_enum_variant)]
enum Dirs<M> {
    One(IngredientIndex, Dir<M>),
    Many(Box<[(IngredientIndex, Dir<M>)]>),
}

/// The memos of one query, as the type they are.
pub(crate) struct Column<M> {
    ingredient: IngredientIndex,
    dirs: Dirs<M>,
}

/// A memo that a column published and then displaced, which readers of the column may still borrow: dropping it leaks the
/// allocation, and only the retirement path frees it, once its readers cannot remain.
#[must_use = "dropping a displaced memo leaks it"]
pub(crate) struct Displaced<M> {
    memo: std::ptr::NonNull<M>,
}

impl<M> Displaced<M> {
    /// Give up the allocation without freeing it.
    pub(crate) fn into_raw(self) -> std::ptr::NonNull<M> {
        self.memo
    }
}

impl<M: Memo> Column<M> {
    /// The column of the memos of `ingredient`, which is of the structs `structs`.
    pub(crate) fn new(
        ingredient: IngredientIndex,
        structs: impl IntoIterator<Item = IngredientIndex>,
    ) -> Self {
        let mut structs: Vec<IngredientIndex> = structs.into_iter().collect();
        structs.sort_unstable();
        structs.dedup();
        let dirs = match *structs {
            [only] => Dirs::One(only, Dir::default()),
            _ => Dirs::Many(structs.into_iter().map(|s| (s, Dir::default())).collect()),
        };
        Self { ingredient, dirs }
    }

    #[inline(always)]
    fn dir(&self, pos: SlotPos) -> &Dir<M> {
        match &self.dirs {
            Dirs::One(only, dir) if only.as_u32() == pos.ingredient_number() => dir,
            Dirs::One(..) => self.not_of_a_struct(pos),
            Dirs::Many(dirs) => match dirs
                .iter()
                .find(|(s, _)| s.as_u32() == pos.ingredient_number())
            {
                Some((_, dir)) => dir,
                None => self.not_of_a_struct(pos),
            },
        }
    }

    #[cold]
    #[inline(never)]
    fn not_of_a_struct(&self, pos: SlotPos) -> ! {
        panic!(
            "the query {:?} has no memos in the struct {:?}: it was made for other structs",
            self.ingredient,
            pos.ingredient()
        )
    }

    /// The memo at the guarded slot, if one was published.
    #[inline(always)]
    pub(crate) fn get<'db>(&'db self, guard: &SlotGuard<'db>) -> Option<&'db M> {
        let page = self.dir(guard.pos).page(guard.pos.local())?;
        let memo = page.entry(guard.pos.slot).load(Ordering::Acquire);
        // SAFETY: A non-null entry is a `Box<M>` leaked by `publish`. A memo is freed only under exclusive access to the
        // storage (a displaced one when it retires, the rest when the struct is torn down or the column dropped), and the guard
        // holds the borrow `'db` of the storage that excludes it.
        unsafe { memo.as_ref() }
    }

    /// Publish a memo at the guarded slot, and say the memo it displaced, which readers may still borrow.
    pub(crate) fn publish<'db>(
        &'db self,
        guard: &SlotGuard<'db>,
        memo: Box<M>,
    ) -> (&'db M, Option<Displaced<M>>) {
        let dir = self.dir(guard.pos);
        let page = match dir.page(guard.pos.local()) {
            Some(page) => page,
            None => dir.page_or_create(guard.pos),
        };
        let memo = std::ptr::NonNull::from(Box::leak(memo));
        let old = page
            .entry(guard.pos.slot)
            .swap(memo.as_ptr(), Ordering::AcqRel);
        // SAFETY: The column owns the allocation from here on; it is freed as `get` says.
        let new = unsafe { memo.as_ref() };
        let old = std::ptr::NonNull::new(old).map(|memo| Displaced { memo });
        (new, old)
    }

    /// Publish a memo at a slot that nothing else holds, and give back the memo it displaced: no reader borrows it.
    #[cfg(feature = "persistence")]
    pub(crate) fn replace(&self, guard: &mut SlotGuardMut<'_>, memo: Box<M>) -> Option<Box<M>> {
        let dir = self.dir(guard.pos);
        let page = match dir.page(guard.pos.local()) {
            Some(page) => page,
            None => dir.page_or_create(guard.pos),
        };
        let old = page
            .entry(guard.pos.slot)
            .swap(Box::into_raw(memo), Ordering::AcqRel);
        // SAFETY: A non-null entry is a `Box<M>`, and the guard says that no reader has a reference to it, so this takes the
        // only ownership.
        (!old.is_null()).then(|| unsafe { Box::from_raw(old) })
    }

    /// Take the memo out of a slot that nothing else holds.
    pub(crate) fn take(&self, guard: &mut SlotGuardMut<'_>) -> Option<Box<M>> {
        let page = self.dir(guard.pos).page(guard.pos.local())?;
        let old = page
            .entry(guard.pos.slot)
            .swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: As in `replace`.
        (!old.is_null()).then(|| unsafe { Box::from_raw(old) })
    }

    /// Call `f` on the memo of a slot that nothing else holds.
    pub(crate) fn map<R>(
        &self,
        guard: &mut SlotGuardMut<'_>,
        f: impl FnOnce(&mut M) -> R,
    ) -> Option<R> {
        let page = self.dir(guard.pos).page(guard.pos.local())?;
        let memo = page.entry(guard.pos.slot).load(Ordering::Acquire);
        // SAFETY: A non-null entry is a `Box<M>`, and the guard says that no other reference to it is live.
        let memo = unsafe { memo.as_mut() }?;
        Some(f(memo))
    }
}

/// What acts on a column without its memo type: the struct that a memo is of being torn down.
#[doc(hidden)]
pub trait ErasedColumn: Send + Sync {
    /// The query whose memos these are.
    fn ingredient(&self) -> IngredientIndex;

    /// Take the memo of the guarded slot out, to discard it.
    fn take_erased(&self, guard: &mut SlotGuardMut<'_>) -> Option<Box<dyn Memo>>;

    /// The memo of the guarded slot, as what every memo is.
    fn get_dyn<'db>(&'db self, guard: &SlotGuard<'db>) -> Option<&'db dyn Memo>;
}

impl<M: Memo> ErasedColumn for Column<M> {
    fn ingredient(&self) -> IngredientIndex {
        self.ingredient
    }

    fn take_erased(&self, guard: &mut SlotGuardMut<'_>) -> Option<Box<dyn Memo>> {
        Some(self.take(guard)? as Box<dyn Memo>)
    }

    fn get_dyn<'db>(&'db self, guard: &SlotGuard<'db>) -> Option<&'db dyn Memo> {
        Some(self.get(guard)? as &dyn Memo)
    }
}

/// What a struct ingredient knows of its memos: the columns of the queries that are of it, and how many pages it has had, which
/// is what numbers them among its own. Its pages hold a share of it, and which one is shared is what says whose slot a page holds
/// ([`Self::is_same`]): a struct ingredient of this storage and not another with the same index.
pub struct StructColumns {
    shared: Arc<Shared>,
}

struct Shared {
    next_local: AtomicU32,
    columns: OnceLock<Box<[Arc<dyn ErasedColumn>]>>,
}

impl Default for StructColumns {
    /// Every one is its own, an empty one too.
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared {
                next_local: AtomicU32::new(0),
                columns: OnceLock::new(),
            }),
        }
    }
}

impl StructColumns {
    /// The columns of the queries of the struct, which are given once, when the storage is made.
    pub(crate) fn initialize(&mut self, columns: Vec<Arc<dyn ErasedColumn>>) {
        assert!(
            self.shared.columns.get().is_none()
                && self.shared.next_local.load(Ordering::Relaxed) == 0,
            "the columns of a struct are given once, before it has pages"
        );
        let shared = Shared {
            next_local: AtomicU32::new(0),
            columns: OnceLock::from(columns.into_boxed_slice()),
        };
        self.shared = Arc::new(shared);
    }

    pub(crate) fn shared(&self) -> Self {
        Self {
            shared: self.shared.clone(),
        }
    }

    /// Whether `other` is this very one, as [`Self::shared`] makes one, and not another with the same columns.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    /// The number of the next page among the pages of the struct.
    pub(super) fn next_local(&self) -> u32 {
        self.shared.next_local.fetch_add(1, Ordering::Relaxed)
    }

    /// The columns of the queries of the struct.
    pub(crate) fn columns(&self) -> &[Arc<dyn ErasedColumn>] {
        self.shared.columns.get().map_or(&[], |columns| &**columns)
    }

    /// Discard the memos of the slot that nothing else holds: each is taken out, in the order of the queries, and given with its query.
    pub(crate) fn discard_slot(
        &self,
        guard: &mut SlotGuardMut<'_>,
        mut f: impl FnMut(IngredientIndex, Box<dyn Memo>),
    ) {
        for column in self.columns() {
            if let Some(memo) = column.take_erased(guard) {
                f(column.ingredient(), memo);
            }
        }
    }

    /// Says every handle that each memo of the guarded slot holds.
    #[cfg(feature = "persistence")]
    pub(crate) fn trace_slot(&self, guard: &SlotGuard<'_>, tracer: &mut dyn crate::Tracer) {
        for column in self.columns() {
            if let Some(memo) = column.get_dyn(guard) {
                memo.trace_value(tracer);
            }
        }
    }

    /// The memory usage of each memo of the guarded slot.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn memory_usage_of_slot(
        &self,
        guard: &SlotGuard<'_>,
    ) -> Vec<crate::database::MemoInfo> {
        self.columns()
            .iter()
            .filter_map(|column| Some(column.get_dyn(guard)?.memory_usage()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use super::*;
    #[cfg(feature = "salsa_unstable")]
    use crate::database::MemoInfo;

    struct Probe {
        value: u32,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl Memo for Probe {
        fn has_value(&self) -> bool {
            true
        }
        fn remove_outputs(&self, _: &crate::zalsa::Zalsa, _: crate::DatabaseKeyIndex) {}
        #[cfg(feature = "salsa_unstable")]
        fn memory_usage(&self) -> MemoInfo {
            unreachable!()
        }
    }

    fn pos(ingredient: u32, local: u32, slot: usize) -> SlotPos {
        SlotPos::new(
            IngredientIndex::new(ingredient),
            local,
            SlotIndex::new(slot),
        )
    }

    fn probe(value: u32, drops: &Arc<AtomicUsize>) -> Box<Probe> {
        Box::new(Probe {
            value,
            drops: drops.clone(),
        })
    }

    #[test]
    fn a_column_gives_back_what_was_published_where_it_was() {
        let drops = Arc::new(AtomicUsize::new(0));
        let column = Column::<Probe>::new(IngredientIndex::new(9), [IngredientIndex::new(1)]);
        let (a, b) = (
            SlotGuard::new(pos(1, 0, 5)),
            SlotGuard::new(pos(1, 40, 127)),
        );
        assert!(column.get(&a).is_none());
        // A page far from the first is made with the cells between, and a read of a page that has none is empty.
        assert_eq!(column.publish(&b, probe(2, &drops)).0.value, 2);
        assert!(column.get(&a).is_none());
        let (first, displaced) = column.publish(&a, probe(1, &drops));
        assert_eq!(first.value, 1);
        assert!(displaced.is_none());
        assert_eq!(column.get(&a).map(|m| m.value), Some(1));
        assert_eq!(column.get(&b).map(|m| m.value), Some(2));
        assert!(column.get(&SlotGuard::new(pos(1, 0, 6))).is_none());
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        drop(column);
        assert_eq!(
            drops.load(Ordering::Relaxed),
            2,
            "a column frees what it still holds"
        );
    }

    #[test]
    fn a_displaced_memo_is_given_not_freed_and_replace_gives_it_back_owned() {
        let drops = Arc::new(AtomicUsize::new(0));
        let column = Column::<Probe>::new(IngredientIndex::new(9), [IngredientIndex::new(1)]);
        let guard = SlotGuard::new(pos(1, 2, 3));
        column.publish(&guard, probe(1, &drops));
        let (new, displaced) = column.publish(&guard, probe(2, &drops));
        assert_eq!(new.value, 2);
        let displaced = displaced.expect("the first was displaced");
        assert_eq!(drops.load(Ordering::Relaxed), 0, "a reader may hold it");
        // SAFETY: (test) nothing reads it, and it is the allocation `publish` leaked.
        drop(unsafe { Box::from_raw(displaced.into_raw().as_ptr()) });
        assert_eq!(drops.load(Ordering::Relaxed), 1);

        let mut exclusive = SlotGuardMut::new(pos(1, 2, 3));
        #[cfg(feature = "persistence")]
        {
            let old = column
                .replace(&mut exclusive, probe(3, &drops))
                .expect("one was there");
            assert_eq!(old.value, 2);
        }
        let taken = column.take(&mut exclusive).expect("the replacement");
        // Without `replace` (it is for what keeps results) the memo that is taken is the one that was published.
        assert_eq!(
            taken.value,
            if cfg!(feature = "persistence") { 3 } else { 2 }
        );
        assert!(column.take(&mut exclusive).is_none());
        assert_eq!(column.map(&mut exclusive, |m| m.value), None);
    }

    #[test]
    fn a_column_of_an_enum_has_a_directory_for_each_struct_and_tears_down_erased() {
        let drops = Arc::new(AtomicUsize::new(0));
        let column = Arc::new(Column::<Probe>::new(
            IngredientIndex::new(9),
            [IngredientIndex::new(2), IngredientIndex::new(1)],
        ));
        let (one, two) = (SlotGuard::new(pos(1, 0, 0)), SlotGuard::new(pos(2, 0, 0)));
        column.publish(&one, probe(10, &drops));
        column.publish(&two, probe(20, &drops));
        assert_eq!(column.get(&one).map(|m| m.value), Some(10));
        assert_eq!(column.get(&two).map(|m| m.value), Some(20));

        let erased: Arc<dyn ErasedColumn> = column.clone();
        assert_eq!(erased.ingredient(), IngredientIndex::new(9));
        let mut exclusive = SlotGuardMut::new(pos(2, 0, 0));
        assert!(erased.take_erased(&mut exclusive).is_some());
        assert!(erased.take_erased(&mut exclusive).is_none());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn pages_of_a_struct_are_numbered_and_each_list_is_its_own() {
        let (a, b) = (StructColumns::default(), StructColumns::default());
        assert!(a.is_same(&a.shared()));
        assert!(!a.is_same(&b));
        assert_eq!(
            (a.next_local(), a.shared().next_local(), a.next_local()),
            (0, 1, 2)
        );
        assert_eq!(b.next_local(), 0);
        assert!(a.columns().is_empty());
    }
}
