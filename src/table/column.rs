//! Typed columns: where the memos of one query are.
//!
//! A query owns a [`Column<M>`] of its own type of memo, and a column is addressed by the position of a struct slot that a
//! [`SlotGuard`] carries. Nothing in the column is erased: a memo is read, published, replaced and taken as the `M` it is, so there is
//! no type to recover and none to check. What has to act on every column of a struct (tearing down a struct, saying what a memo holds) is
//! done by the ingredient of each query of the struct, which [`StructColumns`] knows by index and the storage reaches by it.
//!
//! A column is a directory per struct ingredient that the query is of, keyed by the number of a page among the pages of that
//! ingredient ([`StructColumns::next_local`]), so a column costs memory for the pages of the structs it has memos in, and no other.

use std::marker::PhantomData;

use crate::sync::Arc;
use crate::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use crate::table::memo::Memo;
use crate::table::{PAGE_LEN, SlotIndex};
use crate::wishing_tree::{Dead, Entry, Lane, Once, Pool};
use crate::{Id, IngredientIndex};
use std::sync::OnceLock;

/// The brand of the pool of the memos of one query: its slots are named by the entries of the pages of its column, and by nothing else.
pub struct Memos<M>(PhantomData<fn() -> M>);

/// How many memos the pool of a query can hold, and how many a chunk of it has: a query that runs for a few structs makes one small chunk.
pub(crate) const MEMOS: usize = 1 << 28;
pub(crate) const MEMO_CHUNK: usize = 64;

/// The memos of one query, each in a slot of its own: a memo is written once, where it is dealt, and read by reference until the pool is
/// swept, which needs the pool exclusively.
pub(crate) type MemoPool<M> = Pool<Once<Box<M>>, Memos<M>, MEMOS, 1, MEMO_CHUNK>;

/// What a thread has been dealt of a pool of memos: the slots it publishes its memos to, which are its own until it gives them back.
#[doc(hidden)]
pub type MemoLane<M> = Lane<Once<Box<M>>, Memos<M>, MEMOS, 1, MEMO_CHUNK>;

/// Where a page names the memo of a slot.
type MemoEntry<M> = Entry<Once<Box<M>>, Memos<M>, MEMOS, 1>;

/// The slot of a memo that a page named and no longer does, which readers of the column may still borrow: it is buried in the pool of the
/// column ([`Column::bury`]) and dropped when the pool is swept, or given back whole to the one that holds the column exclusively
/// ([`Column::reclaim`]).
pub(crate) type Displaced<M> = Dead<Once<Box<M>>, Memos<M>, MEMOS, 1>;

/// The position of a struct slot in the columns: what the page of the slot says (which ingredient it is of, and its number among
/// the pages of that ingredient), and the slot within the page.
///
/// Two words, of which the first holds both numbers of the page, so that a guard is passed and returned in registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct SlotPos {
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
        IngredientIndex::from_stored(self.ingredient_number())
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
/// It says, as its type, which struct ingredient the slot is of: `One<T>` for the slot of a `T`, which the table checked when it made
/// the guard, `Many` for one of a set of structs, and [`Erased`] for one that nothing says. A column reads only the guards of the
/// shape of its structs, so what it finds is the slot of a struct it has memos for, with nothing compared on the way.
#[doc(hidden)]
pub struct SlotGuard<'db, Sh = Erased> {
    pos: SlotPos,
    db: Held<'db, Sh>,
}

impl<Sh> Clone for SlotGuard<'_, Sh> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<Sh> Copy for SlotGuard<'_, Sh> {}

impl<Sh> std::fmt::Debug for SlotGuard<'_, Sh> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlotGuard").field("pos", &self.pos).finish()
    }
}

impl<'db, Sh> SlotGuard<'db, Sh> {
    pub(super) fn new(pos: SlotPos) -> Self {
        Self {
            pos,
            db: PhantomData,
        }
    }
}

/// What a guard holds of its lifetime and its shape: the borrow, and the shape as a type that is not stored.
type Held<'db, Sh> = PhantomData<(&'db (), fn() -> Sh)>;

/// The shape of a guard that says nothing of which struct its slot is of.
#[doc(hidden)]
pub struct Erased;

/// The shape of the slot of a `T`, one struct ingredient: the type is what says which, as one storage has one ingredient of a type.
#[doc(hidden)]
pub struct One<T>(PhantomData<fn() -> T>);

/// The shape of a slot of any of a set of struct ingredients (the variants of a supertype).
#[doc(hidden)]
pub struct Many;

/// A shape of struct slots, and how a column of memos is laid out for it.
#[doc(hidden)]
pub trait Shape: 'static {
    /// What a column of this shape finds its pages by.
    type Dirs<M: Memo>: Send + Sync;

    /// The directories of a column for the struct ingredients `structs`.
    ///
    /// # Panics
    ///
    /// If the shape is of one struct and these are not one.
    fn dirs<M: Memo>(structs: &[IngredientIndex]) -> Self::Dirs<M>;

    /// The struct ingredient that `tag` is of, among `structs`, which are in the order of the leaves of the query's struct: the one of a
    /// shape of one struct, and the leaf that the arm of the tag says for a shape of many.
    fn owner(structs: &[IngredientIndex], tag: Id<Self>) -> Option<IngredientIndex>
    where
        Self: Sized;

    /// The directory of the struct ingredient that `pos` is of, if the column has one: for a guard that says nothing of it.
    fn dir<M: Memo>(dirs: &Self::Dirs<M>, pos: SlotPos) -> Option<&Dir<M>>;

    /// The directory for a guard of this shape.
    fn typed_dir<M: Memo>(dirs: &Self::Dirs<M>, pos: SlotPos) -> &Dir<M>;

    /// A guard of this shape as one of the shape of many: the slot is held, whichever of the struct ingredients it is of.
    fn many(guard: SlotGuard<'_, Self>) -> SlotGuard<'_, Many>
    where
        Self: Sized;

    /// Whether a slot of the type `slot` is one that this shape is of. A shape of many says no: what it is of is for the kinds that
    /// make it up to say.
    fn holds_slot_type(slot: std::any::TypeId) -> bool;
}

/// The directory of a column of one struct ingredient.
#[doc(hidden)]
pub struct OneDir<M: Memo> {
    ingredient: IngredientIndex,
    dir: Dir<M>,
}

impl<T: 'static> Shape for One<T> {
    type Dirs<M: Memo> = OneDir<M>;

    #[inline(always)]
    fn holds_slot_type(slot: std::any::TypeId) -> bool {
        slot == std::any::TypeId::of::<T>()
    }

    #[inline(always)]
    fn many(guard: SlotGuard<'_, Self>) -> SlotGuard<'_, Many> {
        SlotGuard::new(guard.pos)
    }

    #[inline(always)]
    fn owner(structs: &[IngredientIndex], _tag: Id<Self>) -> Option<IngredientIndex> {
        // A query of one struct has the one, which `dirs` said is so.
        structs.first().copied()
    }

    fn dirs<M: Memo>(structs: &[IngredientIndex]) -> OneDir<M> {
        let [ingredient] = *structs else {
            panic!("a query of the slots of one type is of one struct ingredient, not {structs:?}")
        };
        OneDir {
            ingredient,
            dir: Dir::default(),
        }
    }

    fn dir<M: Memo>(dirs: &OneDir<M>, pos: SlotPos) -> Option<&Dir<M>> {
        (dirs.ingredient.as_u32() == pos.ingredient_number()).then_some(&dirs.dir)
    }

    #[inline(always)]
    fn typed_dir<M: Memo>(dirs: &OneDir<M>, _: SlotPos) -> &Dir<M> {
        &dirs.dir
    }
}

impl Shape for Many {
    type Dirs<M: Memo> = Box<[(IngredientIndex, Dir<M>)]>;

    #[inline(always)]
    fn many(guard: SlotGuard<'_, Self>) -> SlotGuard<'_, Many> {
        guard
    }

    fn holds_slot_type(_: std::any::TypeId) -> bool {
        false
    }

    #[inline(always)]
    fn owner(structs: &[IngredientIndex], tag: Id<Self>) -> Option<IngredientIndex> {
        // The arm of a tag that this storage made is a leaf of the query's struct, which has as many leaves as it has structs.
        structs.get(tag.arm().leaf()).copied()
    }

    fn dirs<M: Memo>(structs: &[IngredientIndex]) -> Self::Dirs<M> {
        structs.iter().map(|&s| (s, Dir::default())).collect()
    }

    fn dir<M: Memo>(dirs: &Self::Dirs<M>, pos: SlotPos) -> Option<&Dir<M>> {
        dirs.iter()
            .find(|(s, _)| s.as_u32() == pos.ingredient_number())
            .map(|(_, dir)| dir)
    }

    #[inline(always)]
    fn typed_dir<M: Memo>(dirs: &Self::Dirs<M>, pos: SlotPos) -> &Dir<M> {
        match Self::dir(dirs, pos) {
            Some(dir) => dir,
            None => not_of_a_struct(pos),
        }
    }
}

#[cold]
#[inline(never)]
fn not_of_a_struct(pos: SlotPos) -> ! {
    panic!(
        "a query has no memos in the struct {:?}: it was made for other structs",
        pos.ingredient()
    )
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

/// What an eviction policy keeps of the slots of one page, where the slots are: the page of the memos of a struct ingredient holds it, so
/// that what a hit finds of a slot and what it keeps of it are in the same place, found by the same page.
#[doc(hidden)]
pub struct PageVisits {
    /// Two bits for each slot: the words of a policy that has them. Only the policy that keeps something has the room.
    #[cfg(feature = "salsa_unstable")]
    words: [AtomicU64; VISIT_WORDS],
    /// One word more, for what the policy keeps of the page and not of a slot.
    #[cfg(feature = "salsa_unstable")]
    page: AtomicU64,
}

/// How many words of bits a page of slots has, at 32 slots to a word.
#[cfg(feature = "salsa_unstable")]
pub(crate) const VISIT_WORDS: usize = PAGE_LEN / 32;

impl PageVisits {
    /// A page that has seen no slot.
    pub(crate) const fn new() -> Self {
        Self {
            #[cfg(feature = "salsa_unstable")]
            words: [const { AtomicU64::new(0) }; VISIT_WORDS],
            #[cfg(feature = "salsa_unstable")]
            page: AtomicU64::new(0),
        }
    }

    /// The word of the bits of the slots from `32 * at`: a mask is the range.
    #[cfg(feature = "salsa_unstable")]
    #[inline(always)]
    pub(crate) fn word(&self, at: usize) -> &AtomicU64 {
        &self.words[at & (VISIT_WORDS - 1)]
    }

    /// The word the policy keeps of the page.
    #[cfg(feature = "salsa_unstable")]
    #[inline(always)]
    pub(crate) fn page(&self) -> &AtomicU64 {
        &self.page
    }
}

impl Default for PageVisits {
    fn default() -> Self {
        Self::new()
    }
}

/// A column page: the memos of the slots of one page of a struct ingredient.
struct ColumnPage<M: Memo> {
    /// The memo of each slot, as the word of its slot in the pool of the column: nothing, or a memo that was published.
    entries: [MemoEntry<M>; PAGE_LEN],
    /// The claim of each slot: who is computing the memo of the slot, if anyone. A separate array, so that a read of a memo does not
    /// share its cache lines with the cells of claims, which only a query that is run or verified takes.
    claims: [ClaimCell; PAGE_LEN],
    /// What an eviction policy keeps of the slots.
    visits: PageVisits,
}

/// The word that says whether a query is claimed at one slot, and by whom. It is a word and nothing more here: what its bits are is
/// for the one that makes claims ([`crate::function::ClaimGuard`]), which is the only one that reads or writes it, and only while it
/// holds the lock of the shard that the key of the claim is in.
#[derive(Default)]
pub(crate) struct ClaimCell(AtomicU64);

impl ClaimCell {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    /// The word of the cell.
    #[inline(always)]
    pub(crate) fn word(&self) -> &AtomicU64 {
        &self.0
    }
}

impl<M: Memo> ColumnPage<M> {
    fn new() -> Box<Self> {
        Box::new(Self {
            entries: [const { MemoEntry::<M>::empty() }; PAGE_LEN],
            claims: [const { ClaimCell::new() }; PAGE_LEN],
            visits: PageVisits::new(),
        })
    }

    #[inline(always)]
    fn entry(&self, slot: SlotIndex) -> &MemoEntry<M> {
        slot.entry_of(&self.entries)
    }

    #[inline(always)]
    fn claim(&self, slot: SlotIndex) -> &ClaimCell {
        slot.entry_of(&self.claims)
    }
}

/// The pages of the column that are of one struct ingredient, by the number of the page among that ingredient's pages.
///
/// A page is made when the first memo of it is, and so are the pages before it, which are empty: a read is of a page that is
/// there or of none, and finds it by its number alone.
pub struct Dir<M: Memo> {
    pages: boxcar::Vec<Box<ColumnPage<M>>>,
}

impl<M: Memo> Default for Dir<M> {
    fn default() -> Self {
        Self {
            pages: boxcar::Vec::new(),
        }
    }
}

impl<M: Memo> Dir<M> {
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

/// A guarded slot, and the page of its memos that it is in: what [`Column::page_of`] finds.
pub(crate) struct SlotPage<'db, M: Memo> {
    page: &'db ColumnPage<M>,
    /// The pool the memos of the page are in.
    pool: &'db MemoPool<M>,
    slot: SlotIndex,
}

impl<M: Memo> Clone for SlotPage<'_, M> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Memo> Copy for SlotPage<'_, M> {}

impl<'db, M: Memo> SlotPage<'db, M> {
    /// The memo at the slot, if one was published: borrowed from the pool, which drops it only when it is swept, and the sweep needs the
    /// pool exclusively, which the borrow `'db` of the column excludes.
    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&'db M> {
        self.page
            .entry(self.slot)
            .get(self.pool)
            .map(|memo| &**memo)
    }

    /// What a policy keeps of the slots of the page.
    #[inline(always)]
    pub(crate) fn visits(&self) -> &'db PageVisits {
        &self.page.visits
    }
}

/// The memos of one query, as the type they are, for the slots of structs of the shape `Sh`.
pub(crate) struct Column<M: Memo, Sh: Shape> {
    dirs: Sh::Dirs<M>,
    /// Where the memos are: a page names a memo by the slot it is in.
    pool: MemoPool<M>,
}

impl<M: Memo, Sh: Shape> Column<M, Sh> {
    /// The column of the memos of a query that is of the structs `structs`.
    ///
    /// # Panics
    ///
    /// If the shape is of one struct and `structs` are not one.
    pub(crate) fn new(structs: impl IntoIterator<Item = IngredientIndex>) -> Self {
        let mut structs: Vec<IngredientIndex> = structs.into_iter().collect();
        structs.sort_unstable();
        structs.dedup();
        Self {
            dirs: Sh::dirs(&structs),
            pool: Pool::new(),
        }
    }

    /// The directory for a slot that no type says the struct of: none if the query is not of it.
    #[inline(always)]
    fn dir_of(&self, pos: SlotPos) -> Option<&Dir<M>> {
        Sh::dir(&self.dirs, pos)
    }

    /// The memo at the guarded slot, if one was published.
    #[inline(always)]
    pub(crate) fn get<'db>(&'db self, guard: &SlotGuard<'db, Sh>) -> Option<&'db M> {
        self.page_if_made(guard)?.get()
    }

    /// The cell of the claim of the query at the guarded slot: the page is made if there is none, as a publication would make it.
    ///
    /// The guard is what says that the struct is live, so there is one cell for each key that can be claimed, and none for a key of
    /// a struct that is gone.
    pub(crate) fn claim_cell<'db>(&'db self, guard: &SlotGuard<'db, Sh>) -> &'db ClaimCell {
        let dir = Sh::typed_dir(&self.dirs, guard.pos);
        let page = match dir.page(guard.pos.local()) {
            Some(page) => page,
            None => dir.page_or_create(guard.pos),
        };
        page.claim(guard.pos.slot)
    }

    /// The guarded slot in its page if the page exists, which it does when a memo was published at the slot: what a read finds first.
    #[inline(always)]
    pub(crate) fn page_if_made<'db>(
        &'db self,
        guard: &SlotGuard<'db, Sh>,
    ) -> Option<SlotPage<'db, M>> {
        let page = Sh::typed_dir(&self.dirs, guard.pos).page(guard.pos.local())?;
        Some(SlotPage {
            page,
            pool: &self.pool,
            slot: guard.pos.slot,
        })
    }

    /// The guarded slot in its page, found once for everything a read of the slot takes from it: the memo, and what a policy keeps. The
    /// page is made if there is none, as a publication would make it.
    #[inline(always)]
    pub(crate) fn page_of<'db>(&'db self, guard: &SlotGuard<'db, Sh>) -> SlotPage<'db, M> {
        let dir = Sh::typed_dir(&self.dirs, guard.pos);
        let page = match dir.page(guard.pos.local()) {
            Some(page) => page,
            None => dir.page_or_create(guard.pos),
        };
        SlotPage {
            page,
            pool: &self.pool,
            slot: guard.pos.slot,
        }
    }

    /// What a policy keeps of the page of a slot it was told of, if the query is of the struct there and has a page.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn visits_at(&self, pos: SlotPos) -> Option<&PageVisits> {
        Some(&self.dir_of(pos)?.page(pos.local())?.visits)
    }

    /// Publish a memo at the guarded slot, and say the memo it displaced, which readers may still borrow. What is given back is the memo
    /// as it is in its slot, which is the one published even if another names a newer memo at once. The pool has no slot for it when it
    /// is full, and then nothing is published and the memo is given back.
    pub(super) fn publish<'db>(
        &'db self,
        guard: &SlotGuard<'db, Sh>,
        memo: Box<M>,
        lane: &mut MemoLane<M>,
    ) -> Result<(&'db M, Option<Displaced<M>>), Box<M>> {
        let dir = Sh::typed_dir(&self.dirs, guard.pos);
        let page = match dir.page(guard.pos.local()) {
            Some(page) => page,
            None => dir.page_or_create(guard.pos),
        };
        let Ok(grant) = lane.grant(&self.pool) else {
            return Err(memo);
        };
        let (held, placed) = grant.place_ref(memo);
        let old = page.entry(guard.pos.slot).name(held);
        Ok((&**placed, old))
    }

    /// Publish a memo at a slot that nothing else holds, and give back the slot of the memo it displaced, or the memo if the pool is full.
    #[cfg(feature = "persistence")]
    pub(crate) fn replace(
        &self,
        guard: &mut SlotGuardMut<'_>,
        memo: Box<M>,
    ) -> Result<Option<Displaced<M>>, Box<M>> {
        let dir = self
            .dir_of(guard.pos)
            .unwrap_or_else(|| not_of_a_struct(guard.pos));
        let page = match dir.page(guard.pos.local()) {
            Some(page) => page,
            None => dir.page_or_create(guard.pos),
        };
        let Ok(grant) = self.pool.grant() else {
            return Err(memo);
        };
        Ok(page.entry(guard.pos.slot).name(grant.place(memo)))
    }

    /// The memo at a slot of a struct that nothing says, if the query is of it and one was published: the guard is compared with the
    /// structs of the column, as a guard of its own shape needs no compare.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn get_checked<'db>(&'db self, guard: &SlotGuard<'db, Erased>) -> Option<&'db M> {
        let page = self.dir_of(guard.pos)?.page(guard.pos.local())?;
        page.entry(guard.pos.slot)
            .get(&self.pool)
            .map(|memo| &**memo)
    }

    /// Makes a slot that nothing else holds name no memo, and gives the slot of the memo it named, if it named one.
    pub(crate) fn take(&self, guard: &mut SlotGuardMut<'_>) -> Option<Displaced<M>> {
        let page = self.dir_of(guard.pos)?.page(guard.pos.local())?;
        page.entry(guard.pos.slot).take()
    }

    /// Gives what a lane was dealt back to the pool, for a thread that is done.
    pub(crate) fn release(&self, lane: &mut MemoLane<M>) {
        lane.release(&self.pool);
    }

    /// The pool the memos are in, for what buries or reads a displaced memo where the column is not at hand.
    #[inline(always)]
    pub(crate) fn pool(&self) -> &MemoPool<M> {
        &self.pool
    }

    /// Call `f` on the memo of a slot that nothing else holds. The column is borrowed exclusively, so no reader of the memo is alive.
    pub(crate) fn map<R>(
        &mut self,
        guard: &mut SlotGuardMut<'_>,
        f: impl FnOnce(&mut M) -> R,
    ) -> Option<R> {
        let word = {
            let page = self.dir_of(guard.pos)?.page(guard.pos.local())?;
            page.entry(guard.pos.slot).word()?
        };
        let memo = self.pool.tend().into_mut_at(word)?;
        Some(f(memo))
    }

    /// The memo of a displaced slot as the box it was made as, which is the one that holds it from here on: the slot is dealt again.
    #[cfg(any(test, feature = "persistence"))]
    pub(crate) fn reclaim(&mut self, dead: Displaced<M>) -> Option<Box<M>> {
        self.pool
            .tend()
            .reclaim_with(dead, |[cell]| cell.take())
            .flatten()
    }

    /// Drops the memos that were buried, each by `give_back`, which gives back what the memo owns in other pools and drops it, and says how
    /// many there were. The column is borrowed exclusively, as the readers of what is dropped borrow it.
    pub(crate) fn sweep(&mut self, give_back: impl FnMut(Box<M>)) -> usize {
        self.pool.tend().sweep_with(give_back)
    }
}

/// What a struct ingredient knows of its memos: the columns of the queries that are of it, and how many pages it has had, which
/// is what numbers them among its own. Its pages hold a share of it, and which one is shared is what says whose slot a page holds
/// a struct ingredient of this storage and not another with the same index.
pub struct StructColumns {
    shared: Arc<Shared>,
}

struct Shared {
    next_local: AtomicU32,
    queries: OnceLock<Box<[IngredientIndex<crate::zalsa::Function>]>>,
}

impl Default for StructColumns {
    /// Every one is its own, an empty one too.
    fn default() -> Self {
        Self {
            shared: Arc::new(Shared {
                next_local: AtomicU32::new(0),
                queries: OnceLock::new(),
            }),
        }
    }
}

impl StructColumns {
    /// The queries of the struct, which are given once, when the storage is made: the registrar that gathered them is the only one that
    /// has them to give, and it gives them as it ends, before there is a storage to have pages. What a second giving would be is not
    /// asked: the first one stands.
    pub(crate) fn freeze(&self, queries: Vec<IngredientIndex<crate::zalsa::Function>>) {
        self.shared
            .queries
            .get_or_init(|| queries.into_boxed_slice());
    }

    pub(crate) fn shared(&self) -> Self {
        Self {
            shared: self.shared.clone(),
        }
    }

    /// The number of the next page among the pages of the struct.
    pub(super) fn next_local(&self) -> u32 {
        self.shared.next_local.fetch_add(1, Ordering::Relaxed)
    }

    /// The queries that have memos in the slots of the struct, in the order they were registered.
    pub(crate) fn queries(&self) -> &[IngredientIndex<crate::zalsa::Function>] {
        self.shared.queries.get().map_or(&[], |queries| &**queries)
    }

    /// Whether `query` has memos in the slots of the struct.
    #[cfg(feature = "persistence")]
    pub(crate) fn has_query(&self, query: IngredientIndex<crate::zalsa::Function>) -> bool {
        self.queries().contains(&query)
    }

    /// The query that `index` is, if it has memos in the slots of the struct: the queries were given by the functions themselves, so the
    /// one that is found is a function, which the number alone does not say.
    #[cfg(feature = "persistence")]
    pub(crate) fn query_at(
        &self,
        index: IngredientIndex,
    ) -> Option<IngredientIndex<crate::zalsa::Function>> {
        self.queries()
            .iter()
            .copied()
            .find(|query| query.erase() == index)
    }

    /// Discard the memos of the slot of `id` that nothing else holds, in the order of the queries: what each made is removed, and it is
    /// dropped. If what is done for one panics, the memos of the queries after it are dropped while unwinding, and none is left in the slot
    /// for a reuse that is not going to find it so.
    pub(crate) fn discard_slot<Db: crate::Database>(
        &self,
        zalsa: &crate::zalsa::Zalsa<Db>,
        guard: &mut SlotGuardMut<'_>,
        id: crate::Id,
    ) {
        let mut rest = Remaining {
            zalsa,
            guard,
            queries: self.queries(),
        };
        while let Some((&query, after)) = rest.queries.split_first() {
            rest.queries = after;
            zalsa
                .ingredient_at_function(query)
                .discard_memo(zalsa, rest.guard, Some(id));
        }
    }

    /// The memory usage of each memo of the guarded slot.
    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn memory_usage_of_slot<Db: crate::Database>(
        &self,
        zalsa: &crate::zalsa::Zalsa<Db>,
        guard: &SlotGuard<'_, Erased>,
    ) -> Vec<crate::database::MemoInfo> {
        self.queries()
            .iter()
            .filter_map(|&query| {
                zalsa
                    .ingredient_at_function(query)
                    .memo_memory_usage(guard, zalsa.reading())
            })
            .collect()
    }
}

/// The queries of a slot that are yet to be discarded: dropped, they discard the rest without running anything, so that a panic in what
/// is done for one leaves no memo of the slot behind.
struct Remaining<'a, 'g, 'p, Db: crate::Database> {
    zalsa: &'a crate::zalsa::Zalsa<Db>,
    guard: &'g mut SlotGuardMut<'p>,
    queries: &'a [IngredientIndex<crate::zalsa::Function>],
}

impl<Db: crate::Database> Drop for Remaining<'_, '_, '_, Db> {
    fn drop(&mut self) {
        for &query in self.queries {
            self.zalsa
                .ingredient_at_function(query)
                .discard_memo(self.zalsa, self.guard, None);
        }
    }
}

/// What the memo of a query that was taken out of a slot made: the keys of the tracked structs, which are removed when the slot is
/// discarded, or the memo forgotten. It is owned, so that the memo is dropped, as the type it is, where its type is known.
#[doc(hidden)]
#[cfg(feature = "persistence")]
#[derive(Default)]
pub struct StaleOutputs(smallvec::SmallVec<[crate::DatabaseKeyIndex; 2]>);

#[cfg(feature = "persistence")]
impl StaleOutputs {
    /// What a memo made, as its header says.
    pub(crate) fn new(made: impl Iterator<Item = crate::DatabaseKeyIndex>) -> Self {
        Self(made.collect())
    }

    /// Removes what the memo of `executor` made, as [`MemoHeader::remove_outputs`](crate::function::MemoHeader) does.
    pub(crate) fn remove<Db: crate::Database>(
        &self,
        zalsa: &crate::zalsa::Zalsa<Db>,
        executor: crate::DatabaseKeyIndex,
    ) {
        for key in &self.0 {
            key.delete_stale_struct(zalsa, executor);
        }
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
        type Db = crate::DatabaseImpl<crate::storage_layout::Empty>;
        fn give_back(&mut self, _pools: &crate::reading::Pools<Self::Db>) {}
        #[cfg(feature = "persistence")]
        fn vacant() -> Box<Self> {
            unimplemented!("a memo of a test")
        }
        #[cfg(feature = "salsa_unstable")]
        fn memory_usage(&self, _reading: crate::reading::Reading<'_, Self::Db>) -> MemoInfo {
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
        crate::in_execution(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let column = Column::<Probe, One<Probe>>::new([IngredientIndex::new(1)]);
            let (a, b) = (
                SlotGuard::new(pos(1, 0, 5)),
                SlotGuard::new(pos(1, 40, 127)),
            );
            assert!(column.get(&a).is_none());
            // A page far from the first is made with the cells between, and a read of a page that has none is empty.
            assert_eq!(
                column
                    .publish(&b, probe(2, &drops), &mut MemoLane::default())
                    .ok()
                    .unwrap()
                    .0
                    .value,
                2
            );
            assert!(column.get(&a).is_none());
            let (first, displaced) = column
                .publish(&a, probe(1, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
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
        });
    }

    /// A memo that a publication displaced is still there for whoever borrowed it, is dropped when the column is swept and not before, and
    /// is given to the function of its class once.
    #[test]
    fn a_displaced_memo_is_buried_and_dropped_at_the_sweep() {
        crate::in_execution(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let mut column = Column::<Probe, One<Probe>>::new([IngredientIndex::new(1)]);
            let guard = SlotGuard::new(pos(1, 2, 3));
            column
                .publish(&guard, probe(1, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
            let (new, displaced) = column
                .publish(&guard, probe(2, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
            assert_eq!(new.value, 2);
            let displaced = displaced.expect("the first was displaced");
            let [cell] = column.pool().cells_of_dead(&displaced).unwrap();
            assert_eq!(cell.get().map(|m| m.value), Some(1));
            column.pool().bury_dead(displaced);
            assert_eq!(drops.load(Ordering::Relaxed), 0, "a reader may hold it");
            let mut given = Vec::new();
            assert_eq!(column.sweep(|memo| given.push(memo.value)), 1);
            assert_eq!(given, [1]);
            assert_eq!(column.sweep(|_| unreachable!("nothing is dead")), 0);
            // What `give_back` dropped is dropped: the function of the class is the memo's last owner.
            assert_eq!(drops.load(Ordering::Relaxed), 1);
            assert_eq!(column.get(&guard).map(|m| m.value), Some(2));
        });
    }

    /// A memo that is taken out of a slot by one that holds the column exclusively is the box it was made as, and changed in place by the
    /// one that holds it so.
    #[test]
    fn an_exclusive_column_changes_a_memo_in_place_and_takes_it_out_whole() {
        crate::in_execution(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let mut column = Column::<Probe, One<Probe>>::new([IngredientIndex::new(1)]);
            let guard = SlotGuard::new(pos(1, 2, 3));
            column
                .publish(&guard, probe(1, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
            let mut exclusive = SlotGuardMut::new(pos(1, 2, 3));
            assert_eq!(
                column.map(&mut exclusive, |m| std::mem::replace(&mut m.value, 7)),
                Some(1)
            );
            assert_eq!(column.get(&guard).map(|m| m.value), Some(7));
            let dead = column.take(&mut exclusive).expect("one was there");
            assert!(column.get(&guard).is_none());
            assert!(column.take(&mut exclusive).is_none());
            assert_eq!(column.map(&mut exclusive, |m| m.value), None);
            let memo = column.reclaim(dead).expect("the slot was intact");
            assert_eq!(memo.value, 7);
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            drop(memo);
            assert_eq!(drops.load(Ordering::Relaxed), 1);
            // Its slot is dealt again.
            column
                .publish(&guard, probe(8, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
            assert_eq!(column.get(&guard).map(|m| m.value), Some(8));
        });
    }

    #[test]
    fn a_column_of_an_enum_has_a_directory_for_each_struct_and_tears_down() {
        crate::in_execution(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let column =
                Column::<Probe, Many>::new([IngredientIndex::new(2), IngredientIndex::new(1)]);
            let (one, two) = (SlotGuard::new(pos(1, 0, 0)), SlotGuard::new(pos(2, 0, 0)));
            column
                .publish(&one, probe(10, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
            column
                .publish(&two, probe(20, &drops), &mut MemoLane::default())
                .ok()
                .unwrap();
            assert_eq!(column.get(&one).map(|m| m.value), Some(10));
            assert_eq!(column.get(&two).map(|m| m.value), Some(20));

            let mut exclusive = SlotGuardMut::new(pos(2, 0, 0));
            let dead = column.take(&mut exclusive);
            assert!(dead.is_some());
            assert!(column.take(&mut exclusive).is_none());
            assert_eq!(drops.load(Ordering::Relaxed), 0);
            column.pool().bury_dead(dead.unwrap());
            drop(column);
            assert_eq!(
                drops.load(Ordering::Relaxed),
                2,
                "a column frees what it holds, buried or not"
            );
        });
    }

    #[test]
    fn pages_of_a_struct_are_numbered_and_each_list_is_its_own() {
        crate::in_execution(|| {
            let (a, b) = (StructColumns::default(), StructColumns::default());
            assert_eq!(
                (a.next_local(), a.shared().next_local(), a.next_local()),
                (0, 1, 2)
            );
            assert_eq!(b.next_local(), 0);
            assert!(a.queries().is_empty());
        });
    }
}
