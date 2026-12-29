use crate::Database;
use crossbeam_utils::CachePadded;
use rustc_hash::FxBuildHasher;
use std::hash::BuildHasher;
use std::num::NonZeroU32;

use crate::key::DatabaseKeyIndex;
use crate::plumbing::DbLocal;
use crate::runtime::{
    BlockOnTransferredOwner, BlockResult, BlockTransferredResult, Running, WaitResult,
};
use crate::sync::atomic::Ordering;
use crate::sync::{Mutex, ThreadNo, max_parallelism, thread};
use crate::table::column::ClaimCell;
use crate::tracing;
use crate::zalsa::Zalsa;
use crate::{Id, IngredientIndex};

/// The lock of one shard of a [`SyncTable`], which is the only way to read or write the cell of a claim: a cell is read and written
/// only by whoever holds the lock of the shard that its key is in, so that a claim, a release and a transfer see one another in turn.
pub(crate) struct SyncGuard<'me> {
    /// Held for as long as the guard is: the lock is what the guard is the proof of.
    _held: crate::sync::MutexGuard<'me, ()>,
}

impl<'me> SyncGuard<'me> {
    /// Takes the lock of the shard.
    #[inline(always)]
    fn of(shard: &'me SyncShard) -> Self {
        Self {
            _held: shard.lock.lock(),
        }
    }

    /// What the cell says.
    #[inline(always)]
    fn state(&self, cell: &ClaimCell) -> ClaimState {
        ClaimState(cell.word().load(Ordering::Relaxed))
    }

    /// Say it in the cell. The lock of the shard orders this with every other read and write of the cell.
    #[inline(always)]
    fn put(&mut self, cell: &ClaimCell, state: ClaimState) {
        cell.word().store(state.0, Ordering::Relaxed);
    }

    /// Leave the cell free, and say what it held.
    #[inline(always)]
    fn take(&mut self, cell: &ClaimCell) -> ClaimState {
        let state = self.state(cell);
        self.put(cell, ClaimState::FREE);
        state
    }
}

/// What the cell of the claim of a query at a slot says, as a type that only this module makes: nobody has it, or a thread has it, or its
/// ownership was transferred to another query; and what is true of the claim while someone has it.
///
/// A word of the cell is read as one, so no other bits of it mean anything, and a thread number is only what the cell was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ClaimState(u64);

impl ClaimState {
    const FREE: Self = Self(0);

    const OWNER: u64 = 0b11;
    const THREAD: u64 = 0b01;
    const TRANSFERRED: u64 = 0b10;
    /// Set if any other queries are blocked, waiting for this query to complete.
    const ANYONE_WAITING: u64 = 1 << 2;
    /// Whether any other query has transferred its lock ownership to this query. This is only an optimization so that the expensive
    /// unblocking of transferred queries can be skipped if `false`. It might be `true` in cases where queries *were* transferred to this
    /// query, but have since then been transferred to another query (in a later iteration).
    const TRANSFER_TARGET: u64 = 1 << 3;
    /// Whether this query has been claimed by the query that currently owns it.
    ///
    /// If `a` has been transferred to `b` and the stack for t1 is `b -> a`, then `a` can be claimed and `claimed_twice` is set to `true`.
    /// However, t2 won't be able to claim `a` because it doesn't own `b`.
    const CLAIMED_TWICE: u64 = 1 << 4;
    const THREAD_SHIFT: u32 = 32;
    /// Where the number of the thread is, which the owner bits and the flags are not.
    const THREAD_BITS: u64 = u64::MAX << Self::THREAD_SHIFT;

    /// A claim by a thread that has just made it: nobody waits, nothing was transferred to it.
    #[inline(always)]
    const fn claimed_by(thread: ThreadNo) -> Self {
        Self(Self::THREAD | ((thread.get() as u64) << Self::THREAD_SHIFT))
    }

    #[cfg(all(test, not(shuttle)))]
    #[inline(always)]
    const fn is_free(self) -> bool {
        self.0 & Self::OWNER == 0
    }

    /// Who has the claim, if anyone.
    #[inline(always)]
    fn owner(self) -> Option<SyncOwner> {
        match self.0 & Self::OWNER {
            Self::THREAD => {
                // A claim of a thread holds the number that the thread was given, which is not zero.
                let number = NonZeroU32::new((self.0 >> Self::THREAD_SHIFT) as u32)?;
                Some(SyncOwner::Thread(ThreadNo::from_cell(number)))
            }
            Self::TRANSFERRED => Some(SyncOwner::Transferred),
            _ => None,
        }
    }

    #[inline(always)]
    const fn anyone_waiting(self) -> bool {
        self.0 & Self::ANYONE_WAITING != 0
    }

    #[inline(always)]
    const fn is_transfer_target(self) -> bool {
        self.0 & Self::TRANSFER_TARGET != 0
    }

    #[inline(always)]
    const fn claimed_twice(self) -> bool {
        self.0 & Self::CLAIMED_TWICE != 0
    }

    #[inline(always)]
    const fn with_flag(self, flag: u64) -> Self {
        Self(self.0 | flag)
    }

    #[inline(always)]
    const fn without_flag(self, flag: u64) -> Self {
        Self(self.0 & !flag)
    }

    /// The same claim, handed to the thread that now has it.
    #[inline(always)]
    const fn owned_by(self, thread: ThreadNo) -> Self {
        Self(
            (self.0 & !Self::OWNER & !Self::THREAD_BITS)
                | Self::THREAD
                | ((thread.get() as u64) << Self::THREAD_SHIFT),
        )
    }

    /// The same claim, whose ownership has gone to another query.
    #[inline(always)]
    const fn transferred(self) -> Self {
        Self((self.0 & !Self::OWNER & !Self::THREAD_BITS) | Self::TRANSFERRED)
    }
}

/// Tracks the keys that are currently being processed; used to coordinate between
/// worker threads.
///
/// What is tracked of a key is in its cell, which is in the column of the query at the slot of the struct that the key names. The table is
/// the locks of the shards that order the reads and writes of the cells, and which of them a key is in.
pub struct SyncTable {
    shards: Box<[CachePadded<SyncShard>]>,
    ingredient: IngredientIndex<crate::zalsa::Function>,
}

struct SyncShard {
    lock: Mutex<()>,

    /// Fits into the shard's cache-line padding and keeps it out of `ClaimGuard`.
    ingredient: IngredientIndex<crate::zalsa::Function>,
}

pub enum ClaimResult<'a, Guard> {
    /// Successfully claimed the query.
    Claimed(Guard),
    /// Can't claim the query because it is running on an other thread.
    Running(Running<'a>),
    /// Claiming the query results in a cycle.
    Cycle {
        /// `true` if this is a cycle with an inner query. For example, if `a` transferred its ownership to
        /// `b`. If the thread claiming `b` tries to claim `a`, then this results in a cycle except when calling
        /// [`SyncTable::try_claim`] with [`Reentrancy::Allow`].
        inner: bool,
    },
}

impl SyncTable {
    pub(crate) fn new(ingredient: IngredientIndex<crate::zalsa::Function>) -> Self {
        let shard_count = max_parallelism().next_power_of_two().max(2);

        Self {
            shards: (0..shard_count)
                .map(|_| {
                    CachePadded::new(SyncShard {
                        lock: Mutex::default(),
                        ingredient,
                    })
                })
                .collect(),
            ingredient,
        }
    }

    #[inline]
    fn shard_index(&self, hash: u64) -> usize {
        let hash = hash as usize;
        let shift = usize::BITS - self.shards.len().trailing_zeros();
        (hash << 7) >> shift
    }

    #[inline]
    fn shard_for(&self, hash: u64) -> &SyncShard {
        &self.shards[self.shard_index(hash)]
    }

    /// Claims the given key index, whose cell is `cell`, or blocks if it is running on another thread.
    pub(crate) fn try_claim<'me, Db: Database>(
        &'me self,
        zalsa: &'me Zalsa<Db>,
        zalsa_local: &'me DbLocal<Db>,
        key_index: Id<crate::table::column::Many>,
        cell: &'me ClaimCell,
        reentrant: Reentrancy,
    ) -> ClaimResult<'me, ClaimGuard<'me, Db>> {
        let hash = FxBuildHasher.hash_one(key_index);
        let shard = self.shard_for(hash);
        let mut write = SyncGuard::of(shard);
        let state = write.state(cell);
        let claim = |mode| ClaimGuard {
            key_index,
            zalsa,
            zalsa_local,
            shard,
            cell,
            mode,
        };
        match state.owner() {
            None => {
                write.put(cell, ClaimState::claimed_by(ThreadNo::current()));
                ClaimResult::Claimed(claim(ReleaseMode::Default))
            }
            Some(SyncOwner::Thread(id)) => {
                // NB: `Ordering::Relaxed` is sufficient here, as there are no loads that are "gated" on this
                // value. Everything that is written is also protected by a lock that must be acquired. The role of
                // this boolean is to decide *whether* to acquire the lock, not to gate future atomic reads.
                write.put(cell, state.with_flag(ClaimState::ANYONE_WAITING));
                match zalsa.runtime().block(
                    DatabaseKeyIndex::of_function(self.ingredient, key_index).erase(),
                    id,
                    write,
                ) {
                    BlockResult::Running(blocked_on) => ClaimResult::Running(blocked_on),
                    BlockResult::Cycle => ClaimResult::Cycle { inner: false },
                }
            }
            Some(SyncOwner::Transferred) => {
                match self.try_claim_transferred(zalsa, key_index, cell, &mut write, reentrant) {
                    Ok(Transferred::Claim(mode)) => ClaimResult::Claimed(claim(mode)),
                    Ok(Transferred::Cycle) => ClaimResult::Cycle { inner: true },
                    Err(other_thread) => ClaimResult::Running(other_thread.block(write)),
                }
            }
        }
    }

    /// Claims the given key index, or blocks if it is running on another thread.
    pub(crate) fn peek_claim<'me, Db: Database>(
        &'me self,
        zalsa: &'me Zalsa<Db>,
        key_index: Id<crate::table::column::Many>,
        cell: &'me ClaimCell,
        reentrant: Reentrancy,
    ) -> ClaimResult<'me, ()> {
        let hash = FxBuildHasher.hash_one(key_index);
        let mut write = SyncGuard::of(self.shard_for(hash));
        let state = write.state(cell);
        match state.owner() {
            None => ClaimResult::Claimed(()),
            Some(SyncOwner::Thread(id)) => {
                // NB: see `try_claim` for why `Relaxed` is sufficient.
                write.put(cell, state.with_flag(ClaimState::ANYONE_WAITING));
                match zalsa.runtime().block(
                    DatabaseKeyIndex::of_function(self.ingredient, key_index).erase(),
                    id,
                    write,
                ) {
                    BlockResult::Running(blocked_on) => ClaimResult::Running(blocked_on),
                    BlockResult::Cycle => ClaimResult::Cycle { inner: false },
                }
            }
            Some(SyncOwner::Transferred) => {
                match self.peek_claim_transferred(zalsa, key_index, cell, &mut write, reentrant) {
                    Ok(claimed) => claimed,
                    Err(other_thread) => ClaimResult::Running(other_thread.block(write)),
                }
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn try_claim_transferred<'me, Db: Database>(
        &'me self,
        zalsa: &'me Zalsa<Db>,
        key_index: Id<crate::table::column::Many>,
        cell: &ClaimCell,
        write: &mut SyncGuard<'me>,
        reentrant: Reentrancy,
    ) -> Result<Transferred, Box<BlockOnTransferredOwner<'me>>> {
        let database_key_index = DatabaseKeyIndex::of_function(self.ingredient, key_index).erase();
        let thread_id = ThreadNo::current();
        let state = write.state(cell);

        match zalsa
            .runtime()
            .block_transferred(database_key_index, thread_id)
        {
            BlockTransferredResult::ImTheOwner if reentrant.is_allow() => {
                debug_assert!(!state.claimed_twice());
                write.put(
                    cell,
                    state
                        .owned_by(thread_id)
                        .with_flag(ClaimState::CLAIMED_TWICE),
                );
                Ok(Transferred::Claim(ReleaseMode::SelfOnly))
            }
            BlockTransferredResult::ImTheOwner => Ok(Transferred::Cycle),
            BlockTransferredResult::OwnedBy(other_thread) => {
                write.put(cell, state.with_flag(ClaimState::ANYONE_WAITING));
                Err(other_thread)
            }
            BlockTransferredResult::Released => {
                write.put(cell, ClaimState::claimed_by(thread_id));
                Ok(Transferred::Claim(ReleaseMode::Default))
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn peek_claim_transferred<'me, Db: Database>(
        &'me self,
        zalsa: &'me Zalsa<Db>,
        key_index: Id<crate::table::column::Many>,
        cell: &ClaimCell,
        write: &mut SyncGuard<'me>,
        reentrant: Reentrancy,
    ) -> Result<ClaimResult<'me, ()>, Box<BlockOnTransferredOwner<'me>>> {
        let database_key_index = DatabaseKeyIndex::of_function(self.ingredient, key_index).erase();
        let thread_id = ThreadNo::current();

        match zalsa
            .runtime()
            .block_transferred(database_key_index, thread_id)
        {
            BlockTransferredResult::ImTheOwner if reentrant.is_allow() => {
                Ok(ClaimResult::Claimed(()))
            }
            BlockTransferredResult::ImTheOwner => Ok(ClaimResult::Cycle { inner: true }),
            BlockTransferredResult::OwnedBy(other_thread) => {
                let state = write.state(cell);
                write.put(cell, state.with_flag(ClaimState::ANYONE_WAITING));
                Err(other_thread)
            }
            BlockTransferredResult::Released => Ok(ClaimResult::Claimed(())),
        }
    }

    /// Marks `key_index`, whose cell is `cell`, as a transfer target.
    ///
    /// Returns the `SyncOwnerId` of the thread that currently owns this query.
    ///
    /// Note: The result of this method will immediately become stale unless the thread owning `key_index`
    /// is currently blocked on this thread (claiming `key_index` from this thread results in a cycle).
    pub(super) fn mark_as_transfer_target(
        &self,
        key_index: Id<crate::table::column::Many>,
        cell: &ClaimCell,
    ) -> Option<SyncOwner> {
        let hash = FxBuildHasher.hash_one(key_index);
        let mut syncs = SyncGuard::of(self.shard_for(hash));
        let state = syncs.state(cell);
        let owner = state.owner()?;
        // We set `anyone_waiting` to true because it is used in `ClaimGuard::release`
        // to exit early if the query doesn't need to release any locks.
        // However, there are now dependent queries that need to be released, that's why we set `anyone_waiting` to true,
        // so that `ClaimGuard::release` no longer exits early.
        syncs.put(
            cell,
            state
                .with_flag(ClaimState::ANYONE_WAITING)
                .with_flag(ClaimState::TRANSFER_TARGET),
        );
        Some(owner)
    }
}

/// What claiming a query that transferred its ownership comes to, when it is not to wait.
enum Transferred {
    /// The claim is this thread's, released as `mode` says.
    Claim(ReleaseMode),
    /// Claiming it is a cycle.
    Cycle,
}

#[derive(Copy, Clone, Debug)]
pub enum SyncOwner {
    /// Query is owned by this thread
    Thread(ThreadNo),

    /// The query's lock ownership has been transferred to another query.
    /// E.g. if `a` transfers its ownership to `b`, then only the thread in the critical path
    /// to complete `b` can claim `a` (in most instances, only the thread owning `b` can claim `a`).
    ///
    /// The thread owning `a` is stored in the `DependencyGraph`.
    ///
    /// A query can be marked as `Transferred` even if it has since then been released by the owning query.
    /// In that case, the query is effectively unclaimed and the `Transferred` state is stale. The reason
    /// for this is that it avoids the need for locking each sync table when releasing the transferred queries.
    Transferred,
}

/// Marks an active 'claim' in the synchronization map. The claim is
/// released when this value is dropped.
///
/// The guard is the only way to release its cell and it is made only by the claim that took the cell from free, so a release finds the
/// cell held: `Drop` runs once, and `complete` releases and then forgets the guard, so nothing releases a claim twice.
#[must_use]
pub struct ClaimGuard<'me, Db: Database> {
    key_index: Id<crate::table::column::Many>,
    zalsa: &'me Zalsa<Db>,
    shard: &'me SyncShard,
    /// The cell of the claim, which this guard is the one holder of the claim in: releasing is writing it, with no key to find it by.
    cell: &'me ClaimCell,
    mode: ReleaseMode,
    zalsa_local: &'me DbLocal<Db>,
}

impl<'me, Db: Database> ClaimGuard<'me, Db> {
    #[cfg(feature = "persistence")]
    pub(super) fn belongs_to(&self, table: &SyncTable) -> bool {
        std::ptr::eq(self.shard, table.shard_for(self.hash()))
    }

    pub(crate) const fn zalsa(&self) -> &'me Zalsa<Db> {
        self.zalsa
    }

    pub(crate) fn zalsa_local(&self) -> &'me DbLocal<Db> {
        self.zalsa_local
    }

    pub(crate) const fn database_key_index(&self) -> DatabaseKeyIndex<crate::zalsa::Function> {
        DatabaseKeyIndex::of_function(self.shard.ingredient, self.key_index)
    }

    pub(crate) fn set_release_mode(&mut self, mode: ReleaseMode) {
        self.mode = mode;
    }

    #[cfg(feature = "persistence")]
    #[inline]
    fn hash(&self) -> u64 {
        FxBuildHasher.hash_one(self.key_index)
    }

    /// The lock of the shard of this claim.
    #[inline(always)]
    fn lock(&self) -> SyncGuard<'me> {
        SyncGuard::of(self.shard)
    }

    #[cold]
    #[inline(never)]
    fn release_panicking(&self) {
        let state = self.lock().take(self.cell);
        let result = if self.zalsa_local.should_trigger_local_cancellation() {
            WaitResult::Cancelled
        } else {
            WaitResult::Panicked
        };
        tracing::debug!(
            "Release claim on {:?} due to {:?}",
            self.database_key_index(),
            result
        );
        self.release(state, result);
    }

    #[inline(always)]
    fn release(&self, state: ClaimState, wait_result: WaitResult) {
        if !state.anyone_waiting() {
            return;
        }

        let runtime = self.zalsa.runtime();
        let database_key_index = self.database_key_index().erase();

        if state.claimed_twice() {
            runtime.undo_transfer_lock(database_key_index);
        }

        runtime.unblock_queries_blocked_on(database_key_index, wait_result);

        if state.is_transfer_target() {
            runtime.unblock_transferred_queries_owned_by(database_key_index, wait_result);
        }
    }

    #[cold]
    #[inline(never)]
    fn release_self(&self) {
        let mut syncs = self.lock();
        let state = syncs.state(self.cell);

        if state.claimed_twice() {
            syncs.put(
                self.cell,
                state.without_flag(ClaimState::CLAIMED_TWICE).transferred(),
            );
        } else {
            syncs.put(self.cell, ClaimState::FREE);
            self.release(state, WaitResult::Completed);
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn transfer(
        &self,
        new_owner: DatabaseKeyIndex<crate::zalsa::Function>,
    ) -> Option<WaitResult> {
        // Get the owning thread of `new_owner`.
        // The thread id is guaranteed to not be stale because `new_owner` must be blocked on `self_key`
        // or `transfer_lock` will panic (at least in debug builds).
        let Some(new_owner_thread_id) = self
            .zalsa
            .ingredient_at_function(new_owner.ingredient_index())
            .mark_as_transfer_target(new_owner.key_index())
        else {
            self.give_up_transfer()
        };

        let mut syncs = self.lock();

        let self_key = self.database_key_index();
        tracing::debug!(
            "Transferring lock ownership of {self_key:?} to {new_owner:?} ({new_owner_thread_id:?})"
        );

        let state = syncs.state(self.cell);
        syncs.put(
            self.cell,
            state.transferred().without_flag(ClaimState::CLAIMED_TWICE),
        );

        match self.zalsa.runtime().transfer_lock(
            self_key.erase(),
            new_owner.erase(),
            new_owner_thread_id,
            syncs,
        ) {
            Ok(waited) => waited,
            Err(_not_blocked) => self.give_up_transfer(),
        }
    }

    /// The query this lock was to go to is not locked, or is not blocked on it, which the one who asked for the transfer promised it
    /// was. Whoever waits on this claim is told it panicked and the claim is released, as for any panic of its owner, and then this
    /// panics. It is a drop that is running, so there is no one to give an error to.
    #[cold]
    #[inline(never)]
    fn give_up_transfer(&self) -> ! {
        let state = self.lock().take(self.cell);
        self.release(state, WaitResult::Panicked);

        panic!("the new owner of a transferred lock must be a locked query that is blocked on it")
    }

    /// Completes the claim on the memo, releasing or transferring its lock.
    ///
    /// Returns `true` if the lock was transferred to another query and
    /// this thread blocked waiting for the new owner's lock to be released.
    /// In that case, any computed memo need to be refetched because they may have
    /// changed since `complete` was called.
    ///
    /// Panics if this thread waited on an owner that panicked.
    pub(crate) fn complete(mut self) -> bool {
        let wait_result = self.drop_impl();
        // The claim has been released or transferred. Disarm this guard before
        // propagating a panic so unwinding cannot release the claim again.
        std::mem::forget(self);
        if matches!(wait_result, Some(WaitResult::Panicked)) {
            crate::Cancelled::propagate_panic();
        }
        wait_result.is_some()
    }

    fn drop_impl(&mut self) -> Option<WaitResult> {
        match self.mode {
            ReleaseMode::Default => {
                let state = self.lock().take(self.cell);

                self.release(state, WaitResult::Completed);
                None
            }
            ReleaseMode::SelfOnly => {
                self.release_self();
                None
            }
            ReleaseMode::TransferTo(new_owner) => self.transfer(new_owner),
        }
    }
}

impl<Db: Database> Drop for ClaimGuard<'_, Db> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.release_panicking();
            return;
        }

        self.drop_impl();
    }
}

impl std::fmt::Debug for SyncTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncTable").finish()
    }
}

#[cfg(all(not(shuttle), target_pointer_width = "64"))]
const _: [(); std::mem::size_of::<
    ClaimGuard<'static, crate::DatabaseImpl<crate::storage_layout::Empty>>,
>()] = [(); std::mem::size_of::<[usize; 7]>()];

/// Controls how the lock is released when the `ClaimGuard` is dropped.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) enum ReleaseMode {
    /// The default release mode.
    ///
    /// Releases the query for which this claim guard holds the lock and any queries that have
    /// transferred ownership to this query.
    #[default]
    Default,

    /// Only releases the lock for this query. Any query that has transferred ownership to this query
    /// will remain locked.
    ///
    /// If this thread panics, the query will be released as normal (default mode).
    SelfOnly,

    /// Transfers the ownership of the lock to the specified query.
    ///
    /// The query will remain locked and only the thread owning the transfer target will be resumed.
    ///
    /// The transfer target must be a query that's blocked on this query to guarantee that the transfer target doesn't complete
    /// before the transfer is finished (which would leave this query locked forever).
    ///
    /// If this thread panics, the query will be released as normal (default mode).
    TransferTo(crate::cycle::FunctionKey),
}

impl<Db: Database> std::fmt::Debug for ClaimGuard<'_, Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimGuard")
            .field("key_index", &self.key_index)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// Controls whether this thread can claim a query that transferred its ownership to a query
/// this thread currently holds the lock for.
///
/// For example: if query `a` transferred its ownership to query `b`, and this thread holds
/// the lock for `b`, then this thread can also claim `a` — but only when using [`Self::Allow`].
#[derive(Copy, Clone, PartialEq, Eq)]
pub enum Reentrancy {
    /// Allow `try_claim` to reclaim a query's that transferred its ownership to a query
    /// hold by this thread.
    Allow,

    /// Only allow claiming queries that haven't been claimed by any thread.
    Deny,
}

impl Reentrancy {
    const fn is_allow(self) -> bool {
        matches!(self, Reentrancy::Allow)
    }
}

#[cfg(all(test, not(shuttle)))]
mod tests {
    use super::*;

    fn is_thread(state: ClaimState, thread: ThreadNo) -> bool {
        matches!(state.owner(), Some(SyncOwner::Thread(owner)) if owner == thread)
    }

    #[test]
    fn a_free_cell_has_no_owner_and_no_flags() {
        let state = ClaimState::FREE;
        assert!(state.is_free());
        assert!(state.owner().is_none());
        assert!(!state.anyone_waiting() && !state.is_transfer_target() && !state.claimed_twice());
    }

    #[test]
    fn a_claim_says_its_thread_and_nothing_else() {
        let me = ThreadNo::current();
        let state = ClaimState::claimed_by(me);
        assert!(!state.is_free());
        assert!(is_thread(state, me));
        assert!(!state.anyone_waiting() && !state.is_transfer_target() && !state.claimed_twice());
    }

    #[test]
    fn handing_a_claim_on_keeps_its_flags_and_changes_its_owner() {
        let me = ThreadNo::current();
        let other = std::thread::spawn(ThreadNo::current).join().unwrap();
        assert_ne!(me, other);

        let state = ClaimState::claimed_by(me)
            .with_flag(ClaimState::ANYONE_WAITING)
            .with_flag(ClaimState::TRANSFER_TARGET);
        let handed = state.owned_by(other);
        assert!(is_thread(handed, other));
        assert!(handed.anyone_waiting() && handed.is_transfer_target());
        assert!(!handed.claimed_twice());

        let transferred = handed.with_flag(ClaimState::CLAIMED_TWICE).transferred();
        assert!(matches!(transferred.owner(), Some(SyncOwner::Transferred)));
        assert!(transferred.anyone_waiting() && transferred.is_transfer_target());
        assert!(transferred.claimed_twice());

        // Taking it back from the transfer is a claim of a thread again, with the thread's number and nothing of the other's.
        let back = transferred.owned_by(me);
        assert!(is_thread(back, me));
    }

    #[test]
    fn a_thread_has_one_number_which_gives_its_standard_id_back() {
        let me = ThreadNo::current();
        assert_eq!(me, ThreadNo::current());
        assert_eq!(me.id(), Some(std::thread::current().id()));
        // While the other thread runs its number names it, and is not mine.
        let (number, id) = std::thread::spawn(|| {
            let number = ThreadNo::current();
            assert_eq!(number.id(), Some(std::thread::current().id()));
            (number, std::thread::current().id())
        })
        .join()
        .unwrap();
        assert_ne!(number, me);
        assert_ne!(id, std::thread::current().id());
    }

    #[test]
    fn numbers_are_given_back_when_threads_end() {
        // Each thread ends before the next begins, so the numbers in use stay few however many threads there have been.
        let most = (0..5_000)
            .map(|_| {
                std::thread::spawn(|| ThreadNo::current().get())
                    .join()
                    .unwrap()
            })
            .max()
            .unwrap();
        assert!(
            most < 1_000,
            "{most} numbers were needed for threads that ran one at a time"
        );
    }

    #[test]
    fn a_cell_of_a_page_starts_free() {
        let cell = ClaimCell::default();
        assert!(ClaimState(cell.word().load(Ordering::Relaxed)).is_free());
    }
}
