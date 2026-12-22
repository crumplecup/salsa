#![cfg(all(feature = "persistence"))]

mod common;

use salsa::Durability;

trait Needs: salsa::Database + salsa::Has<NonPersistedInput> + salsa::Has<query> {}

common::databases!(jars(NonPersistedInput, query));

impl Needs for LoggerDatabase {}

impl Needs for EventLoggerDatabase {}

impl Needs for DiscardLoggerDatabase {}

impl Needs for ExecuteValidateLoggerDatabase {}

#[salsa::input(singleton)]
struct NonPersistedInput {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn query(db: &impl Needs) -> usize {
    NonPersistedInput::get(db).value(db)
}

#[test]
#[should_panic(expected = "must be persistable")]
fn never_change_dependency_must_be_persistable() {
    let mut db = LoggerDatabase::default();
    let _ = NonPersistedInput::builder(0)
        .durability(Durability::NEVER_CHANGE)
        .new(&db);
    query(&db);

    let _serialized =
        serde_json::to_string_pretty(&<dyn salsa::Database>::as_serialize(&mut db)).unwrap();
}
