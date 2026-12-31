//! A read gives its value or [`Stopped`]. `Stopped` is not a value of any query: it is never published, and nothing computed by a
//! query that was given it is. Why is kept by the handle that was stopped, and asked for where it matters ([`Failed`]).

use crate::Cancelled;

/// A read gave no value. It has no size: a fetch is its value or this, and nothing else is carried or tested.
///
/// Inside a query, pass it on with `?`. A query's own failures are no business of this type: they are part of its value, as in
/// `Result<Result<T, E>, Stopped>`, and are published as any value is. A panic is neither: it is a bug, and unwinds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopped(());

impl Stopped {
    /// Only salsa says that a read was stopped.
    #[inline(always)]
    pub(crate) const fn new() -> Self {
        Self(())
    }
}

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a read gave no value")
    }
}

impl std::error::Error for Stopped {}

/// Why a read gave no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failed(Box<Reason>);

/// What a [`Failed`] is for.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Reason {
    /// The query reads itself, through whatever it reads, and recovers from no cycle.
    Cycle(CycleFound),
    /// The read was not let go on: the handle was asked to stop, or a write is waiting.
    Cancelled(Cancelled),
    /// A query did what a fixpoint iteration does not support.
    Unsupported(Unsupported),
    /// What salsa keeps of a cycle does not hold together. It is a defect of salsa and not of the query that was read, which gave no value
    /// and published nothing.
    Defect(Defect),
}

/// What salsa found in its own account of a cycle that cannot be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Defect {
    message: String,
}

/// What a fixpoint iteration does not support, and was asked to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsupported {
    kind: Unmet,
    message: String,
}

impl Unsupported {
    /// What was asked.
    pub fn kind(&self) -> Unmet {
        self.kind
    }
}

/// What a fixpoint iteration does not support.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Unmet {
    /// A query in the cycle accumulated values, or read a query that did: the dependency tree they are found by is not kept.
    Accumulated,
    /// The function that makes a cycle's first value made tracked structs: it is not a query, and has no ownership to give them.
    TrackedInInitial,
    /// The function that recovers from a cycle read a query, and so introduced a cycle of its own.
    RecoveryCycled,
    /// The cycle iterated as many times as it is let ([`MAX_ITERATIONS`](crate::MAX_ITERATIONS)) and its values did not converge.
    NoConvergence,
}

/// A cycle that nothing recovers from, as it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CycleFound {
    message: String,
}

impl Failed {
    #[cold]
    pub(crate) fn cycle(message: String) -> Self {
        Self(Box::new(Reason::Cycle(CycleFound { message })))
    }

    #[cold]
    pub(crate) fn cancelled(cancelled: Cancelled) -> Self {
        Self(Box::new(Reason::Cancelled(cancelled)))
    }

    #[cold]
    pub(crate) fn defect(message: String) -> Self {
        Self(Box::new(Reason::Defect(Defect { message })))
    }

    #[cold]
    pub(crate) fn unsupported(kind: Unmet, message: String) -> Self {
        Self(Box::new(Reason::Unsupported(Unsupported { kind, message })))
    }

    pub fn reason(&self) -> &Reason {
        &self.0
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.reason() {
            Reason::Cycle(found) => f.write_str(&found.message),
            Reason::Cancelled(cancelled) => write!(f, "{cancelled}"),
            Reason::Unsupported(unsupported) => f.write_str(&unsupported.message),
            Reason::Defect(defect) => write!(
                f,
                "salsa found a cycle in a state it cannot be in: {}",
                defect.message
            ),
        }
    }
}

impl std::error::Error for Failed {}

/// What a tracked function is declared to return, read for the value its memo holds.
#[diagnostic::on_unimplemented(
    message = "a tracked function returns `Result<T, salsa::Stopped>`, and `{Self}` is not one",
    note = "an error of the query's own is part of `T`: `Result<Result<T, E>, salsa::Stopped>`"
)]
pub trait Returns {
    type Value;
}

impl<T> Returns for Result<T, Stopped> {
    type Value = T;
}
