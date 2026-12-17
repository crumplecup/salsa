//! Typed errors at the boundary around Serde's format-specific error types.

use std::error::Error;
use std::fmt;
use std::panic::Location;

/// Which part of saving a database failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveErrorKind {
    /// Encoding an accumulator's contributions into their inner byte payload.
    Accumulator { accumulator: &'static str },
    /// Encoding a query's result into its inner byte payload.
    Memo { query: &'static str },
    /// Encoding a retained query variant.
    Variant { query: &'static str },
    /// Reading an already encoded query result from the spill store.
    Spill { query: &'static str },
    /// The outer serializer or a segmented-save callback failed.
    Serialize,
}

/// A save failure retaining its original error and the requesting call site.
///
/// Returned by `try_serialize` and `try_save_segments` on
/// [`dyn Database`](crate::Database).
/// The source is owned, remains downcastable, and exposes its original chain.
/// Outer serializer errors are retained as-is; which nested sources they expose
/// is determined by that serializer's `Error::source` implementation.
/// Errors a custom Serde implementation has already converted into text cannot
/// be recovered.
#[derive(Debug)]
pub struct SaveError {
    // Boxed, as `RestoreError` is.
    inner: Box<SaveErrorInner>,
}

#[derive(Debug)]
struct SaveErrorInner {
    kind: SaveErrorKind,
    source: Box<dyn Error + Send + Sync>,
    location: &'static Location<'static>,
}

impl SaveError {
    fn new(
        kind: SaveErrorKind,
        source: Box<dyn Error + Send + Sync>,
        location: &'static Location<'static>,
    ) -> Self {
        Self {
            inner: Box::new(SaveErrorInner {
                kind,
                source,
                location,
            }),
        }
    }

    /// The operation that failed, identifying an inner codec when applicable.
    pub fn kind(&self) -> SaveErrorKind {
        self.inner.kind
    }

    /// The save call site, forwarded through `#[track_caller]` helpers.
    pub fn location(&self) -> &'static Location<'static> {
        self.inner.location
    }
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.inner.kind {
            SaveErrorKind::Accumulator { accumulator } => {
                write!(f, "failed to save accumulator {accumulator}")?
            }
            SaveErrorKind::Memo { query } => write!(f, "failed to save query {query}")?,
            SaveErrorKind::Variant { query } => write!(f, "failed to save variant of {query}")?,
            SaveErrorKind::Spill { query } => write!(f, "failed to save spilled query {query}")?,
            SaveErrorKind::Serialize => f.write_str("failed to serialize database")?,
        }
        write!(f, " at {}", self.inner.location)
    }
}

impl Error for SaveError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.inner.source)
    }
}

/// Explicit context shared by the serialization views of one save.
///
/// Serde's `Error::custom` accepts only `Display`, so an outer serializer cannot
/// retain an inner MessagePack error itself. Retain that error here before
/// passing a format-specific error back through Serde. No payloads are cached.
#[doc(hidden)]
pub struct SaveContext {
    // Preserve Send + Sync on serialization views, including the legacy views
    // carrying no context. The lock is acquired only on a codec failure.
    error: parking_lot::Mutex<Option<SaveError>>,
    location: &'static Location<'static>,
}

impl SaveContext {
    #[track_caller]
    pub(crate) fn new() -> Self {
        Self {
            error: parking_lot::Mutex::new(None),
            location: Location::caller(),
        }
    }

    pub(crate) fn finish<T, E>(self, result: Result<T, E>) -> Result<T, SaveError>
    where
        E: Into<Box<dyn Error + Send + Sync>>,
    {
        if let Some(error) = self.error.into_inner() {
            return Err(error);
        }
        result.map_err(|source| {
            SaveError::new(SaveErrorKind::Serialize, source.into(), self.location)
        })
    }
}

/// Bridge the compatibility Serde API while retaining the original error when
/// the caller selected a typed save. Nested variant encoding must keep the
/// first (innermost) failure rather than replacing it with the outer wrapper.
pub(crate) fn encode_error<E: serde::ser::Error>(
    errors: Option<&SaveContext>,
    kind: SaveErrorKind,
    source: rmp_serde::encode::Error,
) -> E {
    let serialized = E::custom(&source);
    if let Some(errors) = errors {
        let mut first = errors.error.lock();
        if first.is_none() {
            *first = Some(SaveError::new(kind, Box::new(source), errors.location));
        }
    }
    serialized
}

/// Retain store errors before the compatibility Serde API converts them to text.
pub(crate) fn spill_error<E: serde::ser::Error>(
    errors: Option<&SaveContext>,
    source: crate::SpillError,
) -> E {
    let source = match errors {
        Some(errors) => source.at(errors.location),
        None => source,
    };
    let serialized = E::custom(&source);
    if let Some(errors) = errors {
        let mut first = errors.error.lock();
        if first.is_none() {
            *first = Some(SaveError::new(
                SaveErrorKind::Spill {
                    query: source.query(),
                },
                Box::new(source),
                errors.location,
            ));
        }
    }
    serialized
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    struct BrokenWriter;

    impl io::Write for BrokenWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(13))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn nested_encoding_preserves_the_innermost_foreign_source() {
        let errors = SaveContext::new();
        let source = rmp_serde::encode::write(&mut BrokenWriter, &42).unwrap_err();
        let intermediate: rmp_serde::encode::Error =
            encode_error(Some(&errors), SaveErrorKind::Memo { query: "read" }, source);
        let outer: serde_json::Error = encode_error(
            Some(&errors),
            SaveErrorKind::Variant { query: "read" },
            intermediate,
        );
        let error = errors.finish::<(), _>(Err(outer)).unwrap_err();
        assert_eq!(error.kind(), SaveErrorKind::Memo { query: "read" });
        let report = eyre::Report::new(error);
        assert!(
            report
                .chain()
                .any(|source| source.is::<rmp_serde::encode::Error>())
        );
        let io = report
            .chain()
            .find_map(|source| source.downcast_ref::<io::Error>())
            .unwrap();
        assert_eq!(io.raw_os_error(), Some(13));
    }

    #[test]
    fn independent_save_contexts_do_not_share_failures() {
        let outer = SaveContext::new();
        let inner = SaveContext::new();
        let _: serde_json::Error = encode_error(
            Some(&inner),
            SaveErrorKind::Accumulator {
                accumulator: "Diagnostic",
            },
            rmp_serde::encode::write(&mut BrokenWriter, &42).unwrap_err(),
        );
        // Even a callback that swallows the serializer's error cannot report
        // success from a typed save after an inner codec has failed.
        assert!(inner.finish(Ok::<_, io::Error>(())).is_err());
        assert!(outer.finish(Ok::<_, io::Error>(())).is_ok());
    }
}
