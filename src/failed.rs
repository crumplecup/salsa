//! Why a read gave no value. Nothing is thrown: the read returns it, a tracked function hands it to its caller as its error, and
//! nothing computed by a query that was given one is published.

/// Why a read gave no value. It is not a failure of the query that was asked for, and it is never published: whoever asks again
/// is computed for.
///
/// A query's own failures are its `Err`, which is published as any result is. A panic is neither: it is a bug, and unwinds.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Failed {
    /// The query reads itself, through whatever it reads, and recovers from no cycle.
    Cycle(Box<CycleFound>),
}

/// A cycle that nothing recovers from, as it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub struct CycleFound {
    message: String,
}

impl Failed {
    #[cold]
    pub(crate) fn cycle(message: String) -> Self {
        Self::Cycle(Box::new(CycleFound { message }))
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cycle(found) => f.write_str(&found.message),
        }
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
    type Error: Clone + From<Failed>;

    /// The error that says a read got no value.
    fn from_failure(failed: Failed) -> Self;

    /// The value or the error, borrowed.
    fn parts(&self) -> Result<&Self::Value, &Self::Error>;
}

impl<T, E: From<Failed> + Clone> Fallible for Result<T, E> {
    type Value = T;
    type Error = E;

    #[cold]
    fn from_failure(failed: Failed) -> Self {
        Err(E::from(failed))
    }

    #[inline(always)]
    fn parts(&self) -> Result<&T, &E> {
        self.as_ref()
    }
}
