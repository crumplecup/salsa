//! The proof that what a memo holds in the pools of its storage can be read.
//!
//! A memo that is published holds, besides its words, a tag for the lists in the pools of the storage it was made in (its edges, and its
//! extra header: see `wishing_tree`). The tag is an index, and an index means something only beside the pool it indexes. A reader gets
//! the pool from the one thing it already has to hold to read a memo: the borrow of the storage. [`Reading`] is that borrow, taken once
//! for a fetch, a verify or an execute and passed to what reads, so that a reader cannot be called without the storage the memo's lists
//! are in, and no reader looks for it.
//!
//! The brand is the storage's: a `Reading` of one storage is not accepted for a memo of another (see `Zalsa::reading`). (For now the brand
//! is one type, [`Edges`], for every storage; the generative brand of `prototypes/brand` is to replace it.)
use crate::wishing_tree::{Lane, Once, Pool};
use crate::zalsa_local::edge_cells::{PackedCell, WideCell};

/// The brand of the pools of edges.
pub(crate) struct Edges;

/// How many lists of edges a pool can address: every slot a word can name. The directory of a pool grows as slots are dealt, so this is
/// room and not memory.
pub(crate) const LISTS: usize = 1 << 28;

/// How many edges a list in the pool has at most: a longer one is kept where it always was.
pub(crate) const LIST: usize = 8;

/// How many slots of a pool of long lists a chunk of it has: a chunk is made when its first slot is dealt, and a long list is rare.
pub(crate) const LONG_CHUNK: usize = 256;

/// How many lists longer than [`LIST`] a pool can address, which is as many as a word can name (these are rare, and the chunks are small).
pub(crate) const LONGS: usize = 1 << 28;

pub(crate) type PackedPool = Pool<PackedCell, Edges, LISTS, LIST>;
pub(crate) type WidePool = Pool<WideCell, Edges, LISTS, LIST>;
pub(crate) type PackedLane = Lane<PackedCell, Edges, LISTS, LIST>;
pub(crate) type WideLane = Lane<WideCell, Edges, LISTS, LIST>;

/// A list of more than [`LIST`] edges is one slot, which holds the list as a boxed slice of the cells: written once, read by reference, and
/// dropped when the pool is swept.
pub(crate) type LongPackedPool = Pool<Once<Box<[PackedCell]>>, Edges, LONGS, 1, LONG_CHUNK>;
pub(crate) type LongWidePool = Pool<Once<Box<[WideCell]>>, Edges, LONGS, 1, LONG_CHUNK>;
pub(crate) type LongPackedLane = Lane<Once<Box<[PackedCell]>>, Edges, LONGS, 1, LONG_CHUNK>;
pub(crate) type LongWideLane = Lane<Once<Box<[WideCell]>>, Edges, LONGS, 1, LONG_CHUNK>;

/// The pools of the lists of edges that the memos of a storage hold: which database they are of does not matter to them.
#[derive(Default)]
pub struct Lists {
    pub(crate) packed: PackedPool,
    pub(crate) wide: WidePool,
    pub(crate) long_packed: LongPackedPool,
    pub(crate) long_wide: LongWidePool,
}

impl Lists {
    pub(crate) fn sweep(&mut self) {
        self.long_packed.sweep();
        self.long_wide.sweep();
    }
}

/// The brand of the pool of extras.
pub(crate) struct Extras;

/// How many extras a pool can address, and how many a chunk of it has: they are the memos that create tracked structs or take part in a cycle;
/// the chunks are small because an extra is large.
pub(crate) const EXTRAS: usize = 1 << 28;
pub(crate) const EXTRA_CHUNK: usize = 16;

type Extra<Db> = crate::zalsa_local::QueryRevisionsExtraInner<Db>;

/// The extras of the memos of a storage: each is one value, written once at the publication of the memo, read by reference, and given
/// back by the exchange that buries it.
pub(crate) type ExtraPool<Db> = Pool<Once<Extra<Db>>, Extras, EXTRAS, 1, EXTRA_CHUNK>;
pub(crate) type ExtraLane<Db> = Lane<Once<Extra<Db>>, Extras, EXTRAS, 1, EXTRA_CHUNK>;
pub(crate) type ExtraWord<Db> = crate::wishing_tree::Word<Once<Extra<Db>>, Extras, EXTRAS, 1>;

/// The brand of the pool of the extras of assigned origins.
pub(crate) struct AssignedExtras;

/// What an assigned origin with extra data holds, in a slot of its own: the origin has room for a word and not for a key besides it.
pub(crate) struct AssignedExtra<Db: crate::storage_layout::HasJars> {
    pub(crate) key: crate::DatabaseKeyIndex,
    pub(crate) extra: Extra<Db>,
}

pub(crate) type AssignedPool<Db> =
    Pool<Once<AssignedExtra<Db>>, AssignedExtras, EXTRAS, 1, EXTRA_CHUNK>;
pub(crate) type AssignedLane<Db> =
    Lane<Once<AssignedExtra<Db>>, AssignedExtras, EXTRAS, 1, EXTRA_CHUNK>;
pub(crate) type AssignedWord<Db> =
    crate::wishing_tree::Word<Once<AssignedExtra<Db>>, AssignedExtras, EXTRAS, 1>;

/// The slots a thread has been dealt from the pools that hold the extra data of revisions.
pub(crate) struct ExtraLanes<Db: crate::storage_layout::HasJars> {
    pub(crate) extras: ExtraLane<Db>,
    pub(crate) assigned: AssignedLane<Db>,
}

impl<Db: crate::storage_layout::HasJars> Default for ExtraLanes<Db> {
    fn default() -> Self {
        Self {
            extras: ExtraLane::default(),
            assigned: AssignedLane::default(),
        }
    }
}

impl<Db: crate::storage_layout::HasJars> ExtraLanes<Db> {
    /// Gives every slot back, for a thread that is done.
    pub(crate) fn release(&mut self, pools: &Pools<Db>) {
        self.extras.release(&pools.extras);
        self.assigned.release(&pools.assigned);
    }
}

/// The pools of a storage: the lists of edges that its memos hold, which a memo names by a word and a reader finds here, and what is of
/// its database.
pub struct Pools<Db: crate::storage_layout::HasJars> {
    lists: Lists,
    pub(crate) extras: ExtraPool<Db>,
    pub(crate) assigned: AssignedPool<Db>,
}

/// What is in the extras is state the database's queries read and write only through its own atomics and the exclusive borrows that publish
/// and bury it, as what `DbLocal` holds is.
impl<Db: crate::storage_layout::HasJars> std::panic::RefUnwindSafe for Pools<Db> {}

impl<Db: crate::storage_layout::HasJars> Default for Pools<Db> {
    fn default() -> Self {
        Self {
            lists: Lists::default(),
            extras: ExtraPool::default(),
            assigned: AssignedPool::default(),
        }
    }
}

impl<Db: crate::storage_layout::HasJars> std::ops::Deref for Pools<Db> {
    type Target = Lists;

    #[inline(always)]
    fn deref(&self) -> &Lists {
        &self.lists
    }
}

impl<Db: crate::storage_layout::HasJars> std::ops::DerefMut for Pools<Db> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Lists {
        &mut self.lists
    }
}

impl<Db: crate::storage_layout::HasJars> Pools<Db> {
    /// The proof that the pools can be read, for as long as they are borrowed.
    #[inline(always)]
    pub(crate) const fn reading(&self) -> Reading<'_, Db> {
        Reading { pools: self }
    }

    /// Publishes with the slots of a lane that is made for it and given back after: for a publisher that is not a thread running queries
    /// (a restore, a poisoned memo, a kept result that is adopted), which has no slots of its own.
    pub(crate) fn publishing_once<R>(&self, f: impl FnOnce(Publishing<'_, Db>) -> R) -> R {
        let lanes = std::cell::RefCell::new(ExtraLanes::default());
        let out = f(Publishing {
            pools: self,
            lanes: &lanes,
        });
        lanes.into_inner().release(self);
        out
    }

    /// Drops the values of the slots that were given up while a reader could not be ruled out, and deals the slots again. The pools are
    /// borrowed exclusively, which is the proof that none of those values is read.
    pub(crate) fn sweep(&mut self) {
        self.lists.sweep();
        self.extras.sweep();
        self.assigned.sweep();
    }
}

/// What publishes the extra data of revisions: the pools, which are borrowed shared, and the slots of the pool of extras that this thread
/// has been dealt, which are the thread's own. Made from a thread's [`DbLocal`](crate::zalsa_local::DbLocal) and a storage that it
/// runs queries of, so the slot that is dealt is of the pool that a reader of the published revisions reads.
pub(crate) struct Publishing<'a, Db: crate::storage_layout::HasJars> {
    pub(crate) pools: &'a Pools<Db>,
    pub(crate) lanes: &'a std::cell::RefCell<ExtraLanes<Db>>,
}

/// The slots a thread has been dealt from each pool.
#[derive(Default)]
pub(crate) struct Lanes {
    pub(crate) packed: PackedLane,
    pub(crate) wide: WideLane,
    pub(crate) long_packed: LongPackedLane,
    pub(crate) long_wide: LongWideLane,
}

impl Lanes {
    /// Gives every slot back, for a thread that is done.
    pub(crate) fn release(&mut self, pools: &Lists) {
        self.packed.release(&pools.packed);
        self.wide.release(&pools.wide);
        self.long_packed.release(&pools.long_packed);
        self.long_wide.release(&pools.long_wide);
    }
}

/// The pools of the storage `'z` are borrowed shared, so they are not changed but by granting and publishing, which no reader of a
/// published list sees. Copy, and one pointer.
pub struct Reading<'z, Db: crate::storage_layout::HasJars> {
    pools: &'z Pools<Db>,
}

impl<Db: crate::storage_layout::HasJars> Clone for Reading<'_, Db> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: crate::storage_layout::HasJars> Copy for Reading<'_, Db> {}

impl<'z, Db: crate::storage_layout::HasJars> Reading<'z, Db> {
    #[inline(always)]
    pub(crate) const fn pools(self) -> &'z Pools<Db> {
        self.pools
    }
}

impl<Db: crate::storage_layout::HasJars> crate::zalsa::Zalsa<Db> {
    /// The proof that this storage's pools can be read, for as long as the storage is borrowed.
    #[inline(always)]
    pub(crate) const fn reading(&self) -> Reading<'_, Db> {
        self.store.pools.reading()
    }
}

/// How many storages are dropping the memos they hold (debug builds): an origin that is dropped then is the storage going, which takes its
/// pools with it, and not a slot lost.
#[cfg(debug_assertions)]
pub(crate) static TEARING_DOWN: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Made with a storage, and the first of its fields to drop: it says that the memos are about to be dropped, and, in a build with debug
/// assertions, that no slot was lost while the storage was alive. A storage gives back every slot that its memos held when they were
/// retired or replaced; a memo that is dropped holding one in any other place is a leak that no type can see (a type that is dropped
/// is not a type that was used), so the whole of the tests are the check.
pub(crate) struct TeardownBegin(#[cfg(debug_assertions)] usize);

impl TeardownBegin {
    pub(crate) fn new() -> Self {
        Self(
            #[cfg(debug_assertions)]
            LOST_SLOTS.load(std::sync::atomic::Ordering::Relaxed),
        )
    }
}

#[cfg(debug_assertions)]
impl Drop for TeardownBegin {
    fn drop(&mut self) {
        let lost = LOST_SLOTS.load(std::sync::atomic::Ordering::Relaxed);
        TEARING_DOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        assert!(
            lost == self.0 || std::thread::panicking(),
            "{} slots of the pools were lost while the storage was alive: a memo was dropped holding them",
            lost - self.0
        );
    }
}

/// A scope in which the memos that are dropped go with the pools they hold slots of (debug builds).
#[cfg(debug_assertions)]
pub(crate) struct TearingDown(());

#[cfg(debug_assertions)]
impl TearingDown {
    pub(crate) fn begin() -> Self {
        TEARING_DOWN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(())
    }
}

#[cfg(debug_assertions)]
impl Drop for TearingDown {
    fn drop(&mut self) {
        TEARING_DOWN.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// The last of the fields of a storage that hold memos to drop, after which the storage is no longer going.
pub(crate) struct TeardownEnd;

#[cfg(debug_assertions)]
impl Drop for TeardownEnd {
    fn drop(&mut self) {
        TEARING_DOWN.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// How many slots of the pools were lost (counted in builds with debug assertions only, which is where the tests that say a workload loses
/// none run; a release build does not pay for the count when a storage is dropped): held by an origin that was dropped without giving it back. A slot that is lost is not dealt again
/// for as long as its pool lives, and the lists that find no slot are kept in allocations, so a loss is a cost and not a fault.
#[cfg(debug_assertions)]
pub(crate) static LOST_SLOTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
