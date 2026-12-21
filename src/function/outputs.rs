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
        zalsa.memo_key_input(key.erase())?;
        let function = zalsa
            .lookup_ingredient(key.ingredient_index().erase())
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
        let stamps = crate::ingredient::LinkedZalsa::new(zalsa, identity.ingredient_index())
            .tracked_output_stamps(id)?;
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
#[doc(hidden)]
pub struct ClaimedOutput<'claim> {
    claim: &'claim ClaimGuard<'claim>,
    ingredient: &'claim dyn Ingredient,
    id: Id,
    stamps: Box<[Revision]>,
}

impl ClaimedOutput<'_> {
    /// Validate the erased ingredient before granting access to the claimed slot.
    /// Callers cannot substitute an output or a database from a different claim.
    pub(crate) fn storage(&self, ingredient: &dyn Ingredient) -> &crate::zalsa::Zalsa {
        assert!(
            std::ptr::addr_eq(self.ingredient, ingredient),
            "output capability belongs to a different ingredient"
        );
        self.claim.zalsa()
    }

    pub(crate) fn id(&self) -> Id {
        self.id
    }

    pub(crate) fn stamps(&self) -> &[Revision] {
        &self.stamps
    }

    pub(crate) fn into_stamps(self) -> Box<[Revision]> {
        self.stamps
    }

    pub(crate) fn fingerprint(&self) -> Option<u64> {
        self.ingredient
            .as_persist()
            .tracked_output_fingerprint(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as salsa;
    use crate::function::{ClaimResult, Reentrancy};
    use crate::ingredient::PersistIngredient;
    use crate::plumbing::{AsId, ZalsaDatabase};
    use crate::{Database, Setter};

    #[salsa::input(persist)]
    struct Source {
        value: String,
    }

    #[salsa::tracked(persist)]
    struct Output<'db> {
        name: String,
        #[tracked]
        value: String,
    }

    #[salsa::tracked]
    fn make(db: &dyn Database, source: Source) -> Output<'_> {
        Output::new(db, "output".into(), source.value(db).clone())
    }

    fn claim(db: &crate::DatabaseImpl, source: Source) -> ClaimGuard<'_> {
        let function = make::fn_ingredient_(db, db.zalsa()).ingredient();
        let slot = function.memo_slot(db.zalsa(), source.as_id()).unwrap();
        let ClaimResult::Claimed(claim) = function.sync_table.try_claim(
            db.zalsa(),
            db.zalsa_local(),
            source.as_id(),
            slot.claim_cell(),
            Reentrancy::Deny,
        ) else {
            panic!("the fixture query is idle");
        };
        claim
    }

    #[test]
    fn output_capability_rejects_foreign_ingredients() {
        crate::in_execution(|| {
            let db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            make(&db, source);
            let other = crate::DatabaseImpl::default();
            let other_source = Source::new(&other, "other".into());
            let other_output = make(&other, other_source);
            let borrowed = other_output.value(&other);

            let claim = claim(&db, source);
            let outputs = ClaimedOutputs::new(&claim).unwrap();
            assert!(outputs.get(1).is_none());
            let output = outputs.get(0).unwrap();
            let fingerprint = output.fingerprint().unwrap();
            let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Output::ingredient(&other).tracked_output_fingerprint(&output)
            }));
            assert!(rejected.is_err());
            assert_eq!(output.fingerprint(), Some(fingerprint));
            assert_eq!(borrowed, "other");
        });
    }

    #[test]
    fn output_fingerprints_leave_fallback_fields_writable() {
        crate::in_execution(|| {
            let mut db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            let old = make(&db, source).as_id();
            source.set_value(&mut db).to("second".into());
            {
                let claim = claim(&db, source);
                let outputs = ClaimedOutputs::new(&claim).unwrap();
                assert!(!outputs.is_current());
                assert!(outputs.get(0).unwrap().fingerprint().is_some());
            }
            let updated = make(&db, source);
            assert_eq!(updated.as_id(), old);
            assert_eq!(updated.value(&db), "second");
        });
    }

    #[test]
    fn output_membership_rejects_a_claim_from_foreign_synchronization() {
        crate::in_execution(|| {
            let db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            make(&db, source);
            let other = crate::DatabaseImpl::default();
            let other_source = Source::new(&other, "other".into());
            make(&other, other_source);
            let foreign = make::fn_ingredient_(&other, other.zalsa());
            let own = make::fn_ingredient_(&db, db.zalsa()).ingredient();
            let slot = own.memo_slot(db.zalsa(), source.as_id()).unwrap();
            let ClaimResult::Claimed(claim) = foreign.sync_table.try_claim(
                db.zalsa(),
                db.zalsa_local(),
                source.as_id(),
                slot.claim_cell(),
                Reentrancy::Deny,
            ) else {
                panic!("the fixture query is idle");
            };
            assert!(ClaimedOutputs::new(&claim).is_none());
        });
    }

    #[test]
    fn atomic_stamps_reject_missing_wrongly_typed_and_stale_slots() {
        crate::in_execution(|| {
            let db = crate::DatabaseImpl::default();
            let source = Source::new(&db, "first".into());
            let id = make(&db, source).as_id();
            let ingredient = crate::ingredient::LinkedZalsa::new(
                db.zalsa(),
                Output::ingredient(&db).ingredient_index(),
            );
            assert!(ingredient.tracked_output_stamps(id).is_some());
            for invalid in [
                source.as_id(),
                id.next_generation().unwrap(),
                Id::from_bits(u64::from(u32::MAX)),
            ] {
                assert!(ingredient.tracked_output_stamps(invalid).is_none());
            }
        });
    }
}
