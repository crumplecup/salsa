//! What a tracked method makes must not trip `unused_lifetimes` in the crate that uses it, which a crate may deny: the
//! user's own `allow` on the method does not reach what the macros make beside it.
#![deny(unused_lifetimes)]
#![cfg(feature = "persistence")]

trait Needs:
    salsa::Database + salsa::Has<Call> + salsa::Has<Call_big> + salsa::Has<Call_small>
{
}

#[salsa::db(jars(Call, Call_big, Call_small))]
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

impl Needs for TestDb {}

#[salsa::interned(unsafe(no_lifetime), revisions = usize::MAX, persist)]
struct Call {
    id: u32,
}

#[salsa::tracked]
impl Call {
    #[salsa::tracked(returns(ref), persist)]
    fn big<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Call>,
    ) -> Result<Vec<u32>, salsa::Stopped> {
        Ok(vec![*Call::id_in(query.slotted(this), query)])
    }

    #[salsa::tracked(persist)]
    fn small<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Call>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*Call::id_in(query.slotted(this), query))
    }
}

#[test]
fn a_persisted_tracked_method_with_no_lifetime_of_its_own_compiles_under_deny() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let call = Call::new_in(session, 1).key();
            assert_eq!(Call_big::in_session(session, call).unwrap().len(), 1);
            assert_eq!(*Call_small::in_session(session, call).unwrap(), 1);
        })
        .unwrap();
}
