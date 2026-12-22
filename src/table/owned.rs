//! Pages whose slots the ingredient owns, typed: no cast, no vtable, no uninitialized memory.
//!
//! The table keeps the header of such a page (its owner, its columns, how many of its slots are allocated), so that what has only an id
//! (the memos of a slot, a save) still finds the owner; the slots are in the ingredient's [`OwnedPages`], found by the page number
//! of the id in three levels of 512, the way the table finds a page. A page number that the ingredient has no page for is absent, and
//! that is how an id of another ingredient is refused: there is no owner to compare, and no type to check.

use std::any::TypeId;
use std::sync::OnceLock;

#[cfg(feature = "persistence")]
use super::RestoreAllocationError;
use super::{
    PAGE_LEN, Page, PageIndex, PageWriter, Slot, SlotIndex, Table, foreign_handle, make_id,
    split_id,
};
use crate::table::column::{One, SlotGuard, StructColumns};
use crate::{Id, IngredientIndex};

/// What a page header says of slots that are not in the table.
#[derive(Clone, Copy)]
pub(crate) struct OwnedMeta {
    pub(super) type_name: fn() -> &'static str,
    pub(super) slot_type_id: TypeId,
    pub(super) id_struct_type_id: fn() -> TypeId,
}

impl OwnedMeta {
    pub(crate) fn of<T: Slot>() -> Self {
        Self {
            type_name: std::any::type_name::<T>,
            slot_type_id: TypeId::of::<T>(),
            id_struct_type_id: T::id_struct_type_id,
        }
    }
}

const BITS: usize = 9;
const FAN: usize = 1 << BITS;
const MASK: usize = FAN - 1;

type Level<X> = [OnceLock<Box<X>>; FAN];

fn new_level<X>() -> Box<Level<X>> {
    Box::new(std::array::from_fn(|_| OnceLock::new()))
}

struct Mid<T> {
    next: Level<Leaf<T>>,
}

struct Leaf<T> {
    next: Level<OwnedPage<T>>,
}

/// The slots of one page, each written once.
pub(crate) struct OwnedPage<T> {
    slots: Box<[OnceLock<T>]>,
    /// The ingredient and the number among its struct's pages that the table's header of this page has: what a guard of a slot of
    /// the page is made from, so that holding a slot of the ingredient's pages does not look in the table's too.
    ingredient: IngredientIndex,
    local: u32,
}

impl<T> OwnedPage<T> {
    fn new(ingredient: IngredientIndex, local: u32) -> Self {
        Self {
            slots: (0..PAGE_LEN).map(|_| OnceLock::new()).collect(),
            ingredient,
            local,
        }
    }
}

/// The pages of one ingredient, by the page number of the table that they are the pages of.
pub(crate) struct OwnedPages<T> {
    top: Box<Level<Mid<T>>>,
}

impl<T: Slot> Default for OwnedPages<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Slot> OwnedPages<T> {
    pub(crate) fn new() -> Self {
        Self { top: new_level() }
    }

    fn page(&self, page: usize) -> Option<&OwnedPage<T>> {
        let mid = self.top[(page >> (2 * BITS)) & MASK].get()?;
        let leaf = mid.next[(page >> BITS) & MASK].get()?;
        Some(&**leaf.next[page & MASK].get()?)
    }

    fn page_or_insert(
        &self,
        page: usize,
        ingredient: IngredientIndex,
        local: u32,
    ) -> &OwnedPage<T> {
        let mid = self.top[(page >> (2 * BITS)) & MASK].get_or_init(|| {
            Box::new(Mid {
                next: std::array::from_fn(|_| OnceLock::new()),
            })
        });
        let leaf = mid.next[(page >> BITS) & MASK].get_or_init(|| {
            Box::new(Leaf {
                next: std::array::from_fn(|_| OnceLock::new()),
            })
        });
        leaf.next[page & MASK].get_or_init(|| Box::new(OwnedPage::new(ingredient, local)))
    }

    fn page_mut(&mut self, page: usize) -> Option<&mut OwnedPage<T>> {
        let mid = self.top[(page >> (2 * BITS)) & MASK].get_mut()?;
        let leaf = mid.next[(page >> BITS) & MASK].get_mut()?;
        Some(&mut **leaf.next[page & MASK].get_mut()?)
    }

    /// The initialized slot that `id` names, if this ingredient has it.
    #[inline]
    pub(crate) fn get(&self, id: Id) -> Option<&T> {
        // An id that no page can have (a saved or foreign one) is no slot of this ingredient.
        if id.index() as usize / PAGE_LEN >= super::MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        self.page(page.0)?.slots.get(slot.0)?.get()
    }

    /// The slot `id` names, and the guard of it, in one look: what the page has is what a guard of its slot is made from.
    #[inline]
    pub(crate) fn get_guarded(&self, id: Id) -> Option<(&T, SlotGuard<'_, One<T>>)> {
        if id.index() as usize / PAGE_LEN >= super::MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.page(page.0)?;
        let value = page.slots.get(slot.0)?.get()?;
        Some((
            value,
            SlotGuard::new(super::column::SlotPos::new(
                page.ingredient,
                page.local,
                slot,
            )),
        ))
    }

    /// As [`Self::get`], for a handle that this storage made: the table says what is wrong with one that it did not.
    #[inline]
    pub(crate) fn get_or_foreign(&self, table: &Table, id: Id) -> &T {
        match self.get(id) {
            Some(slot) => slot,
            None => foreign_handle(
                table,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            ),
        }
    }

    /// The slot, to change: the exclusive borrow of the pages is the only access to them.
    #[inline]
    pub(crate) fn get_mut(&mut self, id: Id) -> Option<&mut T> {
        if id.index() as usize / PAGE_LEN >= super::MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        self.page_mut(page.0)?.slots.get_mut(slot.0)?.get_mut()
    }

    /// As [`Self::get_mut`], for a handle that this storage made.
    #[inline]
    pub(crate) fn get_mut_or_foreign(&mut self, table: &Table, id: Id) -> &mut T {
        match self.get_mut(id) {
            Some(slot) => slot,
            None => foreign_handle(
                table,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            ),
        }
    }

    /// The initialized slots, in the order of their ids.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (Id<One<T>>, &T)> + '_ {
        self.top.iter().enumerate().flat_map(|(i, mid)| {
            mid.get().into_iter().flat_map(move |mid| {
                mid.next.iter().enumerate().flat_map(move |(j, leaf)| {
                    leaf.get().into_iter().flat_map(move |leaf| {
                        leaf.next.iter().enumerate().flat_map(move |(k, page)| {
                            let number = (i << (2 * BITS)) | (j << BITS) | k;
                            page.get().into_iter().flat_map(move |page| {
                                page.slots.iter().enumerate().filter_map(move |(s, slot)| {
                                    let slot = slot.get()?;
                                    let id =
                                        make_id(PageIndex::existing(number), SlotIndex::masked(s));
                                    Some((id.of_owned(page), slot))
                                })
                            })
                        })
                    })
                })
            })
        })
    }
}

impl Table {
    /// The guard of the slot `id` names, if it is an initialized slot of an owned page of slots of type `T`: the header is all that a
    /// guard is made from, so the ingredient's pages are not looked at.
    #[inline]
    pub(crate) fn owned_guard_if_of<T: Slot>(&self, id: Id) -> Option<SlotGuard<'_, One<T>>> {
        // An `Id` is below `Id::MAX_U32`, so its page is below `MAX_PAGES` and there is no bound to check beyond the pages there are.
        let (page, slot) = split_id(id);
        let header = self.pages.get(page.0)?;
        match &header.store {
            super::Store::Owned(meta)
                if meta.slot_type_id == TypeId::of::<T>()
                    && slot.0
                        < header.allocated.load(std::sync::atomic::Ordering::Acquire) as usize =>
            {
                Some(SlotGuard::new(header.pos(slot)))
            }
            _ => None,
        }
    }

    /// As [`Self::owned_guard_if_of`], for a handle that this storage made.
    #[inline]
    pub(crate) fn owned_guard<T: Slot>(&self, id: Id) -> SlotGuard<'_, One<T>> {
        match self.owned_guard_if_of::<T>(id) {
            Some(guard) => guard,
            None => foreign_handle(
                self,
                id,
                Some((TypeId::of::<T>(), std::any::type_name::<T>())),
            ),
        }
    }

    /// Pushes the header of a page whose slots the ingredient owns, and the right to write it.
    #[inline]
    pub(crate) fn push_owned_writer(
        &self,
        ingredient: IngredientIndex,
        columns: StructColumns,
        meta: OwnedMeta,
    ) -> PageWriter {
        PageWriter {
            page: PageIndex::pushed(self.pages.push(Page::new_owned(ingredient, columns, meta))),
        }
    }

    /// Puts `value` in the next slot of the page that `writer` is the writer of, if it has one: the value is given back when the page is
    /// full. The slot is written in `pages`, and then counted in the header, which is what readers of the header go by.
    #[inline]
    pub(crate) fn allocate_owned<'db, T: Slot, V>(
        &'db self,
        pages: &'db OwnedPages<T>,
        writer: &mut PageWriter,
        value: V,
    ) -> Result<(Id<One<T>>, &'db T), V>
    where
        V: FnOnce(Id) -> T,
    {
        let Some(header) = self.pages.get(writer.page.0) else {
            return Err(value);
        };
        let index = header.allocated.load(std::sync::atomic::Ordering::Acquire) as usize;
        if index >= PAGE_LEN {
            return Err(value);
        }
        let id = make_id(writer.page, SlotIndex::new(index));
        let page = pages.page_or_insert(writer.page.0, header.ingredient, header.local);
        let Some(cell) = page.slots.get(index) else {
            return Err(value);
        };
        let slot = cell.get_or_init(|| value(id));
        header
            .allocated
            .store((index + 1) as u32, std::sync::atomic::Ordering::Release);
        Ok((id.of_owned(page), slot))
    }

    /// Restore a saved slot into the owned pages of `ingredient`: as `allocate_restored`, for a page that the ingredient owns.
    #[cfg(feature = "persistence")]
    pub(crate) fn allocate_restored_owned<T: Slot>(
        &mut self,
        pages: &OwnedPages<T>,
        ingredient: IngredientIndex,
        id: Id,
        value: T,
    ) -> Result<Id<One<T>>, RestoreAllocationError> {
        let page_idx = PageIndex::restored(id).ok_or(RestoreAllocationError::OutOfRange)?;
        let header = self
            .pages
            .get(page_idx.0)
            .ok_or(RestoreAllocationError::OutOfRange)?;
        match &header.store {
            super::Store::Owned(meta)
                if meta.slot_type_id == TypeId::of::<T>() && header.ingredient == ingredient => {}
            _ => return Err(RestoreAllocationError::OtherType),
        }
        // `&mut self` makes this the unique writer to the page, which is what a writer of it says.
        let mut writer = PageWriter { page: page_idx };
        self.allocate_owned(pages, &mut writer, |_| value)
            .map(|(id, _)| id)
            .map_err(|_| RestoreAllocationError::Full)
    }

    /// Pushes an empty owned page for `ingredient`: restore makes the pages that a saved state says it had before it writes a slot.
    #[cfg(feature = "persistence")]
    pub(crate) fn push_restored_owned_page(
        &self,
        ingredient: IngredientIndex,
        columns: &StructColumns,
        meta: OwnedMeta,
    ) {
        self.push_owned_writer(ingredient, columns.shared(), meta);
    }
}

/// Where a struct ingredient's slots are, as the allocation of one thread sees it: the table's erased pages, or the ingredient's own.
pub(crate) trait Placement<'db, T: Slot>: Copy {
    /// The header of a new page and its writer.
    fn push(
        self,
        table: &'db Table,
        ingredient: IngredientIndex,
        columns: StructColumns,
    ) -> PageWriter;

    /// A writer of a page that is not full, if one is up for grabs, and a new one if not.
    fn fetch(
        self,
        table: &'db Table,
        ingredient: IngredientIndex,
        columns: impl FnOnce() -> StructColumns,
    ) -> PageWriter;

    /// Put `value` in the next slot of the page of `writer`.
    fn place<V: FnOnce(Id) -> T>(
        self,
        table: &'db Table,
        writer: &mut PageWriter,
        value: V,
    ) -> Result<(Id<One<T>>, &'db T), V>;
}

/// The slots are in the table.
#[derive(Clone, Copy)]
pub(crate) struct InTable;

impl<'db, T: Slot> Placement<'db, T> for InTable {
    fn push(
        self,
        table: &'db Table,
        ingredient: IngredientIndex,
        columns: StructColumns,
    ) -> PageWriter {
        table.push_writer::<T>(ingredient, columns)
    }

    fn fetch(
        self,
        table: &'db Table,
        ingredient: IngredientIndex,
        columns: impl FnOnce() -> StructColumns,
    ) -> PageWriter {
        table.fetch_or_push_writer::<T>(ingredient, columns)
    }

    #[inline]
    fn place<V: FnOnce(Id) -> T>(
        self,
        table: &'db Table,
        writer: &mut PageWriter,
        value: V,
    ) -> Result<(Id<One<T>>, &'db T), V> {
        table.allocate(writer, value)
    }
}

impl<'db, T: Slot> Placement<'db, T> for &'db OwnedPages<T> {
    fn push(
        self,
        table: &'db Table,
        ingredient: IngredientIndex,
        columns: StructColumns,
    ) -> PageWriter {
        table.push_owned_writer(ingredient, columns, OwnedMeta::of::<T>())
    }

    fn fetch(
        self,
        table: &'db Table,
        ingredient: IngredientIndex,
        columns: impl FnOnce() -> StructColumns,
    ) -> PageWriter {
        table
            .take_non_full_page(ingredient)
            .unwrap_or_else(|| table.push_owned_writer(ingredient, columns(), OwnedMeta::of::<T>()))
    }

    #[inline]
    fn place<V: FnOnce(Id) -> T>(
        self,
        table: &'db Table,
        writer: &mut PageWriter,
        value: V,
    ) -> Result<(Id<One<T>>, &'db T), V> {
        table.allocate_owned(self, writer, value)
    }
}
