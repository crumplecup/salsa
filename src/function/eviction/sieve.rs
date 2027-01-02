//! An implementation of the SIEVE cache eviction algorithm described in the
//! [NSDI '24 paper]. The [SIEVE project website] provides a visual explanation.
//!
//! # How SIEVE works
//!
//! SIEVE keeps keys in a queue in the order they were added. A key is resident
//! while it is in the queue. Each resident key has a `visited` bit. The hand
//! points to the next key to inspect, starting with the oldest key.
//!
//! - New residents enter at the newest end with `visited = false`.
//! - Reading a resident key sets `visited = true` without moving the key.
//! - When space is needed, the hand starts at its current position and inspects
//!   residents toward the newest end. It stops as soon as it evicts an
//!   unvisited resident. A visited resident instead gets a second chance: its
//!   visited bit is cleared and the hand advances to the next newer resident.
//! - The next time space is needed, the hand resumes at the resident after the
//!   previous victim. Across eviction requests, it therefore moves toward newer
//!   residents, wrapping to the oldest after passing the newest.
//!
//! For example, `*` marks a visited resident:
//!
//! ```text
//! newest                         oldest
//!   [D]      [C*]      [B]      [A*]
//!                                  ^ hand
//!
//! inspect A*: clear its visited bit, advance to B
//! inspect B:  B is unvisited, so evict B
//! next hand:  C*
//! ```
//!
//! The visited bit records whether the key was read after it was added to the
//! queue or after the hand last cleared the bit.
//!
//! ## Bounded selection
//!
//! Concurrent reads can set visited bits again while SIEVE scans the queue. To
//! avoid holding the mutex indefinitely, SIEVE limits the scan to two passes. If
//! it still has not selected a key, it selects the next key even if it is visited.
//!
//! # Implementation
//!
//! SIEVE separates the state needed for reads from the state needed to manage
//! the queue. This lets threads read resident keys without taking a mutex.
//!
//! `state_pages` stores the atomic resident and visited bits. The state mutex
//! protects the queue and pending evictions.
//!
//! The queue is split into two deques at the hand. `passed` contains the
//! older keys that the hand has already inspected. `candidates` contains
//! the keys from the hand to the newest key. Both deques store keys from
//! oldest to newest. When `candidates` is empty, SIEVE swaps the deques to
//! wrap the hand.
//!
//! The resulting layout is:
//!
//! ```text
//! Sieve
//! ├── capacity
//! ├── state_pages: StatePages         lock-free hit state
//! │   └── StatePageCell               lazily owns one StatePage allocation
//! │       └── StatePage               state for 1,024 table slots
//! │           ├── resident/visited bits
//! │           └── pending-page queue index
//! └── state: CachePadded<Mutex<State>> admission and eviction state
//!     ├── passed: VecDeque<u32>       residents before the hand
//!     ├── candidates: VecDeque<u32>   residents from the hand to newest
//!     └── pending_pages: Vec<PendingPage>
//!         └── 1,024-bit bitmap        selected slots awaiting validation
//! ```
//!
//! On a read, SIEVE looks up the [`StatePage`] for the key. If the key is
//! resident, SIEVE sets its visited bit atomically and returns. If the key
//! is not resident, or is removed before the read can mark it, SIEVE takes
//! the state mutex to add it to the queue.
//!
//! State pages must remain valid while other threads access them. Reads and
//! eviction can update the same bits concurrently, so the bit updates must
//! also be atomic.
//!
//! ## State-page mapping without a hash map
//!
//! SIEVE uses [`Id::index`] to find the resident and visited bits without
//! hashing. Each state page covers 1,024 table slots and uses 256 bytes for
//! these bits. Pages are allocated on first use.
//!
//! ## Deferred eviction
//!
//! When the queue is full, SIEVE selects a key for eviction to make room
//! for the next key. Selecting keys immediately is important for correctness.
//! If SIEVE waited until the next sweep, keys could receive additional
//! second chances, changing which values survive. It also keeps the queue
//! within its configured capacity.
//!
//! SIEVE removes the selected key from the queue and clears its resident
//! bit. However, Salsa cannot immediately drop the memo value because
//! queries may still hold references to it. Instead, SIEVE records the key
//! for eviction at the next sweep.
//!
//! To keep the memory overhead small, SIEVE groups pending evictions by
//! state page. Each [`PendingPage`] stores a page number and a 1,024-bit
//! bitmap, with one bit for each slot selected for eviction. The state page
//! stores an index into `State::pending_pages`, allowing SIEVE to update
//! the bitmap directly when selecting another key from the same page.
//!
//! Between selection and the sweep, a query may read the selected key
//! again. The memo value is still available, so SIEVE can reuse it and
//! add the key back to the queue. Its pending bit remains set. During
//! the sweep, SIEVE therefore checks the pending bitmap against the
//! resident bits and only evicts values whose keys are still absent
//! from the queue.
//!
//! ## Synchronization
//!
//! SIEVE uses a mutex to protect the queue and select keys for eviction.
//! Reads of resident keys do not take this mutex. Instead, they use atomic
//! operations to set the visited bit. This allows reads and eviction to
//! run concurrently.
//!
//! Each key has a resident bit and a visited bit in the same atomic word.
//! A read can only set the visited bit while the resident bit is set.
//! If eviction clears the resident bit first, the read must acquire the
//! mutex to add the key back to the queue. This ensures that a concurrent
//! read cannot mark a key as visited after it has been removed.
//!
//! The bits use relaxed memory ordering because they only track eviction
//! state. Salsa synchronizes access to the memo values separately.
//!
//! State pages are allocated on demand and shared between threads.
//! [`StatePageCell`] uses release ordering when publishing a new page
//! and acquire ordering when reading its pointer. This ensures that
//! readers see a fully initialized page. Once allocated, a page remains
//! valid until SIEVE is disabled or dropped.
//!
//! [NSDI '24 paper]: https://www.usenix.org/conference/nsdi24/presentation/zhang-yazhuo
//! [SIEVE project website]: https://cachemon.github.io/SIEVE-website/

use std::collections::VecDeque;

use crate::Id;
use crate::sync::Mutex;
use crate::sync::atomic::Ordering;

use super::{EvictionPolicy, HasCapacity, PageVisits, Pages};
use crossbeam_utils::CachePadded;

/// SIEVE eviction policy.
///
/// New entries join the queue with their visited bit clear. A cache hit
/// atomically sets that bit without moving the entry in the queue.
pub struct Sieve {
    /// Maximum number of residents. Zero disables SIEVE entirely.
    ///
    /// Mutation requires `&mut self`, so hit paths can read this without an
    /// atomic or the state mutex.
    capacity: usize,

    /// What a disabled policy had queued, to be forgotten at the next sweep: the bits of its slots are in the pages of the memos, which
    /// only a sweep can find.
    forgotten: Option<State>,

    /// What the last sweep chose, which is the buffer that the next one fills.
    victims: Vec<Id<crate::table::column::Many>>,

    /// Tracks the keys in insertion order, the current position of the hand,
    /// and the keys selected for eviction at the next sweep.
    ///
    /// Padding keeps queue updates from invalidating the cache lines that
    /// resident hits read for `capacity`.
    state: CachePadded<Mutex<State>>,
}

impl EvictionPolicy for Sieve {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            forgotten: None,
            victims: Vec::new(),
            state: CachePadded::new(Mutex::new(State::with_capacity(capacity))),
        }
    }

    #[inline]
    fn record_use<'v, P: Pages>(
        &self,
        id: Id<crate::table::column::Many>,
        visits: impl FnOnce() -> Option<&'v PageVisits>,
        pages: impl FnOnce() -> P,
    ) {
        if self.capacity == 0 {
            return;
        }
        let Some(page) = visits().map(StatePage) else {
            return;
        };
        let (_, offset) = state_page_number_and_offset(id.slot_index());
        if page.record_use(offset) {
            return;
        }

        self.record_admission(id, page, pages);
    }

    fn evicted<'s>(
        &'s mut self,
        pages: &impl Pages,
        _limits: &super::Limits,
    ) -> &'s [Id<crate::table::column::Many>] {
        self.victims.clear();
        if let Some(forgotten) = self.forgotten.take() {
            forgotten.forget(pages);
        }
        let capacity = self.capacity;
        if capacity == 0 {
            return &[];
        }

        let victims = &mut self.victims;
        let state = self.state.get_mut();
        // A capacity that was lowered is met here, where the pages of the slots to choose among can be found.
        while state.len() > capacity {
            state.schedule_eviction(pages);
        }
        // Pop from the end so the remaining pages keep their indexes if
        // dropping a memo panics. Unfinished evictions on this page are lost.
        while let Some(pending_page) = state.pending_pages.pop() {
            let Some(page) = pages
                .of(pending_page.page_number.first_slot())
                .map(StatePage)
            else {
                continue;
            };
            page.clear_pending_page_index(state.pending_pages.len());

            pending_page.for_each_evicted_offset(page, |offset| {
                victims.push(slot_id(pending_page.page_number, offset));
            });
        }

        // Sparse ids can temporarily queue one page per resident. Once empty,
        // retain only a small amount of storage relative to a dense cache.
        state
            .pending_pages
            .shrink_to(capacity.div_ceil(STATE_PAGE_LEN).saturating_mul(2));
        victims
    }
}

impl HasCapacity for Sieve {
    fn set_capacity(&mut self, capacity: usize) {
        self.capacity = capacity;
        if capacity == 0 {
            let queued = std::mem::take(self.state.get_mut());
            let forgotten = self.forgotten.get_or_insert_with(State::default);
            forgotten.passed.extend(queued.passed);
            forgotten.candidates.extend(queued.candidates);
            forgotten.pending_pages.extend(queued.pending_pages);
        } else {
            self.state.get_mut().reserve_capacity(capacity);
        }
    }
}

impl Sieve {
    fn record_admission<P: Pages>(
        &self,
        id: Id<crate::table::column::Many>,
        page: StatePage<'_>,
        pages: impl FnOnce() -> P,
    ) {
        let (_, offset) = state_page_number_and_offset(id.slot_index());
        let mut state = self.state.lock();

        // Another thread may have admitted the slot before we acquired the mutex.
        if page.record_use(offset) {
            return;
        }

        // A capacity that was lowered has not been met yet: room is made for the slot.
        if state.len() >= self.capacity {
            let pages = pages();
            loop {
                state.schedule_eviction(&pages);
                if state.len() < self.capacity {
                    break;
                }
            }
        }

        state.candidates.push_back(id.slot_index());
        page.admit(offset);
    }
}

/// Tracks the queue, the hand, and pending evictions.
///
/// The following invariants hold between mutations.
///
/// - The queue consists of `passed` followed by `candidates`, ordered
///   from oldest to newest. The hand points to the first key in `candidates`.
/// - Every resident slot appears exactly once in either `passed` or
///   `candidates`. Every slot in these deques has its resident bit set.
/// - Each state page appears at most once in `pending_pages`. Its
///   `pending_page_index` stores its position in the vector plus one.
///   Zero means the page has no entry in the vector.
#[derive(Default)]
struct State {
    /// Slots given a second chance since the last wrap, oldest first.
    passed: VecDeque<u32>,
    /// Slots from the hand to the newest admission, oldest first.
    candidates: VecDeque<u32>,
    /// Stores one entry per page, with a bitmap of slots selected for eviction.
    /// This reduces memory usage and lets the sweep look up each page only once.
    pending_pages: Vec<PendingPage>,
}

impl State {
    fn with_capacity(capacity: usize) -> Self {
        // Either deque can hold all residents. Reserve both to avoid growing
        // a buffer under the admission mutex when the hand crosses a hot set.
        Self {
            passed: VecDeque::with_capacity(capacity),
            candidates: VecDeque::with_capacity(capacity),
            pending_pages: Vec::new(),
        }
    }

    /// Makes every slot that was queued absent in the pages of the memos, and the pages without a pending entry: what a policy that is
    /// disabled leaves behind.
    fn forget(self, pages: &impl Pages) {
        for &slot in self.passed.iter().chain(&self.candidates) {
            let (_, offset) = state_page_number_and_offset(slot);
            if let Some(page) = pages.of(slot).map(StatePage) {
                page.clear_resident(offset);
            }
        }
        for pending in &self.pending_pages {
            if let Some(page) = pages.of(pending.page_number.first_slot()).map(StatePage) {
                page.reset_pending_page_index();
            }
        }
    }

    fn reserve_capacity(&mut self, capacity: usize) {
        self.passed
            .reserve_exact(capacity.saturating_sub(self.passed.len()));
        self.candidates
            .reserve_exact(capacity.saturating_sub(self.candidates.len()));
    }

    fn len(&self) -> usize {
        self.passed.len() + self.candidates.len()
    }

    fn schedule_eviction(&mut self, pages: &impl Pages) {
        // Allow two passes in case concurrent reads set visited bits again.
        // Then force an eviction to avoid scanning indefinitely.
        let mut budget = self.len().saturating_mul(2);
        // The hand passes the slots of a page one after the other: the page is looked for when the hand reaches a new one.
        let mut here: Option<(StatePageNumber, StatePage<'_>)> = None;
        loop {
            let slot = self
                .candidates
                .pop_front()
                .expect("non-empty resident queue");
            let (number, offset) = state_page_number_and_offset(slot);
            let page = match here {
                Some((at, page)) if at == number => page,
                _ => {
                    let Some(page) = pages.of(slot).map(StatePage) else {
                        continue;
                    };
                    here = Some((number, page));
                    page
                }
            };

            let keep = if budget == 0 {
                std::hint::cold_path();
                // Concurrent hits re-marked every candidate. Force progress.
                page.clear_resident(offset);
                false
            } else {
                budget -= 1;
                page.grant_second_chance(offset)
            };

            if keep {
                self.passed.push_back(slot);
            }

            // Wrap immediately, even after removing the newest resident.
            // Otherwise an incoming slot would jump ahead of the survivors.
            if self.candidates.is_empty() {
                std::mem::swap(&mut self.passed, &mut self.candidates);
            }

            if !keep {
                self.mark_pending(number, page, offset);
                return;
            }
        }
    }

    #[inline]
    fn mark_pending(
        &mut self,
        number: StatePageNumber,
        page: StatePage<'_>,
        offset: StatePageOffset,
    ) {
        let queue_index = page.pending_page_index().unwrap_or_else(|| {
            let index = self.pending_pages.len();
            self.pending_pages.push(PendingPage::new(number));
            page.set_pending_page_index(index);
            index
        });
        let pending = &mut self.pending_pages[queue_index];
        debug_assert_eq!(pending.page_number, number);
        pending.mark(offset);
    }
}

const SLOTS_PER_PENDING_WORD: usize = u64::BITS as usize;
const PENDING_WORDS: usize = STATE_PAGE_LEN / SLOTS_PER_PENDING_WORD;

/// Tracks slots selected for eviction from one [`StatePage`].
///
/// Each set bit in `pending` identifies a slot selected for eviction.
/// Adding a key back to the queue sets its resident bit. The sweep
/// checks this bit and keeps the memo value if it is set.
struct PendingPage {
    /// The page containing the selected slots.
    page_number: StatePageNumber,
    /// A bitmap of slots selected for eviction.
    pending: [u64; PENDING_WORDS],
}

impl PendingPage {
    #[inline]
    fn new(page_number: StatePageNumber) -> Self {
        Self {
            page_number,
            pending: [0; PENDING_WORDS],
        }
    }

    #[inline]
    fn mark(&mut self, offset: StatePageOffset) {
        let (word, pending_mask) = offset.pending_word();
        self.pending[word] |= pending_mask;
    }

    /// Visits non-resident pending slots in ascending page-offset order.
    ///
    /// This intentionally uses a callback instead of an iterator. An iterator
    /// must preserve the current word and word index across calls to `next`;
    /// measured iterator versions increased `fill_and_evict` instructions.
    fn for_each_evicted_offset(&self, page: StatePage<'_>, mut f: impl FnMut(StatePageOffset)) {
        for (word_index, &pending) in self.pending.iter().enumerate() {
            if pending == 0 {
                continue;
            }

            // The drain has exclusive access to the policy. A pending slot
            // that was re-admitted must keep its memo.
            let mut pending = pending & !page.resident_bits(word_index);
            while pending != 0 {
                let bit = pending.trailing_zeros() as usize;
                let offset = StatePageOffset::new(word_index * SLOTS_PER_PENDING_WORD + bit);
                f(offset);
                pending &= pending - 1;
            }
        }
    }
}

/// Number of low slot-index bits used for the offset within a state page: a state page is the part of a page of the memos that is of one
/// query, which holds what the policy keeps of its slots.
const STATE_PAGE_LEN_BITS: usize = crate::table::PAGE_LEN_BITS;
/// Number of table slots represented by one state page.
const STATE_PAGE_LEN: usize = crate::table::PAGE_LEN;

/// The number of a state page: the high bits of the index of a slot, so fewer than 2^25.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StatePageNumber(u32);

impl StatePageNumber {
    /// The number of the page of a slot.
    #[inline(always)]
    const fn of_slot(slot: u32) -> Self {
        Self(slot >> STATE_PAGE_LEN_BITS)
    }

    #[inline(always)]
    const fn get(self) -> usize {
        self.0 as usize
    }

    /// The index of the first slot of the page, which finds it.
    #[inline(always)]
    const fn first_slot(self) -> u32 {
        self.0 << STATE_PAGE_LEN_BITS
    }
}

/// Resident and visited bits stored for each id in a [`StatePage`].
const SLOT_STATE_BITS: usize = 2;
/// Number of ids represented by one resident/visited word.
const SLOTS_PER_STATE_WORD: usize = u64::BITS as usize / SLOT_STATE_BITS;
const STATE_WORDS: usize = STATE_PAGE_LEN / SLOTS_PER_STATE_WORD;
const _: () = assert!(STATE_WORDS == crate::table::column::VISIT_WORDS);

/// Stores eviction state for [`STATE_PAGE_LEN`] consecutive table slots.
///
/// Each slot has a resident bit and a visited bit in the same atomic word.
/// This ensures that a concurrent read can only mark a slot as visited
/// while it is still resident. If eviction removes the slot first, the
/// read must add it back to the queue.
#[derive(Clone, Copy)]
struct StatePage<'p>(
    /// Each word holds 32 visited bits in the low half and the corresponding resident bits in the high half. If a slot's visited bit is
    /// set, its resident bit is also set.
    ///
    /// The word of the page holds the position in `State::pending_pages`, counting from one: zero means the page has no pending entry.
    /// Updates must keep this index consistent with `State::pending_pages`. The state mutex prevents concurrent admissions from adding
    /// the same page twice. Code with `&mut Sieve`, such as the sweep, can update both without locking because no other thread can
    /// access the policy. The words are atomic because the pages of the memos are shared between threads.
    &'p PageVisits,
);

impl StatePage<'_> {
    /// Marks the slot as visited if it is resident.
    ///
    /// Returns `false` if the slot needs to be admitted.
    #[inline]
    fn record_use(&self, offset: StatePageOffset) -> bool {
        let (word, resident_mask, visited_mask) = offset.state_word();
        let word = self.0.word(word);
        let mut state = word.load(Ordering::Relaxed);

        // Most hits are already visited. Only unvisited slots need the
        // resident mask and compare-and-exchange loop.
        if state as u32 & visited_mask as u32 != 0 {
            return true;
        }

        loop {
            // Not resident. The caller must return to the admission path.
            if state & resident_mask == 0 {
                return false;
            }

            // Set the visited bit. If another thread changed the word,
            // check whether the slot is still resident or already visited.
            match word.compare_exchange_weak(
                state,
                state | visited_mask,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(new_state) if new_state & visited_mask != 0 => return true,
                Err(new_state) => state = new_state,
            }
        }
    }

    /// Marks a slot resident and unvisited, including a pending victim being
    /// re-admitted before its memo value is deleted.
    fn admit(&self, offset: StatePageOffset) {
        let (word, resident_mask, visited_mask) = offset.state_word();
        // We checked that the slot was absent under the admission mutex.
        // A concurrent hit can only mark a resident slot, so both bits are
        // still clear. Setting just the resident bit preserves neighboring slots.
        let old = self.0.word(word).fetch_or(resident_mask, Ordering::Relaxed);
        debug_assert_eq!(old & (resident_mask | visited_mask), 0);
    }

    /// Atomically grants a second chance or makes an unvisited slot
    /// non-resident and eligible for pending eviction.
    #[inline]
    fn grant_second_chance(&self, offset: StatePageOffset) -> bool {
        let (word, resident_mask, visited_mask) = offset.state_word();
        let word = self.0.word(word);
        let mut state = word.load(Ordering::Relaxed);

        loop {
            debug_assert_ne!(
                state & resident_mask,
                0,
                "queued slot should have a resident state bit"
            );

            let visited = state & visited_mask != 0;
            if visited {
                // Only selection can clear this bit, and we hold the admission
                // mutex. Changes to neighboring slots need not trigger a retry.
                word.fetch_and(!visited_mask, Ordering::Relaxed);
                return true;
            }
            let new_state = state & !resident_mask;
            match word.compare_exchange_weak(state, new_state, Ordering::Relaxed, Ordering::Relaxed)
            {
                Ok(_) => return false,
                Err(new_state) => state = new_state,
            }
        }
    }

    /// Combines the resident bits from two state words into
    /// a bitmap that matches the layout of `PendingPage::pending`.
    fn resident_bits(&self, pending_word: usize) -> u64 {
        let lo = self.0.word(2 * pending_word).load(Ordering::Relaxed);
        let hi = self.0.word(2 * pending_word + 1).load(Ordering::Relaxed);
        (lo >> 32) | (hi & (u64::MAX << 32))
    }

    #[inline]
    fn pending_page_index(&self) -> Option<usize> {
        match self.0.page().load(Ordering::Relaxed) as u32 {
            0 => None,
            index => Some((index - 1) as usize),
        }
    }

    #[inline]
    fn set_pending_page_index(&self, index: usize) {
        debug_assert!(self.pending_page_index().is_none());
        self.0.page().store(index as u64 + 1, Ordering::Relaxed);
    }

    fn clear_pending_page_index(&self, index: usize) {
        debug_assert_eq!(self.pending_page_index(), Some(index));
        self.0.page().store(0, Ordering::Relaxed);
    }

    /// Says that the page has no pending entry, whatever it had.
    fn reset_pending_page_index(&self) {
        self.0.page().store(0, Ordering::Relaxed);
    }

    /// Atomically marks the slot at `offset` absent by clearing its resident and
    /// visited bits.
    #[inline]
    fn clear_resident(&self, offset: StatePageOffset) {
        let (word, resident_mask, visited_mask) = offset.state_word();
        self.0
            .word(word)
            .fetch_and(!(resident_mask | visited_mask), Ordering::Relaxed);
    }
}

/// Offset of one table slot within a [`StatePage`].
///
/// Values are in `0..STATE_PAGE_LEN`. Keeping the offset distinct from other
/// indexes prevents accidentally using a resident, pending-queue, or table-page
/// index to access the state-page bitmaps.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct StatePageOffset(usize);

impl StatePageOffset {
    const fn new(offset: usize) -> Self {
        debug_assert!(offset < STATE_PAGE_LEN);
        Self(offset)
    }

    const fn get(self) -> usize {
        self.0
    }

    /// Returns the word index, resident mask, and visited mask in
    /// [`StatePage::state`].
    const fn state_word(self) -> (usize, u64, u64) {
        let offset = self.get();
        let bit = offset % SLOTS_PER_STATE_WORD;
        let visited_mask = (1u32 << bit) as u64;
        let resident_mask = visited_mask << SLOTS_PER_STATE_WORD;
        (offset / SLOTS_PER_STATE_WORD, resident_mask, visited_mask)
    }

    /// Returns the word index and one-bit mask in [`PendingPage::pending`].
    const fn pending_word(self) -> (usize, u64) {
        let offset = self.get();
        let bit = offset % SLOTS_PER_PENDING_WORD;
        (offset / SLOTS_PER_PENDING_WORD, 1 << bit)
    }
}

/// Splits the table-slot index of an id into a state-page number and offset.
///
/// SIEVE state follows the physical table slot, so the generation component of
/// the id is intentionally not part of this mapping.
#[inline]
const fn state_page_number_and_offset(slot: u32) -> (StatePageNumber, StatePageOffset) {
    let offset = StatePageOffset::new(slot as usize & (STATE_PAGE_LEN - 1));
    (StatePageNumber::of_slot(slot), offset)
}

/// Reconstructs the physical table-slot id used by memo eviction.
///
/// Memo lookup uses only [`Id::index`]; the generation is irrelevant here.
fn slot_id(
    page_number: StatePageNumber,
    offset: StatePageOffset,
) -> Id<crate::table::column::Many> {
    let id = (page_number.get() << STATE_PAGE_LEN_BITS) | offset.get();
    // Callers recombine a page number and offset originally produced by `state_page_number_and_offset` for an
    // existing id, so the index is in range and the clamp does not act.
    Id::clamped(id as u32).of_kind()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pages of what the policy keeps, as the pages of the memos hold them: one for every page of slots a test uses.
    struct Store(Vec<PageVisits>);

    impl Store {
        fn new() -> Self {
            Self((0..4).map(|_| PageVisits::new()).collect())
        }

        fn of(&self, slot: u32) -> Option<&PageVisits> {
            self.0.get(StatePageNumber::of_slot(slot).get())
        }
    }

    struct View<'a>(&'a Store);

    impl Pages for View<'_> {
        fn of(&self, slot: u32) -> Option<&PageVisits> {
            self.0.of(slot)
        }
    }

    fn id(index: u32) -> Id<crate::table::column::Many> {
        assert!(index < Id::MAX_U32);
        Id::from_bits(u64::from(index) + 1).of_kind()
    }

    fn used(sieve: &Sieve, store: &Store, id: Id<crate::table::column::Many>) {
        sieve.record_use(id, || store.of(id.index()), || View(store));
    }

    fn drain_evicted(sieve: &mut Sieve, store: &Store) -> Vec<Id<crate::table::column::Many>> {
        sieve
            .evicted(&View(store), &crate::function::Limits::default())
            .to_vec()
    }

    #[test]
    fn evicting_the_newest_wraps_the_hand_before_admission() {
        crate::in_execution(|| {
            let store = Store::new();
            let mut sieve = Sieve::new(2);
            used(&sieve, &store, id(0));
            used(&sieve, &store, id(0));
            used(&sieve, &store, id(1));
            used(&sieve, &store, id(2));
            assert_eq!(drain_evicted(&mut sieve, &store), [id(1)]);

            // The hand wrapped to the survivor 0 before 2 joined the queue.
            used(&sieve, &store, id(3));
            assert_eq!(drain_evicted(&mut sieve, &store), [id(0)]);
        });
    }

    #[test]
    fn resizing_preserves_pending_evictions_and_survivors() {
        crate::in_execution(|| {
            let store = Store::new();
            let mut sieve = Sieve::new(3);
            used(&sieve, &store, id(0));
            used(&sieve, &store, id(1));
            used(&sieve, &store, id(2));

            sieve.set_capacity(1);
            sieve.set_capacity(2);
            used(&sieve, &store, id(3));
            assert_eq!(drain_evicted(&mut sieve, &store), [id(0), id(1)]);

            used(&sieve, &store, id(4));
            assert_eq!(drain_evicted(&mut sieve, &store), [id(2)]);
        });
    }

    #[test]
    fn disabling_discards_residents_and_ignores_uses() {
        crate::in_execution(|| {
            let store = Store::new();
            let mut sieve = Sieve::new(1);
            let resident = id(0);
            let ignored_while_disabled = id(1);
            let incoming = id(2);

            used(&sieve, &store, resident);
            sieve.set_capacity(0);
            used(&sieve, &store, ignored_while_disabled);
            assert!(drain_evicted(&mut sieve, &store).is_empty());

            sieve.set_capacity(1);
            used(&sieve, &store, resident);
            used(&sieve, &store, incoming);
            assert_eq!(drain_evicted(&mut sieve, &store), [resident]);
        });
    }

    #[test]
    fn drain_preserves_readmitted_slots_in_both_halves_of_a_pending_word() {
        crate::in_execution(|| {
            let store = Store::new();
            let mut sieve = Sieve::new(2);
            used(&sieve, &store, id(30));
            used(&sieve, &store, id(31));
            used(&sieve, &store, id(32));
            used(&sieve, &store, id(63));
            used(&sieve, &store, id(64));

            // Both slots were selected and then re-admitted before the drain.
            used(&sieve, &store, id(31));
            used(&sieve, &store, id(32));
            assert_eq!(drain_evicted(&mut sieve, &store), [id(30), id(63), id(64)]);
        });
    }

    #[test]
    fn a_page_that_was_swept_is_queued_on_again() {
        crate::in_execution(|| {
            let store = Store::new();
            let mut sieve = Sieve::new(1);
            let second = STATE_PAGE_LEN as u32;
            used(&sieve, &store, id(0));
            used(&sieve, &store, id(second));
            used(&sieve, &store, id(second + 1));
            used(&sieve, &store, id(second + 2));
            let mut first = drain_evicted(&mut sieve, &store);
            first.sort();
            assert_eq!(first, [id(0), id(second), id(second + 1)]);

            // Queue a fresh victim on a page that was popped.
            used(&sieve, &store, id(second + 3));
            assert_eq!(drain_evicted(&mut sieve, &store), [id(second + 2)]);
        });
    }

    #[test]
    fn state_page_number_covers_largest_id() {
        let id = id(Id::MAX_U32 - 1);
        let (page_number, offset) = state_page_number_and_offset(id.index());

        assert_eq!(slot_id(page_number, offset), id);
    }
}
