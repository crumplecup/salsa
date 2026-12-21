pub use shim::*;

/// Taking an owned `Thread` to read its ID increments and decrements its
/// reference count. Each worker only needs to do that the first time.
#[inline]
pub(crate) fn current_thread_id() -> thread::ThreadId {
    crate::sync::thread_local! {
        static ID: thread::ThreadId = thread::current().id();
    }
    ID.with(|id| *id)
}

/// The number that salsa gives a thread the first time the thread claims or blocks: what a claim cell can hold, and what the
/// dependency graph names a thread by. [`ThreadNo::id`] gives the standard id back, for an event.
///
/// A number is never given to another thread, so one that is held anywhere names the thread it was given to.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct ThreadNo(std::num::NonZeroU32);

impl std::fmt::Debug for ThreadNo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.id())
    }
}

/// The standard ids of the threads that were given a number, by number less one. Only a thread that is new to salsa takes the lock,
/// and an event that names a thread reads it.
static THREAD_IDS: std::sync::Mutex<Vec<thread::ThreadId>> = std::sync::Mutex::new(Vec::new());

impl ThreadNo {
    /// The number of the thread that asks, which is given on the first ask.
    #[inline]
    pub(crate) fn current() -> Self {
        crate::sync::thread_local! {
            static NO: ThreadNo = ThreadNo::given_to_current();
        }
        NO.with(|no| *no)
    }

    #[cold]
    #[inline(never)]
    fn given_to_current() -> Self {
        let mut ids = THREAD_IDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ids.push(thread::current().id());
        // The length after a push is not zero, so the only way to fail is a number that does not fit.
        let number = u32::try_from(ids.len())
            .ok()
            .and_then(std::num::NonZeroU32::new)
            .unwrap_or_else(|| too_many_threads());
        Self(number)
    }

    /// The number, for a cell that holds one.
    #[inline(always)]
    pub(crate) const fn get(self) -> u32 {
        self.0.get()
    }

    /// The thread that has this number, from a cell that held one.
    #[inline(always)]
    pub(crate) const fn from_cell(number: std::num::NonZeroU32) -> Self {
        Self(number)
    }

    /// The standard id of the thread.
    pub(crate) fn id(self) -> thread::ThreadId {
        let ids = THREAD_IDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ids[(self.0.get() - 1) as usize]
    }
}

#[cold]
#[inline(never)]
fn too_many_threads() -> ! {
    panic!("more threads than a thread number can name were given a number")
}

pub(crate) fn max_parallelism() -> usize {
    static MAX_PARALLELISM: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

    *MAX_PARALLELISM.get_or_init(|| {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    })
}

#[cfg(feature = "shuttle")]
pub mod shim {
    pub use shuttle::sync::*;
    pub use shuttle::{thread, thread_local};

    /// A wrapper around shuttle's `Mutex` to mirror parking-lot's API.
    #[derive(Default, Debug)]
    pub struct Mutex<T>(shuttle::sync::Mutex<T>);

    impl<T> Mutex<T> {
        pub const fn new(value: T) -> Mutex<T> {
            Mutex(shuttle::sync::Mutex::new(value))
        }

        pub fn lock(&self) -> MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }

        pub fn get_mut(&mut self) -> &mut T {
            self.0.get_mut().unwrap()
        }
    }

    /// A wrapper around shuttle's `Condvar` to mirror parking-lot's API.
    #[derive(Default, Debug)]
    pub struct Condvar(shuttle::sync::Condvar);

    impl Condvar {
        // We cannot match parking-lot identically because shuttle's version takes ownership of the `MutexGuard`.
        pub fn wait<'a, T>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
            self.0.wait(guard).unwrap()
        }

        pub fn notify_one(&self) {
            self.0.notify_one();
        }

        pub fn notify_all(&self) {
            self.0.notify_all();
        }
    }
}

// Shuttle supplies its own atomics, so this dependency is only used without it.
#[cfg(feature = "shuttle")]
use portable_atomic as _;

// Under shuttle, parking-lot is used only by the persistence code.
#[cfg(all(feature = "shuttle", not(feature = "persistence")))]
use parking_lot as _;

#[cfg(not(feature = "shuttle"))]
pub mod shim {
    pub use std::sync::*;
    pub use std::{thread, thread_local};

    pub use parking_lot::{Mutex, MutexGuard};

    pub mod atomic {
        pub use portable_atomic::AtomicU64;
        pub use std::sync::atomic::*;
    }

    /// A wrapper around parking-lot's `Condvar` to mirror shuttle's API.
    pub struct Condvar(parking_lot::Condvar);

    // this is not derived because it confuses rust-analyzer ... https://github.com/rust-lang/rust-analyzer/issues/19755
    #[allow(clippy::derivable_impls)]
    impl Default for Condvar {
        fn default() -> Self {
            Self(Default::default())
        }
    }

    // this is not derived because it confuses rust-analyzer ... https://github.com/rust-lang/rust-analyzer/issues/19755
    impl std::fmt::Debug for Condvar {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_tuple("Condvar").field(&self.0).finish()
        }
    }

    impl Condvar {
        pub fn wait<'a, T>(&self, mut guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
            self.0.wait(&mut guard);
            guard
        }

        pub fn notify_one(&self) {
            self.0.notify_one();
        }

        pub fn notify_all(&self) {
            self.0.notify_all();
        }
    }
}
