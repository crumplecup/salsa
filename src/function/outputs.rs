//! Read a creator's output guards while its query claim prevents field updates.
//!
//! A claim for an unrelated query is insufficient. Derive the identities from
//! the claimed query's current memo, then validate each slot's ingredient before
//! calling the erased tracked-struct implementation. No field reference escapes
//! this module, and these reads do not lock fields against fallback execution.

use crate::Database;
use crate::storage_layout::Jars;
use crate::function::{ClaimGuard, MemoHeader};
use crate::ingredient::Ingredient;
use crate::{Id, Revision};

use crate::tracked_struct::Identity;

pub(crate) struct ClaimedOutputs<'claim, Db: Database> {
    claim: &'claim ClaimGuard<'claim, Db>,
    header: &'claim MemoHeader,
}

impl<'claim, Db: Database> ClaimedOutputs<'claim, Db> {
    pub(crate) fn new(claim: &'claim ClaimGuard<'_, Db>) -> Option<Self> {
        let zalsa = claim.zalsa();
        let key = claim.database_key_index();
        zalsa.memo_key_input(key.erase())?;
        let function = zalsa.ingredient_at(key.ingredient_index().erase());
        if !claim.belongs_to(function.sync_table()?) {
            return None;
        }
        let header = function.memo( key.key_index())?.header();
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

    pub(crate) fn get(&self, index: usize) -> Option<ClaimedOutput<'_, Db>> {
        let &(identity, id) = self.identities().get(index)?;
        let zalsa = self.claim.zalsa();
        if zalsa.table().initialized_ingredient_index(id)? != identity.ingredient_index() {
            return None;
        }
        let ingredient = zalsa.ingredient_at(identity.ingredient_index());
        if !ingredient.is_tracked_struct() {
            return None;
        }
        let stamps = zalsa.ingredient_at(identity.ingredient_index())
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
pub struct ClaimedOutput<'claim, Db: Database> {
    claim: &'claim ClaimGuard<'claim, Db>,
    ingredient: crate::ingredient_at::IngredientAt<'claim, Db>,
    id: Id,
    stamps: Box<[Revision]>,
}

/// What the tracked struct ingredient of a [`ClaimedOutput`] is given to read the output with: the claim and the slot, and no
/// ingredient. [`ClaimedOutput::fingerprint`] is the only place that makes one, and it calls the ingredient the output was found
/// in, so the ingredient that receives it is the output's own and there is nothing to compare.
#[doc(hidden)]
pub struct OwnOutput<'claim, Db: Database> {
    claim: &'claim ClaimGuard<'claim, Db>,
    id: Id,
}

impl<Db: Database> OwnOutput<'_, Db> {
    pub(crate) fn storage(&self) -> &crate::zalsa::Zalsa<Db> {
        self.claim.zalsa()
    }

    pub(crate) fn id(&self) -> Id {
        self.id
    }
}

impl<Db: Database> ClaimedOutput<'_, Db> {
    pub(crate) fn stamps(&self) -> &[Revision] {
        &self.stamps
    }

    pub(crate) fn into_stamps(self) -> Box<[Revision]> {
        self.stamps
    }

    pub(crate) fn fingerprint(&self) -> Option<u64> {
        self.ingredient
            .tracked_output_fingerprint(OwnOutput {
                claim: self.claim,
                id: self.id,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as salsa;
    use crate::function::{ClaimResult, Reentrancy};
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
    fn make(db: &Db, source: Source) -> Output<'_> {
        Output::new(db, "output".into(), source.value(db).clone())
    }

    /// The database of these tests: with `inventory` every jar is registered, and without it these are, by hand.
    #[salsa::db]
    #[derive(Clone)]
    struct TestDb {
        storage: salsa::Storage<Self>,
    }

    #[salsa::db]
    impl salsa::Database for TestDb {}

    impl Default for TestDb {
        fn default() -> Self {
            #[cfg(feature = "inventory")]
            let storage = salsa::Storage::default();
            #[cfg(not(feature = "inventory"))]
            let storage = salsa::Storage::builder()
                .ingredient::<Source>()
                .ingredient::<Output<'_>>()
                .ingredient::<make>()
                .build();
            Self { storage }
        }
    }

    fn claim(db: &TestDb, source: Source) -> ClaimGuard<'_, Db> {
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

    /// An output is read by the ingredient it was found in and no other: the ingredient is not an argument that could be another, so
    /// what remains to check is that a second database with its own output of the same kind does not change what the first reads.
    #[test]
    fn output_fingerprint_is_of_its_own_ingredient() {
        crate::in_execution(|| {
            let db = TestDb::default();
            let source = Source::new(&db, "first".into());
            make(&db, source);
            let other = TestDb::default();
            let other_source = Source::new(&other, "other".into());
            let other_output = make(&other, other_source);
            let borrowed = other_output.value(&other);

            let claim = claim(&db, source);
            let outputs = ClaimedOutputs::new(&claim).unwrap();
            assert!(outputs.get(1).is_none());
            let output = outputs.get(0).unwrap();
            let fingerprint = output.fingerprint().unwrap();
            assert_eq!(output.fingerprint(), Some(fingerprint));
            assert_eq!(borrowed, "other");
        });
    }

    #[test]
    fn output_fingerprints_leave_fallback_fields_writable() {
        crate::in_execution(|| {
            let mut db = TestDb::default();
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
            let db = TestDb::default();
            let source = Source::new(&db, "first".into());
            make(&db, source);
            let other = TestDb::default();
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
            let db = TestDb::default();
            let source = Source::new(&db, "first".into());
            let id = make(&db, source).as_id();
            let ingredient = db.zalsa().ingredient_at(Output::ingredient(&db).ingredient_index(),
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
