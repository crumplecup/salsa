//! Errors retained across the format-specific Serde restoration boundary.

use std::error::Error;
use std::fmt;
use std::panic::Location;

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
    /// Contributor links must be concrete input edges, not outputs or summaries.
    InvalidContributorEdge { index: usize },
    /// A retained contribution graph cannot be traversed safely.
    InvalidContributionGraph { reason: &'static str },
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
            Self::InvalidContributionGraph { reason } => {
                write!(f, "invalid retained contribution graph: {reason}")
            }
            Self::InvalidContributorEdge { index } => {
                write!(f, "contributor edge {index} must be a concrete input")
            }
        }
    }
}

impl Error for DependencyRestoreError {}

/// A restore request cannot safely publish a replacement database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreStateError {
    /// The snapshot names an ingredient outside this database's layout.
    InvalidIngredient { index: u32, count: usize },
    /// An ingredient appears twice in a snapshot or segment manifest.
    DuplicateIngredient { index: u32 },
    /// Struct data must precede tracked-function memos.
    IngredientOrder { index: u32 },
    /// A memo's serialized input type or ID does not identify a live slot registered for its query.
    InvalidMemoKey {
        query: u32,
        input: u32,
        key: crate::Id,
    },
    /// Atomic segmented restoration requires the manifest written by `save_segments`.
    MissingManifest,
    /// Segments must follow their manifest's order (structs before their memos).
    UnexpectedSegment { expected: u32, actual: u32 },
    /// A segment not present in the manifest was supplied after the last expected one.
    ExtraSegment { index: u32 },
    /// Commit was requested before every segment in the manifest was restored.
    MissingSegment { index: u32 },
    /// A prior failure discarded this transaction's staged state.
    Aborted,
    /// A saved id has no index, so it names no slot.
    InvalidId { bits: u64 },
    /// A saved durability is not one of the four.
    InvalidDurability { value: u8 },
    /// A saved slot is in a page that the saved state did not say it had: past the last that a table can have, or past the pages it listed.
    SlotOutOfRange { id: crate::Id },
    /// The saved state lists more pages than a table can have.
    TooManyPages { count: usize },
    /// The saved state says that an ingredient owns a page, and it owns none: it is not an input, an interned or a tracked struct.
    NotPageOwner { page: usize, index: u32 },
    /// The saved state says that one ingredient owns a page that this database has already made for another.
    PageOwnerMismatch { page: usize, index: u32 },
    /// A saved slot is in a page that has no room for it.
    PageFull { id: crate::Id },
    /// A pool of the storage has no slot for the edges or the extra data of a saved memo.
    PoolFull,
    /// A saved slot is in a page of slots of another kind of struct.
    SlotOfOtherType { id: crate::Id },
    /// A singleton input has one slot, and more than one is saved.
    DuplicateSingleton { id: crate::Id },
    /// The slots of a struct ingredient are saved in the order that they were allocated, and this one is not where
    /// the order puts it.
    SlotOutOfOrder { id: crate::Id, allocated: crate::Id },
}

impl fmt::Display for RestoreStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidIngredient { index, count } => write!(
                f,
                "ingredient {index} is outside the database's {count} ingredients"
            ),
            Self::DuplicateIngredient { index } => {
                write!(f, "ingredient {index} occurs more than once")
            }
            Self::IngredientOrder { index } => write!(
                f,
                "struct ingredient {index} follows tracked-function memos"
            ),
            Self::InvalidMemoKey { query, input, key } => write!(
                f,
                "memo for query {query}, input ingredient {input}, key {key:?} has no matching live input slot"
            ),
            Self::MissingManifest => {
                f.write_str("atomic segmented restoration requires an ingredient manifest")
            }
            Self::UnexpectedSegment { expected, actual } => {
                write!(f, "expected segment {expected}, received {actual}")
            }
            Self::ExtraSegment { index } => write!(f, "unexpected extra segment {index}"),
            Self::MissingSegment { index } => write!(f, "segment {index} has not been restored"),
            Self::Aborted => f.write_str("the restore transaction has already failed"),
            Self::InvalidId { bits } => write!(f, "saved id {bits} has no index"),
            Self::InvalidDurability { value } => {
                write!(f, "saved durability {value} is not one of the four")
            }
            Self::SlotOutOfRange { id } => {
                write!(
                    f,
                    "saved slot {id:?} is in a page that the saved state did not say it had"
                )
            }
            Self::TooManyPages { count } => {
                write!(
                    f,
                    "the saved state lists {count} pages, more than a table can have"
                )
            }
            Self::NotPageOwner { page, index } => {
                write!(
                    f,
                    "the saved state says ingredient {index} owns page {page}, and it owns none"
                )
            }
            Self::PageOwnerMismatch { page, index } => {
                write!(
                    f,
                    "the saved state says ingredient {index} owns page {page}, which another owns"
                )
            }
            Self::PageFull { id } => {
                write!(f, "saved slot {id:?} is in a page that has no room for it")
            }
            Self::PoolFull => write!(
                f,
                "a pool of the storage has no slot for the edges or the extra data of a saved memo"
            ),
            Self::SlotOfOtherType { id } => {
                write!(
                    f,
                    "saved slot {id:?} is in a page of another kind of struct"
                )
            }
            Self::DuplicateSingleton { id } => {
                write!(f, "saved slot {id:?} is a second one of a singleton input")
            }
            Self::SlotOutOfOrder { id, allocated } => write!(
                f,
                "saved slot {id:?} was allocated at {allocated:?}: the slots are saved in allocation order"
            ),
        }
    }
}

impl Error for RestoreStateError {}

/// Which part of restoring a database failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RestoreErrorKind {
    /// Invalid dependency ranges, references, or table ordering.
    Dependency(DependencyRestoreError),
    /// The deserializer failed while reading the snapshot.
    Deserialize,
    /// Invalid ingredient layout or incomplete/aborted transaction.
    State(RestoreStateError),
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
/// `try_deserialize` and `RestoreTransaction` stage a replacement and publish it
/// only on success. The legacy single-segment compatibility method still applies
/// its segment in place. Deserializer side effects outside Salsa are not rolled back.
#[derive(Debug)]
pub struct RestoreError {
    // Boxed: an error is returned through `?` beside a value, and a large one makes every such return larger,
    // which is paid whether or not it ever happens.
    inner: Box<RestoreErrorInner>,
}

#[derive(Debug)]
struct RestoreErrorInner {
    kind: RestoreErrorKind,
    source: Box<dyn Error + Send + Sync>,
    location: &'static Location<'static>,
}

impl RestoreError {
    fn new(
        kind: RestoreErrorKind,
        source: Box<dyn Error + Send + Sync>,
        location: &'static Location<'static>,
    ) -> Self {
        Self {
            inner: Box::new(RestoreErrorInner {
                kind,
                source,
                location,
            }),
        }
    }

    /// The failed operation, including structured dependency validation details.
    pub fn kind(&self) -> RestoreErrorKind {
        self.inner.kind
    }

    /// The restore call site, forwarded through `#[track_caller]` helpers.
    pub fn location(&self) -> &'static Location<'static> {
        self.inner.location
    }
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "failed to restore database at {}", self.inner.location)
    }
}

impl Error for RestoreError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&*self.inner.source)
    }
}

/// A restore that the state it reads refuses: what it says cannot be made a database (a saved slot in no page, a second singleton), or the
/// bytes of an entry cannot be read. It is not the format failing: the format's own errors are the `Err` of what serde returns, and this
/// is the value that the read returns, so that it crosses the deserializer that the state is read through as what it is and not as text.
///
/// One pointer, as an error returned by value is (see `error_sizes`).
#[derive(Debug)]
#[doc(hidden)]
pub struct Refusal(Box<Refused>);

#[derive(Debug)]
enum Refused {
    /// The state says what is not so, and which way is typed.
    Kind(RestoreErrorKind),
    /// The bytes of an entry are not the encoding of what they should be: the error of the format that decodes the entries.
    Read(Box<dyn Error + Send + Sync>),
}

/// What is read from a state that may refuse to be restored: the failure of the format is the `Err` of serde's result around this one.
#[doc(hidden)]
pub type Restored<T = ()> = Result<T, Refusal>;

impl Refusal {
    #[cold]
    #[inline(never)]
    pub(crate) fn of(kind: RestoreErrorKind) -> Self {
        Self(Box::new(Refused::Kind(kind)))
    }

    /// The entry could not be decoded from its bytes: `error` is what the format that decodes them says.
    #[cold]
    #[inline(never)]
    pub(crate) fn read(error: impl Error + Send + Sync + 'static) -> Self {
        Self(Box::new(Refused::Read(Box::new(error))))
    }
}

impl Refusal {
    /// The refusal as the error of a format, for the restores that say nothing typed: what it says is text then.
    pub(crate) fn into_error<E: serde::de::Error>(self) -> E {
        E::custom(self)
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            Refused::Kind(RestoreErrorKind::Dependency(error)) => error.fmt(f),
            Refused::Kind(RestoreErrorKind::State(error)) => error.fmt(f),
            Refused::Kind(RestoreErrorKind::Deserialize) => {
                f.write_str("the state could not be read")
            }
            Refused::Read(error) => error.fmt(f),
        }
    }
}

impl From<RestoreStateError> for Refusal {
    fn from(error: RestoreStateError) -> Self {
        Self::of(RestoreErrorKind::State(error))
    }
}

impl From<DependencyRestoreError> for Refusal {
    fn from(error: DependencyRestoreError) -> Self {
        Self::of(RestoreErrorKind::Dependency(error))
    }
}

/// Reads a map by `read`, and if `read` refuses what it reads, leaves what is left of the map unread, as a format needs: a format that is
/// asked for a map checks that it was read to its end, and a refusal is not an error of the format, so the entries that are left are
/// skipped (and an error of the format while skipping them is the format's own to say).
///
/// `read` is at an entry boundary when it refuses: a key that it has read, it has read the value of.
pub(crate) fn draining_map<'de, M, T>(
    mut access: M,
    read: impl FnOnce(&mut M) -> Result<Restored<T>, M::Error>,
) -> Result<Restored<T>, M::Error>
where
    M: serde::de::MapAccess<'de>,
{
    let restored = read(&mut access)?;
    if restored.is_err() {
        while let Ok(Some(_)) = access.next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()
        {
        }
    }
    Ok(restored)
}

/// As [`draining_map`], for a sequence: what is left of it is skipped when `read` refuses.
pub(crate) fn draining_seq<'de, S, T>(
    mut access: S,
    read: impl FnOnce(&mut S) -> Result<Restored<T>, S::Error>,
) -> Result<Restored<T>, S::Error>
where
    S: serde::de::SeqAccess<'de>,
{
    let restored = read(&mut access)?;
    if restored.is_err() {
        while let Ok(Some(_)) = access.next_element::<serde::de::IgnoredAny>() {}
    }
    Ok(restored)
}

/// Unwraps a [`Restored`] inside a visitor or a seed whose value is one: a refusal is the value that is returned, and the read stops.
macro_rules! refused {
    ($restored:expr) => {
        match $restored {
            ::std::result::Result::Ok(value) => value,
            ::std::result::Result::Err(refusal) => {
                return ::std::result::Result::Ok(::std::result::Result::Err(refusal));
            }
        }
    };
}

pub(crate) use refused;

/// What a restore of a state runs under, which the restore gives to each ingredient it restores and which is nowhere else: the revision
/// the state was saved at (what the stamps that stand for "valid as of the save" are restored as) and the form its entries are in. It is
/// made from the header of the state, so an ingredient that is given one is restored as that state says.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Frame {
    saved_at: crate::Revision,
    form: crate::blob::Form,
}

impl Frame {
    pub(crate) const fn new(saved_at: crate::Revision, form: crate::blob::Form) -> Self {
        Self { saved_at, form }
    }

    /// The revision the state was saved at.
    pub(crate) const fn saved_at(self) -> crate::Revision {
        self.saved_at
    }

    /// The form the entries of the state are in.
    pub(crate) const fn form(self) -> crate::blob::Form {
        self.form
    }
}

/// What a restore runs under at its entry: the call site that asked for it, which is the location of the error that it returns. The failures
/// of the restore are the values that its reads return (see [`Refusal`]), so nothing else is kept.
pub(crate) struct RestoreContext {
    location: &'static Location<'static>,
}

impl RestoreContext {
    #[track_caller]
    pub(crate) fn enter() -> Self {
        Self {
            location: Location::caller(),
        }
    }

    pub(crate) fn state(&self, source: RestoreStateError) -> RestoreError {
        RestoreError::new(
            RestoreErrorKind::State(source),
            Box::new(source),
            self.location,
        )
    }

    /// The result of a restore: what it read, or what it refused (see [`Refusal`]), or the format that it is read through failing.
    pub(crate) fn finish<T, E>(self, result: Result<Restored<T>, E>) -> Result<T, RestoreError>
    where
        E: Into<Box<dyn Error + Send + Sync>>,
    {
        match result {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(Refusal(refused))) => Err(match *refused {
                Refused::Kind(kind) => {
                    let source: Box<dyn Error + Send + Sync> = match kind {
                        RestoreErrorKind::Dependency(source) => Box::new(source),
                        RestoreErrorKind::State(source) => Box::new(source),
                        RestoreErrorKind::Deserialize => {
                            unreachable!("a format error is not a refusal")
                        }
                    };
                    RestoreError::new(kind, source, self.location)
                }
                Refused::Read(source) => {
                    RestoreError::new(RestoreErrorKind::Deserialize, source, self.location)
                }
            }),
            Err(source) => Err(RestoreError::new(
                RestoreErrorKind::Deserialize,
                source.into(),
                self.location,
            )),
        }
    }
}

/// The id that `bits` was saved as, or the refusal that it names no slot.
pub(crate) fn restored_id(bits: u64) -> Restored<crate::Id> {
    crate::Id::try_from_bits(bits).ok_or_else(|| RestoreStateError::InvalidId { bits }.into())
}

/// The refusal of a saved slot that the table cannot allocate.
pub(crate) fn allocation_error(
    id: crate::Id,
    error: crate::table::RestoreAllocationError,
) -> Refusal {
    use crate::table::RestoreAllocationError;
    match error {
        RestoreAllocationError::OutOfRange => RestoreStateError::SlotOutOfRange { id },
        RestoreAllocationError::Full => RestoreStateError::PageFull { id },
        RestoreAllocationError::OtherType => RestoreStateError::SlotOfOtherType { id },
    }
    .into()
}

/// The refusal of a second saved slot of a singleton input.
pub(crate) fn duplicate_singleton(id: crate::Id) -> Refusal {
    RestoreStateError::DuplicateSingleton { id }.into()
}

/// The refusal of a saved slot that is not where the order of allocation puts it.
pub(crate) fn out_of_order_slot(id: crate::Id, allocated: crate::Id) -> Refusal {
    RestoreStateError::SlotOutOfOrder { id, allocated }.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failure is the value a read returns, so restores do not share one: each is its own result.
    #[test]
    fn a_refusal_is_the_kind_it_says_and_a_format_error_is_a_deserialize_error() {
        let refused = RestoreContext::enter()
            .finish::<(), serde::de::value::Error>(Ok(Err(
                DependencyRestoreError::MissingSets.into()
            )))
            .unwrap_err();
        assert_eq!(
            refused.kind(),
            RestoreErrorKind::Dependency(DependencyRestoreError::MissingSets)
        );
        let other = RestoreContext::enter()
            .finish::<(), serde::de::value::Error>(Ok(Err(RestoreStateError::Aborted.into())))
            .unwrap_err();
        assert_eq!(
            other.kind(),
            RestoreErrorKind::State(RestoreStateError::Aborted)
        );
        let format = RestoreContext::enter()
            .finish::<(), serde::de::value::Error>(Err(serde::de::Error::custom("damaged")))
            .unwrap_err();
        assert_eq!(format.kind(), RestoreErrorKind::Deserialize);
        RestoreContext::enter()
            .finish::<(), serde::de::value::Error>(Ok(Ok(())))
            .unwrap();
    }
}
