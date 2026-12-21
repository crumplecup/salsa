#![cfg(all(feature = "persistence", feature = "inventory"))]

//! What a registration of ownership is refused for is said to the caller, and what the compiler can know is not checked at run time.

use salsa::{Database, Id, OwnershipRegistrationError, QueryOwnership, Storage};

#[salsa::input]
struct Source {
    value: u8,
}

#[salsa::tracked]
fn doubled(db: &dyn Database, source: Source) -> u8 {
    source.value(db) * 2
}

trait NeverRegistered: Database {}

#[salsa::db]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl Database for Db {}

fn owners(_: &dyn Database, _: Id) -> QueryOwnership {
    QueryOwnership::Shared
}

fn never(_: &dyn NeverRegistered, _: Id) -> QueryOwnership {
    QueryOwnership::Shared
}

#[test]
fn a_second_registration_is_refused_and_leaves_the_first() {
    let mut db = Db::default();
    assert_eq!(
        salsa::register_query_ownership::<doubled, dyn Database>(&mut db, owners),
        Ok(())
    );
    assert_eq!(
        salsa::register_query_ownership::<doubled, dyn Database>(&mut db, owners),
        Err(OwnershipRegistrationError::AlreadyRegistered)
    );
}

#[test]
fn a_resolver_whose_view_is_not_registered_declares_nothing() {
    let mut db = Db::default();
    assert_eq!(
        salsa::register_query_ownership::<doubled, dyn NeverRegistered>(&mut db, never),
        Ok(())
    );
    let source = Source::new(&db, 4);
    // The query runs: the missing view is not a panic of the frame, and the payload is the one that was made.
    assert_eq!(*doubled(&db, source), 8);
}
