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
use crate::wishing_tree::{Lane, Pool};
use crate::zalsa_local::edge_cells::{PackedCell, WideCell};

/// The brand of the pools of edges.
pub(crate) struct Edges;

/// How many lists of edges a pool can address.
pub(crate) const LISTS: usize = 1 << 20;

/// How many edges a list in the pool has at most: a longer one is kept where it always was.
pub(crate) const LIST: usize = 8;

pub(crate) type PackedPool = Pool<PackedCell, Edges, LISTS, LIST>;
pub(crate) type WidePool = Pool<WideCell, Edges, LISTS, LIST>;
pub(crate) type PackedLane = Lane<PackedCell, Edges, LISTS, LIST>;
pub(crate) type WideLane = Lane<WideCell, Edges, LISTS, LIST>;

/// The pools of a storage: the lists of edges that its memos hold, which a memo names by a word and a reader finds here.
#[derive(Default)]
pub struct Pools {
    pub(crate) packed: PackedPool,
    pub(crate) wide: WidePool,
}

impl Pools {
    /// The proof that the pools can be read, for as long as they are borrowed.
    #[inline(always)]
    pub(crate) const fn reading(&self) -> Reading<'_> {
        Reading { pools: self }
    }
}

/// The slots a thread has been dealt from each pool.
#[derive(Default)]
pub(crate) struct Lanes {
    pub(crate) packed: PackedLane,
    pub(crate) wide: WideLane,
}

impl Lanes {
    /// Gives every slot back, for a thread that is done.
    pub(crate) fn release(&mut self, pools: &Pools) {
        self.packed.release(&pools.packed);
        self.wide.release(&pools.wide);
    }
}

/// The pools of the storage `'z` are borrowed shared, so they are not changed but by granting and publishing, which no reader of a
/// published list sees. Copy, and one pointer.
#[derive(Clone, Copy)]
pub struct Reading<'z> {
    pools: &'z Pools,
}

impl<'z> Reading<'z> {
    #[inline(always)]
    pub(crate) const fn pools(self) -> &'z Pools {
        self.pools
    }
}

impl<Db: crate::Database> crate::zalsa::Zalsa<Db> {
    /// The proof that this storage's pools can be read, for as long as the storage is borrowed.
    #[inline(always)]
    pub(crate) const fn reading(&self) -> Reading<'_> {
        self.store.pools.reading()
    }
}

/// How many slots of the pools were lost (counted in builds with debug assertions only, which is where the tests that say a workload loses
/// none run; a release build does not pay for the count when a storage is dropped): held by an origin that was dropped without giving it back. A slot that is lost is not dealt again
/// for as long as its pool lives, and the lists that find no slot are kept in allocations, so a loss is a cost and not a fault.
#[cfg(debug_assertions)]
pub(crate) static LOST_SLOTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
