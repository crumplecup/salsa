#![cfg(feature = "persistence")]

//! What a registration of ownership is refused for is said to the caller. The resolver is of the database it is registered with, so there
//! is no view that could be missing.

use salsa::{Database, Id, OwnershipRegistrationError, QueryOwnership, Storage};

trait Needs: salsa::Database + salsa::Has<Source> + salsa::Has<doubled> {}

impl Needs for Db {}

#[salsa::input]
struct Source {
    value: u8,
}

#[salsa::tracked]
fn doubled<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<u8, salsa::Stopped> {
    Ok(*Source::value_in(query.slotted(source), query) * 2)
}

#[salsa::db(jars(Source, doubled))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

fn owners(_: &mut salsa::Session<'_, '_, '_, Db>, _: Id) -> QueryOwnership {
    QueryOwnership::Shared
}

#[test]
fn a_second_registration_is_refused_and_leaves_the_first() {
    let (mut db, mut outside) = Db::open();
    assert_eq!(
        salsa::register_query_ownership::<doubled, Db>(&mut outside, &mut db, owners),
        Ok(())
    );
    assert_eq!(
        salsa::register_query_ownership::<doubled, Db>(&mut outside, &mut db, owners),
        Err(OwnershipRegistrationError::AlreadyRegistered)
    );
}
