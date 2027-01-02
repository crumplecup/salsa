#![cfg(feature = "persistence")]

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<TransientValue<'static>>
    + salsa::Has<create>
    + salsa::Has<payload>
    + salsa::Has<outer>
    + salsa::Has<inner>
    + salsa::Has<flattened_value>
    + salsa::Has<forwarding_value>
    + salsa::Has<persisted_value>
{
}

#[salsa::db(jars(Input, Value<'static>, TransientValue<'static>, create, payload, outer, inner, flattened_value, forwarding_value, persisted_value))]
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

#[salsa::input(persist)]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(persist)]
struct Value<'db> {
    value: u32,
}

/// A new input, as the database holds it.
fn new_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Input, TestDb> {
    outside
        .session(db, |session| {
            let made = Input::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

/// What a saved state keeps of an input, and what is carried to the process that restores it: the handle is not carried, its number is.
fn bits_of(input: &salsa::Detached<Input, TestDb>) -> u64 {
    input.id().as_bits()
}

/// The handle for the input that `bits` names in `db`, a storage that a state was restored into.
fn reseat(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    bits: u64,
) -> salsa::Detached<Input, TestDb> {
    outside
        .session(db, |session| {
            let key = session
                .adopt_id::<Input>(salsa::Id::from_bits(bits))
                .unwrap();
            session.detach(key)
        })
        .unwrap()
}

/// What a query that is keyed on an input gives for it.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $input:expr) => {{
        let input = $input;
        $outside
            .session($db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    }};
}

/// What `payload` gives for the value that `create` made for the input.
fn payload_of(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<Input, TestDb>,
) -> u32 {
    outside
        .session(db, |session| {
            let input = session.attach(input).unwrap();
            let created = create::in_session(session, input).unwrap();
            let value = session.attach::<Value<'static>>(created).unwrap();
            payload::in_session(session, value).unwrap()
        })
        .unwrap()
}

#[test]
fn serialize_stale_interned_query_key() {
    let (mut db, mut outside) = TestDb::open();
    let input = new_input(&mut outside, &db, 1);
    assert_eq!(payload_of(&mut outside, &db, input), 1);

    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap();
}

#[test]
fn serialize_through_stale_nonpersistent_key() {
    const TEST: &str = "serialize_through_stale_nonpersistent_key";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = TestDb::open();
            let input = new_input(&mut outside, &db, 1);
            assert_eq!(ask!(outside, &db, outer, input), 1);
            db.synthetic_write(&mut outside, salsa::Changeable::LOW);

            // Flattening the dependency on `inner` reads a memo whose key wasn't enumerated:
            // neither `TransientValue` nor `inner` is persisted.
            let serialized =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (bits_of(&input), serialized)
        },
        |(input, serialized)| {
            let (mut restored, mut outside) = TestDb::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();

            let input = reseat(&mut outside, &restored, input);
            assert_eq!(ask!(outside, &restored, outer, input), 1);
            Input::set_value(&mut outside, input, &mut restored)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &restored, outer, input), 2);
        },
    );
}

#[test]
fn restored_flattened_queries_validate_idle_interned_keys_before_reading_their_memos() {
    const TEST: &str =
        "restored_flattened_queries_validate_idle_interned_keys_before_reading_their_memos";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = TestDb::open();
            let input = new_input(&mut outside, &db, 1);
            assert_eq!(ask!(outside, &db, flattened_value, input), 1);
            let serialized =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (bits_of(&input), serialized)
        },
        |(input, serialized)| {
            let (mut db, mut outside) = TestDb::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();

            let input = reseat(&mut outside, &db, input);
            db.synthetic_write(&mut outside, salsa::Changeable::LOW);
            // The flattened set is unordered: its query is verified before its interned
            // key edge. A new revision has made the key's validation idle, not invalid.
            assert_eq!(ask!(outside, &db, flattened_value, input), 1);
            Input::set_value(&mut outside, input, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, flattened_value, input), 2);
        },
    );
}

#[test]
fn restore_into_a_later_revision() {
    const TEST: &str = "restore_into_a_later_revision";
    process::across_restart(
        TEST,
        || {
            let (mut source, mut outside) = TestDb::open();
            let input = new_input(&mut outside, &source, 1);
            assert_eq!(payload_of(&mut outside, &source, input), 1);
            let serialized = serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                &mut source,
                &mut outside,
            ))
            .unwrap();

            (bits_of(&input), serialized)
        },
        |(input, serialized)| {
            let (mut restored, mut outside) = TestDb::open();
            restored.synthetic_write(&mut outside, salsa::Changeable::LOW);
            // Memos are restored before the saved runtime revision replaces the destination's revision.
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&serialized),
            )
            .unwrap();

            let input = reseat(&mut outside, &restored, input);
            assert_eq!(payload_of(&mut outside, &restored, input), 1);
        },
    );
}

#[salsa::tracked(returns(copy), persist)]
fn create<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Value<'static>, TestDb>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok({
        let made = Value::new_in(query, value).key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy), persist)]
fn payload<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _value: salsa::Branded<'db, 'b, Value<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(1)
}

#[salsa::interned]
struct TransientValue<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), persist)]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok(*{
        let arg = TransientValue::new_in(query, value).key();
        inner::in_query(query, arg)
    }?)
}

#[salsa::tracked(returns(copy))]
fn inner<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    value: salsa::Branded<'db, 'b, TransientValue<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(TransientValue::value_in(query.slotted(value), query))
}

#[salsa::tracked(persist, returns(copy))]
fn flattened_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*forwarding_value::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
fn forwarding_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok(*{
        let arg = Value::new_in(query, value).key();
        persisted_value::in_query(query, arg)
    }?)
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    value: salsa::Branded<'db, 'b, Value<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Value::value_in(query.slotted(value), query))
}
