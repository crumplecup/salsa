//! A claim of a query together with the slot it is of, which is what publishing a result takes.
//!
//! The key, the cell of its claim and the slot its memo goes to come from one opening of the key, so a claim cannot be of one key
//! and publish to another. A claim ends published ([`Claim::publish`], which takes it) or dropped, which releases it.
//!
//! A slot takes a memo only with a [`MayPublish`], which is made here alone: by a [`Claim`], and by an [`InCycle`], which is what
//! trying to claim a key that is already claimed further down gives.

use crate::Id;
use crate::function::memo::Memo;
use crate::function::sync::{ClaimGuard, ClaimResult, Reentrancy};
use crate::function::{Configuration, IngredientImpl, Inputs};
use crate::ingredient_cache::Bound;
use crate::runtime::Running;
use crate::table::memo::TypedSlot;
use crate::zalsa_local::DbLocal;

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

/// What trying to claim a key comes to.
pub(super) enum Tried<'db, C: Configuration> {
    Claimed(Claim<'db, C>),
    /// Another thread is running it.
    Running(Running<'db>),
    /// It is claimed by this query or one that waits for it.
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
    ) -> &'db Memo<C> {
        let key = ingredient.ingredient().function_key(self.at.tag);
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

    /// Claims the query of this key, or blocks while another thread runs it.
    #[inline(always)]
    pub(super) fn try_claim(
        self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        zalsa_local: &'db DbLocal<C::DbView>,
        reentrant: Reentrancy,
    ) -> Tried<'db, C> {
        match ingredient.ingredient().sync_table.try_claim(
            ingredient.zalsa(),
            zalsa_local,
            self.tag.many(),
            self.slot.claim_cell(),
            reentrant,
        ) {
            ClaimResult::Claimed(guard) => Tried::Claimed(Claim { guard, at: self }),
            ClaimResult::Running(running) => Tried::Running(running),
            ClaimResult::Cycle { .. } => Tried::Cycle(InCycle { at: self }),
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
    /// Publishes the result of the query and gives the claim up, which wakes whoever waits on it: after the memo is there.
    ///
    /// None if the claim went to another query and this thread waited for it, after which the memo is to be fetched again.
    #[inline(always)]
    pub(super) fn publish(
        self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> Option<&'db Memo<C>> {
        let published = self.insert(ingredient, memo);
        if self.guard.complete() {
            None
        } else {
            Some(published)
        }
    }

    /// Publishes a memo and keeps the claim: an iteration of a cycle, which the next replaces, or a kept result, whose claim
    /// its holder drops.
    #[inline(always)]
    pub(super) fn publish_and_keep(
        &self,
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
        #[cfg(feature = "persistence")]
        return ingredient.insert_memo_at(key, memo, &self.at.slot, MayPublish(()));
        #[cfg(not(feature = "persistence"))]
        ingredient.insert_memo(key.slot(), memo, &self.at.slot, MayPublish(()))
    }
}
