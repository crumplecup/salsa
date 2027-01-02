//! Public API facades for the implementation details of [`Zalsa`] and [`ZalsaLocal`].
use std::marker::PhantomData;
use std::panic::RefUnwindSafe;

use crate::sync::{Arc, Condvar, Mutex};
use crate::zalsa::{Zalsa, ZalsaDatabase};
use crate::zalsa_local::Parked;
use crate::{Database, Event, EventKind};

/// A handle to non-local database state.
pub struct StorageHandle<Db: HasStorage> {
    // Note: Drop order is important, zalsa_impl needs to drop before coordinate
    /// Reference to the database.
    zalsa_impl: Arc<Zalsa<Db>>,

    // Note: Drop order is important, coordinate needs to drop after zalsa_impl
    /// Coordination data for cancellation of other handles when `zalsa_mut` is called.
    /// This could be stored in Zalsa but it makes things marginally cleaner to keep it separate.
    coordinate: CoordinateDrop,

    /// We store references to `Db`
    phantom: PhantomData<fn() -> Db>,
}

impl<Db: HasStorage> Clone for StorageHandle<Db> {
    fn clone(&self) -> Self {
        *self.coordinate.clones.lock() += 1;

        Self {
            zalsa_impl: self.zalsa_impl.clone(),
            coordinate: CoordinateDrop(Arc::clone(&self.coordinate)),
            phantom: PhantomData,
        }
    }
}

impl<Db: HasStorage> StorageHandle<Db> {
    /// A new storage, which only [`Storage::open_with_spill`] makes: a handle that is made here has the first token to go with it.
    pub(crate) fn with_spill(
        events: <Db as crate::storage_layout::HasJars>::Events,
        spill: <Db as crate::storage_layout::HasJars>::Spill,
    ) -> Self {
        Self {
            zalsa_impl: Arc::new(Zalsa::new(events, spill)),
            coordinate: CoordinateDrop(Arc::new(Coordinate {
                clones: Mutex::new(1),
                cvar: Default::default(),
            })),
            phantom: PhantomData,
        }
    }

    pub fn into_storage(self) -> Storage<Db> {
        Storage {
            handle: self,
            parked: Parked::new(),
            scratches: Default::default(),
        }
    }
}

/// Access the "storage" of a Salsa database: this is an internal plumbing trait
/// automatically implemented by `#[salsa::db]` applied to a struct.
///
/// `storage` and `storage_mut` are meant to return the same storage field, owned by `self`. Nothing relies on it for memory safety: the
/// exclusivity that a write needs is counted (`Storage::cancel_others` waits for every other handle of the runtime), and what a read
/// returns is borrowed from the `&self` it was asked of. An implementation that returns something else makes writes invisible to reads,
/// or ids of one storage meet another, which is a typed panic at the table and not undefined behaviour.
pub trait HasStorage: Database + crate::storage_layout::HasJars + Sized {
    fn storage(&self) -> &Storage<Self>;
    fn storage_mut(&mut self) -> &mut Storage<Self>;
}

/// Concrete implementation of the [`Database`] trait with local state that can be used to drive computations.
pub struct Storage<Db: HasStorage> {
    handle: StorageHandle<Db>,

    /// What this handle keeps of its thread's state between sessions.
    parked: Parked<Db>,

    /// What this handle keeps for a stretch of the database, by kind (see [`Scratch`](crate::Scratch)).
    ///
    /// Boxed so that a database that holds its own storage has no size that depends on a type that is found through the database.
    scratches: Box<<Db as crate::storage_layout::HasJars>::Scratches>,
}

impl<Db: HasStorage> Drop for Storage<Db> {
    fn drop(&mut self) {
        self.parked.release(
            self.handle.zalsa_impl.table(),
            self.handle.zalsa_impl.reading().pools(),
            self.handle.zalsa_impl.jars(),
        );
    }
}

struct Coordinate {
    /// Counter of the number of clones of actor. Begins at 1.
    /// Incremented when cloned, decremented when dropped.
    clones: Mutex<usize>,
    cvar: Condvar,
}

// We cannot panic while holding a lock to `clones: Mutex<usize>` and therefore we cannot enter an
// inconsistent state.
impl RefUnwindSafe for Coordinate {}

impl<Db: HasStorage> Storage<Db> {
    /// Creates the storage, and with it the first [`Outside`](crate::Outside) of it: what opens a session.
    pub fn open() -> (Self, crate::Outside<Db>)
    where
        <Db as crate::storage_layout::HasJars>::Events: Default,
        <Db as crate::storage_layout::HasJars>::Spill: Default,
    {
        Self::open_with(Default::default())
    }

    /// [`Self::open`], with the sink of its events: its type is the one that the database names in `events(..)`, and `salsa::NoEvents` if it
    /// names none. The sink is called by the salsa runtime at various points during execution.
    pub fn open_with(
        events: <Db as crate::storage_layout::HasJars>::Events,
    ) -> (Self, crate::Outside<Db>)
    where
        <Db as crate::storage_layout::HasJars>::Spill: Default,
    {
        Self::open_with_spill(events, Default::default())
    }

    /// [`Self::open`], with the sink of its events and the store that it spills to: its type is the one that the database names in
    /// `spill(..)`, and `salsa::NoSpill` if it names none.
    pub fn open_with_spill(
        events: <Db as crate::storage_layout::HasJars>::Events,
        spill: <Db as crate::storage_layout::HasJars>::Spill,
    ) -> (Self, crate::Outside<Db>) {
        (Self::with_spill(events, spill), crate::Outside::born())
    }

    fn with_spill(
        events: <Db as crate::storage_layout::HasJars>::Events,
        spill: <Db as crate::storage_layout::HasJars>::Spill,
    ) -> Self {
        Self {
            handle: StorageHandle::with_spill(events, spill),
            parked: Parked::new(),
            scratches: Default::default(),
        }
    }

    /// The scratch of this handle.
    #[inline(always)]
    pub fn scratches(&self) -> &<Db as crate::storage_layout::HasJars>::Scratches {
        &self.scratches
    }

    /// Convert this instance of [`Storage`] into a [`StorageHandle`].
    ///
    /// This will discard the local state of this [`Storage`], thereby returning a value that
    /// is both [`Sync`] and [`std::panic::UnwindSafe`].
    pub fn into_zalsa_handle(self) -> StorageHandle<Db> {
        // The handle that is given is a clone of this one, which is dropped on the way out: what a storage that is dropped gives back
        // (the unfilled pages of the thread, its lanes of the pools) is given back by its own `Drop`, so that nothing is moved out of it.
        self.handle.clone()
    }

    // ANCHOR: cancel_other_workers
    /// Sets cancellation flag and blocks until all other workers with access
    /// to this storage have completed.
    ///
    /// This could deadlock if there is a single worker with two handles to the
    /// same database!
    ///
    /// Needs to be paired with a call to `reset_cancellation_flag`.
    fn cancel_others(&mut self, _outside: &mut crate::Outside<Db>) -> &mut Zalsa<Db> {
        {
            let _cancellation_flag = CancellationFlagGuard::new(&self.handle.zalsa_impl);

            self.handle
                .zalsa_impl
                .event(|| Event::new(EventKind::DidSetCancellationFlag));

            let mut clones = self.handle.coordinate.clones.lock();
            while *clones != 1 {
                clones = self.handle.coordinate.cvar.wait(clones);
            }
        }

        // The ref count on the `Arc` should now be 1
        let zalsa = Arc::get_mut(&mut self.handle.zalsa_impl).unwrap();
        // Increment the cancellation count only after cancelled workers have dropped their
        // handles. Otherwise, a worker unwinding from cancellation could insert a provisional
        // memo with the new cancellation count.
        let overflow = zalsa.runtime_mut().bump_cancellation_count();
        if overflow {
            zalsa.new_revision();
        }
        zalsa
    }
    // ANCHOR_END: cancel_other_workers
}

impl<T: HasStorage> ZalsaDatabase for T {
    #[inline(always)]
    fn zalsa(&self) -> &Zalsa<T> {
        &self.storage().handle.zalsa_impl
    }

    fn zalsa_mut(&mut self, outside: &mut crate::Outside<T>) -> &mut Zalsa<T> {
        self.storage_mut().cancel_others(outside)
    }

    #[cfg(feature = "persistence")]
    fn zalsa_mut_for_inspection(&mut self, outside: &mut crate::Outside<T>) -> &mut Zalsa<T> {
        let storage = self.storage_mut();
        if Arc::strong_count(&storage.handle.zalsa_impl) == 1 {
            // Exclusive access to the sole handle prevents all query execution
            // and slot reuse, without invalidating any provisional results.
            Arc::get_mut(&mut storage.handle.zalsa_impl).unwrap()
        } else {
            storage.cancel_others(outside)
        }
    }

    #[cfg(feature = "persistence")]
    fn zalsa_commit_restore(
        &mut self,
        outside: &mut crate::Outside<T>,
        staged: crate::zalsa::Sealed<Zalsa<T>>,
    ) {
        let storage = self.storage_mut();
        let previous = storage.cancel_others(outside).commit_restore(staged);
        // Page numbers cached by the old runtime must never be used with its replacement.
        // Clear them before dropping old user values, whose destructors may panic.
        storage.parked.forget_pools();
        *storage.scratches = Default::default();
        drop(previous);
    }

    #[inline(always)]
    fn parked(&self) -> &Parked<Self> {
        &self.storage().parked
    }

    #[inline(always)]
    fn cancellation(&self) -> &crate::zalsa_local::CancellationToken {
        self.storage().parked.cancelled()
    }
}

impl<Db: HasStorage> Clone for Storage<Db> {
    fn clone(&self) -> Self {
        Self {
            handle: self.handle.clone(),
            parked: Parked::new(),
            scratches: Default::default(),
        }
    }
}

struct CoordinateDrop(Arc<Coordinate>);

impl std::ops::Deref for CoordinateDrop {
    type Target = Arc<Coordinate>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for CoordinateDrop {
    fn drop(&mut self) {
        *self.0.clones.lock() -= 1;
        self.0.cvar.notify_all();
    }
}

#[must_use]
struct CancellationFlagGuard<'a, Db: Database>(&'a Zalsa<Db>);

impl<'a, Db: Database> CancellationFlagGuard<'a, Db> {
    fn new(zalsa: &'a Zalsa<Db>) -> Self {
        zalsa.runtime().set_cancellation_flag();
        Self(zalsa)
    }
}

impl<Db: Database> Drop for CancellationFlagGuard<'_, Db> {
    fn drop(&mut self) {
        self.0.runtime().reset_cancellation_flag();
    }
}
