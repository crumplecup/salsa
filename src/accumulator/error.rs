/// Failure to read a persisted accumulator's contributions.
///
/// Returned by generated `query::try_accumulated` methods. Query execution can
/// still panic or be cancelled according to the normal Salsa query semantics.
/// The infallible `query::accumulated` methods panic with this typed payload;
/// prefer `try_accumulated` to handle saved payload failures as a `Result`.
/// The location identifies the accumulated read that failed, rather than the
/// internal codec helper. Helpers can forward their caller with `#[track_caller]`.
/// Calls through a function pointer or an untracked closure stop that forwarding.
///
/// The codec error is retained as [`std::error::Error::source`], including any
/// foreign sources it exposes. A custom Serde codec that converts an error to
/// text with `Error::custom` has already erased its source; Salsa cannot recover it.
#[derive(Debug)]
#[non_exhaustive]
pub enum AccumulatorReadError {
    /// The function whose values were asked for gave none.
    Stopped {
        stopped: crate::Stopped,
        location: &'static std::panic::Location<'static>,
    },
    /// Saved contributions were found for a type that has no persistence codec.
    MissingCodec {
        accumulator: &'static str,
        location: &'static std::panic::Location<'static>,
    },
    /// The accumulator's codec rejected its saved contributions.
    #[cfg(feature = "persistence")]
    Decode {
        accumulator: &'static str,
        source: rmp_serde::decode::Error,
        location: &'static std::panic::Location<'static>,
    },
}

impl AccumulatorReadError {
    #[cold]
    #[track_caller]
    pub(crate) fn stopped(stopped: crate::Stopped) -> Self {
        Self::Stopped {
            stopped,
            location: std::panic::Location::caller(),
        }
    }

    /// The call site that requested the failed accumulated read.
    pub fn location(&self) -> &'static std::panic::Location<'static> {
        match self {
            Self::Stopped { location, .. } => location,
            Self::MissingCodec { location, .. } => location,
            #[cfg(feature = "persistence")]
            Self::Decode { location, .. } => location,
        }
    }

    #[cfg(feature = "persistence")]
    #[track_caller]
    pub(crate) fn missing_codec(accumulator: &'static str) -> Self {
        Self::MissingCodec {
            accumulator,
            location: std::panic::Location::caller(),
        }
    }

    #[cfg(feature = "persistence")]
    #[track_caller]
    pub(crate) fn decode(accumulator: &'static str, source: rmp_serde::decode::Error) -> Self {
        Self::Decode {
            accumulator,
            source,
            location: std::panic::Location::caller(),
        }
    }
}

impl std::fmt::Display for AccumulatorReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped { stopped, .. } => write!(f, "{stopped}"),
            Self::MissingCodec { accumulator, .. } => {
                write!(
                    f,
                    "saved accumulator {accumulator} has no persistence codec"
                )
            }
            #[cfg(feature = "persistence")]
            Self::Decode {
                accumulator,
                source,
                ..
            } => {
                write!(f, "failed to restore accumulator {accumulator}: {source}")
            }
        }?;
        write!(f, " at {}", self.location())
    }
}

#[cfg(all(test, feature = "persistence"))]
mod tests {
    use super::AccumulatorReadError;
    use std::error::Error;
    use std::fmt;
    use std::io;

    #[derive(Debug)]
    struct ForeignCause;

    impl fmt::Display for ForeignCause {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("foreign root cause")
        }
    }

    impl Error for ForeignCause {}

    #[derive(Debug)]
    struct ForeignFailure(ForeignCause);

    impl fmt::Display for ForeignFailure {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("foreign reader failed")
        }
    }

    impl Error for ForeignFailure {
        fn source(&self) -> Option<&(dyn Error + 'static)> {
            Some(&self.0)
        }
    }

    struct FailedReader;

    impl io::Read for FailedReader {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                ForeignFailure(ForeignCause),
            ))
        }
    }

    #[track_caller]
    fn decode_through_helper() -> AccumulatorReadError {
        // Use a real foreign failure through MessagePack, rather than only
        // constructing an error enum by hand.
        let source = rmp_serde::from_read::<_, Vec<u32>>(FailedReader).unwrap_err();
        AccumulatorReadError::decode("Diagnostic", source)
    }

    #[test]
    fn foreign_sources_survive_helpers_boxing_and_reporting() {
        let line = line!() + 1;
        let error = decode_through_helper();
        let location = error.location();
        assert_eq!(location.file(), file!());
        assert_eq!(location.line(), line);

        // Boxing in a map_err closure must retain the original error and its
        // location, rather than reconstructing it or saving its Display text.
        let result: Result<(), _> = Err(error);
        let boxed = result
            .map_err(|error| Box::new(error) as Box<dyn Error + Send + Sync>)
            .unwrap_err();
        let error = boxed.downcast::<AccumulatorReadError>().unwrap();
        assert!(std::ptr::eq(error.location(), location));
        let report = eyre::Report::new(*error).wrap_err("reading diagnostics");
        assert!(
            report
                .chain()
                .any(|error| error.is::<rmp_serde::decode::Error>())
        );
        let io = report
            .chain()
            .find_map(|error| error.downcast_ref::<io::Error>())
            .expect("the original io::Error must remain downcastable");
        assert_eq!(io.kind(), io::ErrorKind::PermissionDenied);
        assert!(io.get_ref().unwrap().is::<ForeignFailure>());
        assert!(report.chain().any(|error| error.is::<ForeignCause>()));
        let rendered = format!("{report:?}");
        assert!(rendered.contains(&format!("{}:{line}:", file!())));
        assert!(rendered.contains("foreign root cause"));
    }

    #[test]
    fn missing_codec_records_its_call_site_without_a_source() {
        #[track_caller]
        fn helper() -> AccumulatorReadError {
            AccumulatorReadError::missing_codec("Diagnostic")
        }

        let line = line!() + 1;
        let error = helper();
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(error.source().is_none());
        assert!(error.to_string().contains(&format!("{}:{line}:", file!())));
    }
}

impl std::error::Error for AccumulatorReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(feature = "persistence")]
            Self::Decode { source, .. } => Some(source),
            Self::Stopped { stopped, .. } => Some(stopped),
            Self::MissingCodec { .. } => None,
        }
    }
}
