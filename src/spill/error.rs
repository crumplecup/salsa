use std::error::Error;
use std::fmt;
use std::panic::{self, Location, UnwindSafe};

use super::SpillKey;

/// Why a spilled memo could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpillErrorKind {
    /// No spill store is installed.
    StoreUnavailable,
    /// The store no longer has the memo's bytes.
    MissingValue,
    /// The store failed to read the bytes.
    Read,
    /// The stored or lazily restored bytes could not be decoded.
    Decode,
    /// Decoding requires the `persistence` feature.
    PersistenceUnavailable,
}

/// A failure to read a spilled or lazily restored query result.
///
/// Use [`Self::catch`] around a query call to receive these failures as typed
/// errors. Foreign store and codec errors remain available through [`Error::source`].
///
/// ```no_run
/// # fn example() -> Result<(), salsa::SpillError> {
/// # fn run_queries() {}
/// salsa::SpillError::catch(|| run_queries())?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct SpillError {
    // Boxed: an error is returned through `?` beside a value, and a large one makes every such return larger,
    // which is paid whether or not it ever happens. One pointer, with the niche the pointer has.
    inner: Box<SpillErrorInner>,
}

#[derive(Debug)]
struct SpillErrorInner {
    kind: SpillErrorKind,
    query: &'static str,
    key: Option<SpillKey>,
    source: Option<Box<dyn Error + Send + Sync>>,
    location: &'static Location<'static>,
}

// Only Salsa's own failures are caught, even if application code panics with
// a SpillError that it obtained from an earlier catch.
struct SpillUnwind(SpillError);

impl SpillError {
    /// Run a top-level query call, returning spill-read failures from its dependencies or itself.
    ///
    /// Place this boundary outside tracked query bodies: a failed computation
    /// must unwind completely rather than memoize a fallback with incomplete dependencies.
    ///
    /// Query signatures do not carry storage errors. Like [`crate::Cancelled::catch`],
    /// this boundary uses unwinding to leave nested queries and release their
    /// guards. It requires `panic = "unwind"`. Cancellation and application
    /// panics continue unwinding unchanged; they are not converted into spill errors.
    /// Other workers waiting on an unwound query can receive
    /// [`crate::Cancelled::PropagatedPanic`], following Salsa's cancellation semantics.
    ///
    /// A failed read is not cached: after repairing the store, the memo can be
    /// read again. Query side effects before the failure are not rolled back.
    /// The error records this boundary's caller. Helpers should use `#[track_caller]`
    /// and invoke this method directly, rather than through an untracked closure.
    #[track_caller]
    pub fn catch<F, T>(f: F) -> Result<T, Self>
    where
        F: FnOnce() -> T + UnwindSafe,
    {
        // Capture before entering the closure: track_caller does not propagate
        // through closure calls or function pointer coercions.
        let location = Location::caller();
        match panic::catch_unwind(f) {
            Ok(value) => Ok(value),
            Err(payload) => match payload.downcast::<SpillUnwind>() {
                Ok(error) => Err(error.0.at(location)),
                Err(payload) => panic::resume_unwind(payload),
            },
        }
    }

    /// The operation that failed.
    pub fn kind(&self) -> SpillErrorKind {
        self.inner.kind
    }

    /// The query whose result could not be read.
    pub fn query(&self) -> &'static str {
        self.inner.query
    }

    /// Its store key, or `None` for bytes held by a restored snapshot.
    pub fn key(&self) -> Option<SpillKey> {
        self.inner.key
    }

    /// The requesting catch or typed save call site, forwarded through tracked helpers.
    pub fn location(&self) -> &'static Location<'static> {
        self.inner.location
    }

    #[track_caller]
    pub(crate) fn new(
        kind: SpillErrorKind,
        query: &'static str,
        key: Option<SpillKey>,
        source: Option<Box<dyn Error + Send + Sync>>,
    ) -> Self {
        Self {
            inner: Box::new(SpillErrorInner {
                kind,
                query,
                key,
                source,
                location: Location::caller(),
            }),
        }
    }

    pub(crate) fn at(mut self, location: &'static Location<'static>) -> Self {
        self.inner.location = location;
        self
    }

    #[cold]
    pub(crate) fn throw(self) -> ! {
        // Do not invoke the application's panic hook for an expected I/O failure.
        panic::resume_unwind(Box::new(SpillUnwind(self)))
    }
}

impl fmt::Display for SpillError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self.inner.kind {
            SpillErrorKind::StoreUnavailable => "no spill store is installed",
            SpillErrorKind::MissingValue => "the spilled value is missing",
            SpillErrorKind::Read => "the spill store could not read the value",
            SpillErrorKind::Decode => "the encoded value could not be decoded",
            SpillErrorKind::PersistenceUnavailable => "the persistence feature is required",
        };
        write!(f, "failed to read query {}: {reason}", self.inner.query)?;
        if let Some(key) = self.inner.key {
            write!(f, " ({key:?})")?;
        }
        write!(f, " at {}", self.inner.location)
    }
}

impl Error for SpillError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.inner.source.as_deref().map(|source| source as _)
    }
}

/// The operation that prevented a spill batch from releasing its payloads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpillWriteErrorKind {
    /// A query's resident value could not be encoded.
    Encode { query: &'static str, key: SpillKey },
    /// The store rejected a query's encoded value.
    Write { query: &'static str, key: SpillKey },
    /// The store failed to finish the batch.
    Flush,
}

/// A spill encoding, write, or flush failure, retaining the original error.
///
/// No payload selected for this batch is released before all writes and the
/// final flush succeed. The store may contain partial writes after a failure;
/// retrying writes those keys again. Existing disk-only memos still depend on
/// the store honoring its contract to retain previously flushed values.
#[derive(Debug)]
pub struct SpillWriteError {
    // Boxed, as `SpillError` is.
    inner: Box<SpillWriteErrorInner>,
}

#[derive(Debug)]
struct SpillWriteErrorInner {
    kind: SpillWriteErrorKind,
    source: Box<dyn Error + Send + Sync>,
    location: &'static Location<'static>,
}

impl SpillWriteError {
    /// The failed operation and, for encoding or writing, its query and key.
    pub fn kind(&self) -> SpillWriteErrorKind {
        self.inner.kind
    }

    /// The requesting spill or retirement call, forwarded through tracked helpers.
    pub fn location(&self) -> &'static Location<'static> {
        self.inner.location
    }

    #[track_caller]
    pub(crate) fn new(kind: SpillWriteErrorKind, source: Box<dyn Error + Send + Sync>) -> Self {
        Self {
            inner: Box::new(SpillWriteErrorInner {
                kind,
                source,
                location: Location::caller(),
            }),
        }
    }

    pub(crate) fn at(mut self, location: &'static Location<'static>) -> Self {
        self.inner.location = location;
        self
    }
}

impl fmt::Display for SpillWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.inner.kind {
            SpillWriteErrorKind::Encode { query, key } => {
                write!(f, "failed to encode query {query} ({key:?})")
            }
            SpillWriteErrorKind::Write { query, key } => {
                write!(f, "failed to spill query {query} ({key:?})")
            }
            SpillWriteErrorKind::Flush => f.write_str("failed to flush the spill store"),
        }?;
        write!(f, " at {}", self.inner.location)
    }
}

impl Error for SpillWriteError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.inner.source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::panic::AssertUnwindSafe;

    #[test]
    fn unrelated_unwinds_keep_their_payloads() {
        struct ApplicationFailure(u32);
        let panic = panic::catch_unwind(|| {
            SpillError::catch(|| panic::resume_unwind(Box::new(ApplicationFailure(42))))
        })
        .unwrap_err();
        assert_eq!(panic.downcast::<ApplicationFailure>().unwrap().0, 42);

        let cancellation =
            crate::Cancelled::catch(|| SpillError::catch(|| crate::Cancelled::Local.throw()));
        assert!(matches!(cancellation, Err(crate::Cancelled::Local)));
    }

    #[test]
    fn an_application_panicking_with_a_previous_error_is_not_caught() {
        let error = SpillError::new(SpillErrorKind::MissingValue, "read", None, None);
        let panic = panic::catch_unwind(AssertUnwindSafe(|| {
            SpillError::catch(AssertUnwindSafe(|| panic::resume_unwind(Box::new(error))))
        }))
        .unwrap_err();
        assert!(panic.is::<SpillError>());
    }
}
