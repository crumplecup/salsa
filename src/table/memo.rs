use std::any::{Any, TypeId};
use std::fmt::Debug;
use std::mem;
use std::ptr::{self, NonNull};

use crate::DatabaseKeyIndex;
use crate::Id;
use crate::function::ErasedMemo;
use crate::ingredient_cache::Bound;
use crate::memo_ingredient_indices::MemoIndex;
use crate::sync::atomic::AtomicPtr;
use crate::zalsa::MemoIngredientIndex;
use crate::zalsa::Zalsa;

mod storage;

/// Adds the registered concrete memo type's vtable without dereferencing the pointer.
///
/// Dereferencing the result requires a live, aligned allocation of the same concrete type.
pub(crate) type ToDynMemo = fn(NonNull<DummyMemo>) -> NonNull<dyn Memo>;

/// The "memo table" stores the memoized results of tracked function calls.
/// A Salsa struct's [`Id`](crate::Id) selects the table and the tracked
/// function's [`MemoIngredientIndex`] selects the memo.
///
/// # Safety invariant
///
/// The table can store one memo pointer inline. Otherwise, it allocates a
/// pointer array with one entry per registered memo type. The type
/// at each index determines how to drop that memo, and the number of types
/// determines the length of the boxed slice to free.
///
/// A page is a block of slots for one ingredient. Each slot has its own
/// `MemoTable`. When Salsa allocates a page, it clones the ingredient's
/// shared slice of registered memo types. Insertion, lookup and page destruction use the
/// page's `Arc`. Slot reuse and memory reporting use the ingredient's `Arc`.
/// Both must point to the same immutable list for the lifetime of the page.
#[derive(Default)]
pub struct MemoTable {
    entries: storage::MemoEntries,
}

#[cfg(not(feature = "shuttle"))]
const _: [(); mem::size_of::<MemoTable>()] = [(); mem::size_of::<usize>()];

pub trait Memo: Any + Send + Sync {
    fn has_value(&self) -> bool;

    /// Removes the outputs that were created when this query ran. This includes
    /// tracked structs and specified queries.
    fn remove_outputs(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex);

    /// Returns memory usage information about the memoized value.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(&self) -> crate::database::MemoInfo;

    /// Says every handle the memoized value holds, if it holds one.
    #[cfg(feature = "persistence")]
    fn trace_value(&self, _tracer: &mut dyn crate::Tracer) {}
}

/// Data for a memoized entry.
/// This is a type-erased `Box<M>`, where `M` is the type of memo associated
/// with that particular ingredient index.
///
/// # Implementation note
///
/// Every entry is associated with some ingredient that has been added to the database.
/// That ingredient has a fixed type of values that it produces etc.
/// Therefore, once a given entry goes from `Empty` to `Full`,
/// the type-id associated with that entry should never change.
///
/// We take advantage of this and use an `AtomicPtr` to store the actual memo.
/// This allows us to store into the memo-entry without acquiring a write-lock.
/// However, using `AtomicPtr` means we cannot use a `Box<dyn Any>` or any other wide pointer.
/// We cast the pointer to `*mut DummyMemo` and recover the boxed memo
/// using its registered type in [`MemoEntry::take`].
#[derive(Default, Debug)]
struct MemoEntry {
    /// An [`AtomicPtr`][] to a `Box<M>` for the erased memo type `M`
    atomic_memo: AtomicPtr<DummyMemo>,
}

/// Type metadata for one memo-table slot.
///
/// Both fields describe the slot's concrete memo type, and the slot stores only that type.
#[derive(Clone, Copy, Debug)]
pub struct MemoEntryType {
    /// The `type_id` of the erased memo type `M`
    type_id: TypeId,

    /// A type-coercion function for the erased memo type `M`.
    to_dyn_fn: ToDynMemo,
}

impl MemoEntryType {
    #[inline]
    pub fn of<M: Memo>() -> Self {
        Self {
            type_id: TypeId::of::<M>(),
            to_dyn_fn: Self::to_dyn_fn::<M>(),
        }
    }

    fn to_dummy<M: Memo>(memo: NonNull<M>) -> NonNull<DummyMemo> {
        memo.cast()
    }

    /// Restores a concrete pointer previously erased by [`MemoEntryType::to_dummy`].
    ///
    /// # Safety
    ///
    /// `memo` must have been produced by [`MemoEntryType::to_dummy`] from a live, aligned `M`.
    unsafe fn from_dummy<M: Memo>(memo: NonNull<DummyMemo>) -> NonNull<M> {
        memo.cast()
    }

    pub(crate) const fn to_dyn_fn<M: Memo>() -> ToDynMemo {
        fn to_dyn<M: Memo>(memo: NonNull<DummyMemo>) -> NonNull<dyn Memo> {
            let memo: NonNull<M> = memo.cast();
            memo
        }

        to_dyn::<M>
    }
}

/// Pointee marker for erased memo pointers; never instantiated or dereferenced.
#[derive(Debug)]
pub(crate) struct DummyMemo;

impl Memo for DummyMemo {
    fn has_value(&self) -> bool {
        unreachable!("DummyMemo is never stored in a memo table")
    }

    fn remove_outputs(&self, _zalsa: &Zalsa, _executor: DatabaseKeyIndex) {}

    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(&self) -> crate::database::MemoInfo {
        crate::database::MemoInfo {
            debug_name: "dummy",
            output: crate::database::SlotInfo {
                debug_name: "dummy",
                size_of_metadata: 0,
                size_of_fields: 0,
                heap_size_of_fields: None,
                memos: Vec::new(),
            },
        }
    }
}

/// A page stores both the pointer and the length of its ingredient's
/// immutable type list, so memo lookup need not load a separate vector header.
///
/// Which list a page holds is also what says whose slot it is: [`Self::is_same_list`] is how a
/// page is told to belong to an ingredient of this storage and not to another with the same
/// index. So every list is an allocation of its own, an empty one too: `Arc::<[T]>::default()`
/// is one allocation shared by every empty list, which would make a struct without memos of one
/// storage the owner of a slot of another.
pub struct MemoTableTypes {
    types: crate::sync::Arc<[MemoEntryType]>,
}

impl Default for MemoTableTypes {
    fn default() -> Self {
        Self::new(std::iter::empty())
    }
}

impl MemoTableTypes {
    pub(crate) fn new(types: impl Iterator<Item = MemoEntryType>) -> Self {
        Self {
            types: types.collect(),
        }
    }

    pub(crate) fn initialize(&mut self, types: Self) {
        assert!(self.types.is_empty(), "memo types already registered");
        *self = types;
    }

    pub(crate) fn shared(&self) -> Self {
        Self {
            types: self.types.clone(),
        }
    }

    /// Whether `other` is this very list, as [`Self::shared`] makes one, and not another list with the same types.
    pub(crate) fn is_same_list(&self, other: &Self) -> bool {
        crate::sync::Arc::ptr_eq(&self.types, &other.types)
    }

    pub fn len(&self) -> usize {
        self.types.len()
    }

    /// `memos` shown with this list.
    ///
    /// Every access to `memos` must use the same immutable list of memo types, as described in [`MemoTable`], and
    /// if `memos` belongs to a storage's slot, `'a` must not outlive that storage's borrow: memos displaced through
    /// the view are retired against that storage's revisions. A page does both for the slots it holds (it shows a slot's
    /// table with its own list, for the borrow of the page), so the page is the one way to a table of a storage, and
    /// this is visible to `table` and what it holds, and to nothing else.
    #[inline]
    pub(super) fn attach_memos<'a>(&'a self, memos: &'a MemoTable) -> MemoTableWithTypes<'a> {
        MemoTableWithTypes { types: self, memos }
    }

    /// As [`Self::attach_memos`], to change, including when freeing the entries. In addition, no reference to a memo
    /// stored in `memos` may be live, or be created other than through the returned view, for `'a`: the view can
    /// replace, detach and free those memos. A `&mut MemoTable` alone does not ensure this, because memos are separate
    /// allocations that readers borrow through the storage rather than the table. The callers that hold a storage's
    /// table (`Page::memos_mut`, which is `unsafe` for that, and the drop of a page) say how they exclude them.
    #[inline]
    pub(super) fn attach_memos_mut<'a>(
        &'a self,
        memos: &'a mut MemoTable,
    ) -> MemoTableWithTypesMut<'a> {
        MemoTableWithTypesMut { types: self, memos }
    }
}

#[derive(Clone, Copy)]
pub struct MemoTableWithTypes<'a> {
    types: &'a MemoTableTypes,
    memos: &'a MemoTable,
}

/// A memo table slot whose observed allocations remain valid for shared access for `'a`.
pub(crate) struct MemoSlot<'a> {
    table: MemoTableWithTypes<'a>,
    memo_ingredient_index: MemoIngredientIndex,
}

impl<'a> MemoSlot<'a> {
    /// Creates a memo slot with an allocation-lifetime guarantee.
    ///
    /// # Safety
    ///
    /// Any allocation observed in this slot must remain at the same address and valid for shared
    /// access for `'a`.
    #[inline]
    pub(crate) unsafe fn new(
        table: MemoTableWithTypes<'a>,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> Self {
        Self {
            table,
            memo_ingredient_index,
        }
    }

    /// Loads the current memo and checks its registered type.
    #[inline]
    pub(crate) fn get<M: Memo>(&self) -> Option<&'a M> {
        let memo = self.table.get(self.memo_ingredient_index)?;
        // SAFETY: The table checks the type and the caller of `new` guarantees
        // the allocation remains valid even when the slot is replaced.
        Some(unsafe { memo.as_ref() })
    }

    /// Loads the erased memo currently stored in this slot.
    #[inline]
    pub(crate) fn get_erased(&self) -> Option<ErasedMemo<'a>> {
        // SAFETY: Guaranteed by the caller of `MemoSlot::new`.
        unsafe { self.table.get_erased(self.memo_ingredient_index) }
    }
}

/// An ingredient that registered the type of its memos with its storage: where the memo of a salsa
/// struct is, as a [`MemoIndex`] of its type, and the table that holds it.
///
/// An implementation gives the index its own map made (see [`crate::memo_ingredient_indices::TypedMemoMap`]),
/// which only registration can make, and the table of the storage it is given.
pub(crate) trait RegisteredMemos<M: Memo> {
    fn registered_slot<'z>(
        &self,
        zalsa: &'z Zalsa,
        id: Id,
    ) -> (MemoTableWithTypes<'z>, MemoIndex<M>);

    /// The index alone, for a caller that has the table.
    fn registered_index(&self, zalsa: &Zalsa, id: Id) -> MemoIndex<M>;
}

/// A [`MemoSlot`] that is read as the memo type its index was registered with: no type is looked up
/// or checked, because the index is of that type (see [`MemoIndex`]).
pub(crate) struct TypedSlot<'a, M> {
    slot: MemoSlot<'a>,
    index: MemoIndex<M>,
}

impl<'a, M: Memo> TypedSlot<'a, M> {
    /// The slot of `id` for the memo of an ingredient, in the storage it is bound to: the index is the
    /// ingredient's own, so it is of type `M` in the tables of that storage, which the ingredient
    /// registered it with.
    #[inline(always)]
    pub(crate) fn new<I: RegisteredMemos<M>>(ingredient: Bound<'a, I>, id: Id) -> Self {
        let (table, index) = ingredient.registered_slot(ingredient.zalsa(), id);
        Self {
            slot: MemoSlot {
                table,
                memo_ingredient_index: index.untyped(),
            },
            index,
        }
    }

    /// [`Self::new`] for a caller that has the table of the slot, which a [`crate::Branded`] of the
    /// session of `ingredient` is the only holder of: the table was found in the storage the
    /// ingredient is bound to.
    #[inline(always)]
    pub(crate) fn at<I: RegisteredMemos<M>>(
        ingredient: Bound<'a, I>,
        table: MemoTableWithTypes<'a>,
        id: Id,
    ) -> Self {
        let index = ingredient.registered_index(ingredient.zalsa(), id);
        Self {
            slot: MemoSlot {
                table,
                memo_ingredient_index: index.untyped(),
            },
            index,
        }
    }

    /// The memo, if one has been inserted.
    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&'a M> {
        let memo = self
            .slot
            .table
            .entries()
            .get(self.index.untyped().as_usize())?
            .cast::<M>();
        // SAFETY: The index is of type `M` in the table's storage (see `new`), so the entry is a
        // pointer to an `M` that `insert` published. The storage is borrowed for `'a` by the
        // ingredient's `Bound`, and a memo is freed only under exclusive access to it, so the
        // allocation is valid for `'a` even when the slot is replaced.
        Some(unsafe { memo.as_ref() })
    }

    /// The index the memo is at, with its type.
    #[inline(always)]
    pub(crate) fn index(&self) -> MemoIndex<M> {
        self.index
    }
}

/// The position of a memo of one type in the table of its storage, which an [`Unpublished`] of that type
/// is published at: made only from a [`TypedSlot`], and an `Unpublished` only from an owner that gave up
/// its allocation, which a [`crate::function::delete::Publication`] pairs by the type of the slot.
#[cfg(feature = "persistence")]
pub(crate) struct Registered<'a> {
    table: MemoTableWithTypes<'a>,
    index: MemoIngredientIndex,
}

#[cfg(feature = "persistence")]
impl Registered<'_> {
    /// Publish the memo, and give the memo it displaced, if any, which is of the same type.
    ///
    /// Nothing is checked: the memo is of the type registered at the position. The table owns the
    /// memo from here on.
    pub(crate) fn publish(self, memo: Unpublished) -> Option<NonNull<DummyMemo>> {
        NonNull::new(self.table.store(self.index.as_usize(), memo.memo))
    }
}

#[cfg(feature = "persistence")]
impl<'a, M: Memo> TypedSlot<'a, M> {
    /// Where a memo of type `M` is published in this slot's table.
    #[inline(always)]
    pub(crate) fn registered(&self) -> Registered<'a> {
        Registered {
            table: self.slot.table,
            index: self.index.untyped(),
        }
    }
}

impl<'a> MemoTableWithTypes<'a> {
    /// Publish an owned memo, returning it and the allocation it displaced, if any.
    ///
    /// The displaced allocation may still have published readers, so the returned owner never
    /// frees it: dropping it leaks the allocation, and only retirement can reclaim it.
    pub(crate) fn insert<M: Memo>(
        self,
        memo_ingredient_index: MemoIngredientIndex,
        memo: Box<M>,
    ) -> (&'a M, Option<Displaced<M>>) {
        let index = memo_ingredient_index.as_usize();
        let type_ = &self.types.types[index];

        // Verify that we are casting to the correct type, before giving up ownership so that a
        // type mismatch cannot leak the incoming box.
        if type_.type_id != TypeId::of::<M>() {
            type_assert_failed(memo_ingredient_index);
        }

        // Stop using the box before publication creates shared aliases to its allocation.
        let memo = NonNull::from(Box::leak(memo));
        let old_memo = self.store(index, MemoEntryType::to_dummy(memo));

        // SAFETY: The table now owns this allocation. A displaced allocation is freed only after
        // its storage's next exclusive access, and a memo can be freed in place only through a
        // mutable view, whose construction excludes references such as this one for `'a`.
        let new = unsafe { memo.as_ref() };
        let old = NonNull::new(old_memo).map(|old_memo| Displaced {
            // SAFETY: We asserted that the type is correct above.
            memo: unsafe { MemoEntryType::from_dummy(old_memo) },
        });
        (new, old)
    }

    /// Returns a pointer to the memo at the given index, if one has been inserted.
    #[inline]
    pub(crate) fn get<M: Memo>(
        &self,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> Option<NonNull<M>> {
        let index = memo_ingredient_index.as_usize();
        let memo = self.entries().get(index)?;
        let type_ = self
            .types
            .types
            .get(index)
            .expect("occupied slot must have a registered memo type");

        // Verify that we are casting to the correct type.
        if type_.type_id != TypeId::of::<M>() {
            type_assert_failed(memo_ingredient_index);
        }

        // SAFETY: We asserted that the type is correct above.
        Some(unsafe { MemoEntryType::from_dummy(memo) })
    }

    /// Returns a type-erased view with the slot's registered type metadata.
    ///
    /// # Safety
    ///
    /// Any allocation observed in the table entry must remain at the same address and valid for
    /// shared access for `'a`.
    #[inline]
    unsafe fn get_erased(
        &self,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> Option<ErasedMemo<'a>> {
        let index = memo_ingredient_index.as_usize();
        let memo = self.entries().get(index)?;
        let type_ = self
            .types
            .types
            .get(index)
            .expect("occupied slot must have a registered memo type");

        // SAFETY: `insert` type-checks and release-publishes a pointer to the memo allocation's
        // base address, with spatial provenance covering the allocation, paired with `type_`; the
        // acquire load observes its initialization. The caller guarantees that the allocation
        // remains valid for `'a`.
        Some(unsafe { ErasedMemo::from_raw_parts(memo, type_.to_dyn_fn, type_.type_id) })
    }

    /// Says every handle that each memo of the table holds. The inspection is the proof that no memo is replaced or freed
    /// meanwhile: it borrows the storage's exclusive guard.
    #[cfg(feature = "persistence")]
    pub(crate) fn trace_memos(
        &self,
        _inspection: &crate::zalsa::MemoInspection<'_>,
        tracer: &mut dyn crate::Tracer,
    ) {
        for (index, memo) in self.entries().iter() {
            let type_ = &self.types.types[index];
            // SAFETY: The `TypeId` is asserted in `insert()`. The inspection excludes replacing or freeing a memo while
            // it is looked at.
            let dyn_memo: &dyn Memo = unsafe { (type_.to_dyn_fn)(memo).as_ref() };
            dyn_memo.trace_value(tracer);
        }
    }

    /// Returns the heap size of the entry array in bytes and the memory usage of each memo.
    ///
    /// # Safety
    ///
    /// The caller must ensure exclusive access to the database's storage for the
    /// duration of this call, so memos cannot be replaced or freed during traversal.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) unsafe fn memory_usage(&self) -> (usize, Vec<crate::database::MemoInfo>) {
        let entries = self.entries();
        let occupied = entries.iter();
        let mut memory_usage = Vec::with_capacity(occupied.size_hint().0);

        for (index, memo) in occupied {
            let type_ = &self.types.types[index];
            // SAFETY: The `TypeId` is asserted in `insert()`. The caller guarantees
            // exclusive database access, so the memo remains valid while we measure it.
            let dyn_memo: &dyn Memo = unsafe { (type_.to_dyn_fn)(memo).as_ref() };
            memory_usage.push(dyn_memo.memory_usage());
        }

        (entries.heap_size(), memory_usage)
    }
}

/// A memo allocation that a table can take: leaked from an owner, owned by nothing else. It is only
/// made from what has that guarantee, an owner that gave it up.
#[cfg(feature = "persistence")]
pub(crate) struct Unpublished {
    memo: NonNull<DummyMemo>,
}

#[cfg(feature = "persistence")]
impl Unpublished {
    /// The allocation of an owner that has given it up to be published.
    pub(crate) fn from_leaked(leaked: crate::function::delete::Leaked) -> Self {
        Self {
            memo: leaked.into_memo(),
        }
    }
}

/// An allocation displaced from a memo slot, which published readers may still borrow.
///
/// Dropping it leaks the allocation. Ownership moves to a retirement path that frees it
/// only once its readers cannot remain live.
#[must_use = "dropping a displaced memo leaks it"]
pub(crate) struct Displaced<M> {
    memo: NonNull<M>,
}

impl<M> Displaced<M> {
    /// Give up the allocation without freeing it.
    pub(crate) fn into_raw(self) -> NonNull<M> {
        self.memo
    }
}

pub(crate) struct MemoTableWithTypesMut<'a> {
    types: &'a MemoTableTypes,
    memos: &'a mut MemoTable,
}

impl MemoTableWithTypesMut<'_> {
    /// Publish an owned memo and transfer the displaced allocation back to the caller.
    /// Construction of this view excludes references to either allocation.
    #[cfg(feature = "persistence")]
    pub(crate) fn replace<M: Memo>(
        &mut self,
        memo_ingredient_index: MemoIngredientIndex,
        memo: Box<M>,
    ) -> Option<Box<M>> {
        let table = MemoTableWithTypes {
            types: self.types,
            memos: self.memos,
        };
        let old = table.insert(memo_ingredient_index, memo).1?;
        // SAFETY: Insertion checks the registered type. Construction of this view excludes
        // borrowers, and replacing the pointer transferred its sole ownership to this call.
        Some(unsafe { Box::from_raw(old.into_raw().as_ptr()) })
    }

    /// Calls `f` on the memo at `memo_ingredient_index`.
    ///
    /// Returns the callback's result, or `None` without calling it if the memo is absent.
    pub(crate) fn map_memo<M: Memo, R>(
        self,
        memo_ingredient_index: MemoIngredientIndex,
        f: impl FnOnce(&mut M) -> R,
    ) -> Option<R> {
        let table = MemoTableWithTypes {
            types: self.types,
            memos: self.memos,
        };
        let mut memo = table.get::<M>(memo_ingredient_index)?;
        // SAFETY: Construction of this view excludes other references to its memos.
        Some(f(unsafe { memo.as_mut() }))
    }

    /// To drop an entry, we need its type, so we don't implement `Drop`, and instead have this method.
    ///
    /// Note that calling this multiple times is safe, dropping an uninitialized entry is a no-op.
    #[inline]
    pub fn drop(&mut self) {
        self.take_memos(|_, memo| drop(memo));
    }
}

/// This function is explicitly outlined to avoid debug machinery in the hot-path.
#[cold]
#[inline(never)]
fn type_assert_failed(memo_ingredient_index: MemoIngredientIndex) -> ! {
    panic!("inconsistent type-id for `{memo_ingredient_index:?}`")
}

impl MemoEntry {
    /// # Safety
    ///
    /// The type must match and no references to the memo may remain.
    #[inline]
    unsafe fn take(&mut self, type_: &MemoEntryType) -> Option<Box<dyn Memo>> {
        let memo = mem::replace(self.atomic_memo.get_mut(), ptr::null_mut());
        let memo = NonNull::new(memo)?;
        // SAFETY: Our preconditions.
        Some(unsafe { Box::from_raw((type_.to_dyn_fn)(memo).as_ptr()) })
    }
}

impl Drop for DummyMemo {
    fn drop(&mut self) {
        unreachable!("should never get here")
    }
}

impl std::fmt::Debug for MemoTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoTable").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list says whose slot a page holds only if no two lists are the same one, whatever they hold.
    #[test]
    fn every_list_is_its_own_even_when_empty() {
        let (a, b) = (MemoTableTypes::default(), MemoTableTypes::default());
        assert!(a.is_same_list(&a.shared()));
        assert!(!a.is_same_list(&b));
        let (c, d) = (
            MemoTableTypes::new(std::iter::empty()),
            MemoTableTypes::new(std::iter::empty()),
        );
        assert!(!c.is_same_list(&d));
        assert!(!a.is_same_list(&c));
    }
}
