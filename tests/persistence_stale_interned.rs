#![cfg(feature = "persistence")]

use salsa::{Database, Setter};

trait Needs:
    salsa::Database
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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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

#[test]
fn serialize_stale_interned_query_key() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 1);
    let value = create(&db, input);
    assert_eq!(payload(&db, value.to_db(&db)), 1);

    db.synthetic_write(salsa::Durability::LOW);
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
}

#[test]
fn serialize_through_stale_nonpersistent_key() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 1);
    assert_eq!(outer(&db, input), 1);
    db.synthetic_write(salsa::Durability::LOW);

    // Flattening the dependency on `inner` reads a memo whose key wasn't enumerated:
    // neither `TransientValue` nor `inner` is persisted.
    let serialized = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    drop(db);
    let mut restored = TestDb::default();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut serde_json::Deserializer::from_str(&serialized),
    )
    .unwrap();

    assert_eq!(outer(&restored, input), 1);
    input.set_value(&mut restored).to(2);
    assert_eq!(outer(&restored, input), 2);
}

#[test]
fn restored_flattened_queries_validate_idle_interned_keys_before_reading_their_memos() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 1);
    assert_eq!(flattened_value(&db, input), 1);
    let serialized = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    drop(db);
    let mut db = TestDb::default();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut serde_json::Deserializer::from_str(&serialized),
    )
    .unwrap();

    db.synthetic_write(salsa::Durability::LOW);
    // The flattened set is unordered: its query is verified before its interned
    // key edge. A new revision has made the key's validation idle, not invalid.
    assert_eq!(flattened_value(&db, input), 1);
    input.set_value(&mut db).to(2);
    assert_eq!(flattened_value(&db, input), 2);
}

#[test]
fn restore_into_a_later_revision() {
    let mut source = TestDb::default();
    let input = Input::new(&source, 1);
    assert_eq!(payload(&source, create(&source, input).to_db(&source)), 1);
    let serialized =
        serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut source)).unwrap();

    drop(source);
    let mut restored = TestDb::default();
    restored.synthetic_write(salsa::Durability::LOW);
    // Memos are restored before the saved runtime revision replaces the destination's revision.
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut serde_json::Deserializer::from_str(&serialized),
    )
    .unwrap();

    assert_eq!(
        payload(&restored, create(&restored, input).to_db(&restored)),
        1
    );
}

#[salsa::tracked(returns(copy), persist)]
fn create(db: &impl Needs, input: Input) -> salsa::Detached<Value<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt({ Value::new(db, input.value(db)) }).unwrap())
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), persist)]
fn payload(_db: &impl Needs, _value: Value<'_>) -> u32 {
    1
}

#[salsa::interned]
struct TransientValue<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), persist)]
fn outer(db: &impl Needs, input: Input) -> u32 {
    inner(db, TransientValue::new(db, input.value(db)))
}

#[salsa::tracked(returns(copy))]
fn inner(db: &impl Needs, value: TransientValue<'_>) -> u32 {
    value.value(db)
}

#[salsa::tracked(persist, returns(copy))]
fn flattened_value(db: &impl Needs, input: Input) -> u32 {
    forwarding_value(db, input)
}

#[salsa::tracked(returns(copy))]
fn forwarding_value(db: &impl Needs, input: Input) -> u32 {
    persisted_value(db, Value::new(db, input.value(db)))
}

#[salsa::tracked(persist, returns(copy))]
fn persisted_value<'db>(db: &'db impl Needs, value: Value<'db>) -> u32 {
    *value.value(db)
}
