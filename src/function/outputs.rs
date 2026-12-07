//! Read a creator's output guards while its query claim prevents field updates.
//!
//! A claim for an unrelated query is insufficient. Derive the identities from
//! the claimed query's current memo, then validate each slot's ingredient before
//! calling the erased tracked-struct implementation. No field reference escapes
//! this module, and these reads do not lock fields against fallback execution.

use crate::function::{ClaimGuard, MemoHeader};
use crate::ingredient::Ingredient;
use crate::{Id, Revision};

use crate::tracked_struct::Identity;

pub(crate) struct ClaimedOutputs<'claim> {
    claim: &'claim ClaimGuard<'claim>,
    header: &'claim MemoHeader,
}

impl<'claim> ClaimedOutputs<'claim> {
    pub(crate) fn new(claim: &'claim ClaimGuard<'_>) -> Option<Self> {
        let zalsa = claim.zalsa();
        let key = claim.database_key_index();
        zalsa.memo_key_input(key)?;
        let function = zalsa
            .lookup_ingredient(key.ingredient_index())
            .as_function()?;
        if !claim.belongs_to(function.sync_table()) {
            return None;
        }
        let header = function.memo(zalsa, key.key_index())?.header();
        Some(Self { claim, header })
    }

    pub(crate) fn identities(&self) -> &[(Identity, Id)] {
        self.header.revisions.tracked_struct_ids()
    }

    pub(crate) fn is_current(&self) -> bool {
        self.header
            .is_verified_at(self.claim.zalsa().current_revision())
    }

    pub(crate) fn has_specified_outputs(&self) -> bool {
        self.header.origin().outputs().next().is_some()
    }

    pub(crate) fn get(&self, index: usize) -> Option<ClaimedOutput<'_>> {
        let &(identity, id) = self.identities().get(index)?;
        let zalsa = self.claim.zalsa();
        if zalsa.table().initialized_ingredient_index(id)? != identity.ingredient_index() {
            return None;
        }
        let ingredient = zalsa.lookup_ingredient(identity.ingredient_index());
        if !ingredient.is_tracked_struct() {
            return None;
        }
        // SAFETY: The initialized slot belongs to this ingredient, and its ID
        // comes from this claim's current memo. The borrowed creator claim
        // prevents updates, deletion and slot reuse during this read.
        let stamps = unsafe { ingredient.tracked_output_stamps(zalsa, id) }?;
        Some(ClaimedOutput {
            claim: self.claim,
            ingredient,
            id,
            stamps,
        })
    }
}

/// A live output slot belonging to the claimed query's current memo.
/// Its constructor is private to the membership check above.
pub(crate) struct ClaimedOutput<'claim> {
    claim: &'claim ClaimGuard<'claim>,
    ingredient: &'claim dyn Ingredient,
    id: Id,
    stamps: Box<[Revision]>,
}

impl ClaimedOutput<'_> {
    pub(crate) fn stamps(&self) -> &[Revision] {
        &self.stamps
    }

    pub(crate) fn into_stamps(self) -> Box<[Revision]> {
        self.stamps
    }

    pub(crate) fn fingerprint(&self) -> Option<u64> {
        // SAFETY: Membership and storage provenance were checked at construction;
        // the live stamp check remains true while this creator claim is held.
        // Serialization returns owned data, never a reference into these fields.
        unsafe {
            self.ingredient
                .tracked_output_fingerprint(self.claim.zalsa(), self.id)
        }
    }
}
