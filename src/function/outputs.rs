//! Read a creator's output guards while its query claim prevents field updates.
//!
//! A claim for an unrelated query is insufficient. Derive the identities from
//! the claimed query's current memo, then validate each slot's ingredient before
//! calling the erased tracked-struct implementation. No field reference escapes
//! this module, and these reads do not lock fields against fallback execution.

use crate::Database;
use crate::function::sync::Held;
use crate::function::{ClaimGuard, MemoHeader};
use crate::{Id, Revision};

use crate::tracked_struct::Identity;

pub(crate) struct ClaimedOutputs<'claim, Db: Database> {
    claim: Held<'claim, Db>,
    header: &'claim MemoHeader<Db>,
}

impl<'claim, Db: Database> ClaimedOutputs<'claim, Db> {
    pub(crate) fn new<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        claim: &'claim ClaimGuard<'_, '_, Db, W, T>,
    ) -> Option<Self> {
        let zalsa = claim.zalsa();
        let key = claim.database_key_index();
        zalsa.memo_key_input(key.erase())?;
        let function = zalsa.ingredient_at(key.ingredient_index().erase());
        if !claim.belongs_to(function.sync_table()?) {
            return None;
        }
        let header = function.memo(key.key_index())?.header();
        Some(Self {
            claim: claim.held(),
            header,
        })
    }

    pub(crate) fn identities(&self) -> &[(Identity, Id)] {
        self.header
            .revisions
            .tracked_struct_ids(self.claim.zalsa().reading())
    }

    pub(crate) fn is_current(&self) -> bool {
        self.header
            .is_verified_at(self.claim.zalsa().current_revision())
    }

    pub(crate) fn has_specified_outputs(&self) -> bool {
        self.header
            .origin(self.claim.zalsa().reading())
            .outputs()
            .next()
            .is_some()
    }

    pub(crate) fn get(&self, index: usize) -> Option<ClaimedOutput<'_, Db>> {
        let &(identity, id) = self.identities().get(index)?;
        let zalsa = self.claim.zalsa();
        let ingredient = zalsa.ingredient_at(identity.ingredient_index());
        if !ingredient.is_tracked_struct() {
            return None;
        }
        let stamps = zalsa
            .ingredient_at(identity.ingredient_index())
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
    claim: Held<'claim, Db>,
    ingredient: crate::ingredient_at::IngredientAt<'claim, Db>,
    id: Id,
    stamps: Box<[Revision]>,
}

/// What the tracked struct ingredient of a [`ClaimedOutput`] is given to read the output with: the claim and the slot, and no
/// ingredient. [`ClaimedOutput::fingerprint`] is the only place that makes one, and it calls the ingredient the output was found
/// in, so the ingredient that receives it is the output's own and there is nothing to compare.
#[doc(hidden)]
pub struct OwnOutput<'claim, Db: Database> {
    claim: Held<'claim, Db>,
    id: Id,
}

// The claim of the creator of the output is held: it excludes the field writes of the output and its deletion, as an inspection does.
#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
impl<Db: Database> crate::table::Quiescent for OwnOutput<'_, Db> {}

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
        self.ingredient.tracked_output_fingerprint(OwnOutput {
            claim: self.claim,
            id: self.id,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as salsa;
    use crate::Setter;
    use crate::function::Reentrancy;
    use crate::function::sync::ClaimResult;
    use crate::plumbing::ZalsaDatabase;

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

    trait Needs:
        salsa::Database
        + salsa::Identity<Is = TestDb>
        + salsa::Has<Source>
        + salsa::Has<Output<'static>>
        + salsa::Has<make>
    {
    }

    impl Needs for TestDb {}

    #[salsa::tracked]
    fn make<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        source: salsa::Branded<'db, 'b, Source>,
    ) -> Result<salsa::Detached<Output<'static>, TestDb>, salsa::Stopped> {
        let value = Source::value_in(query.slotted(source), query).clone();
        Ok({
            let made = Output::new_in(query, "output".into(), value).key();
            query.detach(made)
        })
    }

    /// A source with `value`.
    fn new_source(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        value: &str,
    ) -> salsa::Detached<Source, TestDb> {
        outside
            .session(db, |session| {
                let made = Source::new_in(session, value.into()).key();
                session.detach(made)
            })
            .unwrap()
    }

    /// What `make` gives for `source`.
    fn made(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        source: salsa::Detached<Source, TestDb>,
    ) -> salsa::Detached<Output<'static>, TestDb> {
        outside
            .session(db, |session| {
                *make::in_session(session, session.attach(source).unwrap()).unwrap()
            })
            .unwrap()
    }

    /// The tracked value of an output that `make` gave.
    fn value_of(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        output: salsa::Detached<Output<'static>, TestDb>,
    ) -> String {
        outside
            .session(db, |session| {
                let output = session.attach::<Output<'static>>(output).unwrap();
                Output::value_in(session.slotted(output), session).clone()
            })
            .unwrap()
    }

    /// The database of these tests.
    #[salsa::db(jars(Source, Output<'static>, make))]
    #[derive(Clone)]
    struct TestDb {
        storage: salsa::Storage<Self>,
    }

    impl TestDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }

    impl salsa::Database for TestDb {}

    fn claim<'a, T: crate::zalsa_local::Top<TestDb>>(
        db: &'a TestDb,
        zalsa_local: crate::zalsa_local::Asking<'a, 'a, TestDb, T>,
        source: salsa::Detached<Source, TestDb>,
    ) -> ClaimGuard<'a, 'a, TestDb, crate::zalsa_local::Runs, T> {
        let function = make::fn_ingredient_(db, db.zalsa()).ingredient();
        let (tag, slot) = function.memo_slot_tagged(db.zalsa(), source.id()).unwrap();
        let Some(ClaimResult::Claimed(claim)) = function.sync_table.try_claim(
            db.zalsa(),
            zalsa_local,
            tag.many(),
            slot.claim_cell(),
            Reentrancy::Deny,
        ) else {
            panic!("the fixture query is idle");
        };
        claim
    }

    /// An output is read by the ingredient it was found in and no other: the ingredient is not an argument that could be another.
    #[test]
    fn output_fingerprint_is_of_its_own_ingredient() {
        crate::in_execution(|| {
            let (db, mut outside) = TestDb::open();
            let source = new_source(&mut outside, &db, "first");
            made(&mut outside, &db, source);

            outside.root(&db, |zalsa_local| {
                let claim = claim(&db, zalsa_local, source);
                let outputs = ClaimedOutputs::new(&claim).unwrap();
                assert!(outputs.get(1).is_none());
                let output = outputs.get(0).unwrap();
                let fingerprint = output.fingerprint().unwrap();
                assert_eq!(output.fingerprint(), Some(fingerprint));
            });
        });
    }

    #[test]
    fn output_fingerprints_leave_fallback_fields_writable() {
        crate::in_execution(|| {
            let (mut db, mut outside) = TestDb::open();
            let source = new_source(&mut outside, &db, "first");
            let old = made(&mut outside, &db, source).id();
            Source::set_value(&mut outside, source, &mut db)
                .unwrap()
                .to("second".into());
            outside.root(&db, |zalsa_local| {
                let claim = claim(&db, zalsa_local, source);
                let outputs = ClaimedOutputs::new(&claim).unwrap();
                assert!(!outputs.is_current());
                assert!(outputs.get(0).unwrap().fingerprint().is_some());
            });
            let updated = made(&mut outside, &db, source);
            assert_eq!(updated.id(), old);
            assert_eq!(value_of(&mut outside, &db, updated), "second");
        });
    }

    #[test]
    fn atomic_stamps_reject_missing_wrongly_typed_and_stale_slots() {
        crate::in_execution(|| {
            let (db, mut outside) = TestDb::open();
            let source = new_source(&mut outside, &db, "first");
            let id = made(&mut outside, &db, source).id();
            let ingredient = db.zalsa().ingredient_at(
                crate::ingredient::Ingredient::<TestDb>::ingredient_index(Output::ingredient(&db)),
            );
            assert!(ingredient.tracked_output_stamps(id).is_some());
            for invalid in [
                source.id(),
                id.next_generation().unwrap(),
                Id::from_bits(u64::from(u32::MAX)),
            ] {
                assert!(ingredient.tracked_output_stamps(invalid).is_none());
            }
        });
    }
}
