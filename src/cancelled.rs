use std::fmt;
use std::panic::{self, UnwindSafe};

/// What cancellation was raised in the session that holds it: how many times, and the last reason. It is the session's own (a field of
/// its [`DbLocal`](crate::zalsa_local::DbLocal)), written only where cancellation is raised, which is cold. A job reads it twice (when it
/// starts, as a [`Mark`], and when it ends) to find out whether anything was raised in between, whatever became of the unwind. A session
/// that is opened inside another by [`Session::nested`](crate::Session::nested) gives what it raised to the one it is inside, and one that
/// is opened on its own raises nothing in the others.
#[derive(Default)]
pub(crate) struct Raised {
    count: u64,
    code: u8,
}

/// How many cancellations a session had raised when a job began.
#[derive(Clone, Copy)]
pub(crate) struct Mark(u64);

/// What a session that started from outside every query ends with: the request to cancel is answered, so it does not outlast it. A session
/// that is opened inside another ends nothing, as the one it is inside is still running.
#[must_use]
pub(crate) struct Ends<'t>(&'t crate::zalsa_local::CancellationToken);

impl<'t> Ends<'t> {
    pub(crate) fn of(token: &'t crate::zalsa_local::CancellationToken) -> Self {
        Self(token)
    }
}

impl Drop for Ends<'_> {
    fn drop(&mut self) {
        self.0.reset();
    }
}

impl Raised {
    /// Notes that `cancelled` was raised. It is not inlined into the places that raise, so that what they cost to compile, and to inline
    /// into their callers, is as it was.
    #[cold]
    #[inline(never)]
    pub(crate) fn note(&mut self, cancelled: Cancelled) {
        self.count = self.count.wrapping_add(1);
        self.code = cancelled.code();
    }

    /// A mark of the cancellations raised so far, for [`Raised::since`].
    #[inline]
    pub(crate) fn mark(&self) -> Mark {
        Mark(self.count)
    }

    /// The last cancellation raised since `mark`, if any was: even when the unwind it began was caught, and the code that caught it went
    /// on.
    #[inline]
    pub(crate) fn since(&self, mark: Mark) -> Option<Cancelled> {
        (self.count != mark.0).then(|| Cancelled::from_code(self.code))
    }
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
    /// Unwinds a thread that waited on a query that panicked, which is the one thing that is thrown. What raises it says so to the session
    /// it raises it in first ([`Local::propagate_panic`](crate::zalsa_local::Local::propagate_panic)).
    #[cold]
    pub(crate) fn unwind_propagated() -> ! {
        // We use resume and not panic here to avoid running the panic
        // hook (that is, to avoid collecting and printing backtrace).
        panic::resume_unwind(Box::new(Cancelled::PropagatedPanic));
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
