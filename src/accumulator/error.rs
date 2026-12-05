/// Failure to read a persisted accumulator's contributions.
///
/// Returned by generated `query::try_accumulated` methods. Query execution can
/// still panic or be cancelled according to the normal Salsa query semantics.
#[derive(Debug)]
#[non_exhaustive]
pub enum AccumulatorReadError {
    /// Saved contributions were found for a type that has no persistence codec.
    MissingCodec { accumulator: &'static str },
    /// The accumulator's codec rejected its saved contributions.
    #[cfg(feature = "persistence")]
    Decode {
        accumulator: &'static str,
        source: rmp_serde::decode::Error,
    },
}

impl std::fmt::Display for AccumulatorReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingCodec { accumulator } => {
                write!(
                    f,
                    "saved accumulator {accumulator} has no persistence codec"
                )
            }
            #[cfg(feature = "persistence")]
            Self::Decode {
                accumulator,
                source,
            } => {
                write!(f, "failed to restore accumulator {accumulator}: {source}")
            }
        }
    }
}

impl std::error::Error for AccumulatorReadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(feature = "persistence")]
            Self::Decode { source, .. } => Some(source),
            Self::MissingCodec { .. } => None,
        }
    }
}
