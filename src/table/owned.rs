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

/// The page number and the slot number of an id. The index of an id is below `u32::MAX`, so its page is below `2^25`, which the three levels
/// of the pages (`3 * BITS` bits) hold without any page being named by two ids.
#[inline(always)]
fn locate(id: Id) -> (usize, usize) {
    let index = id.index() as usize;
    (index >> super::PAGE_LEN_BITS, index & super::PAGE_LEN_MASK)
}

/// What no tag of these pages comes to: a tag is made as its slot is allocated, and a slot is never taken out of its page.
#[cold]
#[inline(never)]
fn tag_names_no_slot() -> ! {
    unreachable!("a tag of a page names a slot that was allocated in it")
}

const BITS: usize = 9;
const FAN: usize = 1 << BITS;
const MASK: usize = FAN - 1;

type Level<X> = [OnceLock<Box<X>>; FAN];

fn new_level<X>() -> Box<Level<X>> {
    Box::new(std::array::from_fn(|_| OnceLock::new()))
}

struct Leaf<T> {
    /// The pages themselves, and not boxes of them: a lookup follows one pointer less.
    next: [OnceLock<OwnedPage<T>>; FAN],
}

/// The slots of one page, each written once.
pub(crate) struct OwnedPage<T> {
    slots: Box<[OnceLock<T>; PAGE_LEN]>,
    /// The ingredient and the number among its struct's pages that the table's header of this page has: what a guard of a slot of
    /// the page is made from, so that holding a slot of the ingredient's pages does not look in the table's too.
    ingredient: IngredientIndex,
    local: u32,
}

impl<T> OwnedPage<T> {
    fn new(ingredient: IngredientIndex, local: u32) -> Self {
        Self {
            // Collected on the heap, and then given its length as a type, so that a page of large slots is not built on the stack. The
            // length is `PAGE_LEN`, so the fallback (the same page, built in place) is not taken.
            slots: (0..PAGE_LEN)
                .map(|_| OnceLock::new())
                .collect::<Box<[_]>>()
                .try_into()
                .unwrap_or_else(|_| Box::new(std::array::from_fn(|_| OnceLock::new()))),
            ingredient,
            local,
        }
    }
}

/// The pages below this number are found in two steps, and the rest in three: the numbers are the table's, which every ingredient's
/// pages share, and a table that has more than this many pages has more than 33 million slots.
const NEAR: usize = FAN * FAN;

/// How many of the first pages are found without a level between: 1024 pages are 131072 slots, and the cells are 16 KiB.
const FLAT: usize = 1024;

/// The pages that are past [`NEAR`]: the same, a level up.
type Far<T> = [OnceLock<Box<Level<Leaf<T>>>>; FAR_FAN];
const FAR_FAN: usize = 1 << (25 - 2 * BITS);

/// The pages of one ingredient, by the page number of the table that they are the pages of.
pub(crate) struct OwnedPages<T> {
    /// The first pages, one cell each: an id of the first `FLAT` pages is found in one step.
    flat: Box<[OnceLock<Box<OwnedPage<T>>>; FLAT]>,
    near: Box<Level<Leaf<T>>>,
    far: OnceLock<Box<Far<T>>>,
}

impl<T: Slot> Default for OwnedPages<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Slot> OwnedPages<T> {
    pub(crate) fn new() -> Self {
        Self {
            flat: Box::new(std::array::from_fn(|_| OnceLock::new())),
            near: new_level(),
            far: OnceLock::new(),
        }
    }

    #[inline(always)]
    fn page(&self, page: usize) -> Option<&OwnedPage<T>> {
        if page < FLAT {
            self.flat[page].get().map(|boxed| &**boxed)
        } else if page < NEAR {
            let leaf = self.near[page >> BITS].get()?;
            leaf.next[page & MASK].get()
        } else {
            self.far_page(page)
        }
    }

    #[cold]
    #[inline(never)]
    fn far_page(&self, page: usize) -> Option<&OwnedPage<T>> {
        let far = self.far.get()?;
        let near = far[(page >> (2 * BITS)) % FAR_FAN].get()?;
        let leaf = near[(page >> BITS) & MASK].get()?;
        leaf.next[page & MASK].get()
    }

    fn page_or_insert(
        &self,
        page: usize,
        ingredient: IngredientIndex,
        local: u32,
    ) -> &OwnedPage<T> {
        if page < FLAT {
            return self.flat[page].get_or_init(|| Box::new(OwnedPage::new(ingredient, local)));
        }
        let level = if page < NEAR {
            &*self.near
        } else {
            let far = self
                .far
                .get_or_init(|| Box::new(std::array::from_fn(|_| OnceLock::new())));
            &**far[(page >> (2 * BITS)) % FAR_FAN].get_or_init(new_level)
        };
        let leaf = level[(page >> BITS) & MASK].get_or_init(|| {
            Box::new(Leaf {
                next: std::array::from_fn(|_| OnceLock::new()),
            })
        });
        leaf.next[page & MASK].get_or_init(|| OwnedPage::new(ingredient, local))
    }

    fn page_mut(&mut self, page: usize) -> Option<&mut OwnedPage<T>> {
        if page < FLAT {
            return self.flat[page].get_mut().map(|boxed| &mut **boxed);
        }
        let level = if page < NEAR {
            &mut *self.near
        } else {
            let far = self.far.get_mut()?;
            &mut **far[(page >> (2 * BITS)) % FAR_FAN].get_mut()?
        };
        let leaf = level[(page >> BITS) & MASK].get_mut()?;
        leaf.next[page & MASK].get_mut()
    }

    /// The initialized slot that `id` names, if this ingredient has it.
    #[inline(always)]
    pub(crate) fn get(&self, id: Id) -> Option<&T> {
        let (page, slot) = locate(id);
        self.page(page)?.slots[slot].get()
    }

    /// The slot `id` names, with `id` as that of a slot of this ingredient: the page that has the slot is what says so.
    #[inline(always)]
    pub(crate) fn get_tagged(&self, id: Id) -> Option<(Id<One<T>>, &T)> {
        let (page, slot) = locate(id);
        let page = self.page(page)?;
        let value = page.slots[slot].get()?;
        Some((id.of_owned(page), value))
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

    /// The slot that `tag` names: a tag is made only as its slot is allocated in these pages, so the slot is there, and is not looked for
    /// by anything but the page that holds it.
    #[inline(always)]
    pub(crate) fn at(&self, tag: Id<One<T>>) -> &T {
        match self.get(tag.erase()) {
            Some(slot) => slot,
            None => tag_names_no_slot(),
        }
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
        let (page, slot) = locate(id);
        self.page_mut(page)?.slots[slot].get_mut()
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
        let near = self.near.iter().enumerate();
        let far = self.far.get().into_iter().flat_map(|far| {
            far.iter().enumerate().flat_map(|(i, level)| {
                level.get().into_iter().flat_map(move |level| {
                    level
                        .iter()
                        .enumerate()
                        .map(move |(j, leaf)| ((i << BITS) | j, leaf))
                })
            })
        });
        let tree = near.chain(far).flat_map(|(j, leaf)| {
            leaf.get().into_iter().flat_map(move |leaf| {
                leaf.next
                    .iter()
                    .enumerate()
                    .filter_map(move |(k, page)| Some(((j << BITS) | k, page.get()?)))
            })
        });
        let flat = self
            .flat
            .iter()
            .enumerate()
            .filter_map(|(number, page)| Some((number, &**page.get()?)));
        flat.chain(tree).flat_map(|(number, page)| {
            page.slots.iter().enumerate().filter_map(move |(s, slot)| {
                let slot = slot.get()?;
                let id = make_id(PageIndex::existing(number), SlotIndex::masked(s));
                Some((id.of_owned(page), slot))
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
        (header.meta.slot_type_id == TypeId::of::<T>()
            && slot.0 < header.allocated.load(std::sync::atomic::Ordering::Acquire) as usize)
            .then(|| SlotGuard::new(header.pos(slot)))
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

    /// A writer of a page of `T` slots of `ingredient` that is not full, if one is up for grabs, and a new page's if not.
    #[cold]
    #[inline(never)]
    pub(crate) fn fetch_or_push_owned_writer<T: Slot>(
        &self,
        ingredient: IngredientIndex,
        columns: impl FnOnce() -> StructColumns,
    ) -> PageWriter {
        self.take_non_full_page(ingredient)
            .unwrap_or_else(|| self.push_owned_writer(ingredient, columns(), OwnedMeta::of::<T>()))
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
    pub(crate) fn allocate_owned<'p, T: Slot, V>(
        &self,
        pages: &'p OwnedPages<T>,
        writer: &mut PageWriter,
        value: V,
    ) -> Result<(Id<One<T>>, &'p T), V>
    where
        V: FnOnce(Id<One<T>>) -> T,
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
        let id = id.of_owned(page);
        let slot = cell.get_or_init(|| value(id));
        header
            .allocated
            .store((index + 1) as u32, std::sync::atomic::Ordering::Release);
        Ok((id, slot))
    }

    /// Restore a saved slot into the owned pages of `ingredient`: as `allocate_restored`, for a page that the ingredient owns.
    #[cfg(feature = "persistence")]
    pub(crate) fn allocate_restored_owned<'p, T: Slot>(
        &mut self,
        pages: &'p OwnedPages<T>,
        ingredient: IngredientIndex,
        id: Id,
        value: impl FnOnce(Id<One<T>>) -> T,
    ) -> Result<(Id<One<T>>, &'p T), RestoreAllocationError> {
        let page_idx = PageIndex::restored(id).ok_or(RestoreAllocationError::OutOfRange)?;
        let header = self
            .pages
            .get(page_idx.0)
            .ok_or(RestoreAllocationError::OutOfRange)?;
        if header.meta.slot_type_id != TypeId::of::<T>() || header.ingredient != ingredient {
            return Err(RestoreAllocationError::OtherType);
        }
        // `&mut self` makes this the unique writer to the page, which is what a writer of it says.
        let mut writer = PageWriter { page: page_idx };
        self.allocate_owned(pages, &mut writer, value)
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Probe(usize);

    impl Slot for Probe {
        fn id_struct_type_id() -> TypeId {
            TypeId::of::<Self>()
        }
    }

    /// Pages in the flat cells, in the first level of the tree, and in the far levels are each found by their number, are absent
    /// where none was put, and are visited in the order of their ids.
    #[test]
    fn pages_are_found_in_every_region() {
        let numbers = [
            0,
            1,
            FLAT - 1,
            FLAT,
            5000,
            NEAR - 1,
            NEAR,
            3 * NEAR + 7,
            super::super::MAX_PAGES - 1,
        ];
        let mut pages = OwnedPages::<Probe>::new();
        let ingredient = IngredientIndex::new(0);
        for &number in &numbers {
            let page = pages.page_or_insert(number, ingredient, 0);
            page.slots[3].get_or_init(|| Probe(number));
        }
        let id_of = |number: usize, slot: usize| {
            make_id(PageIndex::existing(number), SlotIndex::masked(slot))
        };
        for &number in &numbers {
            assert_eq!(pages.get(id_of(number, 3)).map(|it| it.0), Some(number));
            assert!(pages.get(id_of(number, 4)).is_none(), "slot not written");
            assert!(pages.get_guarded(id_of(number, 3)).is_some());
        }
        for absent in [2, FLAT + 1, NEAR - 2, NEAR + 1, 2 * NEAR] {
            assert!(pages.get(id_of(absent, 3)).is_none(), "page {absent}");
        }
        for &number in &numbers {
            pages.get_mut(id_of(number, 3)).unwrap().0 += 1;
        }
        let seen: Vec<usize> = pages.iter().map(|(_, slot)| slot.0).collect();
        let expected: Vec<usize> = numbers.iter().map(|n| n + 1).collect();
        assert_eq!(seen, expected);
    }
}
