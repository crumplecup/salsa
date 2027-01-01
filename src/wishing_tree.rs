//! Slots that are hung out ready, and taken by tag: storage for lists of small `Copy` items (the edges of a query) that needs no `unsafe`,
//! no lock and no allocation where a list is made.
//!
//! The memory is made once, as one array of slots of one size ([`Pool`]). What a thread is given is a [`Tag`] of one slot, and the proofs
//! are in the types, so that nothing is checked where a list is written or read:
//!
//! - **The class is a type.** The cell, the number of slots and the length of each are the type parameters of the pool and of every tag
//!   it makes, so a tag of one class is not a tag of another, and an index is below the number of slots because the type says so (it is
//!   masked, which the compiler sees through: there is no range check).
//! - **A tag is made in one place, from a proof of disjointness.** Inside [`core`] (the only code that can write `Tag { .. }`) a tag comes from
//!   exactly three things: a range of the reserve that one `fetch_add` handed to one caller (the reserve is written by nobody while threads
//!   run, and the adds hand out disjoint ranges), a range of the open chunk that one `fetch_add` handed to one caller (the same), a chunk that
//!   the caller made itself, and a [`Word`] that its holder gave up in exchange ([`Pool::take_from`], for cells that a new list
//!   overwrites): the place that keeps the word is shown exclusively, and made to forget it, so it gives the slot once. Nothing else can
//!   make a tag, and a `Tag` is not `Clone`, so there is one of each slot.
//! - **A tag is owned.** Whoever holds it is the only one that can write the slot it names. A list is written by the [`Grant`] that holds
//!   the slot (and the cells it found there), and a grant that is dropped gives its slot back; a grant that is filled is then a [`Stored`], which is read by reference (`&Stored` cannot be retired) and given back by value ([`Lane::retire`]),
//!   which is the whole of the protocol for the slot being free.
//! - **A length is bounded by its type.** [`Len`] is at most the slot's length, and what reads a list is `take(len)` of the slot: no
//!   slice index, no assert.
//! - **A lane is a thread's, and no thread waits for another.** A [`Lane`] holds only the tags that its thread has been dealt (it does not
//!   borrow the pool, which is shown to each call, so a lane can live in a thread's handle beside the storage that owns the pool), so a grant is
//!   a pop of a vector, and a slot that the thread gives back is kept by its lane. A lane takes more from the pool only when it has none,
//!   with one `fetch_add` for a batch, and what it cannot hold goes to an append-only vector that only the exclusive phase reads. A slot
//!   given back by a thread that does not deal it again is dealt again after the next [`Pool::sweep`], which is the exclusive phase's:
//!   what threads share while they run is a counter, a cursor, and appends, and none of them has a step that waits for another thread.
//!   (A pool is *spent* for a thread when nothing is left that is not in another thread's custody: [`Full`] is a value, not a wait.)
//!
//! - **Custody is a type.** What a thread is making or reading is [`Held`], which is not `Send`: a list (or a future that holds one across
//!   an `.await`) cannot move to another thread by accident. The ways out are gates, each a function that consumes the state it leaves:
//!   [`Held::into_word`] gives a [`Word`] (a number that can be read and cannot be given back), and [`Entry::name`] names the list in an
//!   entry and hands back the one it displaced as a [`Dead`], which is buried where a reader may still hold it and swept where none can.
//!
//! A list that a place has no room for a tag of is kept as a [`Word`], one number (the slot, and the length), and is read by
//! [`Pool::list_at`], which makes no tag: it is a slice of the cells, so a list in a pool is read as a list anywhere else is.
//!
//! The only failure is that the pool is spent ([`Full`]), at the grant, which is where a caller can do something about it.

#![forbid(unsafe_code)]

use std::marker::PhantomData;

pub use self::core::{Dead, Grant, Pool, Tag, Tending, Written};

/// What a slot is made of: an item that is kept as atomic words, so that a slot that is shared can be written by whoever holds its tag
/// and read by whoever holds a reference to what was stored, with no `unsafe`. On the targets we run on a relaxed load or store of a word
/// is a plain `mov`; the list is published by whatever hands the [`Stored`] to its readers (the install of the memo that holds it).
pub trait Cell: Sync + Sized {
    type Item: Copy;

    /// A cell that holds nothing yet.
    fn vacant() -> Self;

    fn load(&self) -> Self::Item;

    fn store(&self, item: Self::Item);

    /// Back to what [`vacant`](Self::vacant) is, for a cell that nothing else can reach.
    fn clear(&mut self) {
        *self = Self::vacant();
    }
}

/// Cells that a new list overwrites, whatever the last one left in them: the atomic words, which have nothing to drop. A slot of these
/// can go back to the lanes by a shared reference to the pool ([`Lane::retire`]). A slot of cells that are not (a write-once cell holds a
/// value that is dropped) goes back only by being buried ([`Pool::bury_dead`]) and swept ([`Pool::sweep_with`]), which takes the pool
/// exclusively: nothing reads it then.
pub trait Overwrite: Cell {}

/// The storage and the ways slots are dealt, and the only code that makes a [`Tag`]: what is outside this module can hold and move tags
/// and cannot make one. Every operation is total, and none waits for another thread: a step is a load, a `fetch_add`, an append to a
/// lock-free vector, or one compare-and-swap that is tried again only when another thread has changed what it looked at.
///
/// **A slot is in one of three conditions, and the condition is a type.** [`Vacant`]: nothing is in the slot, or what is in it is
/// overwritten by the next write (a cell of [`Overwrite`]), so a write to it needs nothing emptied first. [`Written`]: a list or a value was
/// written, and the slot is named or about to be. [`Buried`]: no place names it, a reader that had it before may still read it, and it is
/// emptied at the next tend. Each exchange between them is a function in this module, and is the only way to get the next condition:
/// a grant makes a slot `Written` ([`Grant::into_tag`]), an overwritable `Written` slot is `Vacant` again by being given back
/// ([`Tag::vacated`]), a slot is `Buried` by being buried, and **the only way from `Buried` to `Vacant` is [`Tending::empty_slot`]**, which
/// takes the pool exclusively and runs the emptying of the cells in the same step, so that no slot that is dealt holds a value that
/// was not dropped or handed to its class.
mod core {
    use std::marker::PhantomData;
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};

    use super::Cell;

    /// The condition of a slot that nothing is in, or that the next write overwrites: a slot that is dealt is in it.
    pub struct Vacant;

    /// The condition of a slot that was written: its list or value is named, or is about to be.
    pub struct Written;

    /// The condition of a slot that no place names and that a reader may still read: it is emptied at the tend.
    pub struct Buried;

    /// An index of a slot in a condition, below `SLOTS` because the type says so.
    struct Index<const SLOTS: usize, S>(u32, PhantomData<fn() -> S>);

    impl<const SLOTS: usize, S> Clone for Index<SLOTS, S> {
        fn clone(&self) -> Self {
            *self
        }
    }

    impl<const SLOTS: usize, S> Copy for Index<SLOTS, S> {}

    impl<const SLOTS: usize, S> Index<SLOTS, S> {
        /// The number of slots is a power of two that fits an index, so that the mask is the range.
        const OK: () = assert!(
            SLOTS.is_power_of_two() && SLOTS <= 1 << 31,
            "the number of slots must be a power of two, and at most 2^31"
        );

        /// The index `at`, if it is below the number of slots: the one check, made where a run, a list or a word gives one up. The
        /// condition is the caller's to say, and each caller is a place that knows it (see the uses).
        fn new(at: u32) -> Option<Self> {
            let () = Self::OK;
            ((at as usize) < SLOTS).then_some(Self(at, PhantomData))
        }

        #[inline(always)]
        fn get(self) -> usize {
            let () = Self::OK;
            self.0 as usize & (SLOTS - 1)
        }

        /// The same slot in another condition: private, and called only by the exchanges that make that condition true.
        fn becomes<T>(self) -> Index<SLOTS, T> {
            Index(self.0, PhantomData)
        }
    }

    impl<const SLOTS: usize> Index<SLOTS, Vacant> {
        /// The slot `offset` of chunk `chunk`, if there is such a slot: a slot of a chunk that was just made is empty.
        fn of_chunk(chunk: usize, offset: usize, slots_in_chunk: usize) -> Option<Self> {
            let at = chunk.checked_mul(slots_in_chunk)?.checked_add(offset)?;
            Self::new(u32::try_from(at).ok()?)
        }
    }

    /// The right to one slot, which is the slot: not `Clone`, so there is one of it, and it is a value that is moved to where the slot is
    /// written, and moved again to where the slot is given back. Made only in this module. Its condition is in its type: a tag that is
    /// dealt is [`Vacant`]; the tag of a list that was written is [`Written`].
    pub struct Tag<C: Cell, B, const SLOTS: usize, const LEN: usize, S = Vacant> {
        index: Index<SLOTS, S>,
        _of: PhantomData<fn() -> (C, B)>,
    }

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize, S> Tag<C, B, SLOTS, LEN, S> {
        fn of(index: Index<SLOTS, S>) -> Self {
            Self {
                index,
                _of: PhantomData,
            }
        }

        /// The index of the slot, for a word.
        pub(super) fn index_bits(&self) -> u32 {
            self.index.0
        }
    }

    impl<C: super::Overwrite, B, const SLOTS: usize, const LEN: usize> Tag<C, B, SLOTS, LEN, Written> {
        /// A written slot of cells that a new list overwrites is vacant as it is: there is nothing in it to empty.
        pub(super) fn vacated(self) -> Tag<C, B, SLOTS, LEN, Vacant> {
            Tag::of(self.index.becomes())
        }
    }

    /// The cells of `CH` slots. `CH` is how many slots one allocation holds: a power of two, so that the position in a chunk is a mask,
    /// and a pool of values that are rare has fewer, so that the first of them does not make an allocation of thousands.
    struct Chunk<C: Cell, const LEN: usize, const CH: usize> {
        cells: Box<[[C; LEN]; CH]>,
    }

    impl<C: Cell, const LEN: usize, const CH: usize> Chunk<C, LEN, CH> {
        fn new() -> Self {
            let cells: Vec<[C; LEN]> = (0..CH)
                .map(|_| std::array::from_fn(|_| C::vacant()))
                .collect();
            Self {
                cells: cells
                    .into_boxed_slice()
                    .try_into()
                    .unwrap_or_else(|_| unreachable!("there are CH of them")),
            }
        }
    }

    /// Every slot of a class, made once, in chunks that are allocated when the slots of one are first wanted, and kept in an append-only
    /// vector that never moves what it holds: a tag is made only for a slot of a chunk that is there, so what a tag names is found. (A
    /// lookup that finds none, which is not a state that can be reached, is answered with `None`, as any lookup of a word that names
    /// nothing is: no cells are made up for it.)
    ///
    /// **Dealing has no waiting step, and a slot is never dealt to two threads.** Where a slot comes from, in the order a deal tries them:
    /// - the thread's own lane (nothing shared: see [`Lane`](super::Lane));
    /// - the *reserve*, a run of vacant slots that was given to the pool by the tend and is read by every thread and written by none,
    ///   taken by one `fetch_add` on a cursor (no loop: disjoint ranges are what the adds give);
    /// - the *open* chunk, where the slots never dealt are, taken by one `fetch_add` on the offset in the chunk;
    /// - a chunk of the thread's own: one that the offset ran off the end of is not waited for, and the thread that ran off makes another,
    ///   takes what it wants of it first, and offers the rest as the open chunk (one compare-and-swap that is tried again only if the open
    ///   chunk changed under it). A chunk that lost the offer is not lost: its slots are given back to the reserve.
    ///
    /// A slot that is given back while threads are dealing goes to the lane that gave it, or to `returned`, an append that is read only by
    /// the tend. A slot that is buried is appended to `dead`, and emptied there. So what threads share while they run is a counter, two
    /// cursors, and two append-only vectors, and what they must wait for is nothing.
    pub struct Pool<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize = 4096> {
        chunks: boxcar::Vec<Chunk<C, LEN, CH>>,
        /// The chunk that slots are taken from: its number in the high half and the offset of the next slot in the low half. It is at
        /// the limit of a chunk when the chunk has none to give (which it is when the pool is new).
        open: AtomicU64,
        /// Vacant slots that are dealt before any of the open chunk: written only while the pool is borrowed exclusively.
        reserve: Vec<Index<SLOTS, Vacant>>,
        /// How much of the reserve has been taken. It may pass the end of the reserve, which is then spent.
        cursor: AtomicUsize,
        /// Vacant slots that were given back and are not in a lane: they are the reserve after the next tend.
        returned: boxcar::Vec<Index<SLOTS, Vacant>>,
        /// The slots that are buried: given up while a reader of their value could not be ruled out, and not yet emptied.
        dead: boxcar::Vec<Index<SLOTS, Buried>>,
        /// Whose pool it is: the tags it makes are of this brand, and no other pool's tag is taken by it.
        _brand: PhantomData<fn() -> B>,
    }

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Pool<C, B, SLOTS, LEN, CH> {
        /// The slots of a chunk are found by a mask, so there are a power of two of them.
        const CHUNK_IS_A_POWER_OF_TWO: () = assert!(CH.is_power_of_two());

        /// How many chunks the slots of the pool fill.
        const CHUNKS: usize = SLOTS.div_ceil(CH);

        /// How many slots of a chunk are slots of the pool: all of them, unless the pool has fewer slots than a chunk has. A chunk whose
        /// offset has reached this has none left to give.
        const LIMIT: usize = if SLOTS < CH { SLOTS } else { CH };

        pub fn new() -> Self {
            let () = Index::<SLOTS, Vacant>::OK;
            let () = Self::CHUNK_IS_A_POWER_OF_TWO;
            Self {
                chunks: boxcar::Vec::new(),
                open: AtomicU64::new(Self::LIMIT as u64),
                reserve: Vec::new(),
                cursor: AtomicUsize::new(0),
                returned: boxcar::Vec::new(),
                dead: boxcar::Vec::new(),
                _brand: PhantomData,
            }
        }

        /// How many chunks have been allocated.
        #[cfg(test)]
        pub fn chunks_made(&self) -> usize {
            self.chunks.count()
        }

        /// The chunk that holds slot `index`, if it has been made.
        #[inline(always)]
        fn chunk<S>(&self, index: Index<SLOTS, S>) -> Option<&Chunk<C, LEN, CH>> {
            self.chunks.get(index.get() / CH)
        }

        /// The cells of the slot a tag names, if its chunk has been made, which it has for a tag that was dealt: a tag is made only for a
        /// slot of a chunk that is there. What is not there is not given cells of another slot, or of none: it is `None`.
        #[inline(always)]
        pub fn cells<'p, S>(&'p self, tag: &Tag<C, B, SLOTS, LEN, S>) -> Option<&'p [C; LEN]> {
            self.chunk(tag.index)
                .map(|chunk| &chunk.cells[tag.index.get() & (CH - 1)])
        }

        /// The cells of the slot at `index`, as a word names it: any index is read as a slot (it is masked), and one whose chunk was never
        /// made names nothing, so a word that was not made by this pool reads as nothing and is not a fault.
        #[inline(always)]
        pub fn cells_at(&self, index: u32) -> Option<&[C; LEN]> {
            let at = Index::<SLOTS, Written>::new(index & (SLOTS as u32 - 1))?;
            self.chunk(at)
                .map(|chunk| &chunk.cells[index as usize & (CH - 1)])
        }

        /// Gives the slot at `index` back, for a word whose list is no longer named by whoever held the word: the holder took the word
        /// out of what it owned (so that nothing names the list), and the cells of a slot of [`Overwrite`] are overwritten by the next
        /// list, so there is nothing to empty and the slot is vacant as it is. This is the one place a tag is made from a number for
        /// giving back, and it is only for cells that are overwritten. A slot whose chunk was never made is not a slot of this pool.
        pub(super) fn take_back(&self, index: u32)
        where
            C: super::Overwrite,
        {
            let Some(at) = Index::<SLOTS, Written>::new(index & (SLOTS as u32 - 1)) else {
                return;
            };
            if self.chunk(at).is_some() {
                self.give_back(Tag::<C, B, SLOTS, LEN, Written>::of(at).vacated());
            }
        }

        /// Gives a vacant slot back. Only a tag can be given, and it is moved: nobody holds the slot after. The slot is dealt again after
        /// the next tend, or at once if a lane that holds it is the one that deals it.
        pub fn give_back(&self, tag: Tag<C, B, SLOTS, LEN>) {
            self.returned.push(tag.index);
        }

        /// Gives the slot at `index` to the buried, for a word whose holder was made to forget it: the value in the slot is not dropped
        /// until the tend, which needs the pool exclusively, so that no reader of the value can be alive.
        pub(super) fn bury(&self, index: u32) {
            let Some(at) = Index::<SLOTS, Written>::new(index & (SLOTS as u32 - 1)) else {
                return;
            };
            if self.chunk(at).is_some() {
                self.dead.push(at.becomes());
            }
        }

        /// The pool for the tend: the proof that nothing else is using it, which is what empties a buried slot and deals it again.
        pub fn tend(&mut self) -> Tending<'_, C, B, SLOTS, LEN, CH> {
            Tending(self)
        }

        /// Deals up to `n` slots, each to `give`, and says how many there were: none when the pool has no slot left to give. Where a slot
        /// comes from is in the documentation of the pool; no step of it waits for another thread.
        pub(super) fn deal(&self, n: u32, mut give: impl FnMut(Tag<C, B, SLOTS, LEN>)) -> usize {
            let want = (n as usize).max(1);
            loop {
                let reserved = self.reserve.len();
                if self.cursor.load(Relaxed) < reserved {
                    let first = self.cursor.fetch_add(want, Relaxed);
                    let end = first.saturating_add(want).min(reserved);
                    if let Some(run) = self.reserve.get(first..end)
                        && !run.is_empty()
                    {
                        for &index in run {
                            give(Tag::of(index));
                        }
                        return run.len();
                    }
                }
                if (self.open.load(Relaxed) as u32 as usize) < Self::LIMIT {
                    let seen = self.open.fetch_add(want as u64, Acquire);
                    let (chunk, first) = ((seen >> 32) as usize, seen as u32 as usize);
                    if first < Self::LIMIT {
                        let end = first.saturating_add(want).min(Self::LIMIT);
                        let mut dealt = 0;
                        for offset in first..end {
                            if let Some(index) = Index::of_chunk(chunk, offset, CH) {
                                give(Tag::of(index));
                                dealt += 1;
                            }
                        }
                        if dealt > 0 {
                            return dealt;
                        }
                    }
                }
                match self.grow(want, &mut give) {
                    Grown::Dealt(dealt) => return dealt,
                    Grown::Spent => return 0,
                    Grown::Again => {}
                }
            }
        }

        /// The open chunk is spent: makes a chunk of the caller's own, deals the caller what it wants from the front of it, and offers the
        /// rest as the open chunk. A chunk that is not taken up (another was made open first) gives its slots to `returned`, which is
        /// swept into the reserve; and the chunk is the caller's to have made either way, so nothing is waited for.
        #[cold]
        fn grow(&self, want: usize, give: &mut impl FnMut(Tag<C, B, SLOTS, LEN>)) -> Grown {
            // Another thread that ran off the end first has made a chunk open: its slots are taken, and one is not made for nothing.
            if (self.open.load(Acquire) as u32 as usize) < Self::LIMIT {
                return Grown::Again;
            }
            if self.chunks.count() >= Self::CHUNKS {
                return Grown::Spent;
            }
            let chunk = self.chunks.push(Chunk::new());
            let mine = want.min(Self::LIMIT);
            let mut dealt = 0;
            for offset in 0..mine {
                if let Some(index) = Index::of_chunk(chunk, offset, CH) {
                    give(Tag::of(index));
                    dealt += 1;
                }
            }
            if dealt == 0 {
                // Not a chunk of this pool's slots (racing threads made more than it holds): nothing in it is dealt.
                return Grown::Spent;
            }
            let rest = ((chunk as u64) << 32) | mine as u64;
            let offered = self
                .open
                .try_update(AcqRel, Acquire, |seen| {
                    ((seen as u32 as usize) >= Self::LIMIT).then_some(rest)
                })
                .is_ok();
            if !offered {
                for offset in mine..Self::LIMIT {
                    if let Some(index) = Index::of_chunk(chunk, offset, CH) {
                        self.returned.push(index);
                    }
                }
            }
            Grown::Dealt(dealt)
        }
    }

    /// What making a chunk came to.
    enum Grown {
        /// The caller was dealt this many slots.
        Dealt(usize),
        /// The pool has no slot left to give.
        Spent,
        /// Another thread opened a chunk while this one looked: deal from that.
        Again,
    }

    /// The pool while it is tended: made only from `&mut Pool`, so what it holds is the proof that no thread is dealing, giving back,
    /// burying or reading. What needs that proof is a method of it and of nothing else: emptying a buried slot, changing a value in
    /// place, and giving slots to the reserve.
    pub struct Tending<'p, C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize>(
        &'p mut Pool<C, B, SLOTS, LEN, CH>,
    );

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize>
        Tending<'_, C, B, SLOTS, LEN, CH>
    {
        /// Empties a buried slot and gives it back vacant: **the one way from buried to vacant.** `empty` is shown the cells, which nothing
        /// else reads, and says what it took out of them; the slot is returned in the same step, so a slot that is vacant has been
        /// emptied. A slot whose chunk was never made is not one of this pool: nothing is given.
        fn empty_slot<R>(
            &mut self,
            buried: Index<SLOTS, Buried>,
            empty: impl FnOnce(&mut [C; LEN]) -> R,
        ) -> Option<(Index<SLOTS, Vacant>, R)> {
            let chunk = self.0.chunks.get_mut(buried.get() / CH)?;
            let taken = empty(&mut chunk.cells[buried.get() & (CH - 1)]);
            Some((buried.becomes(), taken))
        }

        /// Empties the slots of the buried, and deals them again with the ones that were given back, and says how many were buried.
        pub fn sweep(&mut self) -> usize {
            self.sweep_each(|cells| {
                for cell in cells {
                    cell.clear();
                }
            })
        }

        /// The sweep of [`Self::sweep`], with the emptying of each buried slot left to `empty`, which is shown the cells of the slot and
        /// is the only one that is: what a class does with what it held (drop it, or hand it to a function that gives back what it owns
        /// in other pools) is its own. The slot is dealt again after `empty` has run on it, once.
        ///
        /// This is also where the slots that were given back become the reserve, so a pool that only gives back and never buries is
        /// swept here too.
        pub fn sweep_each(&mut self, mut empty: impl FnMut(&mut [C; LEN])) -> usize {
            let mut swept = 0;
            let mut dealt_again = Vec::new();
            for buried in std::mem::take(&mut self.0.dead) {
                if let Some((vacant, ())) = self.empty_slot(buried, &mut empty) {
                    dealt_again.push(vacant);
                    swept += 1;
                }
            }
            let pool = &mut *self.0;
            let taken = (*pool.cursor.get_mut()).min(pool.reserve.len());
            pool.reserve.drain(..taken);
            *pool.cursor.get_mut() = 0;
            pool.reserve.extend(std::mem::take(&mut pool.returned));
            pool.reserve.extend(dealt_again);
            swept
        }

        /// Gives the slot of a dead token back whole: `empty` is shown its cells, and says what it took out of them; the slot is dealt
        /// again after. A slot whose chunk was never made is not one of this pool: nothing is given.
        #[cfg(any(test, feature = "persistence"))]
        pub fn reclaim_with<R>(
            &mut self,
            dead: Dead<C, B, SLOTS, LEN>,
            empty: impl FnOnce(&mut [C; LEN]) -> R,
        ) -> Option<R> {
            let (vacant, taken) = self.empty_slot(dead.index, empty)?;
            let pool = &mut *self.0;
            let cursor = pool.cursor.get_mut();
            *cursor = (*cursor).min(pool.reserve.len());
            pool.reserve.push(vacant);
            Some(taken)
        }
    }

    impl<'p, C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize>
        Tending<'p, C, B, SLOTS, LEN, CH>
    {
        /// The cells of the slot at `index`, to be changed, for as long as the pool is borrowed: nothing else reads them. The token is
        /// spent, because what it hands out is the borrow of the pool that it holds.
        pub fn into_cells_at_mut(self, index: u32) -> Option<&'p mut [C; LEN]> {
            let at = Index::<SLOTS, Written>::new(index & (SLOTS as u32 - 1))?;
            self.0
                .chunks
                .get_mut(at.get() / CH)
                .map(|chunk| &mut chunk.cells[index as usize & (CH - 1)])
        }
    }

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Default
        for Pool<C, B, SLOTS, LEN, CH>
    {
        fn default() -> Self {
            Self::new()
        }
    }

    /// A slot that is being written: the right to one slot, with the cells of it that were found where it was dealt, so that writing it
    /// looks nothing up and has no case for a slot that is not there. The exchange of abandoning it is its `Drop`: a grant that is dropped
    /// gives its slot back to the pool (nothing was written, so the slot is still vacant). It is moved out by [`Grant::fill`] or
    /// [`Grant::place`], which make the list, and then it is not dropped.
    ///
    /// The slot is held as a copy of its index and not as a [`Tag`], so that it can be given back from `drop` and be turned into a tag
    /// by the exchanges that consume the grant (which `forget` it: it owns nothing, so nothing is lost). Only this module makes a grant,
    /// and only from a tag that it took, so there is still one holder of the slot.
    #[must_use = "a grant that is dropped gives its slot back unwritten: fill it"]
    pub struct Grant<'g, C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize = 4096> {
        pool: &'g Pool<C, B, SLOTS, LEN, CH>,
        cells: &'g [C; LEN],
        index: Index<SLOTS, Vacant>,
    }

    impl<'g, C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize>
        Grant<'g, C, B, SLOTS, LEN, CH>
    {
        /// The grant of a slot that was dealt. A slot whose chunk is not there is not one that was dealt, and is no grant: the tag is
        /// given up.
        pub(super) fn of(
            pool: &'g Pool<C, B, SLOTS, LEN, CH>,
            tag: Tag<C, B, SLOTS, LEN>,
        ) -> Option<Self> {
            let cells = pool.cells(&tag)?;
            Some(Self {
                pool,
                cells,
                index: tag.index,
            })
        }

        /// The cells of the slot.
        #[inline(always)]
        pub(super) fn cells(&self) -> &'g [C; LEN] {
            self.cells
        }

        /// The right to the slot, for the list that is made of it: the grant is spent, its slot is not given back, and it is written.
        #[inline(always)]
        pub(super) fn into_tag(self) -> Tag<C, B, SLOTS, LEN, Written> {
            let tag = Tag::of(self.index.becomes());
            std::mem::forget(self);
            tag
        }
    }

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Drop
        for Grant<'_, C, B, SLOTS, LEN, CH>
    {
        fn drop(&mut self) {
            self.pool.give_back(Tag::of(self.index));
        }
    }

    /// The right to bury a slot that a place named and no longer does: what [`Entry::name`](super::Entry::name) gives for the list it
    /// displaced, to the one caller whose swap displaced it. It is a token as a [`Tag`] is, with no reference to the pool, so that it can be
    /// kept where the pool cannot be borrowed from (the queue beside it): the pool is shown when it is buried ([`Pool::bury_dead`]) or,
    /// while it is tended, when it is given back whole ([`Tending::reclaim_with`]). The value in the slot is not dropped while it waits: a
    /// reader that got it from the entry before the swap may still hold it. A token that is dropped leaves its slot out of the pool for good.
    #[must_use = "a dead slot is out of the pool until it is buried or reclaimed"]
    pub struct Dead<C: Cell, B, const SLOTS: usize, const LEN: usize> {
        index: Index<SLOTS, Buried>,
        _of: PhantomData<fn() -> (C, B)>,
    }

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Dead<C, B, SLOTS, LEN> {
        /// The dead of the slot that a place named by `slot`, which the place gave up by a swap (so that no other place names it).
        pub(super) fn of(slot: u32) -> Option<Self> {
            Some(Self {
                index: Index::new(slot)?,
                _of: PhantomData,
            })
        }
    }

    impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Pool<C, B, SLOTS, LEN, CH> {
        /// Deals one slot with no lane: from the reserve if it has one, else from the open chunk. A lane takes a batch of them at once and
        /// is the way where a thread deals often; this is for a pool that no lane is kept for.
        #[inline]
        pub fn grant(&self) -> Result<Grant<'_, C, B, SLOTS, LEN, CH>, super::Full> {
            let mut dealt = None;
            self.deal(1, |tag| dealt = Some(tag));
            Grant::of(self, dealt.ok_or(super::Full)?).ok_or(super::Full)
        }

        /// Gives the slot of a dead token to the buried: its value is not dropped until the tend, which needs the pool exclusively.
        pub fn bury_dead(&self, dead: Dead<C, B, SLOTS, LEN>) {
            self.bury(dead.index.0);
        }

        /// The cells of a dead slot, which are not emptied until the tend.
        #[inline(always)]
        pub fn cells_of_dead<'p>(&'p self, dead: &Dead<C, B, SLOTS, LEN>) -> Option<&'p [C; LEN]> {
            self.cells_at(dead.index.0)
        }
    }
}

/// A number of items, at most the length of a slot.
pub struct Len<const LEN: usize>(u32);

impl<const LEN: usize> Len<LEN> {
    /// `n`, or `LEN` if there are more.
    fn saturating(n: usize) -> Self {
        Self(u32::try_from(n.min(LEN)).unwrap_or(0))
    }

    #[inline(always)]
    pub fn get(&self) -> usize {
        self.0 as usize
    }
}

/// A list that has been written to a slot: the tag, and how many of the items of the slot it is. Read by reference.
pub struct Stored<C: Cell, B, const SLOTS: usize, const LEN: usize> {
    tag: Tag<C, B, SLOTS, LEN, Written>,
    len: Len<LEN>,
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Stored<C, B, SLOTS, LEN> {
    #[cfg(test)]
    /// How many items the list has.
    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len.get()
    }

    #[cfg(test)]
    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A list as one number, for a place that has room for a number and not for a tag (the metadata of an origin): the slot, and the length.
/// A word is made only by giving up the list ([`Held::into_word`]), and is read by [`Pool::list_at`], which needs no tag and so makes
/// none. It is `Copy` because it owns nothing: the slot is the one the list had, and is given back by [`Pool::take_from`], once, by
/// the place that keeps the word, which forgets it.
pub struct Word<C: Cell, B, const SLOTS: usize, const LEN: usize>(u32, PhantomData<fn() -> (C, B)>);

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Clone for Word<C, B, SLOTS, LEN> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Copy for Word<C, B, SLOTS, LEN> {}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Word<C, B, SLOTS, LEN> {
    /// Bits of the word that hold the length: the slot is below `2^28`, and a length is below `16`.
    const LEN_SHIFT: u32 = 28;
    const OK: () = assert!(
        SLOTS <= 1 << Self::LEN_SHIFT && LEN < 1 << (32 - Self::LEN_SHIFT),
        "a word holds a slot below 2^28 and a length below 16"
    );

    /// The word as a number, to keep where there is room for one.
    #[inline(always)]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// A word that was kept as a number. A number that no list made reads as a list of whatever the cells hold, which is a value
    /// and not a fault.
    #[inline(always)]
    pub const fn from_bits(bits: u32) -> Self {
        Self(bits, PhantomData)
    }

    /// How many items the list has.
    #[inline(always)]
    pub const fn len(self) -> usize {
        (self.0 >> Self::LEN_SHIFT) as usize
    }

    /// The number of the slot the word names.
    #[inline(always)]
    const fn slot(self) -> u32 {
        self.0 & ((1 << Self::LEN_SHIFT) - 1)
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Held<Stored<C, B, SLOTS, LEN>> {
    /// Gives the list up for a number: the slot is still the list's, and is named by the word until it is given back.
    #[inline]
    pub fn into_word(self) -> Word<C, B, SLOTS, LEN> {
        let () = Word::<C, B, SLOTS, LEN>::OK;
        let Stored { tag, len } = self.0;
        Word(
            tag.index_bits() | (len.0 << Word::<C, B, SLOTS, LEN>::LEN_SHIFT),
            PhantomData,
        )
    }
}

/// A place that names a list by a word, shared: the name is an atomic number (one more than the word, so that zero names nothing), and a
/// list is named by being swapped in. What a reader gets is borrowed from the pool, and the swap that displaces a list gives that one
/// caller the [`Dead`] of its slot, so a list is buried once, by whoever took its name away, and never while the entry names it.
///
/// A list is written (its cells set, by [`Grant::fill`] or [`Grant::place`]) before it is named, and the swap that names it is a release
/// that a reader's acquire load pairs with: that pairing is the proof that what the entry names is written.
pub struct Entry<C: Cell, B, const SLOTS: usize, const LEN: usize>(
    std::sync::atomic::AtomicU32,
    PhantomData<fn() -> (C, B)>,
);

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Entry<C, B, SLOTS, LEN> {
    /// A word's bits are below `2^32 - 1`, so that one more than them is a number: a length is below 15.
    const OK: () = {
        let () = Word::<C, B, SLOTS, LEN>::OK;
        assert!(LEN < 15, "an entry names lists of fewer than 15 items");
    };

    /// An entry that names nothing.
    pub const fn empty() -> Self {
        let () = Self::OK;
        Self(std::sync::atomic::AtomicU32::new(0), PhantomData)
    }

    /// The word that the entry names, if it names one.
    #[inline(always)]
    pub fn word(&self) -> Option<Word<C, B, SLOTS, LEN>> {
        let named = self.0.load(std::sync::atomic::Ordering::Acquire);
        named.checked_sub(1).map(Word::from_bits)
    }

    /// The dead of the slot of the word that a swap displaced.
    fn displaced(before: u32) -> Option<Dead<C, B, SLOTS, LEN>> {
        let word = Word::<C, B, SLOTS, LEN>::from_bits(before.checked_sub(1)?);
        Dead::of(word.slot())
    }

    /// Names the list, which is written: what the entry named before is given dead to this caller, if it named anything. The entry has no
    /// pool to show: what it names is a number, and the pool is shown to whoever reads it or buries what it displaced.
    #[inline]
    pub fn name(&self, list: Held<Stored<C, B, SLOTS, LEN>>) -> Option<Dead<C, B, SLOTS, LEN>> {
        let named = list.into_word().bits() + 1;
        let before = self.0.swap(named, std::sync::atomic::Ordering::AcqRel);
        Self::displaced(before)
    }

    /// Makes the entry name nothing: what it named is given dead to this caller, if it named anything. Of two callers at once, one is
    /// given it.
    #[inline]
    pub fn take(&self) -> Option<Dead<C, B, SLOTS, LEN>> {
        let before = self.0.swap(0, std::sync::atomic::Ordering::AcqRel);
        Self::displaced(before)
    }
}

impl<T: Send + Sync, B, const SLOTS: usize> Entry<Once<T>, B, SLOTS, 1> {
    /// The value that the entry names, if it names one: borrowed from the pool, which does not drop it while it is shared.
    #[inline(always)]
    pub fn get<'p, const CH: usize>(
        &self,
        pool: &'p Pool<Once<T>, B, SLOTS, 1, CH>,
    ) -> Option<&'p T> {
        pool.get_at(self.word()?)
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Pool<C, B, SLOTS, LEN, CH> {
    /// The cells of the list a word names, in the order they were written: a slice, so that a list read from here is read as one that
    /// lives anywhere else.
    #[inline(always)]
    pub fn list_at(&self, word: Word<C, B, SLOTS, LEN>) -> &[C] {
        let () = Word::<C, B, SLOTS, LEN>::OK;
        let index = word.0 & ((1 << Word::<C, B, SLOTS, LEN>::LEN_SHIFT) - 1);
        self.cells_at(index)
            .and_then(|cells| cells.get(..word.len()))
            .unwrap_or_default()
    }

    /// Takes the list of `owner` back and gives its slot to be dealt again: the exchange of the right to a slot, made where the owner is
    /// shown exclusively. The exclusive borrow is the proof that nothing reads the list (every reader of it is borrowed from the owner),
    /// and the owner is made to forget the word before the slot goes to the stack, so the slot is given once and no one is left that
    /// names it. Nothing else gives a slot back by a number: a [`Word`] can be read, and cannot be recycled.
    pub fn take_from<K>(&self, owner: &mut K)
    where
        C: Overwrite,
        K: Keeps<C, B, SLOTS, LEN>,
    {
        if let Some(word) = owner.kept() {
            owner.forget();
            let index = word.0 & ((1 << Word::<C, B, SLOTS, LEN>::LEN_SHIFT) - 1);
            self.take_back(index);
        }
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Pool<C, B, SLOTS, LEN, CH> {
    /// Takes the list of `owner` back for the dead, for cells that hold a value that is dropped: the exchange is the one of
    /// [`Pool::take_from`] (the owner is shown exclusively and forgets the word), and the slot waits for [`Pool::sweep`] to be emptied
    /// and dealt again. Nothing can read the value meanwhile: no place names its slot.
    pub fn bury_from<K>(&self, owner: &mut K)
    where
        K: Keeps<C, B, SLOTS, LEN>,
    {
        if let Some(word) = owner.kept() {
            owner.forget();
            let index = word.0 & ((1 << Word::<C, B, SLOTS, LEN>::LEN_SHIFT) - 1);
            self.bury(index);
        }
    }
}

/// A place that keeps the list of a slot as a word, and that every reader of the list is borrowed from. What it promises, and what
/// [`Pool::take_from`] relies on: `forget` leaves it keeping no word (`kept` is `None` after), and the word it keeps is the slot of
/// one list that no other place keeps.
pub trait Keeps<C: Cell, B, const SLOTS: usize, const LEN: usize> {
    /// The word it keeps, if it keeps one of this class.
    fn kept(&self) -> Option<Word<C, B, SLOTS, LEN>>;

    /// Stops keeping the word.
    fn forget(&mut self);
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Pool<C, B, SLOTS, LEN, CH> {
    /// The items of a list, in the order they were written.
    #[inline(always)]
    pub fn items<'p>(
        &'p self,
        stored: &'p Stored<C, B, SLOTS, LEN>,
    ) -> impl ExactSizeIterator<Item = C::Item> + DoubleEndedIterator + 'p {
        self.cells(&stored.tag)
            .and_then(|cells| cells.get(..stored.len.get()))
            .unwrap_or_default()
            .iter()
            .map(C::load)
    }
}

/// What a thread has in its hands: a value that was made here and is used here. Not `Send` and not `Sync`, so it stays on its thread, and
/// is moved off it only through a gate ([`Held::into_word`], [`Entry::name`]).
pub struct Held<T>(T, PhantomData<*const ()>);

impl<T> Held<T> {
    fn new(value: T) -> Self {
        Self(value, PhantomData)
    }
}

impl<T> std::ops::Deref for Held<T> {
    type Target = T;

    #[inline(always)]
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize> Held<Stored<C, B, SLOTS, LEN>> {}

/// The pool has no slot to give.
#[derive(Debug, PartialEq, Eq)]
pub struct Full;

/// How many slots a lane takes from the pool at once.
const BATCH: u32 = 16;

/// How many slots a lane holds at most, which is what its vector is made with: it never grows, so a lane never allocates after it is
/// made. A slot that is given back to a lane that holds this many goes to the pool.
const HELD: usize = 2 * BATCH as usize;

/// The slots a thread has been dealt. A lane holds free tags and no reference to the pool they index, so that it can live where the pool
/// cannot be borrowed from (a thread's handle beside the storage that owns the pool): the pool is shown to each call that needs it, and
/// the brand says it is the pool of these tags. A lane is given back with [`Lane::release`], which a thread that is done calls.
pub struct Lane<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize = 4096> {
    held: Vec<Tag<C, B, SLOTS, LEN>>,
    /// A lane is a thread's: it is not `Sync`, so a reference to one is on the thread that owns it, which is what makes showing one the
    /// proof of which thread is acting. It is `Send`, because a handle that owns one moves from thread to thread whole.
    _thread: PhantomData<std::cell::Cell<()>>,
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Lane<C, B, SLOTS, LEN, CH> {
    pub fn new() -> Self {
        Self {
            held: Vec::with_capacity(HELD),
            _thread: PhantomData,
        }
    }

    /// Keeps a slot, or gives it to the pool if the lane holds as many as it will.
    #[inline]
    fn keep(&mut self, pool: &Pool<C, B, SLOTS, LEN, CH>, tag: Tag<C, B, SLOTS, LEN>) {
        if self.held.len() < HELD {
            self.held.push(tag);
        } else {
            pool.give_back(tag);
        }
    }

    /// A slot to write a list to. The lane is the thread's own, so this takes nothing from the pool unless the lane has run out.
    #[inline]
    pub fn grant<'g>(
        &mut self,
        pool: &'g Pool<C, B, SLOTS, LEN, CH>,
    ) -> Result<Grant<'g, C, B, SLOTS, LEN, CH>, Full> {
        if self.held.is_empty() {
            self.refill(pool);
        }
        let tag = self.held.pop().ok_or(Full)?;
        Grant::of(pool, tag).ok_or(Full)
    }

    /// Gives a list's slot back, where it is dealt again. Whoever holds the `Stored` is the only one that can: it is moved here.
    #[inline]
    pub fn retire(
        &mut self,
        pool: &Pool<C, B, SLOTS, LEN, CH>,
        stored: Held<Stored<C, B, SLOTS, LEN>>,
    ) where
        C: Overwrite,
    {
        self.keep(pool, stored.0.tag.vacated());
    }

    #[cold]
    fn refill(&mut self, pool: &Pool<C, B, SLOTS, LEN, CH>) {
        let held = &mut self.held;
        pool.deal(BATCH, |tag| held.push(tag));
    }

    /// How many slots the lane holds.
    #[cfg(test)]
    pub(crate) fn held(&self) -> usize {
        self.held.len()
    }

    /// Gives every slot the lane holds back to the pool, for a thread that is done.
    pub fn release(&mut self, pool: &Pool<C, B, SLOTS, LEN, CH>) {
        for tag in self.held.drain(..) {
            pool.give_back(tag);
        }
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize> Default
    for Lane<C, B, SLOTS, LEN, CH>
{
    fn default() -> Self {
        Self::new()
    }
}

/// A cell that is written once, with a value of any kind: what a slot of one holds is one value, made at its grant and read by reference
/// until the slot is recycled. The items it holds are none: it is read by [`Pool::get`].
pub struct Once<T>(std::sync::OnceLock<T>);

impl<T> Once<T> {
    /// The value, if it was written.
    #[inline(always)]
    pub fn get(&self) -> Option<&T> {
        self.0.get()
    }

    /// Takes the value out, if it was written: the cell is borrowed exclusively, so no reader of it is alive.
    #[cfg(any(test, feature = "persistence"))]
    #[inline]
    pub fn take(&mut self) -> Option<T> {
        self.0.take()
    }
}

impl<T: Send + Sync> Cell for Once<T> {
    type Item = ();

    fn vacant() -> Self {
        Self(std::sync::OnceLock::new())
    }

    fn load(&self) {}

    fn store(&self, (): ()) {}

    fn clear(&mut self) {
        drop(self.0.take());
    }
}

impl<'g, T: Send + Sync, B, const SLOTS: usize, const CH: usize>
    Grant<'g, Once<T>, B, SLOTS, 1, CH>
{
    /// Writes the value to the slot. The slot is vacant: it was never used, or it was recycled, which empties it.
    #[inline]
    pub fn place(self, value: T) -> Held<Stored<Once<T>, B, SLOTS, 1>> {
        self.place_ref(value).0
    }

    /// [`Self::place`], and the value as it is in the slot, borrowed from the pool: what a publisher hands to its readers is the value that
    /// it wrote, even when another names a newer one in the entry before it looks.
    #[inline]
    pub fn place_ref(self, value: T) -> (Held<Stored<Once<T>, B, SLOTS, 1>>, &'g T) {
        let placed = self.cells()[0].0.get_or_init(|| value);
        let held = Held::new(Stored {
            tag: self.into_tag(),
            len: Len::saturating(1),
        });
        (held, placed)
    }
}

impl<T: Send + Sync, B, const SLOTS: usize, const CH: usize> Tending<'_, Once<T>, B, SLOTS, 1, CH> {
    /// Sweeps the buried as [`Tending::sweep`] does, and hands each value that was in a buried slot to `give_back` instead of dropping it,
    /// once: the function of its class, which gives back what the value owns (a memo's edges are slots of other pools) and then drops it.
    pub fn sweep_with(&mut self, mut give_back: impl FnMut(T)) -> usize {
        self.sweep_each(|[cell]| {
            if let Some(value) = cell.0.take() {
                give_back(value);
            }
        })
    }
}

impl<'p, T: Send + Sync, B, const SLOTS: usize, const CH: usize>
    Tending<'p, Once<T>, B, SLOTS, 1, CH>
{
    /// The value of the slot that a word names, to be changed, for as long as the pool is borrowed: nothing else reads it.
    #[inline]
    pub fn into_mut_at(self, word: Word<Once<T>, B, SLOTS, 1>) -> Option<&'p mut T> {
        let [cell] = self.into_cells_at_mut(word.slot())?;
        cell.0.get_mut()
    }
}

impl<T: Send + Sync, B, const SLOTS: usize, const CH: usize> Pool<Once<T>, B, SLOTS, 1, CH> {
    /// The value of the slot that a word names, read where there is no tag.
    #[inline(always)]
    pub fn get_at(&self, word: Word<Once<T>, B, SLOTS, 1>) -> Option<&T> {
        self.list_at(word).first()?.0.get()
    }
}

impl<C: Cell, B, const SLOTS: usize, const LEN: usize, const CH: usize>
    Grant<'_, C, B, SLOTS, LEN, CH>
{
    /// Writes the items to the slot, as many as it has room for, and makes the list.
    #[inline]
    pub fn fill(self, items: impl IntoIterator<Item = C::Item>) -> Held<Stored<C, B, SLOTS, LEN>> {
        let mut written = 0;
        for (cell, item) in self.cells().iter().zip(items) {
            cell.store(item);
            written += 1;
        }
        Held::new(Stored {
            tag: self.into_tag(),
            len: Len::saturating(written),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering::Relaxed;

    use super::*;

    /// The brand of the pools of the tests.
    struct Brand;

    /// An item of two words, as an edge is.
    struct Pair(AtomicU64);

    impl Overwrite for Pair {}

    impl Cell for Pair {
        type Item = (u32, u32);

        fn vacant() -> Self {
            Self(AtomicU64::new(0))
        }

        fn load(&self) -> (u32, u32) {
            let word = self.0.load(Relaxed);
            (word as u32, (word >> 32) as u32)
        }

        fn store(&self, (a, b): (u32, u32)) {
            self.0.store(u64::from(a) | u64::from(b) << 32, Relaxed);
        }
    }

    type Small = Pool<Pair, Brand, 8, 4>;

    #[test]
    fn what_is_written_is_read() {
        let pool = Small::new();
        let mut lane = Lane::new();
        let stored = lane.grant(&pool).unwrap().fill([(1, 2), (3, 4), (5, 6)]);
        assert_eq!(stored.len(), 3);
        assert_eq!(
            pool.items(&stored).collect::<Vec<_>>(),
            [(1, 2), (3, 4), (5, 6)]
        );
        assert_eq!(
            pool.items(&stored).rev().collect::<Vec<_>>(),
            [(5, 6), (3, 4), (1, 2)]
        );
    }

    #[test]
    fn a_list_is_cut_to_the_slot_and_may_be_empty() {
        let pool = Small::new();
        let mut lane = Lane::new();
        let long = lane.grant(&pool).unwrap().fill((0..10).map(|i| (i, i)));
        assert_eq!(long.len(), 4);
        let none = lane.grant(&pool).unwrap().fill([]);
        assert!(none.is_empty());
        assert_eq!(pool.items(&none).count(), 0);
    }

    #[test]
    fn the_pool_is_spent_at_the_grant_and_a_retired_slot_is_dealt_again() {
        let pool = Small::new();
        let mut lane = Lane::new();
        let mut stored: Vec<_> = (0..8)
            .map(|i| lane.grant(&pool).unwrap().fill([(i, 0)]))
            .collect();
        assert_eq!(lane.grant(&pool).err(), Some(Full));
        lane.retire(&pool, stored.pop().unwrap());
        let again = lane.grant(&pool).unwrap().fill([(99, 99)]);
        assert_eq!(pool.items(&again).collect::<Vec<_>>(), [(99, 99)]);
        // Every list that is still held is as it was written.
        for (i, list) in stored.iter().enumerate() {
            assert_eq!(pool.items(list).collect::<Vec<_>>(), [(i as u32, 0)]);
        }
    }

    /// A grant that is dropped is the exchange of abandoning it: its slot is given back to the pool, and nothing of the pool is lost. It is
    /// dealt again when the pool is swept, which is when what threads gave back is given to the reserve: no thread waits for another to
    /// deal it sooner.
    #[test]
    fn a_grant_that_is_dropped_gives_its_slot_back() {
        let mut pool = Pool::<Pair, Brand, 2, 4>::new();
        let mut lane = Lane::new();
        for _ in 0..2 {
            drop(lane.grant(&pool).unwrap());
        }
        assert!(lane.grant(&pool).is_err());
        assert_eq!(pool.tend().sweep(), 0);
        let a = lane.grant(&pool).unwrap().fill([(1, 1)]);
        let b = lane.grant(&pool).unwrap().fill([(2, 2)]);
        assert!(lane.grant(&pool).is_err());
        assert_eq!(pool.items(&a).collect::<Vec<_>>(), [(1, 1)]);
        assert_eq!(pool.items(&b).collect::<Vec<_>>(), [(2, 2)]);
    }

    type Held8 = Word<Once<std::sync::Arc<()>>, Brand, 8, 1>;

    /// A place that keeps the word of a value.
    struct ValueKeeper(Option<Held8>);

    impl Keeps<Once<std::sync::Arc<()>>, Brand, 8, 1> for ValueKeeper {
        fn kept(&self) -> Option<Held8> {
            self.0
        }

        fn forget(&mut self) {
            self.0 = None;
        }
    }

    /// A value that is given up while a reader could not be ruled out is dead: still there, named by no place, and dropped when the pool is
    /// swept, which takes the pool exclusively. Then its slot is dealt again, once.
    #[test]
    fn a_buried_value_is_dropped_by_the_sweep_and_its_slot_is_dealt_again_once() {
        let mut pool = Pool::<Once<std::sync::Arc<()>>, Brand, 8, 1>::new();
        let mut lane = Lane::new();
        let value = std::sync::Arc::new(());
        let word = lane.grant(&pool).unwrap().place(value.clone()).into_word();
        assert!(pool.get_at(word).is_some());
        assert_eq!(std::sync::Arc::strong_count(&value), 2);

        let mut keeper = ValueKeeper(Some(word));
        pool.bury_from(&mut keeper);
        pool.bury_from(&mut keeper);
        assert!(keeper.0.is_none());
        // Dead and not dropped: nothing reads it, and nothing that holds the pool shared can drop it.
        assert_eq!(std::sync::Arc::strong_count(&value), 2);

        assert_eq!(pool.tend().sweep(), 1);
        assert_eq!(std::sync::Arc::strong_count(&value), 1);
        assert_eq!(pool.tend().sweep(), 0);

        // The slot is dealt once: the pool deals 8 values in all, and one of them is this slot again.
        let mut dealt = 0;
        let mut kept = Vec::new();
        lane.release(&pool);
        assert_eq!(pool.tend().sweep(), 0);
        while let Ok(grant) = lane.grant(&pool) {
            kept.push(grant.place(std::sync::Arc::new(())));
            dealt += 1;
        }
        assert_eq!(dealt, 8);
    }

    /// A dead value is handed to the function of its class when the pool is swept, and not dropped by the pool: what it holds in other
    /// pools is given back by it. Each is handed over once, and its slot is dealt again once.
    #[test]
    fn a_swept_value_is_handed_to_its_class_once_and_its_slot_is_dealt_again_once() {
        let mut pool = Pool::<Once<u32>, Brand, 4, 1>::new();
        let mut lane = Lane::new();
        let mut keepers: Vec<_> = [10, 20, 30]
            .into_iter()
            .map(|value| ValueKeeper32(Some(lane.grant(&pool).unwrap().place(value).into_word())))
            .collect();
        for keeper in &mut keepers {
            pool.bury_from(keeper);
        }

        let mut handed = Vec::new();
        assert_eq!(pool.tend().sweep_with(|value| handed.push(value)), 3);
        handed.sort_unstable();
        assert_eq!(handed, [10, 20, 30]);
        assert_eq!(pool.tend().sweep_with(|value| handed.push(value)), 0);
        assert_eq!(handed.len(), 3);

        // The pool has four slots, and every one of them is dealt again, none twice.
        lane.release(&pool);
        assert_eq!(pool.tend().sweep_with(|value| handed.push(value)), 0);
        let mut dealt = 0;
        let mut kept = Vec::new();
        while let Ok(grant) = lane.grant(&pool) {
            kept.push(grant.place(0));
            dealt += 1;
        }
        assert_eq!(dealt, 4);
    }

    /// A place that keeps the word of a number.
    struct ValueKeeper32(Option<Word<Once<u32>, Brand, 4, 1>>);

    impl Keeps<Once<u32>, Brand, 4, 1> for ValueKeeper32 {
        fn kept(&self) -> Option<Word<Once<u32>, Brand, 4, 1>> {
            self.0
        }

        fn forget(&mut self) {
            self.0 = None;
        }
    }

    /// Values buried by many threads at once are all swept, and each is dropped once.
    #[test]
    fn values_buried_on_many_threads_are_all_swept() {
        const THREADS: usize = 4;
        const EACH: usize = 200;
        // Small chunks and room for many: threads that reach the end of a chunk together each make one, and only one is the open chunk.
        let mut pool = Pool::<Once<std::sync::Arc<()>>, Brand, 16384, 1, 16>::new();
        let value = std::sync::Arc::new(());
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                scope.spawn(|| {
                    let mut lane = Lane::new();
                    for _ in 0..EACH {
                        let word = lane.grant(&pool).unwrap().place(value.clone()).into_word();
                        let mut keeper = SizedKeeper(Some(word));
                        pool.bury_from(&mut keeper);
                    }
                    lane.release(&pool);
                });
            }
        });
        assert_eq!(std::sync::Arc::strong_count(&value), 1 + THREADS * EACH);
        assert_eq!(pool.tend().sweep(), THREADS * EACH);
        assert_eq!(std::sync::Arc::strong_count(&value), 1);
    }

    /// A place that is named by a word, shared: what is in it is read by reference, and what it is given displaces what was there.
    #[test]
    fn an_entry_names_a_value_and_gives_the_displaced_one_dead() {
        use std::sync::Arc;
        let mut pool = Pool::<Once<Arc<u32>>, Brand, 8, 1>::new();
        let entry = Entry::<Once<Arc<u32>>, Brand, 8, 1>::empty();
        assert!(entry.get(&pool).is_none());

        let first = Arc::new(1);
        let dead = entry.name(pool.grant().unwrap().place(first.clone()));
        assert!(dead.is_none(), "nothing was there to displace");
        assert_eq!(entry.get(&pool).map(|v| **v), Some(1));

        let second = Arc::new(2);
        let dead = entry
            .name(pool.grant().unwrap().place(second.clone()))
            .expect("the first was displaced");
        assert_eq!(entry.get(&pool).map(|v| **v), Some(2));
        // The displaced value is dead and not dropped: a reader of it could not be ruled out, and it can still be read by its token.
        assert_eq!(
            pool.cells_of_dead(&dead)
                .and_then(|[cell]| cell.0.get())
                .map(|v| **v),
            Some(1)
        );
        assert_eq!(Arc::strong_count(&first), 2);
        pool.bury_dead(dead);
        assert_eq!(Arc::strong_count(&first), 2);
        assert_eq!(pool.tend().sweep(), 1);
        assert_eq!(Arc::strong_count(&first), 1);
        assert_eq!(Arc::strong_count(&second), 2);

        // Taken out, it names nothing, and what was in it is dead; given back whole to the one that holds the pool exclusively, it is
        // the value itself, and its slot is dealt again.
        let dead = entry.take().expect("the second was named");
        assert!(entry.get(&pool).is_none());
        assert!(entry.take().is_none());
        let value = pool
            .tend()
            .reclaim_with(dead, |[cell]| cell.0.take())
            .flatten();
        assert_eq!(value.map(|v| *v), Some(2));
        assert_eq!(Arc::strong_count(&second), 1);
        assert_eq!(pool.tend().sweep(), 0, "a reclaimed slot is not dead");
        let again = entry.name(pool.grant().unwrap().place(Arc::new(3)));
        assert!(again.is_none());
        assert_eq!(entry.get(&pool).map(|v| **v), Some(3));
    }

    /// A pool that is asked for a slot with no lane deals from the stack and then from the slots never given out, and says it is full when it
    /// has neither.
    #[test]
    fn a_pool_deals_one_slot_with_no_lane_and_says_when_it_is_full() {
        let mut pool = Pool::<Once<u8>, Brand, 2, 1>::new();
        let entry = Entry::<Once<u8>, Brand, 2, 1>::empty();
        let other = Entry::<Once<u8>, Brand, 2, 1>::empty();
        assert!(entry.name(pool.grant().unwrap().place(1)).is_none());
        assert!(other.name(pool.grant().unwrap().place(2)).is_none());
        assert!(pool.grant().is_err(), "both slots are named");
        let dead = entry.take().unwrap();
        assert!(pool.grant().is_err(), "a slot that is dead is not dealt");
        pool.bury_dead(dead);
        assert!(
            pool.grant().is_err(),
            "nor is one that is buried, until the sweep"
        );
        assert_eq!(pool.tend().sweep(), 1);
        assert!(entry.name(pool.grant().unwrap().place(3)).is_none());
        assert_eq!(entry.get(&pool), Some(&3));
        assert_eq!(other.get(&pool), Some(&2));
    }

    /// Threads that name values in one entry at once: every value is read whole by whoever reads it, each displaced value is given dead to
    /// exactly one of them, and what is left after the sweep is the one that the entry names.
    #[test]
    fn values_named_in_one_entry_by_many_threads_are_each_given_dead_once() {
        use std::sync::Arc;
        const THREADS: usize = 4;
        const EACH: usize = 300;
        let mut pool = Pool::<Once<Arc<usize>>, Brand, 16384, 1, 16>::new();
        let entry = Entry::<Once<Arc<usize>>, Brand, 16384, 1>::empty();
        let counted = Arc::new(0usize);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let (pool, entry, counted) = (&pool, &entry, &counted);
                scope.spawn(move || {
                    let mut lane = Lane::new();
                    for _ in 0..EACH {
                        let held = lane.grant(pool).unwrap().place(Arc::clone(counted));
                        if let Some(dead) = entry.name(held) {
                            pool.bury_dead(dead);
                        }
                        // Whatever is read is a whole value: the one named by the entry at that moment.
                        assert_eq!(entry.get(pool).map(|v| **v), Some(0));
                    }
                    lane.release(pool);
                });
            }
        });
        // One value is named; every other was displaced once and is dead, and none is dropped before the sweep.
        assert_eq!(Arc::strong_count(&counted), 1 + THREADS * EACH);
        assert_eq!(pool.tend().sweep(), THREADS * EACH - 1);
        assert_eq!(Arc::strong_count(&counted), 2);
    }

    /// What an entry names is taken by one of the threads that race to take it, and the others are given nothing.
    #[test]
    fn of_threads_that_take_what_an_entry_names_one_is_given_it() {
        use std::sync::atomic::AtomicUsize;
        use std::sync::atomic::Ordering::Relaxed;
        const THREADS: usize = 8;
        for _ in 0..200 {
            let pool = Pool::<Once<u8>, Brand, 8, 1>::new();
            let entry = Entry::<Once<u8>, Brand, 8, 1>::empty();
            assert!(entry.name(pool.grant().unwrap().place(7)).is_none());
            let given = AtomicUsize::new(0);
            std::thread::scope(|scope| {
                for _ in 0..THREADS {
                    scope.spawn(|| {
                        if let Some(dead) = entry.take() {
                            pool.bury_dead(dead);
                            given.fetch_add(1, Relaxed);
                        }
                    });
                }
            });
            assert_eq!(given.load(Relaxed), 1);
            assert!(entry.get(&pool).is_none());
        }
    }

    type Held16384 = Word<Once<std::sync::Arc<()>>, Brand, 16384, 1>;

    struct SizedKeeper(Option<Held16384>);

    impl Keeps<Once<std::sync::Arc<()>>, Brand, 16384, 1> for SizedKeeper {
        fn kept(&self) -> Option<Held16384> {
            self.0
        }

        fn forget(&mut self) {
            self.0 = None;
        }
    }

    #[test]
    fn a_list_as_a_word_is_read_and_given_back() {
        let mut pool = Small::new();
        let mut lane = Lane::new();
        let word = lane
            .grant(&pool)
            .unwrap()
            .fill([(1, 2), (3, 4)])
            .into_word();
        assert_eq!(word.len(), 2);
        let word = Word::from_bits(word.bits());
        assert_eq!(
            pool.list_at(word)
                .iter()
                .map(Cell::load)
                .collect::<Vec<_>>(),
            [(1, 2), (3, 4)]
        );
        assert_eq!(pool.list_at(word).last().map(Cell::load), Some((3, 4)));
        let mut keeper = Keeper(Some(word));
        pool.take_from(&mut keeper);
        assert!(keeper.0.is_none());
        // A place that forgot has nothing to give, so the slot is given back once.
        pool.take_from(&mut keeper);
        assert_eq!(pool.tend().sweep(), 0);
        let again = lane.grant(&pool).unwrap().fill([(9, 9)]);
        assert_eq!(pool.items(&again).collect::<Vec<_>>(), [(9, 9)]);
        // Given twice, a slot would be dealt twice and the pool would deal more lists than it has slots.
        let mut dealt = 1;
        let mut kept = vec![again];
        while let Ok(grant) = lane.grant(&pool) {
            kept.push(grant.fill([(0, 0)]));
            dealt += 1;
        }
        assert_eq!(dealt, 8);
    }

    /// A place that keeps a word: what an origin is to the pools of edges.
    struct Keeper(Option<Word<Pair, Brand, 8, 4>>);

    impl Keeps<Pair, Brand, 8, 4> for Keeper {
        fn kept(&self) -> Option<Word<Pair, Brand, 8, 4>> {
            self.0
        }

        fn forget(&mut self) {
            self.0 = None;
        }
    }

    #[test]
    fn a_lane_that_is_released_gives_what_it_holds_to_the_others() {
        let mut pool = Small::new();
        {
            let mut lane = Lane::new();
            drop(lane.grant(&pool).unwrap());
            // The lane took a batch (all eight were never given out) and holds seven.
            lane.release(&pool);
        }
        assert_eq!(pool.tend().sweep(), 0);
        let mut other = Lane::new();
        let all: Vec<_> = (0..8)
            .map(|i| other.grant(&pool).unwrap().fill([(i, i)]))
            .collect();
        assert_eq!(all.len(), 8);
        assert!(other.grant(&pool).is_err());
    }

    /// What a thread has written is read by reference from every thread, and given back by the thread that holds it.
    #[test]
    fn a_list_is_read_by_every_thread_and_its_slot_is_dealt_again_when_it_is_given_back() {
        let pool = Pool::<Pair, Brand, 8, 4>::new();
        let mut lane = Lane::new();
        let held = lane.grant(&pool).unwrap().fill([(1, 2), (3, 4)]);
        let stored: &Stored<Pair, Brand, 8, 4> = &held;
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    assert_eq!(pool.items(stored).collect::<Vec<_>>(), [(1, 2), (3, 4)]);
                });
            }
        });
        lane.retire(&pool, held);
        // The slot is dealt again.
        let again = lane.grant(&pool).unwrap().fill([(9, 9)]);
        assert_eq!(pool.items(&again).collect::<Vec<_>>(), [(9, 9)]);
    }

    /// Storage is allocated a chunk at a time as slots are first dealt: lists across several chunks are each their own, and read back whole.
    #[test]
    fn slots_across_many_chunks_are_distinct() {
        let pool = Pool::<Pair, Brand, 16384, 2>::new();
        let mut lane = Lane::new();
        let lists: Vec<_> = (0..9000)
            .map(|i| {
                lane.grant(&pool)
                    .unwrap()
                    .fill([(i, i + 1), (i + 2, i + 3)])
            })
            .collect();
        for (i, list) in (0u32..).zip(&lists) {
            assert_eq!(
                pool.items(list).collect::<Vec<_>>(),
                [(i, i + 1), (i + 2, i + 3)]
            );
        }
        assert_eq!(pool.chunks_made(), 3);
    }

    /// The directory grows as slots are dealt: lists that cross from the chunks held by the pool into segment after segment of the
    /// directory are each their own, read back whole, and exactly the chunks that were reached are made.
    #[test]
    fn a_pool_grows_through_the_segments_of_its_directory() {
        const SMALL: usize = 4;
        let pool = Pool::<Pair, Brand, 65536, 2, SMALL>::new();
        assert_eq!(pool.chunks_made(), 0);
        let mut lane = Lane::new();
        let lists: Vec<_> = (0..5_000u32)
            .map(|i| {
                lane.grant(&pool)
                    .unwrap()
                    .fill([(i, i + 1), (i + 2, i + 3)])
            })
            .collect();
        for (i, list) in (0u32..).zip(&lists) {
            assert_eq!(
                pool.items(list).collect::<Vec<_>>(),
                [(i, i + 1), (i + 2, i + 3)]
            );
        }
        // The lane takes slots a batch at a time, so the chunks made are those of the slots it took, and no more than a batch beyond.
        assert!(pool.chunks_made() >= 5_000usize.div_ceil(SMALL));
        assert!(pool.chunks_made() < 5_000usize.div_ceil(SMALL) + 64);
    }

    /// A word that names a slot in a segment that was never made reads as nothing, and cannot make one.
    #[test]
    fn a_word_into_a_segment_that_was_never_made_reads_nothing() {
        let pool = Pool::<Once<u32>, Brand, 1048576, 1, 4>::new();
        let far = Word::<Once<u32>, Brand, 1048576, 1>::from_bits(900_000);
        assert!(pool.get_at(far).is_none());
        assert_eq!(pool.chunks_made(), 0);
    }

    /// Threads that deal slots at once make the chunks and segments between them, each once: every list is read back as it was written.
    #[test]
    fn threads_that_grow_the_directory_together_do_not_share_a_slot() {
        const THREADS: u32 = 4;
        const EACH: u32 = 3_000;
        let pool = Pool::<Pair, Brand, 65536, 2, 4>::new();
        let read_back: Vec<u32> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|thread| {
                    let pool = &pool;
                    scope.spawn(move || {
                        let mut lane = Lane::new();
                        let lists: Vec<_> = (0..EACH)
                            .map(|i| {
                                let id = thread * EACH + i;
                                (id, lane.grant(pool).unwrap().fill([(id, 1), (id, 2)]))
                            })
                            .collect();
                        // A slot that another thread was dealt too would show what it wrote.
                        lists
                            .iter()
                            .filter(|(id, list)| {
                                pool.items(list).collect::<Vec<_>>() == [(*id, 1), (*id, 2)]
                            })
                            .count() as u32
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(read_back, vec![EACH; THREADS as usize]);
    }

    /// A pool of write-once cells is as full as it is sized, and says so at the grant.
    #[test]
    fn a_pool_of_write_once_cells_is_full_at_its_size() {
        let pool = Pool::<Once<u8>, Brand, 4, 1>::new();
        let mut lane = Lane::new();
        let mut placed = Vec::new();
        while let Ok(grant) = lane.grant(&pool) {
            placed.push(grant.place(1));
        }
        assert_eq!(placed.len(), 4);
    }

    /// A lane never grows, so it never allocates: what it cannot hold goes to the pool, and is dealt again from there once the pool is swept.
    #[test]
    fn a_lane_never_grows_and_what_it_cannot_hold_goes_to_the_pool() {
        let mut pool = Pool::<Pair, Brand, 256, 4>::new();
        let mut lane = Lane::new();
        let capacity = lane.held.capacity();
        let stored: Vec<_> = (0..200)
            .map(|i| lane.grant(&pool).unwrap().fill([(i, i)]))
            .collect();
        for list in stored {
            lane.retire(&pool, list);
        }
        assert_eq!(lane.held.capacity(), capacity);
        assert_eq!(lane.held.len(), HELD);
        assert_eq!(pool.tend().sweep(), 0);
        // All 200 are still to be had, from the lane and from the pool.
        let again: Vec<_> = (0..256)
            .map(|i| lane.grant(&pool).unwrap().fill([(i, i)]))
            .collect();
        assert_eq!(again.len(), 256);
        assert_eq!(lane.held.capacity(), capacity);
    }

    /// Threads that make lists, read them and give them back through one pool: every list is as it was written, and no slot is on two
    /// lists at once. No thread waits for another to give a slot back: each deals from its own lane, and when the threads are done what they
    /// gave back is dealt once more, and only once.
    #[test]
    fn lists_made_on_many_threads_are_read_whole_and_slots_are_not_shared() {
        const THREADS: u32 = 4;
        const ROUNDS: u32 = 2_000;
        const AT_ONCE: u32 = 8;
        let mut pool = Pool::<Pair, Brand, 4096, 4, 16>::new();
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let pool = &pool;
                scope.spawn(move || {
                    let mut lane = Lane::new();
                    for round in 0..ROUNDS {
                        let lists: Vec<_> = (0..AT_ONCE)
                            .map(|k| {
                                let id = (thread * ROUNDS + round) * AT_ONCE + k;
                                let stored = lane.grant(pool).unwrap().fill([(id, 1), (id, 2)]);
                                (id, stored)
                            })
                            .collect();
                        // A slot that another thread was dealt too would be overwritten by it in the meantime.
                        std::thread::yield_now();
                        for (id, stored) in &lists {
                            assert_eq!(
                                pool.items(stored).collect::<Vec<_>>(),
                                [(*id, 1), (*id, 2)]
                            );
                        }
                        for (_, stored) in lists {
                            lane.retire(pool, stored);
                        }
                    }
                    lane.release(pool);
                });
            }
        });
        assert_eq!(pool.tend().sweep(), 0);
        let mut lane = Lane::new();
        let mut all = Vec::new();
        while let Ok(grant) = lane.grant(&pool) {
            all.push(grant.fill([(0, 0)]));
        }
        assert_eq!(all.len(), 4096);
    }
}
