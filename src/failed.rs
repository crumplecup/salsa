//! What a query gives in place of a result it could not make.

/// Why a query has no result of its own: it panicked.
///
/// It is published as the query's result, so whoever waits for the query is given it and runs nothing. A query that fails is run
/// again in the next revision. A query with cycle recovery is not caught: a panic in it still unwinds.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub struct Failed {
    /// One pointer, so that a result that may fail is no larger for it than it must be (see `error_sizes`).
    cause: Box<Cause>,
}

/// What a [`Failed`] holds, behind its pointer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
struct Cause {
    message: String,
}

impl Failed {
    /// What the panic said, if it said it with a string.
    pub fn message(&self) -> &str {
        &self.cause.message
    }

    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            cause: Box::new(Cause {
                message: message.into(),
            }),
        }
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the query failed: {}", self.message())
    }
}

impl std::error::Error for Failed {}

/// What a tracked function returns: a value, or why there is none. Every tracked function returns one, and a fetch of it is a
/// `Result` of the value as its return mode gives it, so that a caller says what it does about a failure.
///
/// Every `Result<T, E>` whose error can be made of a [`Failed`] is one.
#[diagnostic::on_unimplemented(
    message = "a tracked function returns a `Result`, and `{Self}` is not one",
    note = "return `Result<T, salsa::Failed>`, or an error of your own that is `From<salsa::Failed>`"
)]
pub trait Fallible {
    type Value;
    type Error: Clone;

    /// The result of a query that could not make one.
    fn from_failure(failed: Failed) -> Self;

    /// The value or the error, borrowed.
    fn parts(&self) -> Result<&Self::Value, &Self::Error>;
}

impl<T, E: From<Failed> + Clone> Fallible for Result<T, E> {
    type Value = T;
    type Error = E;

    fn from_failure(failed: Failed) -> Self {
        Err(E::from(failed))
    }

    #[inline(always)]
    fn parts(&self) -> Result<&T, &E> {
        self.as_ref()
    }
}

/// How the panic of a cycle that no query recovers from begins: it is not a failure of one query, as which of its queries would be
/// said to have failed would depend on which was asked first.
pub(crate) const CYCLE_PANIC: &str = "dependency graph cycle when";

/// What was caught, as the failure it is; or what was caught, to be raised again.
///
/// A failure is a panic that says something with a string, as `panic!` and `assert!` do. A payload of a type of its own is not one:
/// salsa raises its own errors that way (a value that could not be read back), and a cancellation, and none of those says
/// anything about the query, which may well come to a result if it is asked again. A query waited for that panicked is the
/// same: had its panic been a failure, it would have been caught where it ran, and the waiter given it.
#[cold]
pub(crate) fn caught(
    payload: Box<dyn std::any::Any + Send>,
) -> Result<Failed, Box<dyn std::any::Any + Send>> {
    let message = match (
        payload.downcast_ref::<&str>(),
        payload.downcast_ref::<String>(),
    ) {
        (Some(message), _) => message,
        (None, Some(message)) => message.as_str(),
        (None, None) => return Err(payload),
    };
    if message.starts_with(CYCLE_PANIC) {
        return Err(payload);
    }
    Ok(Failed::new(message))
}
