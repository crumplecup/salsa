//! Equality that ignores an interned value can leave a caller holding an unvalidated ID.

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<consumer>
    + salsa::Has<producer>
{
}

#[salsa::db(jars(Input, Value<'static>, consumer, producer))]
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

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned]
struct Value<'db> {
    #[returns(copy)]
    value: u32,
}

#[derive(Clone, Copy, Eq)]
struct Wrapper {
    value: salsa::Detached<Value<'static>, TestDb>,
}

impl PartialEq for Wrapper {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

#[salsa::tracked(returns(copy))]
fn consumer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Value<'static>, TestDb>, salsa::Stopped> {
    Ok(producer::in_query(query, input)?.value)
}

#[salsa::tracked(returns(copy))]
fn producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Wrapper, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok(Wrapper {
        value: {
            let made = Value::new_in(query, value).key();
            query.detach(made)
        },
    })
}

#[test]
fn bad_equality_cannot_expose_unvalidated_interned_data() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    let consumed = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
        outside
            .session(db, |session| {
                consumer::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    let value_of = |outside: &mut salsa::Outside<TestDb>,
                    db: &TestDb,
                    value: salsa::Detached<Value<'static>, TestDb>| {
        outside
            .session(db, |session| {
                let value = session.slotted(session.attach::<Value<'static>>(value).unwrap());
                Value::value_in(value, session)
            })
            .unwrap()
    };

    let a = consumed(&mut outside, &db);
    assert_eq!(value_of(&mut outside, &db, a), 0);
    let a_id = a.id();

    // The producer now interns B instead of A, but the wrappers compare equal.
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    let b = outside
        .session(&db, |session| {
            producer::in_session(session, session.attach(input).unwrap())
                .unwrap()
                .value
        })
        .unwrap();
    assert_eq!(value_of(&mut outside, &db, b), 1);
    assert_ne!(b.id(), a_id);

    // Backdating preserves the consumer's cached A without validating A in this revision.
    let cached_a = consumed(&mut outside, &db);
    assert_eq!(cached_a.id(), a_id);
    // The door refuses it: nothing retained A in this revision.
    outside
        .session(&db, |session| {
            assert_eq!(
                session.attach::<Value<'static>>(cached_a).err(),
                Some(salsa::AttachError::Unretained)
            );
        })
        .unwrap();
}
