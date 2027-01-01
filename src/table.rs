#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
use crate::Database;
use std::any::{Any, TypeId};

use rustc_hash::FxHashMap;

use crate::sync::Mutex;
use crate::sync::atomic::{AtomicU32, Ordering};
use crate::table::column::Shape;
#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
use crate::table::column::SlotGuard;
use crate::table::column::{SlotGuardMut, SlotPos, StructColumns};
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

pub(crate) const PAGE_LEN_BITS: usize = 7;
const PAGE_LEN_MASK: usize = PAGE_LEN - 1;
pub(crate) const PAGE_LEN: usize = 1 << PAGE_LEN_BITS;
const _: () = assert!(PAGE_LEN <= u32::MAX as usize);
const MAX_PAGES: usize = Id::MAX_USIZE / PAGE_LEN;

/// What a holder of the memos of one slot is: while it is held, no reference to a memo of the slot [`Self::slot`] is
/// live, and none can be made, except through the holder. That is a fact of a protocol, and not of the types of the
/// memos: the write lock of the slot of a tracked struct, or the staleness of an interned value under the lock of its
/// shard (it was not read in this revision, and no one can read it until the lock is released).
///
/// So it is implemented only by a type that is made after the checks of such a protocol, and by nothing else; the
/// implementation is the place that says which. [`Table::exclusive_memos`] is what it is for: it needs no other
/// argument, because the table and the list of types come from the page of the slot.
pub(crate) trait SlotExclusion {
    /// The shape of the slot whose memos are held.
    type Shape: Shape;

    /// The slot whose memos are held.
    fn slot(&self) -> Id<Self::Shape>;
}

#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
/// What is held while nothing writes any slot's contents: no query executes and no slot is reused, so the contents of every slot may be
/// read without taking the lock of the slot. It is implemented by the proofs of that and by nothing else.
pub(crate) trait Quiescent {}

/// What is held while nothing else reads or writes any slot's contents: the exclusive borrow of the table that the slots are in, so the
/// contents of a slot may be changed without taking its lock. It is implemented by the proofs of that and by nothing else.
#[cfg(feature = "persistence")]
pub(crate) trait Exclusive {}

pub struct Table {
    pages: boxcar::Vec<Page>,
    /// Map from ingredient to non-full pages that are up for grabs
    non_full_pages: Mutex<FxHashMap<IngredientIndex, Vec<PageWriter>>>,
}

/// A struct's slot: the type of the slots of an ingredient's pages. Each ingredient keeps its own slots (see [`owned::OwnedPages`]), and the
/// table has the header of each page.
pub trait Slot: Any + Send + Sync {
    /// The type of the ID struct of the ingredient whose slots these are, that is, the struct that wraps `salsa::Id` and carries the name of
    /// the ingredient: what a slot says of its own struct, so that a page answers it without a map from ingredients to types.
    fn id_struct_type_id() -> TypeId;
}

struct Page {
    /// The ingredient for elements on this page.
    ingredient: IngredientIndex,

    /// Number of elements of `data` that are initialized.
    allocated: AtomicU32,

    /// What is known of the slots of this page without their type; the slots are in the pages of the ingredient.
    meta: owned::OwnedMeta,

    /// The columns of the queries of this page's ingredient, and what makes this page's number among its pages: which one this
    /// is says whose page it is. Only what saves, restores and inspects reads it: the ingredient has the columns for everything else.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    columns: StructColumns,

    /// The number of this page among the pages of its ingredient, which is how the columns find it.
    local: u32,
}

impl Page {
    fn slot_type_id(&self) -> TypeId {
        self.meta.slot_type_id
    }

    fn type_name(&self) -> &'static str {
        (self.meta.type_name)()
    }

    fn id_struct_type_id(&self) -> TypeId {
        (self.meta.id_struct_type_id)()
    }
}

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
        let page = id.slot_index() as usize / PAGE_LEN;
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
    pub fn ingredient_index<K: Shape>(&self, id: Id<K>) -> IngredientIndex {
        self.page_of(id).ingredient
    }

    /// The page that `id` names, which a handle of this table has. A process has one storage, so an id this storage made always names a
    /// page; one that names none was made up (a number read back from outside), and the plain door says so ([`foreign_handle`]).
    #[inline]
    fn page_of<K: Shape>(&self, id: Id<K>) -> &Page {
        match self.pages.get(split_id(id).0.0) {
            Some(page) => page,
            None => foreign_handle(self, id.erase(), None),
        }
    }

    /// The position of the slot `id` names, if there is a page for it: for a policy that finds what it kept of a slot it was told of,
    /// which may not be there any more. Whether the slot was initialized is not asked: what is kept is in the page of its memos, which
    /// is there or is not whatever the slot is.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn pos_of<K: Shape>(&self, id: Id<K>) -> Option<SlotPos> {
        let (page, slot) = split_id(id);
        Some(self.pages.get(page.0)?.pos(slot))
    }

    /// Find an initialized slot's ingredient without trusting a serialized ID.
    /// Generation validation remains the ingredient's responsibility.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn initialized_ingredient_index(&self, id: Id) -> Option<IngredientIndex> {
        if id.slot_index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        (slot.0 < page.allocated.load(Ordering::Acquire) as usize).then_some(page.ingredient)
    }

    /// `id` as a slot of this table, the owner of its page, and the columns of the queries of the owner's slots, if `id` is an initialized slot of
    /// this table: the one door that a number from outside (a saved memo's key, an id a caller names) goes through, which is checked here and
    /// never again.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn initialized_owner(
        &self,
        id: Id,
    ) -> Option<(Id<column::Many>, IngredientIndex, &StructColumns)> {
        let (slot, page) = self.initialized_page(id)?;
        Some((slot, page.ingredient, &page.columns))
    }

    /// [`Self::initialized_owner`] without the columns, which only a state that is saved or restored has.
    #[cfg(feature = "salsa_unstable")]
    #[inline]
    pub(crate) fn initialized_slot(&self, id: Id) -> Option<(Id<column::Many>, IngredientIndex)> {
        let (slot, page) = self.initialized_page(id)?;
        Some((slot, page.ingredient))
    }

    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    #[inline]
    fn initialized_page(&self, id: Id) -> Option<(Id<column::Many>, &Page)> {
        if id.slot_index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        (slot.0 < page.allocated.load(Ordering::Acquire) as usize).then(|| (id.of_kind(), page))
    }

    /// The type of the ID struct of the page of `id`, which a handle of this table has (see [`Self::page_of`]).
    #[inline]
    pub(crate) fn id_struct_type_id<K: Shape>(&self, id: Id<K>) -> TypeId {
        self.page_of(id).id_struct_type_id()
    }

    /// The type of the slots of the page of `id`, if `id` is an initialized slot of this table: what an id that was not made by this
    /// table's storage may not be.
    #[inline]
    pub(crate) fn initialized_slot_type(&self, id: Id) -> Option<TypeId> {
        if id.slot_index() as usize / PAGE_LEN >= MAX_PAGES {
            return None;
        }
        let (page, slot) = split_id(id);
        let page = self.pages.get(page.0)?;
        (slot.0 < page.allocated.load(Ordering::Acquire) as usize).then(|| page.slot_type_id())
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

    /// The guard of the slot `id` names, without validating or locking it. The inspection keeps the slot alive, without
    /// reuse or deletion, for its storage borrow.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn inspected_guard<'storage, Db: Database, K: Shape>(
        inspection: &crate::zalsa::MemoInspection<'storage, Db>,
        id: Id<K>,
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
    pub(crate) fn inspected_columns<'storage, Db: Database, K: Shape>(
        inspection: &crate::zalsa::MemoInspection<'storage, Db>,
        id: Id<K>,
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
    pub(crate) fn ingredient_and_guard_mut<K: Shape>(
        &mut self,
        id: Id<K>,
    ) -> (IngredientIndex, SlotGuardMut<'_>) {
        let page = self.page_of(id);
        (page.ingredient, SlotGuardMut::new(page.pos(split_id(id).1)))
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

impl Page {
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
            #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
            columns,
            allocated: AtomicU32::new(0),
            meta,
        }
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
}

/// The plain door's one failure: an id that names no slot of the type that was asked for in this table. An id that this table made, asked
/// for as the type of the struct it was made for, always names one, so it is an id that was made up (a process has one storage, so it
/// is not one of another database): the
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
    panic!("`{id:?}` {reason}: it was not made by this storage")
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
pub fn split_id<K>(id: Id<K>) -> (PageIndex, SlotIndex) {
    let index = id.slot_index() as usize;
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

        let pages = owned::OwnedPages::<Probe>::new();
        let mut table = Table::default();
        let refused = table.allocate_restored_owned(
            &pages,
            IngredientIndex::new(0),
            Id::from_bits(u64::from(u32::MAX)),
            |_| Probe(0),
        );
        assert_eq!(refused.err(), Some(RestoreAllocationError::OutOfRange));
        assert_eq!(table.page_count(), 0);
    }

    /// A saved slot is written in a page that the saved state said it had, and a slot of a page it did not say is refused, with no
    /// page made for it: there is no hole to fill.
    #[cfg(feature = "persistence")]
    #[test]
    fn a_saved_slot_in_a_page_that_was_not_made_is_refused_and_no_page_is_pushed() {
        let pages = owned::OwnedPages::<Probe>::new();
        let mut table = Table::default();
        let columns = StructColumns::default();
        let ingredient = IngredientIndex::new(0);
        table.push_restored_owned_page(ingredient, &columns, owned::OwnedMeta::of::<Probe>());
        // The first id of the second page: there is one page.
        let second = Id::from_bits(PAGE_LEN as u64 + 1);
        let refused = table.allocate_restored_owned(&pages, ingredient, second, |_| Probe(0));
        assert_eq!(refused.err(), Some(RestoreAllocationError::OutOfRange));
        assert_eq!(table.page_count(), 1);
        assert!(
            table
                .allocate_restored_owned(&pages, ingredient, Id::from_bits(1), |_| Probe(0))
                .is_ok()
        );
        assert_eq!(table.page_owner(0), Some(ingredient));
        assert_eq!(table.page_owner(1), None);
    }

    /// An id that a page made for the slot it allocated is of that slot's type, and is the same id.
    #[test]
    fn an_allocated_id_is_of_the_type_of_its_page() {
        let table = Table::default();
        let pages = owned::OwnedPages::<Probe>::new();
        let mut writer = table.push_owned_writer(
            IngredientIndex::new(0),
            StructColumns::default().shared(),
            owned::OwnedMeta::of::<Probe>(),
        );
        let page = writer.page;
        let (id, _): (Id<column::One<Probe>>, _) = table
            .allocate_owned(&pages, &mut writer, |_| Probe(0))
            .ok()
            .expect("a fresh page has room");
        assert_eq!(split_id(id.erase()).0, page);
        assert_eq!(id.erase().index(), 0);
    }

    /// The slots that the iteration visits are those of the ingredient's pages, and their ids are the ones the allocation gave.
    #[test]
    fn iteration_yields_the_typed_ids_that_allocation_gave() {
        let table = Table::default();
        let (pages, others) = (
            owned::OwnedPages::<Probe>::new(),
            owned::OwnedPages::<Other>::new(),
        );
        let ingredient = IngredientIndex::new(0);
        let mut writer = table.push_owned_writer(
            ingredient,
            StructColumns::default().shared(),
            owned::OwnedMeta::of::<Probe>(),
        );
        let mut other = table.push_owned_writer(
            ingredient,
            StructColumns::default().shared(),
            owned::OwnedMeta::of::<Other>(),
        );
        let mut made = Vec::new();
        for n in 0..3 {
            let (id, _) = table
                .allocate_owned(&pages, &mut writer, |_| Probe(n))
                .ok()
                .expect("a fresh page has room");
            made.push(id);
        }
        table
            .allocate_owned(&others, &mut other, |_| Other)
            .ok()
            .expect("a fresh page has room");
        let seen: Vec<_> = pages.iter().map(|(id, slot)| (id, slot.0)).collect();
        assert_eq!(seen, made.iter().copied().zip(0..3).collect::<Vec<_>>());
        assert_eq!(others.iter().count(), 1);
    }

    /// A saved state that puts a slot of one type in a page of another is an error of the state, and nothing is written to the page.
    #[cfg(feature = "persistence")]
    #[test]
    fn a_saved_slot_in_a_page_of_another_type_is_refused() {
        let (pages, others) = (
            owned::OwnedPages::<Probe>::new(),
            owned::OwnedPages::<Other>::new(),
        );
        let mut table = Table::default();
        let id = Id::from_bits(1);
        let columns = StructColumns::default();
        let ingredient = IngredientIndex::new(0);
        table.push_restored_owned_page(ingredient, &columns, owned::OwnedMeta::of::<Probe>());
        assert!(
            table
                .allocate_restored_owned(&pages, ingredient, id, |_| Probe(0))
                .is_ok()
        );
        let refused = table.allocate_restored_owned(&others, ingredient, id, |_| Other);
        assert_eq!(refused.err(), Some(RestoreAllocationError::OtherType));
        assert_eq!(table.page_count(), 1);
    }

    struct Probe(u32);
    struct Other;

    impl Slot for Probe {
        fn id_struct_type_id() -> TypeId {
            TypeId::of::<Self>()
        }
    }

    impl Slot for Other {
        fn id_struct_type_id() -> TypeId {
            TypeId::of::<Self>()
        }
    }
}
