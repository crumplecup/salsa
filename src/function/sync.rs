//! The claim of a query at a key: what a computation holds while it makes the key's memo, so that no two make it at once.
//!
//! How claims are had, waited for and lost is [`custody`](super::custody)'s, which knows nothing of queries. This ties it to a
//! storage: the word of a key is in the column of its query at the slot of the struct that the key names, a task is a thread, and
//! the claims of a handle are in the handle.

use std::num::NonZeroU32;

use crate::Database;
use crate::function::custody::{self, Claimed, Claims, Mark, Stop, Want};
use crate::key::DatabaseKeyIndex;
use crate::plumbing::DbLocal;
use crate::sync::atomic::AtomicU64;
use crate::sync::{ThreadNo, thread};
use crate::table::column::ClaimCell;
use crate::zalsa::Zalsa;
use crate::{Event, EventKind, Id, IngredientIndex};

/// What the claims of a storage and of a handle are listed by.
pub(crate) type ClaimKey = DatabaseKeyIndex<crate::zalsa::Function>;

/// The claims of one handle.
pub(crate) type HandleClaims = Claims<ClaimKey>;

/// Where the tasks of one storage meet.
pub(crate) type Custody = custody::Custody<ClaimKey>;

/// The task that asks.
#[inline]
pub(crate) fn this_task() -> NonZeroU32 {
    NonZeroU32::new(ThreadNo::current().get()).expect("a thread's number is not zero")
}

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
pub enum ClaimResult<Guard> {
    Claimed(Guard),
    /// The key is being computed further down the path, or by another handle of this thread: reading it is a cycle.
    Cycle,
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
    pub(crate) fn try_claim<'me, Db: Database>(
        &self,
        zalsa: &'me Zalsa<Db>,
        zalsa_local: &'me DbLocal<Db>,
        key_index: Id<crate::table::column::Many>,
        cell: &'me ClaimCell,
        reentrant: Reentrancy,
    ) -> Option<ClaimResult<ClaimGuard<'me, Db>>> {
        let key = DatabaseKeyIndex::of_function(self.ingredient, key_index);
        let claimed = zalsa.runtime().custody().try_claim(
            &mut zalsa_local.claims(),
            this_task(),
            want(key, cell, reentrant),
        )?;
        Some(guarded(claimed, zalsa, zalsa_local, key, cell))
    }

    /// Claims the key, waiting while an elder task, or a younger one that runs, has it.
    #[inline]
    pub(crate) fn claim<'me, Db: Database>(
        &self,
        zalsa: &'me Zalsa<Db>,
        zalsa_local: &'me DbLocal<Db>,
        key_index: Id<crate::table::column::Many>,
        cell: &'me ClaimCell,
        reentrant: Reentrancy,
    ) -> Result<ClaimResult<ClaimGuard<'me, Db>>, Stop> {
        let key = DatabaseKeyIndex::of_function(self.ingredient, key_index);
        let claimed = zalsa.runtime().custody().claim(
            &mut zalsa_local.claims(),
            this_task(),
            want(key, cell, reentrant),
            |other| word_of(zalsa, other),
            |holder| will_block_on(zalsa, key, holder),
        )?;
        Ok(guarded(claimed, zalsa, zalsa_local, key, cell))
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
            // The thread that is waited for runs, so it has an id; the current thread is only what an id that is gone is given.
            other_thread_id: ThreadNo::from_cell(holder)
                .id()
                .unwrap_or_else(|| thread::current().id()),
            database_key: key.erase(),
        })
    });
}

#[inline]
fn guarded<'me, Db: Database>(
    claimed: Claimed,
    zalsa: &'me Zalsa<Db>,
    zalsa_local: &'me DbLocal<Db>,
    key: ClaimKey,
    cell: &'me ClaimCell,
) -> ClaimResult<ClaimGuard<'me, Db>> {
    let (mark, keep) = match claimed {
        Claimed::Taken(mark) => (mark, false),
        Claimed::Again(mark) => (mark, true),
        Claimed::OnPath => return ClaimResult::Cycle,
    };
    ClaimResult::Claimed(ClaimGuard {
        zalsa,
        zalsa_local,
        key,
        cell,
        mark: Some(mark),
        keep,
    })
}

/// A claim, held. Dropping it gives it up, or leaves it for the head of its cycle ([`Self::keep_for_head`]).
#[must_use]
pub struct ClaimGuard<'me, Db: Database> {
    zalsa: &'me Zalsa<Db>,
    zalsa_local: &'me DbLocal<Db>,
    key: ClaimKey,
    /// The word of the claim.
    cell: &'me ClaimCell,
    /// There until the guard is done with the claim.
    mark: Option<Mark>,
    /// The claim is a cycle member's, which the head gives up with its own.
    keep: bool,
}

impl<'me, Db: Database> ClaimGuard<'me, Db> {
    #[cfg(feature = "persistence")]
    pub(super) fn belongs_to(&self, table: &SyncTable) -> bool {
        self.key.ingredient_index() == table.ingredient
    }

    pub(crate) const fn zalsa(&self) -> &'me Zalsa<Db> {
        self.zalsa
    }

    pub(crate) fn zalsa_local(&self) -> &'me DbLocal<Db> {
        self.zalsa_local
    }

    pub(crate) const fn database_key_index(&self) -> ClaimKey {
        self.key
    }

    /// Whether the claim is still the handle's: an elder task may have taken it while this one waited for another.
    pub(crate) fn holds(&self) -> bool {
        self.mark
            .as_ref()
            .is_some_and(|mark| self.zalsa_local.claims().holds(mark))
    }

    pub(crate) fn keep_for_head(&mut self) {
        self.keep = true;
    }

    /// For a query that runs as the head of a cycle, or may: its claim is given up when it is done, whatever it was before.
    pub(crate) fn give_up_when_done(&mut self) {
        self.keep = false;
    }

    fn end(&mut self, panicked: bool) {
        let Some(mark) = self.mark.take() else {
            return;
        };
        let zalsa = self.zalsa;
        let mut claims = self.zalsa_local.claims();
        if self.keep && !panicked {
            claims.keep(mark);
        } else {
            zalsa.runtime().custody().release(
                &mut claims,
                mark,
                self.cell.word(),
                panicked,
                |other| word_of(zalsa, other),
            );
        }
    }
}

impl<Db: Database> Drop for ClaimGuard<'_, Db> {
    fn drop(&mut self) {
        // A panic that is not a cancellation's is passed on to whoever waits.
        let panicked = thread::panicking() && !self.zalsa_local.should_trigger_local_cancellation();
        self.end(panicked);
    }
}

impl<Db: Database> std::fmt::Debug for ClaimGuard<'_, Db> {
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

/// Gives up what the outermost read of a handle leaves behind: claims taken or given with others, which nothing below it gives
/// up. It does so as well when the read unwinds.
pub(crate) struct Outermost<'me, Db: Database> {
    zalsa: &'me Zalsa<Db>,
    zalsa_local: &'me DbLocal<Db>,
}

impl<'me, Db: Database> Outermost<'me, Db> {
    /// `Some` for a read that no other is below, which is one that began with no claim: `depth` is how many it began with.
    #[inline]
    pub(crate) fn of(
        zalsa: &'me Zalsa<Db>,
        zalsa_local: &'me DbLocal<Db>,
        depth: usize,
    ) -> Option<Self> {
        // Not `then_some`: what it is given is made, and dropped, whether the condition holds or not, and dropping one gives up
        // every claim.
        (depth == 0).then(|| Self { zalsa, zalsa_local })
    }
}

impl<Db: Database> Drop for Outermost<'_, Db> {
    #[inline]
    fn drop(&mut self) {
        let mut claims = self.zalsa_local.claims();
        if claims.depth() > 0 {
            let zalsa = self.zalsa;
            zalsa
                .runtime()
                .custody()
                .release_all(&mut claims, thread::panicking(), |key| word_of(zalsa, key));
        }
    }
}
