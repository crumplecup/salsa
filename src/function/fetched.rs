//! What a read is given: a memo, with the proof of where it was found. A memo is never handed to a reader bare, because what a reader
//! does with it depends on which it is: one that a slot holds and that is verified in this revision is current, and reading it makes
//! the reader no cycle's; one that a round holds is a cycle's iteration that has not settled, and the reader that reads it is the
//! cycle's too, until it settles. A memo that a slot holds and has not been verified is neither: it is what was there before
//! ([`Old`]), and verifying it is what makes it current.

use super::{Configuration, Inputs, Memo, MemoHeader};
use crate::round::{Held, Reusable, Unsettled};

/// A memo that a slot holds: a final result of some revision, which is not known to be of this one. Only a slot makes one, by holding the
/// memo. What a reader can build on is [`Current`], which verifying it makes.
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

    /// The memo as current if `check`, which is given its header, says that it is verified in this revision: the header is the one of this
    /// memo, so what is verified is what is made current. The checks do not depend on the type of the query, and are one copy for all.
    #[inline(always)]
    pub(super) fn verified_by(
        self,
        check: impl FnOnce(&super::memo::MemoHeader<C::DbView>) -> bool,
    ) -> Option<Current<'db, C>> {
        check(&self.0.header).then_some(Current(self.0))
    }
}

/// A memo that a slot holds and that is verified in this revision: a final result, which a reader can build on as it stands. Made by
/// verifying a [`Settled`], or by the slot being given the memo of a query that ran in this revision.
pub struct Current<'db, C: Configuration>(&'db Memo<C>);

impl<C: Configuration> Clone for Current<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Current<'_, C> {}

impl<'db, C: Configuration> Current<'db, C> {
    /// The memo that a slot was given to hold, which was made in this revision.
    #[inline(always)]
    pub(super) fn published(memo: &'db Memo<C>) -> Self {
        Self(memo)
    }

    #[inline(always)]
    pub(crate) fn memo(self) -> &'db Memo<C> {
        self.0
    }
}

/// A memo that a claimed query had before it ran, and where it was found: not verified, if a slot held it, and for the query to
/// compare with and to reuse.
pub enum Old<'db, C: Inputs> {
    Settled(Settled<'db, C>),
    /// What an iteration of a cycle put in the lap its round is at: a reader may be given it as it is.
    Reusable(Reusable<'db, C>),
    /// What an iteration of a cycle put in a lap before: the iteration that follows starts from its value, and no reader is given it.
    Earlier(Unsettled<'db, C>),
}

impl<C: Inputs> Clone for Old<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Inputs> Copy for Old<'_, C> {}

impl<'db, C: Inputs> From<Held<'db, C>> for Old<'db, C> {
    #[inline(always)]
    fn from(held: Held<'db, C>) -> Self {
        match held {
            Held::Reusable(reusable) => Self::Reusable(reusable),
            Held::Earlier(earlier) => Self::Earlier(earlier),
        }
    }
}

impl<'db, C: Inputs> Old<'db, C> {
    /// The memo of an iteration of a cycle, of whichever lap, if it is one.
    #[inline(always)]
    pub(crate) fn unsettled(self) -> Option<Unsettled<'db, C>> {
        match self {
            Self::Settled(_) => None,
            Self::Reusable(reusable) => Some(reusable.unsettled()),
            Self::Earlier(earlier) => Some(earlier),
        }
    }

    #[inline(always)]
    pub(crate) fn header(self) -> &'db MemoHeader<C::DbView> {
        match self {
            Self::Settled(settled) => &settled.memo().header,
            Self::Reusable(reusable) => reusable.header(),
            Self::Earlier(earlier) => earlier.header(),
        }
    }

    /// Whether it holds a value: a settled memo may hold none, and one that is unsettled always does.
    #[inline(always)]
    pub(crate) fn holds_value(self) -> bool {
        match self {
            Self::Settled(settled) => settled.memo().holds_value(),
            Self::Reusable(_) | Self::Earlier(_) => true,
        }
    }

    /// The value it held: a settled memo may have none in memory, and one that is unsettled always has.
    #[inline(always)]
    pub(crate) fn value(self, zalsa: &crate::zalsa::Zalsa<C::DbView>) -> Option<&'db C::Output> {
        match self {
            Self::Settled(settled) => settled.memo().value(zalsa),
            Self::Reusable(reusable) => Some(reusable.provisional().value()),
            Self::Earlier(earlier) => Some(earlier.provisional().value()),
        }
    }
}

/// The head of a cycle, read by what runs under it in its own cycle, with the memo that was read: the reader depends on that head and on
/// no other, whatever else the memo of the last lap said that the head depended on, because it is the head that is running. Made by the
/// read of a query that found the head claimed and that holds the entry of the head in the memo, and by nothing else.
pub struct Head<'db, C: Inputs> {
    unsettled: Unsettled<'db, C>,
    head: crate::cycle::HeadKey<C::DbView>,
}

impl<C: Inputs> Clone for Head<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Inputs> Copy for Head<'_, C> {}

impl<'db, C: Inputs> Head<'db, C> {
    /// The memo of the head that was read, and the entry that it holds of the head.
    #[inline(always)]
    pub(super) fn read(
        unsettled: Unsettled<'db, C>,
        head: crate::cycle::HeadKey<C::DbView>,
    ) -> Self {
        Self { unsettled, head }
    }
}

/// A memo that a read is given, and where it was found.
pub enum Fetched<'db, C: Inputs> {
    Current(Current<'db, C>),
    Unsettled(Reusable<'db, C>),
    /// The memo of a head that is running, read in its own cycle.
    Head(Head<'db, C>),
}

impl<C: Inputs> Clone for Fetched<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Inputs> Copy for Fetched<'_, C> {}

impl<'db, C: Inputs> Fetched<'db, C> {
    /// What a read returns is a reference or two and a tag, as it was before a cycle's proofs were in it: the proofs that go with it are
    /// made where the frame is told, and nothing of them travels with the memo. Checked when a kind is compiled, as `wishing_tree` does.
    const SIZES: () = {
        let word = size_of::<usize>();
        assert!(size_of::<Current<'db, C>>() == word);
        assert!(size_of::<Reusable<'db, C>>() == word);
        assert!(
            size_of::<Head<'db, C>>()
                == size_of::<(Unsettled<'db, C>, crate::cycle::HeadKey<C::DbView>)>()
        );
        assert!(size_of::<Self>() <= size_of::<Head<'db, C>>() + word);
    };

    #[inline(always)]
    pub(crate) fn header(self) -> &'db MemoHeader<C::DbView> {
        let () = Self::SIZES;
        match self {
            Self::Current(current) => &current.memo().header,
            Self::Unsettled(reusable) => reusable.header(),
            Self::Head(head) => head.unsettled.header(),
        }
    }

    /// Whether it is a result that a cycle's iteration has not settled.
    #[inline(always)]
    pub(crate) fn is_unsettled(self) -> bool {
        !matches!(self, Self::Current(_))
    }

    /// The value it holds: a settled memo may have none in memory, and one that is unsettled always has.
    #[inline(always)]
    pub(crate) fn value(self, zalsa: &crate::zalsa::Zalsa<C::DbView>) -> Option<&'db C::Output> {
        match self {
            Self::Current(current) => current.memo().value(zalsa),
            Self::Unsettled(reusable) => Some(reusable.provisional().value()),
            Self::Head(head) => Some(head.unsettled.provisional().value()),
        }
    }
}

impl<'db, C: Inputs> From<Current<'db, C>> for Fetched<'db, C> {
    #[inline(always)]
    fn from(current: Current<'db, C>) -> Self {
        Self::Current(current)
    }
}

impl<'db, C: Inputs> From<Reusable<'db, C>> for Fetched<'db, C> {
    #[inline(always)]
    fn from(reusable: Reusable<'db, C>) -> Self {
        Self::Unsettled(reusable)
    }
}

impl<C: Inputs> Fetched<'_, C> {
    /// Records that the running query read the memo: a settled one makes the reader no cycle's, and an unsettled one makes it the cycle's.
    #[inline(always)]
    pub(super) fn record_read(
        self,
        zalsa_local: &mut crate::zalsa_local::Local<'_, '_, C::DbView>,
        key: crate::DatabaseKeyIndex,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) {
        match self {
            Self::Current(current) => {
                current
                    .memo()
                    .header
                    .record_settled_read(zalsa_local, key, reading)
            }
            Self::Unsettled(reusable) => reusable.header().record_unsettled_read(
                zalsa_local,
                key,
                reusable.driver(),
                reading,
            ),
            Self::Head(head) => head.unsettled.header().record_head_read(
                zalsa_local,
                key,
                head.head,
                crate::round::Driven::by(head.head),
                reading,
            ),
        }
    }
}
