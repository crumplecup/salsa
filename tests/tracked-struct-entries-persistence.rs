#![cfg(feature = "persistence")]

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Entity<'static>>
    + salsa::Has<maybe_entity>
    + salsa::Has<consume>
{
}

#[salsa::db(jars(Input, Entity<'static>, maybe_entity, consume))]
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
fn maybe_entity<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Entity<'static>, TestDb>>, salsa::Stopped> {
    Ok(Input::enabled_in(query.slotted(input), query).then(|| {
        let made = Entity::new_in(query, DELETED_VALUE.to_owned())
            .slotted()
            .key();
        query.detach(made)
    }))
}

#[salsa::tracked(returns(copy), persist)]
fn consume<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    entity: salsa::Branded<'db, 'b, Entity<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Entity::value_in(query.slotted(entity), query).len())
}

#[test]
fn deleted_tracked_structs_are_not_persisted() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, true).key();
            session.detach(made)
        })
        .unwrap();
    let is_some = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                maybe_entity::in_session(session, session.attach(input).unwrap())
                    .unwrap()
                    .is_some()
            })
            .unwrap()
    };

    assert!(is_some(&mut outside, &db));

    Input::set_enabled(&mut outside, input, &mut db)
        .unwrap()
        .to(false);
    assert!(!is_some(&mut outside, &db));

    let serialized =
        serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap();
    assert!(!serialized.contains(DELETED_VALUE));
}
