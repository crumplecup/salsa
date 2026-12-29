use std::cell::Cell;
use std::fmt;
use std::panic::{self, UnwindSafe};

thread_local! {
    /// How many times cancellation was raised on this thread, and the last reason. It is written only
    /// where cancellation is raised, which is cold, and a job reads it twice (when it starts and when
    /// it ends) to find out whether anything was raised in between, whatever became of the unwind.
    static LATCH: Cell<(u64, u8)> = const { Cell::new((0, 0)) };
}

/// Why a query was not let go on.
///
/// `Local` and `PendingWrite` are never thrown: the read that meets them says so ([`Failed`](crate::Failed)), and the session
/// the job ran in is given back as cancelled. `PropagatedPanic` is how a panic reaches the threads that waited on the query that
/// panicked, and unwinds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Cancelled {
    /// The query was operating but the local database execution has been cancelled.
    Local,

    /// The query was operating on revision R, but there is a pending write to move to revision R+1.
    PendingWrite,

    /// The query was blocked on another thread, and that thread panicked.
    PropagatedPanic,
}

impl Cancelled {
    /// Unwinds a thread that waited on a query that panicked, which is the one thing that is thrown.
    #[cold]
    pub(crate) fn propagate_panic() -> ! {
        Cancelled::PropagatedPanic.note();
        // We use resume and not panic here to avoid running the panic
        // hook (that is, to avoid collecting and printing backtrace).
        panic::resume_unwind(Box::new(Cancelled::PropagatedPanic));
    }

    /// Notes on the thread that this was raised. It is not inlined into the places that raise, so that
    /// what they cost to compile, and to inline into their callers, is as it was.
    #[cold]
    #[inline(never)]
    pub(crate) fn note(&self) {
        LATCH.with(|latch| latch.set((latch.get().0.wrapping_add(1), self.code())));
    }

    /// A mark of the cancellations raised on this thread so far, for [`Cancelled::raised_since`].
    #[inline]
    pub(crate) fn mark() -> u64 {
        LATCH.with(|latch| latch.get().0)
    }

    /// The last cancellation raised on this thread since `mark`, if any was: even when the unwind it
    /// began was caught, and the code that caught it went on.
    #[inline]
    pub(crate) fn raised_since(mark: u64) -> Option<Cancelled> {
        let (count, code) = LATCH.with(Cell::get);
        (count != mark).then(|| Self::from_code(code))
    }

    /// What the latch keeps of the reason, which is all of it.
    pub(crate) fn code(&self) -> u8 {
        match self {
            Cancelled::Local => 0,
            Cancelled::PendingWrite => 1,
            Cancelled::PropagatedPanic => 2,
        }
    }

    pub(crate) fn from_code(code: u8) -> Cancelled {
        match code {
            0 => Cancelled::Local,
            1 => Cancelled::PendingWrite,
            _ => Cancelled::PropagatedPanic,
        }
    }

    /// Runs `f`, and catches a panic that was propagated to it.
    pub(crate) fn catch<F, T>(f: F) -> Result<T, Cancelled>
    where
        F: FnOnce() -> T + UnwindSafe,
    {
        match panic::catch_unwind(f) {
            Ok(t) => Ok(t),
            Err(payload) => match payload.downcast() {
                Ok(cancelled) => Err(*cancelled),
                Err(payload) => panic::resume_unwind(payload),
            },
        }
    }
}

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let why = match self {
            Cancelled::Local => "local cancellation request",
            Cancelled::PendingWrite => "pending write",
            Cancelled::PropagatedPanic => "propagated panic",
        };
        f.write_str("cancelled because of ")?;
        f.write_str(why)
    }
}

impl std::error::Error for Cancelled {}
