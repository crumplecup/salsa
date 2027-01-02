//! The claim of a query at a key: what a computation holds while it makes the key's memo, so that no two make it at once.
//!
//! How claims are had, waited for and lost is [`custody`](super::custody)'s, which knows nothing of queries. This ties it to a
//! storage: the word of a key is in the column of its query at the slot of the struct that the key names, a task is a thread, and
//! the claims of a handle are in the handle.

use crate::sync::thread;
use crate::zalsa_local::{Walking, Walks};
use std::num::NonZeroU32;

use crate::Database;
use crate::function::custody::{self, Claimed, Claims, Cycled, Mark, Stop, Taking, Want};
use crate::key::DatabaseKeyIndex;
use crate::sync::atomic::AtomicU64;
use crate::table::column::ClaimCell;
use crate::zalsa::Zalsa;
use crate::{Event, EventKind, Id, IngredientIndex};

/// What the claims of a storage and of a handle are listed by.
pub(crate) type ClaimKey = DatabaseKeyIndex<crate::zalsa::Function>;

/// The claims of one handle.
pub(crate) type HandleClaims = Claims<ClaimKey>;

/// Where the tasks of one storage meet.
pub(crate) type Custody = custody::Custody<ClaimKey>;

/// The word of a key that a handle has claimed, looked up: for a claim that is not the claimer's own at hand.
pub(crate) fn word_of<Db: Database>(zalsa: &Zalsa<Db>, key: ClaimKey) -> Option<&AtomicU64> {
    zalsa
        .ingredient_at_function(key.ingredient_index())
        .claim_word(key.key_index())
}

/// The claims of the queries of one ingredient.
pub struct SyncTable {
    ingredient: IngredientIndex<crate::zalsa::Function>,
}

/// What claiming a key comes to.
pub enum ClaimResult<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>> {
    Claimed(ClaimGuard<'s, 'r, Db, W, T>),
    /// The key is being computed by this task: reading it is a cycle, and which kind says whether it is further down this handle's path.
    /// The state that was given to claim with is given back, as it was given.
    Cycle(Cycled, Walking<'s, 'r, Db, W, T>),
}

/// Whether a member of a cycle, whose claim is kept for its head, may be entered again.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reentrancy {
    Allow,
    Deny,
}

impl SyncTable {
    pub(crate) fn new(ingredient: IngredientIndex<crate::zalsa::Function>) -> Self {
        Self { ingredient }
    }

    /// Claims the key if it can be had without waiting: `None` if another task has it.
    pub(crate) fn try_claim<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        zalsa: &'r Zalsa<Db>,
        mut zalsa_local: Walking<'s, 'r, Db, W, T>,
        key_index: Id<crate::table::column::Many>,
        cell: &'r ClaimCell,
        reentrant: Reentrancy,
    ) -> Option<ClaimResult<'s, 'r, Db, W, T>> {
        let key = DatabaseKeyIndex::of_function(self.ingredient, key_index);
        let task = zalsa_local.task().non_zero();
        let claimed = zalsa.runtime().custody().try_claim(
            zalsa_local.claims_mut(),
            task,
            want(key, cell, reentrant),
        )?;
        Some(guarded(claimed, zalsa, zalsa_local, key, cell))
    }

    /// Claims the key, waiting while an elder task, or a younger one that runs, has it.
    #[inline]
    pub(crate) fn claim<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        zalsa: &'r Zalsa<Db>,
        mut zalsa_local: Walking<'s, 'r, Db, W, T>,
        key_index: Id<crate::table::column::Many>,
        cell: &'r ClaimCell,
        reentrant: Reentrancy,
    ) -> Result<ClaimResult<'s, 'r, Db, W, T>, Denied<'s, 'r, Db, W, T>> {
        let key = DatabaseKeyIndex::of_function(self.ingredient, key_index);
        let task = zalsa_local.task().non_zero();
        let claimed = zalsa.runtime().custody().claim(
            zalsa_local.claims_mut(),
            task,
            want(key, cell, reentrant),
            |other| word_of(zalsa, other),
            |holder| will_block_on(zalsa, key, holder),
        );
        match claimed {
            Ok(claimed) => Ok(guarded(claimed, zalsa, zalsa_local, key, cell)),
            Err(stop) => Err(Denied(stop, zalsa_local)),
        }
    }
}

#[inline]
fn want(key: ClaimKey, cell: &ClaimCell, reentrant: Reentrancy) -> Want<'_, ClaimKey> {
    Want {
        key,
        word: cell.word(),
        again: reentrant == Reentrancy::Allow,
    }
}

#[cold]
fn will_block_on<Db: Database>(zalsa: &Zalsa<Db>, key: ClaimKey, holder: NonZeroU32) {
    zalsa.event(|| {
        Event::new(EventKind::WillBlockOn {
            other_task: crate::task::Task::from_cell(holder).number(),
            database_key: key.erase(),
        })
    });
}

#[inline]
fn guarded<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
    claimed: Claimed,
    zalsa: &'r Zalsa<Db>,
    zalsa_local: Walking<'s, 'r, Db, W, T>,
    key: ClaimKey,
    cell: &'r ClaimCell,
) -> ClaimResult<'s, 'r, Db, W, T> {
    let mark = match claimed {
        Claimed::Taken(mark) | Claimed::Again(mark) => mark,
        Claimed::Cycle(cycled) => return ClaimResult::Cycle(cycled, zalsa_local),
    };
    ClaimResult::Claimed(ClaimGuard {
        zalsa,
        zalsa_local,
        key,
        cell,
        taking: mark.taking(),
        mark: Some(mark),
    })
}

/// Why a claim that waited was not given, and the state it was asked with, given back.
pub(crate) struct Denied<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
    pub(crate) Stop,
    pub(crate) Walking<'s, 'r, Db, W, T>,
);

#[cfg(feature = "persistence")]
/// That a claim is held, for as long as the borrow of it lasts: what it is the proof of is the storage it is a claim in.
pub(crate) struct Held<'c, Db: Database> {
    zalsa: &'c Zalsa<Db>,
}

#[cfg(feature = "persistence")]
impl<Db: Database> Clone for Held<'_, Db> {
    fn clone(&self) -> Self {
        *self
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> Copy for Held<'_, Db> {}

#[cfg(feature = "persistence")]
impl<'c, Db: Database> Held<'c, Db> {
    pub(crate) const fn zalsa(&self) -> &'c Zalsa<Db> {
        self.zalsa
    }
}

/// A claim, held. Dropping it gives it up; only [`Self::leave_for_head`] leaves it for the head of its cycle.
#[must_use]
pub struct ClaimGuard<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>> {
    zalsa: &'r Zalsa<Db>,
    zalsa_local: Walking<'s, 'r, Db, W, T>,
    key: ClaimKey,
    /// The word of the claim.
    cell: &'r ClaimCell,
    /// Which claim of the handle this is, from the one it was taken as: what a round that runs under it says it was made under.
    taking: Taking,
    /// There until the guard is done with the claim.
    mark: Option<Mark>,
}

impl<'s, 'r, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>> ClaimGuard<'s, 'r, Db, W, T> {
    #[cfg(feature = "persistence")]
    pub(super) fn belongs_to(&self, table: &SyncTable) -> bool {
        self.key.ingredient_index() == table.ingredient
    }

    pub(crate) const fn zalsa(&self) -> &'r Zalsa<Db> {
        self.zalsa
    }

    #[cfg(feature = "persistence")]
    /// The proof, for as long as this is borrowed, that the claim is held: what needs only that no other task runs the query, and nothing
    /// of the walk it is held on.
    pub(crate) fn held(&self) -> Held<'_, Db> {
        Held { zalsa: self.zalsa }
    }

    /// The round that the claim is of runs under, if it runs under one.
    pub(crate) fn round(&self) -> Option<&'r crate::round::Round<'r, Db>> {
        self.zalsa_local.round()
    }

    /// The state that the claim holds, as it is seen without being lent on: what only reads or notes in it asks.
    pub(crate) fn state(&self) -> &Walking<'s, 'r, Db, W, T> {
        &self.zalsa_local
    }

    /// The state that the claim holds, lent for as long as this is borrowed: what the claimed query runs on.
    pub(crate) fn zalsa_local(
        &mut self,
    ) -> Walking<'_, 'r, Db, W, <T as crate::zalsa_local::Top<Db>>::Lent<'_>> {
        self.zalsa_local.reborrow()
    }

    pub(crate) const fn database_key_index(&self) -> ClaimKey {
        self.key
    }

    /// Which claim of the handle this is.
    pub(crate) const fn taking(&self) -> Taking {
        self.taking
    }

    /// Whether the claim is still the handle's: an elder task may have taken it while this one waited for another.
    pub(crate) fn holds(&self) -> bool {
        self.mark
            .as_ref()
            .is_some_and(|mark| self.zalsa_local.claims().holds(mark))
    }

    /// Is done with the claim for a cycle's member: it stays held, off the path, for the head to give up with its own. No other
    /// task claims it meanwhile, so a cycle's claims stay with one task.
    #[inline(always)]
    pub(crate) fn leave_for_head(mut self) {
        self.end(true, false);
        std::mem::forget(self);
    }

    /// Is done with the claim on the way that goes right: nothing is left for the drop, which is for the other ways, to ask.
    #[inline(always)]
    pub(crate) fn done(mut self) {
        self.end(false, false);
        std::mem::forget(self);
    }

    #[inline(always)]
    fn end(&mut self, keep: bool, panicked: bool) {
        let Some(mark) = self.mark.take() else {
            return;
        };
        let zalsa = self.zalsa;
        let claims = self.zalsa_local.claims_mut();
        if keep && !panicked {
            claims.keep(mark);
        } else {
            zalsa
                .runtime()
                .custody()
                .release(claims, mark, self.cell.word(), panicked, |other| {
                    word_of(zalsa, other)
                });
        }
    }
}

impl<Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>> Drop for ClaimGuard<'_, '_, Db, W, T> {
    fn drop(&mut self) {
        // A panic that is not a cancellation's is passed on to whoever waits.
        let panicked = thread::panicking() && !self.zalsa_local.should_trigger_local_cancellation();
        self.end(false, panicked);
    }
}

impl<Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>> std::fmt::Debug
    for ClaimGuard<'_, '_, Db, W, T>
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClaimGuard")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for SyncTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncTable").finish()
    }
}

/// A reason to go back to the start: claims were lost ([`Lost`](super::custody::Lost)), or a cycle was learnt of ([`Learnt`](crate::zalsa_local::Learnt)).
/// Nothing else is one, so a read does not go back for none.
pub(crate) trait Reason: Copy + sealed::Sealed {}

mod sealed {
    pub(crate) trait Sealed {}
    impl Sealed for super::super::custody::Lost {}
    impl Sealed for crate::zalsa_local::Learnt {}
}

impl Reason for super::custody::Lost {}
impl Reason for crate::zalsa_local::Learnt {}

/// Gives up what a handle that has gone back to the start still holds, for a reason. Only a loss leaves anything behind: claims given with
/// others after the ones below them were taken, which nothing below is left to give up.
#[cold]
pub(crate) fn start_again<Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
    zalsa: &Zalsa<Db>,
    mut zalsa_local: Walking<'_, '_, Db, W, T>,
    _because: impl Reason,
) {
    zalsa
        .runtime()
        .custody()
        .release_all(zalsa_local.claims_mut(), false, |key| word_of(zalsa, key));
}
