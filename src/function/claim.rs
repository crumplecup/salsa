//! A claim of a query together with the slot it is of, which is what publishing a result takes.
//!
//! The key, the cell of its claim and the slot its memo goes to come from one opening of the key, so a claim cannot be of one key
//! and publish to another. A claim ends published ([`Claim::publish`], which takes it) or dropped, which releases it.
//!
//! A slot takes a memo only with a [`MayPublish`], which is made here alone: by a [`Claim`], and by an [`InCycle`], which is what
//! trying to claim a key that is already claimed further down gives.

use crate::function::custody::Stop;
use crate::function::memo::Memo;
use crate::function::sync::{ClaimGuard, ClaimResult, Reentrancy};
use crate::function::{Configuration, IngredientImpl, Inputs};
use crate::ingredient_cache::Bound;
use crate::table::memo::TypedSlot;
use crate::zalsa_local::DbLocal;
use crate::{Id, Stopped};

/// The right to publish a memo to a slot. Only this module makes one.
pub(crate) struct MayPublish(());

// The one test that needs it is not run under shuttle.
#[cfg(all(test, not(shuttle)))]
impl MayPublish {
    /// For a test of the table, which has no query to claim.
    pub(crate) fn for_test() -> Self {
        Self(())
    }
}

/// The proof that the holder of a claim still has it: what publishing takes.
///
/// A claim is lost only where its holder waits, and the read it waited in gives [`Stopped`] up to the frame that claimed. So a run
/// that handed in a value, with no read refused, has lost nothing, and that is one way to have this. The other is to look
/// ([`Claim::unlost`]), for the holder that waited with no run to speak for it: after verifying a memo.
pub struct Unlost(());

impl Unlost {
    /// Of a run of a query: what it handed in, if it did and no read of it was refused, which a body may have gone on from.
    #[inline(always)]
    pub(super) fn after_run<T, Db: crate::Database>(
        handed_in: Result<T, Stopped>,
        zalsa_local: &DbLocal<Db>,
    ) -> Result<(T, Unlost), Stopped> {
        let refused = zalsa_local.take_stopped();
        match handed_in {
            Ok(value) if !refused => Ok((value, Unlost(()))),
            _ => Err(Stopped::new()),
        }
    }
}

/// What trying to claim a key comes to.
pub(super) enum Tried<'db, C: Configuration> {
    Claimed(Claim<'db, C>),
    /// It is claimed further down the path, which is a cycle.
    Cycle(InCycle<'db, C>),
}

/// A key that was found claimed further down, which is a cycle: the claim is held, and not by this frame.
pub struct InCycle<'db, C: Configuration> {
    at: Keyed<'db, C>,
}

impl<'db, C: Configuration> InCycle<'db, C> {
    #[inline(always)]
    pub(super) fn tag(&self) -> Id<C::StructShape> {
        self.at.tag
    }
}

impl<'db, C: Inputs> InCycle<'db, C> {
    /// Publishes the value a cycle starts from, at the key that was found claimed.
    pub(super) fn publish_initial(
        &self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
        zalsa_local: &DbLocal<C::DbView>,
    ) -> &'db Memo<C> {
        let key = ingredient.ingredient().function_key(self.at.tag);
        memo.header
            .revisions
            .stamp_attempt(zalsa_local.attempt(), ingredient.zalsa().reading());
        #[cfg(feature = "persistence")]
        return ingredient.insert_memo_at(key, memo, &self.at.slot, MayPublish(()));
        #[cfg(not(feature = "persistence"))]
        ingredient.insert_memo(key.slot(), memo, &self.at.slot, MayPublish(()))
    }
}

/// The slot of a query for one struct, with the key it is the slot of. Only opening a key makes one.
pub struct Keyed<'db, C: Configuration> {
    tag: Id<C::StructShape>,
    slot: TypedSlot<'db, Memo<C>, C::StructShape>,
}

impl<C: Configuration> Clone for Keyed<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Keyed<'_, C> {}

impl<'db, C: Inputs> Keyed<'db, C> {
    /// Of a key that the caller holds a handle of.
    #[inline(always)]
    pub(super) fn live(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Self {
        Self {
            tag,
            slot: TypedSlot::of_live(ingredient, tag),
        }
    }

    /// Of a key that may be stale.
    pub(super) fn open(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Result<Self, crate::Gone> {
        Ok(Self {
            tag,
            slot: TypedSlot::open(ingredient, tag)?,
        })
    }

    /// Of a number that nothing says the struct of.
    pub(super) fn find(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        id: Id,
    ) -> Result<Self, crate::Gone> {
        let (tag, slot) = ingredient
            .ingredient()
            .memo_slot_tagged(ingredient.zalsa(), id)?;
        Ok(Self { tag, slot })
    }

    #[inline(always)]
    pub(super) fn tag(&self) -> Id<C::StructShape> {
        self.tag
    }

    #[inline(always)]
    pub(super) fn slot(&self) -> &TypedSlot<'db, Memo<C>, C::StructShape> {
        &self.slot
    }

    /// Claims the query of this key if it can be had without waiting: `None` if another task has it.
    pub(super) fn try_claim(
        self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        zalsa_local: &'db DbLocal<C::DbView>,
        reentrant: Reentrancy,
    ) -> Option<Tried<'db, C>> {
        let claimed = ingredient.ingredient().sync_table.try_claim(
            ingredient.zalsa(),
            zalsa_local,
            self.tag.many(),
            self.slot.claim_cell(),
            reentrant,
        )?;
        Some(self.tried(claimed))
    }

    /// Claims the query of this key, waiting while another task has it.
    #[inline(always)]
    pub(super) fn claim(
        self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        zalsa_local: &'db DbLocal<C::DbView>,
        reentrant: Reentrancy,
    ) -> Result<Tried<'db, C>, Stop> {
        let claimed = ingredient.ingredient().sync_table.claim(
            ingredient.zalsa(),
            zalsa_local,
            self.tag.many(),
            self.slot.claim_cell(),
            reentrant,
        )?;
        Ok(self.tried(claimed))
    }

    #[inline(always)]
    fn tried(self, claimed: ClaimResult<ClaimGuard<'db, C::DbView>>) -> Tried<'db, C> {
        match claimed {
            ClaimResult::Claimed(guard) => Tried::Claimed(Claim { guard, at: self }),
            ClaimResult::Cycle => Tried::Cycle(InCycle { at: self }),
        }
    }
}

/// The claim of a query, held, with the slot it is of.
pub struct Claim<'db, C: Configuration> {
    guard: ClaimGuard<'db, C::DbView>,
    at: Keyed<'db, C>,
}

impl<'db, C: Configuration> Claim<'db, C> {
    #[inline(always)]
    pub(super) fn guard(&self) -> &ClaimGuard<'db, C::DbView> {
        &self.guard
    }

    #[inline(always)]
    pub(super) fn guard_mut(&mut self) -> &mut ClaimGuard<'db, C::DbView> {
        &mut self.guard
    }

    #[inline(always)]
    pub(super) fn tag(&self) -> Id<C::StructShape> {
        self.at.tag
    }

    #[inline(always)]
    pub(super) fn slot(&self) -> &TypedSlot<'db, Memo<C>, C::StructShape> {
        &self.at.slot
    }
}

impl<'db, C: Inputs> Claim<'db, C> {
    /// Looks whether the claim is still held: see [`Unlost`].
    #[inline]
    pub(super) fn unlost(&self) -> Option<Unlost> {
        self.guard.holds().then_some(Unlost(()))
    }

    /// Publishes the result of the query and is done with the claim: given up, which wakes whoever waits on it after the memo
    /// is there, or left for the head of its cycle.
    #[inline(always)]
    pub(super) fn publish(
        self,
        _unlost: Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> &'db Memo<C> {
        let published = self.insert(ingredient, memo);
        self.guard.done();
        published
    }

    /// Publishes a memo and keeps the claim: an iteration of a cycle, which the next replaces, or a kept result, whose claim
    /// its holder drops.
    #[inline(always)]
    pub(super) fn publish_and_keep(
        &self,
        _unlost: &Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> &'db Memo<C> {
        self.insert(ingredient, memo)
    }

    #[inline(always)]
    fn insert(
        &self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> &'db Memo<C> {
        let key = self.guard.database_key_index();
        memo.header.revisions.stamp_attempt(
            self.guard.zalsa_local().attempt(),
            ingredient.zalsa().reading(),
        );
        #[cfg(feature = "persistence")]
        return ingredient.insert_memo_at(key, memo, &self.at.slot, MayPublish(()));
        #[cfg(not(feature = "persistence"))]
        ingredient.insert_memo(key.slot(), memo, &self.at.slot, MayPublish(()))
    }
}
