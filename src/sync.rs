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

/// The number that salsa gives a thread the first time the thread claims: what a claim cell holds to name the task that has the
/// claim, and the task's age, the smaller the elder (`function::custody`). [`ThreadNo::id`] gives the standard id back, for an
/// event.
///
/// A number names the thread it was given to for as long as that thread lives, and is given to another one only after the thread
/// has ended, when nothing can hold a claim or wait for it: a thread releases every claim before it ends. So a number that
/// is held anywhere names a thread that is running, and a process that makes and ends threads for as long as it likes does not run
/// out of numbers: it takes as many threads running at once as a number can name (2^32).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ThreadNo(std::num::NonZeroU32);

impl std::fmt::Debug for ThreadNo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.id())
    }
}

/// The standard ids of the threads that have a number, by number less one, and the numbers that are free. Only a thread that is new to
/// salsa, or that ends, takes the lock, and an event that names a thread reads it.
struct ThreadNumbers {
    ids: Vec<Option<thread::ThreadId>>,
    free: Vec<u32>,
}

static THREAD_NUMBERS: std::sync::Mutex<ThreadNumbers> = std::sync::Mutex::new(ThreadNumbers {
    ids: Vec::new(),
    free: Vec::new(),
});

fn thread_numbers() -> std::sync::MutexGuard<'static, ThreadNumbers> {
    THREAD_NUMBERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The number of a thread, given back when the thread ends.
struct Lease(ThreadNo);

impl Drop for Lease {
    fn drop(&mut self) {
        let mut numbers = thread_numbers();
        let number = self.0.get();
        numbers.ids[(number - 1) as usize] = None;
        numbers.free.push(number);
    }
}

impl ThreadNo {
    /// The number of the thread that asks, which is given on the first ask.
    #[inline]
    pub(crate) fn current() -> Self {
        crate::sync::thread_local! {
            static NO: Lease = Lease(ThreadNo::given_to_current());
        }
        NO.with(|lease| lease.0)
    }

    #[cold]
    #[inline(never)]
    fn given_to_current() -> Self {
        let mut numbers = thread_numbers();
        let id = Some(thread::current().id());
        let number = match numbers.free.pop() {
            Some(number) => {
                numbers.ids[(number - 1) as usize] = id;
                number
            }
            None => {
                numbers.ids.push(id);
                u32::try_from(numbers.ids.len()).unwrap_or_else(|_| too_many_threads())
            }
        };
        std::num::NonZeroU32::new(number).map_or_else(|| too_many_threads(), Self)
    }

    /// The number, for a cell that holds one.
    #[inline(always)]
    pub(crate) const fn get(self) -> u32 {
        self.0.get()
    }

    /// The number, as the type that says it is not zero: what a claim is held under.
    #[inline(always)]
    pub(crate) const fn non_zero(self) -> std::num::NonZeroU32 {
        self.0
    }

    /// The thread that has this number, from a cell that held one.
    #[inline(always)]
    pub(crate) const fn from_cell(number: std::num::NonZeroU32) -> Self {
        Self(number)
    }

    /// The standard id of the thread, if it still runs: a number that is held names a thread that does, so this is `None` only for a
    /// number that was kept after its thread ended.
    pub(crate) fn id(self) -> Option<thread::ThreadId> {
        thread_numbers()
            .ids
            .get((self.0.get() - 1) as usize)
            .copied()
            .flatten()
    }
}

/// A number is only made from the length of a list of the threads that run, or from one that was given back: neither is zero or more
/// than a number holds unless 2^32 threads run at once, which no system allows.
#[cold]
#[inline(never)]
fn too_many_threads() -> ! {
    panic!("more threads run at once than a thread number can name")
}

pub(crate) fn max_parallelism() -> usize {
    static MAX_PARALLELISM: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

    *MAX_PARALLELISM.get_or_init(|| {
        std::thread::available_parallelism()
            .map(usize::from)
            .unwrap_or(1)
    })
}

#[cfg(shuttle)]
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

        pub fn notify_all(&self) {
            self.0.notify_all();
        }
    }
}

// Shuttle supplies its own atomics, so this dependency is only used without it.
#[cfg(shuttle)]
use portable_atomic as _;

// Under shuttle, parking-lot is used only by the persistence code.
#[cfg(all(shuttle, not(feature = "persistence")))]
use parking_lot as _;

#[cfg(not(shuttle))]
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

        pub fn notify_all(&self) {
            self.0.notify_all();
        }
    }
}
