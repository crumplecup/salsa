//! What a read is given: a memo, with the proof of where it was found. A memo is never handed to a reader bare, because what a reader
//! does with it depends on which it is: one that a slot holds is settled, and reading it makes the reader no cycle's; one that a
//! round holds is a cycle's iteration that has not settled, and the reader that reads it is the cycle's too, until it settles.

use super::{Configuration, Inputs, Memo};
use crate::round::Unsettled;

/// A memo that a slot holds: a final result, which a reader can build on as it stands. Only a slot makes one, by holding the memo or by
/// being given it to hold.
pub struct Settled<'db, C: Configuration>(&'db Memo<C>);

impl<C: Configuration> Clone for Settled<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Settled<'_, C> {}

impl<'db, C: Configuration> Settled<'db, C> {
    /// The memo that a slot holds.
    #[inline(always)]
    pub(super) fn held(memo: &'db Memo<C>) -> Self {
        Self(memo)
    }

    #[inline(always)]
    pub(crate) fn memo(self) -> &'db Memo<C> {
        self.0
    }
}

/// A memo that a read is given, and where it was found.
pub enum Fetched<'db, C: Inputs> {
    Settled(Settled<'db, C>),
    Unsettled(Unsettled<'db, C>),
}

impl<C: Inputs> Clone for Fetched<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Inputs> Copy for Fetched<'_, C> {}

impl<'db, C: Inputs> Fetched<'db, C> {
    #[inline(always)]
    pub(crate) fn memo(self) -> &'db Memo<C> {
        match self {
            Self::Settled(settled) => settled.memo(),
            Self::Unsettled(unsettled) => unsettled.memo(),
        }
    }
}

impl<'db, C: Inputs> From<Settled<'db, C>> for Fetched<'db, C> {
    #[inline(always)]
    fn from(settled: Settled<'db, C>) -> Self {
        Self::Settled(settled)
    }
}

impl<'db, C: Inputs> From<Unsettled<'db, C>> for Fetched<'db, C> {
    #[inline(always)]
    fn from(unsettled: Unsettled<'db, C>) -> Self {
        Self::Unsettled(unsettled)
    }
}

impl<C: Inputs> Fetched<'_, C> {
    /// Records that the running query read the memo: a settled one makes the reader no cycle's, and an unsettled one makes it the cycle's.
    #[inline(always)]
    pub(super) fn record_read(
        self,
        zalsa_local: &crate::zalsa_local::DbLocal<C::DbView>,
        key: crate::DatabaseKeyIndex,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) {
        match self {
            Self::Settled(settled) => {
                settled
                    .memo()
                    .header
                    .record_settled_read(zalsa_local, key, reading)
            }
            Self::Unsettled(unsettled) => {
                unsettled
                    .memo()
                    .header
                    .record_unsettled_read(zalsa_local, key, reading)
            }
        }
    }
}
