#![cfg(feature = "persistence")]

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Entity<'static>>
    + salsa::Has<maybe_entity>
    + salsa::Has<consume>
{
}

#[salsa::db(jars(Input, Entity<'static>, maybe_entity, consume))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const DELETED_VALUE: &str = "deleted tracked entry sentinel";

#[salsa::input(persist)]
struct Input {
    #[returns(copy)]
    enabled: bool,
}

#[salsa::tracked(persist)]
struct Entity<'db> {
    value: String,
}

#[salsa::tracked(returns(copy), persist)]
fn maybe_entity(db: &impl Needs, input: Input) -> Option<salsa::Detached<Entity<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            input
                .enabled(db)
                .then(|| Entity::new(db, DELETED_VALUE.to_owned()))
        }
        .map(|made| query.detach(query.adopt(made).unwrap()))
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), persist)]
fn consume(db: &impl Needs, entity: Entity<'_>) -> usize {
    entity.value(db).len()
}

#[test]
fn deleted_tracked_structs_are_not_persisted() {
    let mut db = TestDb::default();
    let input = Input::new(&db, true);
    assert!(maybe_entity(&db, input).is_some());

    input.set_enabled(&mut db).to(false);
    assert!(maybe_entity(&db, input).is_none());

    let serialized = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    assert!(!serialized.contains(DELETED_VALUE));
}
