#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
use crate::Database;
use std::alloc::Layout;
use std::any::{Any, TypeId};
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};
use std::slice;

use rustc_hash::FxHashMap;

use crate::sync::Mutex;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::table::column::{Many, One, SlotGuard, SlotGuardMut, SlotPos, StructColumns};
use crate::zalsa::CurrentRevision;
use crate::{Id, IngredientIndex};

pub(crate) mod column;
pub(crate) mod memo;
pub(crate) mod owned;

/// Why a saved slot could not be given a place in the table.
#[cfg(feature = "persistence")]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum RestoreAllocationError {
    /// The id is in a page that the table does not have: past the last a table can have, or past those the saved state said it had.
    OutOfRange,
    /// The page has no room for another slot.
    Full,
    /// The page is a page of slots of another type than this slot's: the saved state puts two kinds of struct in one page.
    OtherType,
}

const PAGE_LEN_BITS: usize = 7;
const PAGE_LEN_MASK: usize = PAGE_LEN - 1;
const PAGE_LEN: usize = 1 << PAGE_LEN_BITS;
const _: () = assert!(PAGE_LEN <= u32::MAX as usize);
const MAX_PAGES: usize = Id::MAX_USIZE / PAGE_LEN;

/// A typed [`Page`] view.
pub(crate) struct PageView<'p, T: Slot>(&'p Page, NonNull<()>, PhantomData<&'p T>);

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
    /// Hold this slot for as long as the memos at its position are borrowed: whatever the struct's protocol is (the read lock of a
    /// tracked struct, the validation of an interned value) so that it cannot be deleted or reused meanwhile.
    ///
    /// `current_revision` is the proof of the current revision of the database containing this slot, which only that
    /// database makes.
    ///
    /// # Safety
    ///
    /// `slot` must point to an initialized `Self` of the table of that database.
    unsafe fn lock(slot: *const Self, current_revision: CurrentRevision);

    /// As [`Self::lock`], for the slot that `id` names: held, or why `id` does not name the struct in the slot now.
    ///
    /// A slot that cannot be deleted or reused is always the one `id` names.
    ///
    /// # Safety
    ///
    /// As [`Self::lock`].
    unsafe fn try_lock(
        slot: *const Self,
        current_revision: CurrentRevision,
        id: Id,
    ) -> Result<(), crate::Gone> {
        let _ = id;
        // SAFETY: The caller's obligation is that of `lock`.
        unsafe { Self::lock(slot, current_revision) };
        Ok(())
    }

    /// The type of the ID struct of the ingredient whose slots these are, that is, the struct that wraps `salsa::Id` and carries the name of
    /// the ingredient: what a slot says of its own struct, so that a page answers it without a map from ingredients to types.
    fn id_struct_type_id() -> TypeId;
}

/// [`Slot::lock`] for a slot that is erased: what [`SlotVTable`] holds, in place of a cast of the slot.
///
/// # Safety
///
/// `slot` points to a `T`, and `current_revision` is that of the database that owns it.
unsafe fn lock_of<T: Slot>(slot: *const (), current_revision: CurrentRevision) {
    // SAFETY: The caller says that `slot` is a `T` and gives the revision.
    unsafe { T::lock(slot.cast::<T>(), current_revision) }
}

/// [`Slot::try_lock`] for a slot that is erased.
///
/// # Safety
///
/// `slot` points to a `T`, and `current_revision` is that of the database that owns it.
unsafe fn try_lock_of<T: Slot>(
    slot: *const (),
    current_revision: CurrentRevision,
    id: Id,
) -> Result<(), crate::Gone> {
    // SAFETY: The caller says that `slot` is a `T` and gives the revision.
    unsafe { T::try_lock(slot.cast::<T>(), current_revision, id) }
}

struct SlotVTable {
    layout: Layout,
    /// [`Slot`] methods
    lock: unsafe fn(*const (), CurrentRevision),
    try_lock: unsafe fn(*const (), CurrentRevision, Id) -> Result<(), crate::Gone>,
    /// The type name of what is stored as entries in data.
    type_name: fn() -> &'static str,
    /// [`Slot::id_struct_type_id`]
    id_struct_type_id: fn() -> TypeId,
    /// A drop impl to call when the own page drops
    /// SAFETY: The caller is required to supply a valid pointer to a `Box<PageDataEntry<T>>`, and
    /// the correct initialized length.
    drop_impl: unsafe fn(data: *mut (), initialized: usize),
}

impl SlotVTable {
    const fn of<T: Slot>() -> &'static Self {
        const {
            &Self {
                drop_impl: |data, initialized| {
                    // SAFETY: The caller is required to provide a valid data pointer.
                    let data = unsafe { Box::from_raw(data.cast::<PageData<T>>()) };
                    for i in 0..initialized {
                        let item = data[i].get().cast::<T>();
                        // SAFETY: The caller is required to provide a valid initialized length. The memos of
                        // the slot are in the columns of the queries, which free what they hold when they drop.
                        unsafe { ptr::drop_in_place(item) };
                    }
                },
                layout: Layout::new::<T>(),
                type_name: std::any::type_name::<T>,
                id_struct_type_id: T::id_struct_type_id,
                lock: lock_of::<T>,
                try_lock: try_lock_of::<T>,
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

    /// Where the slots of this page are, and what is known of them without their type.
    store: Store,

    /// The columns of the queries of this page's ingredient, and what makes this page's number among its pages: which one this
    /// is says whose page it is (see [`StructColumns::is_same`]).
    columns: StructColumns,

    /// The number of this page among the pages of its ingredient, which is how the columns find it.
    local: u32,
}

/// Where the slots of a page are.
enum Store {
    /// In this table, as erased memory that the table's vtable knows the type of.
    Erased {
        /// The potentially uninitialized data of this page. As we initialize new entries, we increment `allocated`.
        /// This is a box allocated `PageData<SlotType>`
        data: NonNull<()>,
        /// A vtable for the slot type stored in this page.
        slot_vtable: &'static SlotVTable,
        /// The type id of what is stored as entries in data.
        slot_type_id: TypeId,
    },
    /// In the ingredient that owns the page, as typed pages ([`owned::OwnedPages`]): the table has the header of the page (its owner, its
    /// columns, how many slots are allocated) and nothing of the slots, which have no lock protocol to hold.
    Owned(owned::OwnedMeta),
}

impl Page {
    fn slot_type_id(&self) -> TypeId {
        match &self.store {
            Store::Erased { slot_type_id, .. } => *slot_type_id,
            Store::Owned(meta) => meta.slot_type_id,
        }
    }

    fn type_name(&self) -> &'static str {
        match &self.store {
            Store::Erased { slot_vtable, .. } => (slot_vtable.type_name)(),
            Store::Owned(meta) => (meta.type_name)(),
        }
    }

    fn id_struct_type_id(&self) -> TypeId {
        match &self.store {
            Store::Erased { slot_vtable, .. } => (slot_vtable.id_struct_type_id)(),
            Store::Owned(meta) => (meta.id_struct_type_id)(),
        }
    }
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

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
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

    /// The entry of this slot in an array that has one for each slot of a page. The index is masked, which the compiler sees is
    /// in the array, so there is no check.
    #[inline(always)]
    fn entry_of<T>(self, entries: &[T; PAGE_LEN]) -> &T {
        &entries[self.0 & PAGE_LEN_MASK]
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
        self.page_of(id).ingredient
    }

    /// The page that `id` names, which a handle of this table has: an id of another table may name no page here, and the plain door says so
    /// ([`foreign_handle`]).
    #[inline]
    fn page_of(&self, id: Id) -> &Page {
        match self.pages.get(split_id(id).0.0) {
            Some(page) => page,
            None => foreign_handle(self, id, None),
        }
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

    /// The owner of the page of `id`, and the columns of the queries of the owner's slots, if `id` is an initialized slot of this table:
    /// what a saved memo's key is checked against, without trusting the key.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn initialized_owner(&self, id: Id) -> Option<(IngredientIndex, &StructColumns)> {
        if id.index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        (slot.0 < page.allocated.load(Ordering::Acquire) as usize)
            .then_some((page.ingredient, &page.columns))
    }

    /// The columns of the queries of the slots of the page of `id`, which a handle of this table has (see [`Self::page_of`]).
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn columns_of(&self, id: Id) -> &StructColumns {
        &self.page_of(id).columns
    }

    /// The type of the ID struct of the page of `id`, which a handle of this table has (see [`Self::page_of`]).
    #[inline]
    pub(crate) fn id_struct_type_id(&self, id: Id) -> TypeId {
        self.page_of(id).id_struct_type_id()
    }

    /// The type of the slots of the page of `id`, if `id` is an initialized slot of this table: what an id that was not made by this
    /// table's storage may not be.
    #[inline]
    pub(crate) fn initialized_slot_type(&self, id: Id) -> Option<TypeId> {
        if id.index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        (slot.0 < page.allocated.load(Ordering::Acquire) as usize).then(|| page.slot_type_id())
    }

    /// A pointer to the slot `id` if it is an initialized slot of `ingredient`, without trusting a
    /// serialized ID: one lookup for what [`Self::initialized_ingredient_index`] and
    /// [`Self::get_raw`] check together. Generation validation remains the ingredient's responsibility.
    ///
    /// `columns` is the ingredient's, and the page must hold that same one: so an ingredient of another storage that has this
    /// ingredient's index cannot be taken for the owner of the slot.
    pub(crate) fn get_raw_of<T: Slot>(
        &self,
        id: Id,
        ingredient: IngredientIndex,
        columns: &StructColumns,
    ) -> Option<SlotPtr<'_, T>> {
        if id.index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        if page.ingredient != ingredient || !page.columns.is_same(columns) {
            return None;
        }
        let page = page.view_as::<T>()?;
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
        let (page_index, slot) = split_id(id);
        let found = self
            .pages
            .get(page_index.0)
            .and_then(Page::view_as::<T>)
            .and_then(|page| Some((page.0.ingredient, page.get(slot)?)));
        match found {
            Some(found) => found,
            None => foreign_handle(
                self,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            ),
        }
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
        let Some((page, _, slot_ptr)) = self.locate::<T>(id) else {
            foreign_handle(
                self,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            )
        };
        (
            page.0.ingredient,
            SlotPtr {
                ptr: slot_ptr,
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
        match self.pages.get(page.0).and_then(Page::view_as::<T>) {
            Some(page) => page,
            None => wrong_page::<T>(self, page),
        }
    }

    /// Allocate a new page for the given ingredient and with slots of type `T`, and the right to write it.
    #[inline]
    pub(crate) fn push_writer<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        columns: StructColumns,
    ) -> PageWriter {
        PageWriter {
            page: self.push_page::<T>(ingredient, columns),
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
    ) -> Result<(Id<One<T>>, &'db T), V>
    where
        V: FnOnce(Id) -> T,
    {
        self.page::<T>(writer.page).allocate(writer, value)
    }

    /// Allocate a new page for the given ingredient and with slots of type `T`
    #[inline]
    fn push_page<T: Slot>(&self, ingredient: IngredientIndex, columns: StructColumns) -> PageIndex {
        PageIndex::pushed(self.pages.push(Page::new::<T>(ingredient, columns)))
    }

    /// The most pages a table can have.
    #[cfg(feature = "persistence")]
    pub(crate) const fn max_pages() -> usize {
        MAX_PAGES
    }

    /// The owner of each page, in the order of the pages: what a save says, so that a restore makes the pages before it writes any.
    #[cfg(feature = "persistence")]
    pub(crate) fn page_owners(&self) -> impl Iterator<Item = IngredientIndex> + '_ {
        self.pages.iter().map(|(_, page)| page.ingredient)
    }

    /// The owner of the page numbered `page`, if there is one.
    #[cfg(feature = "persistence")]
    pub(crate) fn page_owner(&self, page: usize) -> Option<IngredientIndex> {
        self.pages.get(page).map(|page| page.ingredient)
    }

    /// Pushes an empty page of `T` slots for `ingredient`, the next page: restore makes the pages that a saved state says it had, in
    /// their order, before it writes a slot, so that the page of every saved slot is there with its owner, and nothing is between.
    #[cfg(feature = "persistence")]
    pub(crate) fn push_restored_page<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        columns: &StructColumns,
    ) {
        self.push_page::<T>(ingredient, columns.shared());
    }

    /// The guard of the slot `id` names, of the concrete type `T`: the slot is held (by its own protocol) for as long as the guard
    /// is, so the memos that the columns have at it can be read.
    ///
    /// `current_revision` is the proof of the current revision of the database owning this table.
    ///
    /// # Panics
    ///
    /// If `page` is out of bounds or the type `T` is incorrect.
    #[inline]
    pub(crate) fn guard<T: Slot>(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> SlotGuard<'_, One<T>> {
        let Some((page, slot, slot_ptr)) = self.locate::<T>(id) else {
            foreign_handle(
                self,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            )
        };
        Self::lock_checked(page, slot, slot_ptr, current_revision)
    }

    /// As [`Self::guard`], for an id that this table may not have made: the guard if `id` is an initialized slot whose type is `T`,
    /// and nothing otherwise. The page is looked at once, and what is found is what the guard is made from.
    #[inline]
    pub(crate) fn guard_if_of<T: Slot>(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> Option<SlotGuard<'_, One<T>>> {
        let (page, slot, slot_ptr) = self.locate::<T>(id)?;
        Some(Self::lock_checked(page, slot, slot_ptr, current_revision))
    }

    /// The page and the initialized slot that `id` names, if it names a slot of type `T` in this table: the one look that every lookup by id
    /// is made of. An `Id` is below `Id::MAX_U32`, so its page is below `MAX_PAGES` (see [`PageIndex`]) and there is no bound to check here
    /// beyond the pages that there are.
    #[inline(always)]
    fn locate<T: Slot>(&self, id: Id) -> Option<(PageView<'_, T>, SlotIndex, *mut T)> {
        let (page_index, slot) = split_id(id);
        let page = self.pages.get(page_index.0)?.view_as::<T>()?;
        // Index the initialized slots, as `get` does: a raw pointer, without a reference to the slot.
        let slot_ptr = page.page_data().get(slot.0)?.get().cast::<T>();
        Some((page, slot, slot_ptr))
    }

    /// The guard of a slot of a page whose type and initialized slot were checked.
    #[inline(always)]
    fn lock_checked<'a, T: Slot>(
        page: PageView<'a, T>,
        slot: SlotIndex,
        slot_ptr: *mut T,
        current_revision: CurrentRevision,
    ) -> SlotGuard<'a, One<T>> {
        // SAFETY: The page type and initialized slot were checked, and the proof is of this database's
        // current revision. Pass a raw slot pointer so tracked structs can acquire their read lock before
        // any whole-slot borrow.
        unsafe { T::lock(slot_ptr, current_revision) };

        SlotGuard::new(page.0.pos(slot))
    }

    /// As [`Self::guard`], for a struct that may be gone: the guard of the slot `id` names, or why it does not name what is
    /// in the slot now. A tracked struct that was deleted has nothing to give, and one that was replaced has another's.
    ///
    /// # Panics
    ///
    /// If `page` is out of bounds or the type `T` is incorrect.
    #[inline]
    pub(crate) fn try_guard<T: Slot>(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> Result<SlotGuard<'_, One<T>>, crate::Gone> {
        let Some((page, slot, slot_ptr)) = self.locate::<T>(id) else {
            foreign_handle(
                self,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            )
        };

        // SAFETY: The page type and initialized slot were checked, and the proof is of this database's current revision.
        unsafe { T::try_lock(slot_ptr, current_revision, id)? };

        Ok(SlotGuard::new(page.0.pos(slot)))
    }

    /// As [`Self::try_guard`], without a concrete type.
    pub(crate) fn try_dyn_guard(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> Result<SlotGuard<'_, Many>, crate::Gone> {
        let (_, slot) = split_id(id);
        let page = self.page_of(id);
        // SAFETY: The slot is this page's, and the proof is of the revision of the database.
        unsafe { page.try_lock(slot, current_revision, id)? };
        Ok(SlotGuard::new(page.pos(slot)))
    }

    /// The guard of the slot `id` names.
    ///
    /// Unlike [`Self::guard`], this does not require a concrete type, and instead uses dynamic dispatch.
    ///
    /// `current_revision` is the proof of the current revision of the database owning this table.
    pub(crate) fn dyn_guard(
        &self,
        id: Id,
        current_revision: CurrentRevision,
    ) -> SlotGuard<'_, Many> {
        let (_, slot) = split_id(id);
        let page = self.page_of(id);
        // SAFETY: The slot is this page's, and the proof is of the revision of the database.
        unsafe { page.lock(slot, current_revision) };
        SlotGuard::new(page.pos(slot))
    }

    /// The guard of the slot `id` names, without validating or locking it. The inspection keeps the slot alive, without
    /// reuse or deletion, for its storage borrow.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn inspected_guard<'storage, Db: Database>(
        inspection: &crate::zalsa::MemoInspection<'storage, Db>,
        id: Id,
    ) -> SlotGuard<'storage> {
        let (_, slot) = split_id(id);
        let page = inspection.storage().table().page_of(id);
        // The inspection borrows the storage's exclusive guard, which excludes slot reuse and deletion for `'storage`.
        page.checked_pos(slot).map_or_else(
            || unreachable!("an inspected slot is an initialized one"),
            SlotGuard::new,
        )
    }

    /// The columns of the ingredient of the slot `id`, which the memos of the slot are in.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn inspected_columns<'storage, Db: Database>(
        inspection: &crate::zalsa::MemoInspection<'storage, Db>,
        id: Id,
    ) -> &'storage StructColumns {
        &inspection.storage().table().page_of(id).columns
    }

    /// The guard of the slot that `exclusion` holds, to change: while it is held, no reference to a memo of this slot is live, or can be
    /// made, and it is borrowed mutably here, so this is the only view of the memos that it allows.
    pub(crate) fn exclusive_guard<'a>(
        &'a self,
        exclusion: &'a mut impl SlotExclusion,
    ) -> SlotGuardMut<'a> {
        let id = exclusion.slot();
        SlotGuardMut::new(self.page_of(id).pos(split_id(id).1))
    }

    /// Get the ingredient index and exclusive guard associated with `id`: exclusive access to the table excludes every reader.
    pub(crate) fn ingredient_and_guard_mut(
        &mut self,
        id: Id,
    ) -> (IngredientIndex, SlotGuardMut<'_>) {
        let page = self.page_of(id);
        (page.ingredient, SlotGuardMut::new(page.pos(split_id(id).1)))
    }

    /// Restore a saved slot: put `value` in the next slot of the page that the saved `id` is in, which the saved state made when it said
    /// its pages ([`Self::push_restored_page`]). The page is refused if it is not one of them, and so is the slot if the page is full or
    /// the page is of slots of another type.
    ///
    /// The exclusive borrow of the table is what makes the allocation safe: it makes this the only
    /// writer to every page and excludes every reader of the table, so nothing can allocate in the
    /// page, or observe it, meanwhile.
    #[cfg(feature = "persistence")]
    pub(crate) fn allocate_restored<T: Slot>(
        &mut self,
        id: Id,
        value: T,
    ) -> Result<(Id<One<T>>, &T), RestoreAllocationError> {
        let page_idx = PageIndex::restored(id).ok_or(RestoreAllocationError::OutOfRange)?;
        // `&mut self` makes this the unique writer to the page, which is what a writer of it says.
        let mut writer = PageWriter { page: page_idx };
        self.pages
            .get(page_idx.0)
            .ok_or(RestoreAllocationError::OutOfRange)?
            .view_as::<T>()
            .ok_or(RestoreAllocationError::OtherType)?
            .allocate(&mut writer, |_| value)
            .map_err(|_| RestoreAllocationError::Full)
    }

    /// Enumerate the initialized slots as pointers, without borrowing their mutable contents, which is what the iteration stands on, so
    /// that the slot need not be looked for again.
    pub(crate) fn slot_ptrs_of<T: Slot>(
        &self,
    ) -> impl Iterator<Item = (Id<One<T>>, SlotPtr<'_, T>)> + '_ {
        self.typed_slots::<T>().map(|(id, ptr)| {
            (
                id,
                SlotPtr {
                    ptr,
                    table: PhantomData,
                },
            )
        })
    }

    pub(crate) fn slots_of<T: Slot>(&self) -> impl Iterator<Item = (Id<One<T>>, &T)> + '_ {
        self.typed_slots::<T>().map(|(id, slot)| {
            // SAFETY: `TypedSlots` only visits pages of slots of type `T` and only returns
            // pointers to initialized slots.
            (id, unsafe { &*slot })
        })
    }

    fn typed_slots<T: Slot>(&self) -> TypedSlots<'_, T> {
        TypedSlots {
            pages: self.pages.iter(),
            current_page: None,
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn fetch_or_push_writer<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        columns: impl FnOnce() -> StructColumns,
    ) -> PageWriter {
        if let Some(writer) = self.take_non_full_page(ingredient) {
            return writer;
        }

        self.push_writer::<T>(ingredient, columns())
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

struct TypedSlots<'db, T: Slot> {
    pages: boxcar::vec::Iter<'db, Page>,
    current_page: Option<(PageIndex, PageView<'db, T>, std::ops::Range<usize>)>,
}

impl<T: Slot> Iterator for TypedSlots<'_, T> {
    type Item = (Id<One<T>>, *mut T);

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if let Some((page_index, page, slots)) = &mut self.current_page
                && let Some(slot_index) = slots.next()
            {
                // The range was clamped to the page when it became current, so this keeps every index.
                let slot_index = SlotIndex::masked(slot_index);
                // The range is within the initialized length captured when the page became current, which only grows.
                let Some(slot) = page.slot_ptr(slot_index) else {
                    continue;
                };
                return Some((make_id(*page_index, slot_index).of_page(page), slot));
            }

            self.current_page = self.pages.find_map(|(page_index, page)| {
                let page = page.view_as::<T>()?;
                let slots = 0..(page.0.allocated.load(Ordering::Acquire) as usize).min(PAGE_LEN);
                Some((PageIndex::existing(page_index), page, slots))
            });
            self.current_page.as_ref()?;
        }
    }
}

impl<'db, T: Slot> PageView<'db, T> {
    /// The initialized slot `slot` of this page, if it is one of the initialized ones.
    ///
    /// The page's type is `T` because this is a `PageView<T>`, and `page_data` is the initialized
    /// part of the page, so indexing it is the check that the slot is initialized. Only this slot is
    /// borrowed: others may be updated concurrently.
    #[inline]
    fn get(&self, slot: SlotIndex) -> Option<&'db T> {
        let entry = self.page_data().get(slot.0)?.get().cast::<T>();
        // SAFETY: The entry is within the initialized length, read with `Acquire`, which is after the
        // `Release` store that follows its initialization; slots are never uninitialized again while
        // the page is borrowed.
        Some(unsafe { &*entry })
    }

    /// A pointer to the slot, if it is one of the initialized ones: no reference is made to it, so a slot whose parts are written under
    /// their own locks can be named while they are.
    #[inline]
    fn slot_ptr(&self, slot: SlotIndex) -> Option<*mut T> {
        Some(self.page_data().get(slot.0)?.get().cast::<T>())
    }

    #[inline]
    fn page_data(&self) -> &'db [PageDataEntry<T>] {
        let len = self.0.allocated.load(Ordering::Acquire) as usize;
        // SAFETY: `len` is the initialized length of the page
        unsafe { slice::from_raw_parts(self.1.cast::<PageDataEntry<T>>().as_ptr(), len) }
    }

    /// Allocate a value in this page, which `writer` is the writer of: the only way to write a page, so
    /// `allocate` cannot be called concurrently on it by multiple threads, and the `&mut` is one of it.
    /// Concurrent readers however, are fine.
    ///
    /// Only [`Table::allocate`] and [`Table::allocate_restored`] call it, each with the page of `writer`.
    #[inline]
    fn allocate<V>(&self, writer: &mut PageWriter, value: V) -> Result<(Id<One<T>>, &'db T), V>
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
        let data = self.1.cast::<PageDataEntry<T>>();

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

        Ok((id.of_page(self), value))
    }
}

impl Page {
    #[inline]
    fn new<T: Slot>(ingredient: IngredientIndex, columns: StructColumns) -> Self {
        #[cfg(not(shuttle))]
        let data: Box<PageData<T>> =
            Box::new([const { UnsafeCell::new(MaybeUninit::uninit()) }; PAGE_LEN]);

        // Avoid stack overflows when using larger Shuttle types.
        #[cfg(shuttle)]
        let data: Box<PageData<T>> = (0..PAGE_LEN)
            .map(|_| UnsafeCell::new(MaybeUninit::uninit()))
            .collect::<Box<[_]>>()
            .try_into()
            .expect("collected exactly PAGE_LEN entries");

        Self {
            ingredient,
            local: columns.next_local(),
            columns,
            allocated: AtomicU32::new(0),
            store: Store::Erased {
                data: NonNull::from(Box::leak(data)).cast::<()>(),
                slot_vtable: SlotVTable::of::<T>(),
                slot_type_id: TypeId::of::<T>(),
            },
        }
    }

    /// A page whose slots the ingredient owns: the header only.
    #[inline]
    fn new_owned(
        ingredient: IngredientIndex,
        columns: StructColumns,
        meta: owned::OwnedMeta,
    ) -> Self {
        Self {
            ingredient,
            local: columns.next_local(),
            columns,
            allocated: AtomicU32::new(0),
            store: Store::Owned(meta),
        }
    }

    /// Retrieves the pointer for the given slot of a page that is in the table, which is all that has a slot to lock.
    ///
    /// # Panics
    ///
    /// If slot is out of bounds
    fn get(&self, slot: SlotIndex) -> Option<(*mut (), &'static SlotVTable)> {
        let Store::Erased {
            data, slot_vtable, ..
        } = &self.store
        else {
            return None;
        };
        let len = self.allocated.load(Ordering::Acquire) as usize;
        assert!(
            slot.0 < len,
            "out of bounds access `{slot:?}` (maximum slot `{len}`)"
        );

        // SAFETY: We have checked that the resulting pointer will be within bounds.
        let ptr = unsafe { data.as_ptr().byte_add(slot.0 * slot_vtable.layout.size()) };
        Some((ptr, slot_vtable))
    }

    /// The position of `slot` of this page, which is page number `page_index`.
    #[inline]
    fn pos(&self, slot: SlotIndex) -> SlotPos {
        SlotPos::new(self.ingredient, self.local, slot)
    }

    /// As [`Self::pos`], if `slot` is an initialized slot of this page.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    fn checked_pos(&self, slot: SlotIndex) -> Option<SlotPos> {
        ((slot.0 as u32) < self.allocated.load(Ordering::Acquire)).then(|| self.pos(slot))
    }

    /// Hold `slot`, by its protocol (see [`Slot::lock`]).
    ///
    /// # Safety
    ///
    /// `current_revision` must be the current revision of the database that owns this table.
    ///
    /// # Panics
    ///
    /// If `slot` is not an initialized slot of this page.
    #[inline]
    unsafe fn lock(&self, slot: SlotIndex, current_revision: CurrentRevision) {
        // An owned page has no protocol to hold.
        if let Some((ptr, vtable)) = self.get(slot) {
            // SAFETY: `get` checks that the slot is an initialized one of this page, which is a `slot_vtable` slot, and the caller gives
            // the revision.
            unsafe { (vtable.lock)(ptr, current_revision) }
        }
    }

    /// As [`Self::lock`], for the slot that `id` names, or why `id` does not name what is in it.
    ///
    /// # Safety
    ///
    /// As [`Self::lock`].
    #[inline]
    unsafe fn try_lock(
        &self,
        slot: SlotIndex,
        current_revision: CurrentRevision,
        id: Id,
    ) -> Result<(), crate::Gone> {
        // As `lock`: an owned page has no protocol, so what is in its slot is the struct that `id` names.
        match self.get(slot) {
            // SAFETY: `get` checks that the slot is an initialized one of this page, and the caller gives the revision.
            Some((ptr, vtable)) => unsafe { (vtable.try_lock)(ptr, current_revision, id) },
            None => Ok(()),
        }
    }

    /// This page as a page of slots of type `T`, if that is what its slots are.
    #[inline(always)]
    fn view_as<T: Slot>(&self) -> Option<PageView<'_, T>> {
        match &self.store {
            Store::Erased {
                data, slot_type_id, ..
            } if *slot_type_id == TypeId::of::<T>() => Some(PageView(self, *data, PhantomData)),
            _ => None,
        }
    }
}

/// The writer of a page is of the type of its slots, so a page that is not of the type that its writer allocates is a defect of the table's
/// own bookkeeping, and not of any handle that was given to it.
#[cold]
#[inline(never)]
#[track_caller]
fn wrong_page<T: Slot>(table: &Table, page: PageIndex) -> ! {
    let found = table.pages.get(page.0).map_or_else(
        || "no slots".to_owned(),
        |found| format!("slots of type `{:?}`", found.type_name()),
    );
    panic!(
        "the writer of page {} allocates `{}` slots, and the page has {found}",
        page.0,
        std::any::type_name::<T>()
    )
}

/// The plain door's one failure: an id that names no slot of the type that was asked for in this table. An id that this table made, asked
/// for as the type of the struct it was made for, always names one, so it is an id of another database (or one that was made up): the
/// misuse that the typed door, `Session::adopt`, answers with an `Err`. Every lookup of the table that has no way to say so ends here, and
/// nowhere else, so what is wrong is said once, and is looked for only when it is.
///
/// This function is explicitly outlined to avoid debug machinery in the hot-path.
#[cold]
#[inline(never)]
#[track_caller]
fn foreign_handle(table: &Table, id: Id, wanted: Option<(TypeId, &'static str)>) -> ! {
    let (page_index, slot) = split_id(id);
    let reason = match table.pages.get(page_index.0) {
        None => format!(
            "names page {} of a table with {} pages",
            page_index.0,
            table.pages.count()
        ),
        Some(page) => match wanted {
            Some((type_id, name)) if page.slot_type_id() != type_id => format!(
                "names a page of slots of type `{:?}`, not `{name}`",
                page.type_name()
            ),
            _ => format!(
                "names slot {} of a page with {} slots",
                slot.0,
                page.allocated.load(Ordering::Acquire)
            ),
        },
    };
    panic!("`{id:?}` {reason}: it is a handle of another database")
}

impl Drop for Page {
    fn drop(&mut self) {
        let len = *self.allocated.get_mut() as usize;
        if let Store::Erased {
            data, slot_vtable, ..
        } = &self.store
        {
            // SAFETY: We supply the data pointer and the initialized length
            unsafe { (slot_vtable.drop_impl)(data.as_ptr(), len) };
        }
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

        struct One;
        // SAFETY: A test-only slot, which is never locked.
        unsafe impl Slot for One {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        let mut table = Table::default();
        let refused = table.allocate_restored::<One>(Id::from_bits(u64::from(u32::MAX)), One);
        assert_eq!(refused.err(), Some(RestoreAllocationError::OutOfRange));
        assert_eq!(table.page_count(), 0);
    }

    /// A saved slot is written in a page that the saved state said it had, and a slot of a page it did not say is refused, with no
    /// page made for it: there is no hole to fill.
    #[cfg(feature = "persistence")]
    #[test]
    fn a_saved_slot_in_a_page_that_was_not_made_is_refused_and_no_page_is_pushed() {
        struct One;
        // SAFETY: A test-only slot, which is never locked.
        unsafe impl Slot for One {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        let mut table = Table::default();
        let columns = StructColumns::default();
        table.push_restored_page::<One>(IngredientIndex::new(0), &columns);
        // The first id of the second page: there is one page.
        let second = Id::from_bits(PAGE_LEN as u64 + 1);
        let refused = table.allocate_restored::<One>(second, One);
        assert_eq!(refused.err(), Some(RestoreAllocationError::OutOfRange));
        assert_eq!(table.page_count(), 1);
        assert!(
            table
                .allocate_restored::<One>(Id::from_bits(1), One)
                .is_ok()
        );
        assert_eq!(table.page_owner(0), Some(IngredientIndex::new(0)));
        assert_eq!(table.page_owner(1), None);
    }

    /// An id that a page made for the slot it allocated is of that slot's type, and is the same id.
    #[test]
    fn an_allocated_id_is_of_the_type_of_its_page() {
        struct One;
        // SAFETY: A test-only slot, which is never locked.
        unsafe impl Slot for One {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        let table = Table::default();
        let page =
            table.push_page::<One>(IngredientIndex::new(0), StructColumns::default().shared());
        let (id, _): (Id<column::One<One>>, _) = table
            .page::<One>(page)
            .allocate(&mut PageWriter { page }, |_| One)
            .ok()
            .expect("a fresh page has room");
        assert_eq!(split_id(id.erase()).0, page);
        assert_eq!(id.erase().index(), 0);
    }

    /// The slots that the iteration visits are those of its type, and their ids are the ones the allocation gave.
    #[test]
    fn iteration_yields_the_typed_ids_that_allocation_gave() {
        struct One(u32);
        struct Other;
        // SAFETY: Test-only slots, which are never locked.
        unsafe impl Slot for One {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        // SAFETY: As above.
        unsafe impl Slot for Other {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        let table = Table::default();
        let ingredient = IngredientIndex::new(0);
        let page = table.push_page::<One>(ingredient, StructColumns::default().shared());
        let other = table.push_page::<Other>(ingredient, StructColumns::default().shared());
        let mut writer = PageWriter { page };
        let mut made = Vec::new();
        for n in 0..3 {
            let (id, _) = table
                .page::<One>(page)
                .allocate(&mut writer, |_| One(n))
                .ok()
                .expect("a fresh page has room");
            made.push(id);
        }
        table
            .page::<Other>(other)
            .allocate(&mut PageWriter { page: other }, |_| Other)
            .ok()
            .expect("a fresh page has room");
        let seen: Vec<_> = table
            .slots_of::<One>()
            .map(|(id, slot)| (id, slot.0))
            .collect();
        assert_eq!(seen, made.iter().copied().zip(0..3).collect::<Vec<_>>());
        assert_eq!(
            table
                .slot_ptrs_of::<One>()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            made
        );
        assert_eq!(table.slot_ptrs_of::<Other>().count(), 1);
    }

    /// A saved state that puts a slot of one type in a page of another is an error of the state, and nothing is written to the page.
    #[cfg(feature = "persistence")]
    #[test]
    fn a_saved_slot_in_a_page_of_another_type_is_refused() {
        struct One;
        struct Other;
        // SAFETY: Test-only slots, which are never locked.
        unsafe impl Slot for One {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        // SAFETY: As above.
        unsafe impl Slot for Other {
            unsafe fn lock(_: *const Self, _: CurrentRevision) {
                unreachable!()
            }
            fn id_struct_type_id() -> TypeId {
                TypeId::of::<Self>()
            }
        }
        let mut table = Table::default();
        let id = Id::from_bits(1);
        let columns = StructColumns::default();
        let ingredient = IngredientIndex::new(0);
        table.push_restored_page::<One>(ingredient, &columns);
        assert!(table.allocate_restored::<One>(id, One).is_ok());
        let refused = table.allocate_restored::<Other>(id, Other);
        assert_eq!(refused.err(), Some(RestoreAllocationError::OtherType));
        assert_eq!(table.page_count(), 1);
    }
}
