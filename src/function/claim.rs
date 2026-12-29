//! A claim of a query together with the slot it is of, which is what publishing a result takes.
//!
//! The key, the cell of its claim and the slot its memo goes to come from one opening of the key, so a claim cannot be of one key
//! and publish to another. A claim ends published ([`Claim::publish`], which takes it) or dropped, which releases it.
//!
//! Two publications are made without one, both while the claim is held further up the stack: the initial value of a cycle, and the
//! memo that a panic poisons its key with.

use crate::Id;
use crate::function::memo::Memo;
use crate::function::sync::{ClaimGuard, ClaimResult, Reentrancy};
use crate::function::{Configuration, IngredientImpl, Inputs};
use crate::ingredient_cache::Bound;
use crate::table::memo::TypedSlot;
use crate::zalsa_local::DbLocal;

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
    ) -> ClaimResult<'db, Claim<'db, C>> {
        match ingredient.ingredient().sync_table.try_claim(
            ingredient.zalsa(),
            zalsa_local,
            self.tag.many(),
            self.slot.claim_cell(),
            reentrant,
        ) {
            ClaimResult::Claimed(guard) => ClaimResult::Claimed(Claim { guard, at: self }),
            ClaimResult::Running(running) => ClaimResult::Running(running),
            ClaimResult::Cycle { inner } => ClaimResult::Cycle { inner },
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
        return ingredient.insert_memo_at(key, memo, &self.at.slot);
        #[cfg(not(feature = "persistence"))]
        ingredient.insert_memo(key.slot(), memo, &self.at.slot)
    }
}
