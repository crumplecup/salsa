//! Equality that ignores an interned value can leave a caller holding an unvalidated ID.

use salsa::Setter;
use salsa::plumbing::AsId;

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<consumer>
    + salsa::Has<producer>
{
}

#[salsa::db(jars(Input, Value<'static>, consumer, producer))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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

#[derive(Clone, Copy, Eq, salsa::SalsaValue)]
struct Wrapper<'db> {
    value: Value<'db>,
}

impl PartialEq for Wrapper<'_> {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

#[test]
#[should_panic(expected = "was not interned in the latest revision for its durability")]
fn bad_equality_cannot_expose_unvalidated_interned_data() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 0);
    let a = consumer(&db, input);
    assert_eq!(a.to_db(&db).value(&db), 0);
    let a_id = a.id();

    // The producer now interns B instead of A, but the wrappers compare equal.
    input.set_value(&mut db).to(1);
    let b = producer(&db, input).value;
    assert_eq!(b.value(&db), 1);
    assert_ne!(b.as_id(), a_id);

    // Backdating preserves the consumer's cached A without validating A in this revision.
    let cached_a = consumer(&db, input);
    assert_eq!(cached_a.id(), a_id);
    cached_a.to_db(&db).value(&db);
}

#[salsa::tracked(returns(copy))]
fn consumer<'db>(db: &'db impl Needs, input: Input) -> salsa::Detached<Value<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt({
    producer(db, input).value
}).unwrap())
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn producer<'db>(db: &'db impl Needs, input: Input) -> Wrapper<'db> {
    Wrapper {
        value: Value::new(db, input.value(db)),
    }
}
