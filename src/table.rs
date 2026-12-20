use std::alloc::Layout;
use std::any::{Any, TypeId};
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};
use std::slice;

use memo::MemoTable;
use rustc_hash::FxHashMap;

use crate::sync::Mutex;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::table::memo::{MemoTableTypes, MemoTableWithTypes, MemoTableWithTypesMut};
use crate::zalsa::CurrentRevision;
use crate::{Id, IngredientIndex};

pub(crate) mod memo;

/// Why a saved slot could not be given a place in the table.
#[cfg(feature = "persistence")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestoreAllocationError {
    /// The id is in a page past the last that a table can have.
    PageOutOfRange,
    /// The page has no room for another slot.
    PageFull,
}

const PAGE_LEN_BITS: usize = 7;
const PAGE_LEN_MASK: usize = PAGE_LEN - 1;
const PAGE_LEN: usize = 1 << PAGE_LEN_BITS;
const _: () = assert!(PAGE_LEN <= u32::MAX as usize);
const MAX_PAGES: usize = Id::MAX_USIZE / PAGE_LEN;

/// A typed [`Page`] view.
pub(crate) struct PageView<'p, T: Slot>(&'p Page, PhantomData<&'p T>);

/// A pointer to an initialized slot of type `T` of a table that is borrowed for `'db`: the table makes one only after
/// it has checked the page's type and that the slot is initialized, and its pages are never moved or freed while it is
/// borrowed, so what is read through it for `'db` stays valid. It is a pointer and not a reference because a slot is
/// not borrowed whole: what is read of it is projected field by field.
pub(crate) struct SlotPtr<'db, T> {
    ptr: *mut T,
    table: PhantomData<&'db Table>,
}

impl<T> Clone for SlotPtr<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for SlotPtr<'_, T> {}

impl<T> SlotPtr<'_, T> {
    /// The slot, for what projects its fields and has the argument for it.
    pub(crate) fn as_ptr(self) -> *mut T {
        self.ptr
    }
}

/// What a holder of the memos of one slot is: while it is held, no reference to a memo of the slot [`Self::slot`] is
/// live, and none can be made, except through the holder. That is a fact of a protocol, and not of the types of the
/// memos: the write lock of the slot of a tracked struct, or the staleness of an interned value under the lock of its
/// shard (it was not read in this revision, and no one can read it until the lock is released).
///
/// So it is implemented only by a type that is made after the checks of such a protocol, and by nothing else; the
/// implementation is the place that says which. [`Table::exclusive_memos`] is what it is for: it needs no other
/// argument, because the table and the list of types come from the page of the slot.
pub(crate) trait SlotExclusion {
    /// The slot whose memos are held.
    fn slot(&self) -> Id;
}

pub struct Table {
    pages: boxcar::Vec<Page>,
    /// Map from ingredient to non-full pages that are up for grabs
    non_full_pages: Mutex<FxHashMap<IngredientIndex, Vec<PageWriter>>>,
}

/// # Safety
///
/// Implementors of this trait need to make sure that their type is unique with respect to
/// their owning ingredient as the allocation strategy relies on this.
pub unsafe trait Slot: Any + Send + Sync {
    /// Access the [`MemoTable`][] for this slot.
    ///
    /// `current_revision` is the proof of the current revision of the database containing this slot, which only that
    /// database makes.
    ///
    /// # Safety
    ///
    /// `slot` must point to an initialized `Self` of the table of that database.
    unsafe fn memos(slot: *const Self, current_revision: CurrentRevision) -> *const MemoTable;

    /// As [`Self::memos`], for the slot that `id` names: the memo table, or why `id` does not name the struct in the slot now.
    ///
    /// A slot that cannot be deleted or reused is always the one `id` names.
    ///
    /// # Safety
    ///
    /// As [`Self::memos`].
    unsafe fn try_memos(
        slot: *const Self,
        current_revision: CurrentRevision,
        id: Id,
    ) -> Result<*const MemoTable, crate::Gone> {
        let _ = id;
        // SAFETY: The caller's obligation is that of `memos`.
        Ok(unsafe { Self::memos(slot, current_revision) })
    }

    /// Access the memo table without validating or locking the slot.
    ///
    /// # Safety
    ///
    /// `slot` must be initialized and remain alive without reuse or destruction of its memo
    /// storage for the entire lifetime of any references obtained through the returned pointer.
    ///
    /// Implementations must project the slot's own memo storage while preserving the input
    /// pointer's provenance, including permission to mutate it when `slot` comes from exclusive
    /// table access. Do not form an intermediate mutable reference to the whole slot: ingredients
    /// may retain pointers to its other fields even while the table is exclusively borrowed.
    unsafe fn memos_unchecked(slot: *const Self) -> *const MemoTable;

    /// Mutably access the [`MemoTable`] for this slot.
    fn memos_mut(&mut self) -> &mut MemoTable;
}

/// [Slot::memos]
type SlotMemosFnErased =
    unsafe fn(*const (), current_revision: CurrentRevision) -> *const MemoTable;
/// [Slot::try_memos]
type SlotTryMemosFnErased = unsafe fn(
    *const (),
    current_revision: CurrentRevision,
    id: Id,
) -> Result<*const MemoTable, crate::Gone>;
/// [Slot::memos_unchecked]
type SlotMemosUncheckedFnErased = unsafe fn(*const ()) -> *const MemoTable;

/// [`Slot::memos`] for a slot that is erased: what [`SlotVTable`] holds, in place of a cast of the
/// function's type.
///
/// # Safety
///
/// `slot` points to a `T`, and `current_revision` is that of the database that owns it.
unsafe fn memos_of<T: Slot>(
    slot: *const (),
    current_revision: CurrentRevision,
) -> *const MemoTable {
    // SAFETY: The caller says that `slot` is a `T` and gives the revision.
    unsafe { T::memos(slot.cast::<T>(), current_revision) }
}

/// [`Slot::try_memos`] for a slot that is erased.
///
/// # Safety
///
/// `slot` points to a `T`, and `current_revision` is that of the database that owns it.
unsafe fn try_memos_of<T: Slot>(
    slot: *const (),
    current_revision: CurrentRevision,
    id: Id,
) -> Result<*const MemoTable, crate::Gone> {
    // SAFETY: The caller says that `slot` is a `T` and gives the revision.
    unsafe { T::try_memos(slot.cast::<T>(), current_revision, id) }
}

/// [`Slot::memos_unchecked`] for a slot that is erased.
///
/// # Safety
///
/// `slot` points to an initialized `T`, with the conditions of [`Slot::memos_unchecked`].
unsafe fn memos_unchecked_of<T: Slot>(slot: *const ()) -> *const MemoTable {
    // SAFETY: The caller says that `slot` is an initialized `T`, and the rest.
    unsafe { T::memos_unchecked(slot.cast::<T>()) }
}

struct SlotVTable {
    layout: Layout,
    /// [`Slot`] methods
    memos: SlotMemosFnErased,
    try_memos: SlotTryMemosFnErased,
    memos_unchecked: SlotMemosUncheckedFnErased,
    /// The type name of what is stored as entries in data.
    type_name: fn() -> &'static str,
    /// A drop impl to call when the own page drops
    /// SAFETY: The caller is required to supply a valid pointer to a `Box<PageDataEntry<T>>`, and
    /// the correct initialized length and memo types.
    drop_impl: unsafe fn(data: *mut (), initialized: usize, memo_types: &MemoTableTypes),
}

impl SlotVTable {
    const fn of<T: Slot>() -> &'static Self {
        const {
            &Self {
                drop_impl: |data, initialized, memo_types| {
                    // SAFETY: The caller is required to provide a valid data pointer.
                    let data = unsafe { Box::from_raw(data.cast::<PageData<T>>()) };
                    for i in 0..initialized {
                        let item = data[i].get().cast::<T>();
                        // SAFETY: The caller is required to provide a valid initialized length.
                        // Destroying the page excludes readers of its memos.
                        unsafe {
                            memo_types.attach_memos_mut((*item).memos_mut()).drop();
                            ptr::drop_in_place(item);
                        }
                    }
                },
                layout: Layout::new::<T>(),
                type_name: std::any::type_name::<T>,
                memos: memos_of::<T>,
                try_memos: try_memos_of::<T>,
                memos_unchecked: memos_unchecked_of::<T>,
            }
        }
    }
}

type PageDataEntry<T> = UnsafeCell<MaybeUninit<T>>;
type PageData<T> = [PageDataEntry<T>; PAGE_LEN];

struct Page {
    /// The ingredient for elements on this page.
    ingredient: IngredientIndex,

    /// Number of elements of `data` that are initialized.
    allocated: AtomicU32,

    /// The potentially uninitialized data of this page. As we initialize new entries, we increment `allocated`.
    /// This is a box allocated `PageData<SlotType>`
    data: NonNull<()>,

    /// A vtable for the slot type stored in this page.
    slot_vtable: &'static SlotVTable,
    /// The type id of what is stored as entries in data.
    // FIXME: Move this into SlotVTable once const stable
    slot_type_id: TypeId,

    memo_types: MemoTableTypes,
}

// SAFETY: `Page` is `Send` as we make sure to only ever store `Slot` types in it which
// requires `Send`.`
unsafe impl Send for Page /* where for<M: Memo> M: Send */ {}
// SAFETY: `Page` is `Sync` as we make sure to only ever store `Slot` types in it which
// requires `Sync`.`
unsafe impl Sync for Page /* where for<M: Memo> M: Sync */ {}

/// The index of a page in a table.
///
/// A page that a slot is allocated in has an index below `MAX_PAGES`, which is what keeps the
/// ids of its slots below `Id::MAX_U32` (see `make_id`). Each constructor says how it knows:
/// a page that was just pushed is asserted once, when it is pushed, and a page that is already in
/// the table was asserted when it was pushed. An id that was read back from a saved state says
/// nothing of the sort, and is turned into a page by `restored`, which refuses one past the last.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageIndex(usize);

impl PageIndex {
    /// The index of the page that was just pushed onto the table. This is the cold place to check
    /// the bound, once for every `PAGE_LEN` slots, and it is a hard check, so that no slot is ever
    /// given an id that does not fit.
    #[inline]
    fn pushed(idx: usize) -> Self {
        assert!(idx < MAX_PAGES, "the table has no room for another page");
        Self(idx)
    }

    /// The index of a page that is in the table, or that an id the table made is in: it was
    /// checked when it was pushed.
    #[inline]
    fn existing(idx: usize) -> Self {
        debug_assert!(idx < MAX_PAGES);
        Self(idx)
    }

    /// The page of an id read from a saved state, or `None` if no table could have such a page.
    /// Without this check, restoring a slot would push empty pages until it reached that one.
    #[cfg(feature = "persistence")]
    fn restored(id: Id) -> Option<Self> {
        let page = id.index() as usize / PAGE_LEN;
        (page < MAX_PAGES).then_some(Self(page))
    }

    #[allow(dead_code)]
    pub fn as_usize(&self) -> usize {
        self.0
    }
}

/// The right to write the next slot of one page: held by one place at a time, and so the proof that
/// nothing else writes the page.
///
/// It is made when a page is pushed for allocation ([`Table::push_writer`]) and nowhere else, so
/// there is one for each such page; it is not `Clone`, so moving it is the only way to pass it on, and
/// the list of pages up for grabs holds it while no thread does. [`Table::allocate`] takes it by
/// `&mut`, which is what makes a write to the page the only one.
///
/// It names a page of the table that made it, and is for that table: a thread's writers are dropped
/// with the table's runtime when it is replaced.
#[derive(Debug)]
pub(crate) struct PageWriter {
    page: PageIndex,
}

#[derive(Copy, Clone, Debug)]
pub struct SlotIndex(usize);

impl SlotIndex {
    /// A slot index that the caller has just shown to be in the page. The check is a hard one, which
    /// the compiler drops where the caller's own comparison dominates it.
    #[inline]
    fn new(idx: usize) -> Self {
        assert!(idx < PAGE_LEN);
        Self(idx)
    }

    /// The slot of an index within its page: the low bits, which are in the page whatever they are.
    #[inline]
    fn masked(idx: usize) -> Self {
        Self(idx & PAGE_LEN_MASK)
    }
}

impl Default for Table {
    fn default() -> Self {
        Self {
            pages: boxcar::Vec::new(),
            non_full_pages: Default::default(),
        }
    }
}

impl Table {
    /// Returns the [`IngredientIndex`] for an [`Id`].
    #[inline]
    pub fn ingredient_index(&self, id: Id) -> IngredientIndex {
        let (page_idx, _) = split_id(id);
        self.pages[page_idx.0].ingredient
    }

    /// Find an initialized slot's ingredient without trusting a serialized ID.
    /// Generation validation remains the ingredient's responsibility.
    #[inline]
    pub(crate) fn initialized_ingredient_index(&self, id: Id) -> Option<IngredientIndex> {
        if id.index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        (slot.0 < page.allocated.load(Ordering::Acquire) as usize).then_some(page.ingredient)
    }

    /// A pointer to the slot `id` if it is an initialized slot of `ingredient`, without trusting a
    /// serialized ID: one lookup for what [`Self::initialized_ingredient_index`] and
    /// [`Self::get_raw`] check together. Generation validation remains the ingredient's responsibility.
    ///
    /// `memo_types` is the ingredient's list of memo types, and the page must hold that same list: it
    /// is what the page's memos were made with, so an ingredient of another storage that has this
    /// ingredient's index cannot be taken for the owner of the slot, and what is done to the slot's
    /// memos through the ingredient's list is done with the types they have.
    pub(crate) fn get_raw_of<T: Slot>(
        &self,
        id: Id,
        ingredient: IngredientIndex,
        memo_types: &MemoTableTypes,
    ) -> Option<SlotPtr<'_, T>> {
        if id.index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        if page.ingredient != ingredient || !page.memo_types.is_same_list(memo_types) {
            return None;
        }
        let page = page.assert_type::<T>();
        Some(SlotPtr {
            ptr: page.page_data().get(slot.0)?.get().cast::<T>(),
            table: PhantomData,
        })
    }

    /// Get a reference to the data for `id`, which must have been allocated from this table with type `T`.
    ///
    /// # Panics
    ///
    /// If `id` is out of bounds or the does not have the type `T`.
    pub(crate) fn get<T: Slot>(&self, id: Id) -> &T {
        self.get_with_ingredient_index(id).1
    }

    /// Returns the owning ingredient index together with the result of [`Self::get`].
    #[inline]
    pub(crate) fn get_with_ingredient_index<T: Slot>(&self, id: Id) -> (IngredientIndex, &T) {
        let (page, slot) = split_id(id);
        let page = self.page::<T>(page);
        (page.0.ingredient, page.slot(slot))
    }

    /// Get a raw pointer to the data for `id`, which must have been allocated from this table.
    ///
    /// # Panics
    ///
    /// If `id` is out of bounds or the does not have the type `T`.
    ///
    /// # Safety
    ///
    /// See [`Page::get_raw`][].
    pub(crate) fn get_raw<T: Slot>(&self, id: Id) -> SlotPtr<'_, T> {
        self.get_raw_with_ingredient_index(id).1
    }

    /// Returns the owning ingredient index together with the result of [`Self::get_raw`].
    #[inline]
    pub(crate) fn get_raw_with_ingredient_index<T: Slot>(
        &self,
        id: Id,
    ) -> (IngredientIndex, SlotPtr<'_, T>) {
        let (page, slot) = split_id(id);
        let page_ref = self.page::<T>(page);
        (
            page_ref.0.ingredient,
            SlotPtr {
                ptr: page_ref.page_data()[slot.0].get().cast::<T>(),
                table: PhantomData,
            },
        )
    }

    /// Returns the number of pages that have been allocated.
    pub fn page_count(&self) -> usize {
        self.pages.count()
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn page_capacity(&self) -> usize {
        PAGE_LEN
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn page_infos(&self) -> FxHashMap<IngredientIndex, crate::database::PageInfo> {
        let mut page_fills: FxHashMap<IngredientIndex, Vec<usize>> = FxHashMap::default();

        for (_, page) in self.pages.iter() {
            let fill = page.allocated.load(Ordering::Acquire) as usize;
            if fill > 0 {
                page_fills.entry(page.ingredient).or_default().push(fill);
            }
        }

        page_fills
            .into_iter()
            .filter_map(|(ingredient, fills)| {
                crate::database::PageInfo::from_page_fills(PAGE_LEN, fills)
                    .map(|page_info| (ingredient, page_info))
            })
            .collect()
    }

    /// Gets a reference to the page which has slots of type `T`
    ///
    /// # Panics
    ///
    /// If `page` is out of bounds or the type `T` is incorrect.
    #[inline]
    pub(crate) fn page<T: Slot>(&self, page: PageIndex) -> PageView<'_, T> {
        self.pages[page.0].assert_type::<T>()
    }

    /// Force initialize the page at the given index.
    ///
    /// If the page at the provided index was created using `push_uninit_page`, it
    /// will be initialized using the provided ingredient data.
    ///
    /// Otherwise, the page will be allocated.
    ///
    /// # Panics
    ///
    /// If `page` is out of bounds or the type `T` is incorrect.
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn force_page<T: Slot>(
        &mut self,
        page_idx: PageIndex,
        ingredient: IngredientIndex,
        memo_types: &MemoTableTypes,
    ) {
        let page = self.pages.get_mut(page_idx.0);

        match page {
            Some(page) => {
                // Initialize the page if was created using `push_uninit_page`.
                if page.slot_type_id == TypeId::of::<DummySlot>() {
                    *page = Page::new::<T>(ingredient, memo_types.shared());
                }

                // Ensure the page has the correct type.
                page.assert_type::<T>();
            }

            None => {
                // Create dummy pages until we reach the page we want.
                while self.page_count() < page_idx.as_usize() {
                    // We make sure not to claim any intermediary pages for ourselves, as they may
                    // be required by a different ingredient when it is deserialized.
                    self.push_uninit_page();
                }

                let allocated_idx = self.push_page::<T>(ingredient, memo_types.shared());
                assert_eq!(
                    allocated_idx, page_idx,
                    "allocated index does not match requested index"
                );
            }
        };
    }

    /// Allocate a new page for the given ingredient and with slots of type `T`, and the right to write it.
    #[inline]
    pub(crate) fn push_writer<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        memo_types: MemoTableTypes,
    ) -> PageWriter {
        PageWriter {
            page: self.push_page::<T>(ingredient, memo_types),
        }
    }

    /// Put `value` in the next slot of the page that `writer` is the writer of, if it has one: the
    /// value is given back when the page is full.
    ///
    /// # Panics
    ///
    /// If the page is not of slots of type `T`.
    #[inline]
    pub(crate) fn allocate<'db, T: Slot, V>(
        &'db self,
        writer: &mut PageWriter,
        value: V,
    ) -> Result<(Id, &'db T), V>
    where
        V: FnOnce(Id) -> T,
    {
        self.page::<T>(writer.page).allocate(writer, value)
    }

    /// Allocate a new page for the given ingredient and with slots of type `T`
    #[inline]
    fn push_page<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        memo_types: MemoTableTypes,
    ) -> PageIndex {
        PageIndex::pushed(self.pages.push(Page::new::<T>(ingredient, memo_types)))
    }

    /// Allocate an uninitialized page.
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn push_uninit_page(&self) -> PageIndex {
        // Note that `DummySlot` is a ZST, so the memory wasted by any pages of ingredients
        // that were not serialized should be negligible.
        PageIndex::pushed(self.pages.push(Page::new::<DummySlot>(
            IngredientIndex::new(0),
            MemoTableTypes::default(),
        )))
    }

    /// Get the memo table associated with `id` for the concrete type `T`.
    ///
    /// `current_revision` is the proof of the current revision of the database owning this table.
    ///
    /// # Panics
    ///
    /// If `page` is out of bounds or the type `T` is incorrect.
    #[inline]
    pub(crate) fn memos<T: Slot>(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> MemoTableWithTypes<'_> {
        let (page, slot) = split_id(id);
        let page = self.pages[page.0].assert_type::<T>();
        // Index the initialized slots, as `get` does: a raw pointer, without a reference to the slot.
        let slot = page.page_data()[slot.0].get().cast::<T>();

        // SAFETY: The page type and initialized slot were checked, and the proof is of this database's
        // current revision. Pass a raw slot pointer so
        // tracked structs can acquire their read lock before any whole-slot borrow.
        let memos = unsafe { &*T::memos(slot, current_revision) };

        page.0.with_memo_types(memos)
    }

    /// As [`Self::memos`], for a struct that may be gone: the memo table of the slot `id` names, or why it does not name what is
    /// in the slot now. A tracked struct that was deleted has no memo table to give, and one that was replaced has another's.
    ///
    /// # Panics
    ///
    /// If `page` is out of bounds or the type `T` is incorrect.
    #[inline]
    pub(crate) fn try_memos<T: Slot>(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> Result<MemoTableWithTypes<'_>, crate::Gone> {
        let (page, slot) = split_id(id);
        let page = self.pages[page.0].assert_type::<T>();
        let slot = page.page_data()[slot.0].get().cast::<T>();

        // SAFETY: The page type and initialized slot were checked, and the proof is of this database's current revision.
        let memos = unsafe { &*T::try_memos(slot, current_revision, id)? };

        Ok(page.0.with_memo_types(memos))
    }

    /// As [`Self::try_memos`], without a concrete type.
    pub(crate) fn try_dyn_memos(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> Result<MemoTableWithTypes<'_>, crate::Gone> {
        let (page, slot) = split_id(id);
        let page = &self.pages[page.0];
        // SAFETY: The slot is this page's, and the proof is of the revision of the database.
        unsafe { page.try_memos(slot, current_revision, id) }
    }

    /// Get the memo table associated with `id`.
    ///
    /// Unlike `Table::memos`, this does not require a concrete type, and instead uses dynamic
    /// dispatch.
    ///
    /// `current_revision` is the proof of the current revision of the database owning this table.
    pub(crate) fn dyn_memos(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> MemoTableWithTypes<'_> {
        let (page, slot) = split_id(id);
        let page = &self.pages[page.0];
        // SAFETY: The slot is this page's, and the proof is of the revision of the database.
        unsafe { page.memos(slot, current_revision) }
    }

    /// Get the memo table of `id` without validating or locking its slot. The inspection keeps
    /// the slot alive, without reuse or destruction of its memo storage, for its storage borrow.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn inspected_memos<'storage>(
        inspection: &crate::zalsa::MemoInspection<'storage>,
        id: Id,
    ) -> MemoTableWithTypes<'storage> {
        let (page, slot) = split_id(id);
        let page = &inspection.storage().table().pages[page.0];
        // SAFETY: The inspection borrows the storage's exclusive guard, which excludes slot reuse and
        // destruction for `'storage`.
        unsafe { page.memos_unchecked(slot) }
    }

    /// The memo table of the slot that `exclusion` holds, to change: the table is read from the page of the slot, and the
    /// list of types is the page's own, so a table is never changed with the types of another.
    pub(crate) fn exclusive_memos<'a>(
        &'a self,
        exclusion: &'a mut impl SlotExclusion,
    ) -> MemoTableWithTypesMut<'a> {
        let (page, slot) = split_id(exclusion.slot());
        // SAFETY: `exclusion` is what the trait says: while it is held, no reference to a memo of this slot is live,
        // or can be made, and it is borrowed mutably here, so this is the only view of the memos that it allows.
        unsafe { self.pages[page.0].memos_mut(slot) }
    }

    /// Get the ingredient index and memo table associated with `id`.
    pub(crate) fn ingredient_and_memos_mut(
        &mut self,
        id: Id,
    ) -> (IngredientIndex, MemoTableWithTypesMut<'_>) {
        let (page, slot) = split_id(id);
        let page_index = page.0;
        let page = self
            .pages
            .get_mut(page_index)
            .unwrap_or_else(|| panic!("index `{page_index}` is uninitialized"));
        let ingredient = page.ingredient;
        // SAFETY: Memo readers borrow the storage that owns this table, so exclusive table access
        // excludes them for the returned view's lifetime.
        (ingredient, unsafe { page.memos_mut(slot) })
    }

    /// Restore a saved slot: initialize the page that the saved `id` is in for `T` if it is not already,
    /// as [`Self::force_page`] does, and put `value` in the page's next slot. The page is refused if it
    /// is past the last a table can have, and so is the slot if the page is full.
    ///
    /// The exclusive borrow of the table is what makes the allocation safe: it makes this the only
    /// writer to every page and excludes every reader of the table, so nothing can allocate in the
    /// page, or observe it, meanwhile.
    #[cfg(feature = "persistence")]
    pub(crate) fn allocate_restored<T: Slot>(
        &mut self,
        id: Id,
        ingredient: IngredientIndex,
        memo_types: &MemoTableTypes,
        value: T,
    ) -> Result<(Id, &T), RestoreAllocationError> {
        let page_idx = PageIndex::restored(id).ok_or(RestoreAllocationError::PageOutOfRange)?;
        self.force_page::<T>(page_idx, ingredient, memo_types);
        // `&mut self` makes this the unique writer to the page, which is what a writer of it says.
        let mut writer = PageWriter { page: page_idx };
        self.page::<T>(page_idx)
            .allocate(&mut writer, |_| value)
            .map_err(|_| RestoreAllocationError::PageFull)
    }

    /// Enumerate initialized slot IDs without borrowing their mutable contents.
    pub(crate) fn slot_ids_of<T: Slot>(&self) -> impl Iterator<Item = Id> + '_ {
        ErasedSlots {
            pages: self.pages.iter(),
            current_page: None,
            slot_type_id: TypeId::of::<T>(),
        }
        .map(|(id, _)| id)
    }

    pub(crate) fn slots_of<T: Slot>(&self) -> impl Iterator<Item = (Id, &T)> + '_ {
        ErasedSlots {
            pages: self.pages.iter(),
            current_page: None,
            slot_type_id: TypeId::of::<T>(),
        }
        .map(|(id, slot)| {
            // SAFETY: `ErasedSlots` only visits pages whose `TypeId` matches `T` and only returns
            // pointers to initialized slots.
            (id, unsafe { &*slot.cast::<T>() })
        })
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn fetch_or_push_writer<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        memo_types: impl FnOnce() -> MemoTableTypes,
    ) -> PageWriter {
        if let Some(writer) = self.take_non_full_page(ingredient) {
            return writer;
        }

        self.push_writer::<T>(ingredient, memo_types())
    }

    fn take_non_full_page(&self, ingredient: IngredientIndex) -> Option<PageWriter> {
        self.non_full_pages
            .lock()
            .get_mut(&ingredient)
            .and_then(Vec::pop)
    }

    pub(crate) fn record_unfilled_page(&self, ingredient: IngredientIndex, writer: PageWriter) {
        self.non_full_pages
            .lock()
            .entry(ingredient)
            .or_default()
            .push(writer);
    }
}

struct ErasedSlots<'db> {
    pages: boxcar::vec::Iter<'db, Page>,
    current_page: Option<(PageIndex, &'db Page, std::ops::Range<usize>)>,
    slot_type_id: TypeId,
}

impl Iterator for ErasedSlots<'_> {
    type Item = (Id, *mut ());

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((page_index, page, slots)) = &mut self.current_page
                && let Some(slot_index) = slots.next()
            {
                // The range was clamped to the page when it became current, so this keeps every index.
                let slot_index = SlotIndex::masked(slot_index);
                let id = make_id(*page_index, slot_index);

                // SAFETY: `slot_index` is below the initialized length captured when the page
                // became current, so the resulting pointer is within the page allocation.
                let slot = unsafe {
                    page.data
                        .as_ptr()
                        .byte_add(slot_index.0 * page.slot_vtable.layout.size())
                };

                return Some((id, slot));
            }

            self.current_page = self.pages.find_map(|(page_index, page)| {
                (page.slot_type_id == self.slot_type_id).then(|| {
                    (
                        PageIndex::existing(page_index),
                        page,
                        0..(page.allocated.load(Ordering::Acquire) as usize).min(PAGE_LEN),
                    )
                })
            });
            self.current_page.as_ref()?;
        }
    }
}

impl<'db, T: Slot> PageView<'db, T> {
    /// The initialized slot `slot` of this page.
    ///
    /// The page's type is `T` because this is a `PageView<T>`, and `page_data` is the initialized
    /// part of the page, so indexing it is the check that the slot is initialized. Only this slot is
    /// borrowed: others may be updated concurrently.
    ///
    /// # Panics
    ///
    /// If `slot` is not an initialized slot of this page.
    #[inline]
    fn slot(&self, slot: SlotIndex) -> &'db T {
        let entry = self.page_data()[slot.0].get().cast::<T>();
        // SAFETY: The entry is within the initialized length, read with `Acquire`, which is after the
        // `Release` store that follows its initialization; slots are never uninitialized again while
        // the page is borrowed.
        unsafe { &*entry }
    }

    #[inline]
    fn page_data(&self) -> &'db [PageDataEntry<T>] {
        let len = self.0.allocated.load(Ordering::Acquire) as usize;
        // SAFETY: `len` is the initialized length of the page
        unsafe { slice::from_raw_parts(self.0.data.cast::<PageDataEntry<T>>().as_ptr(), len) }
    }

    /// Allocate a value in this page, which `writer` is the writer of: the only way to write a page, so
    /// `allocate` cannot be called concurrently on it by multiple threads, and the `&mut` is one of it.
    /// Concurrent readers however, are fine.
    ///
    /// Only [`Table::allocate`] and [`Table::allocate_restored`] call it, each with the page of `writer`.
    #[inline]
    fn allocate<V>(&self, writer: &mut PageWriter, value: V) -> Result<(Id, &'db T), V>
    where
        V: FnOnce(Id) -> T,
    {
        let page = writer.page;
        let index = self.0.allocated.load(Ordering::Acquire) as usize;
        if index >= PAGE_LEN {
            return Err(value);
        }

        // Initialize entry `index`
        let id = make_id(page, SlotIndex::new(index));
        let data = self.0.data.cast::<PageDataEntry<T>>();

        // SAFETY: `index` is also guaranteed to be in bounds as per the check above.
        let entry = unsafe { &*data.as_ptr().add(index) };

        // SAFETY: `writer` is the unique writer of this page, and readers will not attempt to
        // access this index until we have updated the length.
        unsafe { (*entry.get()).write(value(id)) };

        // SAFETY: We just initialized the value above.
        let value = unsafe { (*entry.get()).assume_init_ref() };

        // Update the length now that we have initialized the value.
        self.0
            .allocated
            .store((index + 1) as u32, Ordering::Release);

        Ok((id, value))
    }
}

impl Page {
    #[inline]
    fn new<T: Slot>(ingredient: IngredientIndex, memo_types: MemoTableTypes) -> Self {
        #[cfg(not(feature = "shuttle"))]
        let data: Box<PageData<T>> =
            Box::new([const { UnsafeCell::new(MaybeUninit::uninit()) }; PAGE_LEN]);

        // Avoid stack overflows when using larger Shuttle types.
        #[cfg(feature = "shuttle")]
        let data: Box<PageData<T>> = (0..PAGE_LEN)
            .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
            .collect::<Box<[_]>>()
            .try_into()
            .expect("collected exactly PAGE_LEN entries");

        Self {
            ingredient,
            memo_types,
            slot_vtable: SlotVTable::of::<T>(),
            slot_type_id: TypeId::of::<T>(),
            allocated: AtomicU32::new(0),
            data: NonNull::from(Box::leak(data)).cast::<()>(),
        }
    }

    /// Retrieves the pointer for the given slot.
    ///
    /// # Panics
    ///
    /// If slot is out of bounds
    fn get(&self, slot: SlotIndex) -> *mut () {
        let len = self.allocated.load(Ordering::Acquire) as usize;
        assert!(
            slot.0 < len,
            "out of bounds access `{slot:?}` (maximum slot `{len}`)"
        );

        // SAFETY: We have checked that the resulting pointer will be within bounds.
        unsafe {
            self.data
                .as_ptr()
                .byte_add(slot.0 * self.slot_vtable.layout.size())
        }
    }

    /// The memo table of `slot`, with the list of memo types that this page was made with.
    ///
    /// The two are of one page: the table is read from this page's own slot, and the list is the
    /// page's own, so a table is never shown with the types of another.
    ///
    /// # Safety
    ///
    /// `current_revision` must be the current revision of the database that owns this table.
    ///
    /// # Panics
    ///
    /// If `slot` is not an initialized slot of this page.
    #[inline]
    unsafe fn memos(
        &self,
        slot: SlotIndex,
        current_revision: CurrentRevision,
    ) -> MemoTableWithTypes<'_> {
        // SAFETY: `get` checks that the slot is an initialized one of this page, which is a `slot_vtable`
        // slot, and the caller gives the revision.
        let memos = unsafe { &*(self.slot_vtable.memos)(self.get(slot), current_revision) };
        self.with_memo_types(memos)
    }

    /// As [`Self::memos`], for the slot that `id` names, or why `id` does not name what is in it.
    ///
    /// # Safety
    ///
    /// As [`Self::memos`].
    #[inline]
    unsafe fn try_memos(
        &self,
        slot: SlotIndex,
        current_revision: CurrentRevision,
        id: Id,
    ) -> Result<MemoTableWithTypes<'_>, crate::Gone> {
        // SAFETY: `get` checks that the slot is an initialized one of this page, which is a `slot_vtable`
        // slot, and the caller gives the revision.
        let memos = unsafe { (self.slot_vtable.try_memos)(self.get(slot), current_revision, id)? };
        // SAFETY: The pointer is to the memo table of the slot, which is alive and locked.
        Ok(self.with_memo_types(unsafe { &*memos }))
    }

    /// As [`Self::memos`], without validating or locking the slot.
    ///
    /// # Safety
    ///
    /// As [`Slot::memos_unchecked`]: the slot remains alive, and its memo storage is not reused or
    /// destroyed, for the lifetime of any reference that is got through the table.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    #[inline]
    unsafe fn memos_unchecked(&self, slot: SlotIndex) -> MemoTableWithTypes<'_> {
        // SAFETY: `get` checks that the slot is an initialized one of this page; the rest is the caller's.
        let memos = unsafe { &*(self.slot_vtable.memos_unchecked)(self.get(slot)) };
        self.with_memo_types(memos)
    }

    /// As [`Self::memos_unchecked`], to change.
    ///
    /// # Safety
    ///
    /// As [`Self::memos_unchecked`], and no reference to a memo in the table is live, or made
    /// other than through the view, while it is: an exclusive borrow of the page does not
    /// exclude them, because memos are separate allocations that readers borrow through the storage.
    #[inline]
    unsafe fn memos_mut(&self, slot: SlotIndex) -> MemoTableWithTypesMut<'_> {
        // Project only the memo storage, preserving pointers that the ingredient retains to other
        // fields (e.g. the interner's hash map and LRU): a whole-slot `&mut` would invalidate them.
        // SAFETY: `get` checks that the slot is an initialized one of this page; the rest is the caller's.
        let memos = unsafe { &mut *(self.slot_vtable.memos_unchecked)(self.get(slot)).cast_mut() };
        // `memos` is the memo table of a slot of this page, whose list this is; the caller excludes the
        // references that the view could invalidate.
        self.memo_types.attach_memos_mut(memos)
    }

    /// `memos`, which is the memo table of a slot of this page, shown with this page's list of types.
    #[inline]
    fn with_memo_types<'a>(&'a self, memos: &'a MemoTable) -> MemoTableWithTypes<'a> {
        // Every caller reads `memos` from a slot of this page, and the page's slots are made
        // with this list, which is never replaced, so every access of the table uses the same list. `'a`
        // is the borrow of the page, which is a borrow of the table that is of one storage: memos
        // displaced through the view are retired against that storage.
        self.memo_types.attach_memos(memos)
    }

    #[inline]
    fn assert_type<T: Slot>(&self) -> PageView<'_, T> {
        if self.slot_type_id != TypeId::of::<T>() {
            type_assert_failed::<T>(self);
        }

        PageView(self, PhantomData)
    }
}

/// This function is explicitly outlined to avoid debug machinery in the hot-path.
#[cold]
#[inline(never)]
fn type_assert_failed<T: 'static>(page: &Page) -> ! {
    panic!(
        "page has slot type `{:?}` but `{:?}` was expected",
        (page.slot_vtable.type_name)(),
        std::any::type_name::<T>(),
    )
}

impl Drop for Page {
    fn drop(&mut self) {
        let len = *self.allocated.get_mut() as usize;
        // SAFETY: We supply the data pointer and the initialized length
        unsafe { (self.slot_vtable.drop_impl)(self.data.as_ptr(), len, &self.memo_types) };
    }
}

/// A placeholder type representing the slots of an uninitialized `Page`.
struct DummySlot;

// SAFETY: The `DummySlot type is private.
unsafe impl Slot for DummySlot {
    unsafe fn memos(_: *const Self, _: CurrentRevision) -> *const MemoTable {
        unreachable!()
    }

    unsafe fn memos_unchecked(_: *const Self) -> *const MemoTable {
        unreachable!()
    }

    fn memos_mut(&mut self) -> &mut MemoTable {
        unreachable!()
    }
}

fn make_id(page: PageIndex, slot: SlotIndex) -> Id {
    let page = page.0 as u32;
    let slot = slot.0 as u32;
    // The slot is below `PAGE_LEN` and the page below `MAX_PAGES`, which `SlotIndex` and `PageIndex` keep in
    // every way they can be made that reaches here, so the index is at most `MAX_PAGES * PAGE_LEN - 1`, which is
    // below `Id::MAX_U32` (a test below holds it), and the clamp does not act.
    Id::clamped((page << PAGE_LEN_BITS) | slot)
}

#[inline]
pub fn split_id(id: Id) -> (PageIndex, SlotIndex) {
    let index = id.index() as usize;
    let page = index >> PAGE_LEN_BITS;
    (PageIndex::existing(page), SlotIndex::masked(index))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The last slot of the last page makes the largest id a table can make, and `Id` can hold it.
    #[test]
    fn the_last_slot_of_the_last_page_makes_an_id_below_the_maximum() {
        let id = make_id(
            PageIndex::pushed(MAX_PAGES - 1),
            SlotIndex::new(PAGE_LEN - 1),
        );
        assert!(id.index() < Id::MAX_U32);
        let (page, slot) = split_id(id);
        assert_eq!((page, slot.0), (PageIndex(MAX_PAGES - 1), PAGE_LEN - 1));
    }

    #[test]
    #[should_panic(expected = "no room for another page")]
    fn a_page_past_the_last_is_refused_when_it_is_pushed() {
        PageIndex::pushed(MAX_PAGES);
    }

    #[test]
    #[should_panic]
    fn a_slot_past_the_end_of_its_page_is_refused() {
        SlotIndex::new(PAGE_LEN);
    }

    #[test]
    fn an_index_is_masked_into_its_page() {
        assert_eq!(SlotIndex::masked(3).0, 3);
        assert_eq!(SlotIndex::masked(PAGE_LEN + 3).0, 3);
        assert_eq!(SlotIndex::masked(usize::MAX).0, PAGE_LEN - 1);
    }

    /// An id read from a saved state is in a page that a table can have, or it is refused before
    /// any page is pushed to reach it.
    #[cfg(feature = "persistence")]
    #[test]
    fn a_saved_id_past_the_last_page_is_refused_and_no_page_is_pushed() {
        // `from_bits` holds the index plus one.
        let last = Id::from_bits((MAX_PAGES * PAGE_LEN) as u64);
        assert_eq!(PageIndex::restored(last), Some(PageIndex(MAX_PAGES - 1)));
        let past = Id::from_bits((MAX_PAGES * PAGE_LEN) as u64 + 1);
        assert_eq!(PageIndex::restored(past), None);

        let mut table = Table::default();
        let refused = table.allocate_restored::<DummySlot>(
            Id::from_bits(u64::from(u32::MAX)),
            IngredientIndex::new(0),
            &MemoTableTypes::default(),
            DummySlot,
        );
        assert_eq!(refused.err(), Some(RestoreAllocationError::PageOutOfRange));
        assert_eq!(table.page_count(), 0);
    }
}
