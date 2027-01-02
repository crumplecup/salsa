#![cfg(feature = "persistence")]

mod common;

use salsa::Durability;

trait Needs: salsa::Database + salsa::Has<NonPersistedInput> + salsa::Has<query> {}

common::logger_database!(jars(NonPersistedInput, query));

impl Needs for LoggerDatabase {}

#[salsa::input(singleton)]
struct NonPersistedInput {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(NonPersistedInput::value_in(
        NonPersistedInput::get_in(query).unwrap(),
        query,
    ))
}

#[test]
#[should_panic(expected = "must be persistable")]
fn never_change_dependency_must_be_persistable() {
    let (mut db, mut outside) = LoggerDatabase::open();
    outside
        .session(&db, |session| {
            NonPersistedInput::builder(0)
                .durability(Durability::NEVER_CHANGE)
                .new_in(session)
                .unwrap();
            query::in_session(session).unwrap();
        })
        .unwrap();

    let _serialized =
        serde_json::to_string_pretty(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
            .unwrap();
}
