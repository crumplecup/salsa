//! Errors retained across the format-specific Serde restoration boundary.

use std::cell::RefCell;
use std::error::Error;
use std::fmt;
use std::marker::PhantomData;
use std::panic::Location;
use std::rc::Rc;

mod deserializer;
pub(crate) use deserializer::deserialize_ingredient;

/// A malformed persisted dependency table or reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DependencyRestoreError {
    /// A run overflows or extends beyond its ingredient's edge universe.
    InvalidRange {
        set: usize,
        run: usize,
        start: u32,
        length: u32,
        universe: usize,
    },
    /// Runs must be ordered and must not overlap.
    UnorderedRuns { set: usize, run: usize },
    /// A memo refers to a set outside its ingredient's table.
    InvalidReference { set: u32, count: u32 },
    /// A memo's shared references appeared before its ingredient's table.
    MissingSets,
    /// A dependency table field occurred twice or after the memos that use it.
    InvalidFieldOrder { field: &'static str },
    /// The restored set registry cannot represent another table.
    TooManySets,
    /// A serialized edge attempted to bypass local set-reference validation.
    EncodedSetEdge,
}

impl fmt::Display for DependencyRestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRange {
                set,
                run,
                start,
                length,
                universe,
            } => write!(
                f,
                "dependency set {set}, run {run}: range ({start}, {length}) exceeds universe length {universe} or overflows"
            ),
            Self::UnorderedRuns { set, run } => write!(
                f,
                "dependency set {set}, run {run} overlaps or precedes the previous run"
            ),
            Self::InvalidReference { set, count } => write!(
                f,
                "dependency set reference {set} is outside the ingredient's {count} sets"
            ),
            Self::MissingSets => {
                f.write_str("shared dependencies appeared before their ingredient's set table")
            }
            Self::InvalidFieldOrder { field } => {
                write!(f, "dependency field {field} is duplicated or out of order")
            }
            Self::TooManySets => f.write_str("too many restored dependency sets"),
            Self::EncodedSetEdge => {
                f.write_str("dependency set references must use the ingredient's local set table")
            }
        }
    }
}

impl Error for DependencyRestoreError {}

/// Which part of restoring a database failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreErrorKind {
    /// Invalid dependency ranges, references, or table ordering.
    Dependency(DependencyRestoreError),
    /// The deserializer failed while reading the snapshot.
    Deserialize,
}

/// A restore failure retaining its original source and the requesting call site.
///
/// Returned by `try_deserialize` and `try_restore_segment` on
/// [`dyn Database`](crate::Database). Foreign deserializer errors are owned and
/// retain whatever source chain their `Error::source` implementation exposes.
/// Concrete format errors are retained across ingredient type erasure, including
/// errors originating in nested fields, sequences, maps, and enum variants.
/// Tracked helpers forward the call site; function pointers and untracked
/// closures stop that forwarding.
/// Restoration modifies the database in place and is not transactional.
#[derive(Debug)]
pub struct RestoreError {
    kind: RestoreErrorKind,
    source: Box<dyn Error + Send + Sync>,
    location: &'static Location<'static>,
}

impl RestoreError {
    /// The failed operation, including structured dependency validation details.
    pub fn kind(&self) -> RestoreErrorKind {
        self.kind
    }

    /// The restore call site, forwarded through `#[track_caller]` helpers.
    pub fn location(&self) -> &'static Location<'static> {
        self.location
    }
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to restore database at {}", self.location)
    }
}

impl Error for RestoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.source)
    }
}

thread_local! {
    // Ingredient deserialization is type-erased and Serde's custom error accepts
    // only Display. Keep the typed validation failure before that conversion.
    static FAILURE: RefCell<Option<Option<DependencyRestoreError>>> = const { RefCell::new(None) };
}

pub(crate) struct RestoreContext {
    previous: Option<Option<DependencyRestoreError>>,
    location: &'static Location<'static>,
    // Restoring a thread-local slot must happen on the thread that entered it.
    _thread: PhantomData<Rc<()>>,
}

impl RestoreContext {
    #[track_caller]
    pub(crate) fn enter() -> Self {
        Self {
            previous: FAILURE.replace(Some(None)),
            location: Location::caller(),
            _thread: PhantomData,
        }
    }

    pub(crate) fn finish<T, E>(self, result: Result<T, E>) -> Result<T, RestoreError>
    where
        E: Into<Box<dyn Error + Send + Sync>>,
    {
        if let Some(Some(source)) = FAILURE.take() {
            return Err(RestoreError {
                kind: RestoreErrorKind::Dependency(source),
                source: Box::new(source),
                location: self.location,
            });
        }
        result.map_err(|source| RestoreError {
            kind: RestoreErrorKind::Deserialize,
            source: source.into(),
            location: self.location,
        })
    }
}

impl Drop for RestoreContext {
    fn drop(&mut self) {
        FAILURE.set(self.previous.take());
    }
}

pub(crate) fn dependency_error<E: serde::de::Error>(error: DependencyRestoreError) -> E {
    FAILURE.with_borrow_mut(|active| {
        if let Some(failure) = active {
            failure.get_or_insert(error);
        }
    });
    E::custom(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_contexts_and_unwinding_keep_failures_in_their_own_restore() {
        let outer = RestoreContext::enter();
        let _: serde::de::value::Error = dependency_error(DependencyRestoreError::MissingSets);
        let inner = RestoreContext::enter();
        let _: serde::de::value::Error = dependency_error(DependencyRestoreError::TooManySets);
        let error = inner
            .finish::<(), serde::de::value::Error>(Ok(()))
            .unwrap_err();
        assert_eq!(
            error.kind(),
            RestoreErrorKind::Dependency(DependencyRestoreError::TooManySets)
        );
        let unwound = std::panic::catch_unwind(|| {
            let _inner = RestoreContext::enter();
            let _: serde::de::value::Error =
                dependency_error(DependencyRestoreError::EncodedSetEdge);
            panic!("codec interrupted restoration");
        });
        assert!(unwound.is_err());
        let error = outer
            .finish::<(), serde::de::value::Error>(Ok(()))
            .unwrap_err();
        assert_eq!(
            error.kind(),
            RestoreErrorKind::Dependency(DependencyRestoreError::MissingSets)
        );
        RestoreContext::enter()
            .finish::<(), serde::de::value::Error>(Ok(()))
            .unwrap();
        // Compatibility errors outside a typed restore must not leave retained state.
        let _: serde::de::value::Error = dependency_error(DependencyRestoreError::MissingSets);
        assert!(FAILURE.with_borrow(Option::is_none));
    }
}
