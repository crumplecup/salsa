//! Reject an interned value whose dependency was lost when validation displaced its memo.

use salsa::{Database, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<payload>
    + salsa::Has<consumer>
    + salsa::Has<recursive_reader>
    + salsa::Has<producer>
    + salsa::Has<condition>
    + salsa::Has<outer>
    + salsa::Has<dependency>
{
}

#[salsa::db(jars(Input, Value<'static>, payload, consumer, recursive_reader, producer, condition, outer, dependency))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    enabled: bool,
}

#[salsa::interned]
struct Value<'db> {
    #[returns(copy)]
    value: u32,
}

// TODO: Fix validation of displaced memos and replace these expected panics with
// correctness assertions.
#[test]
#[should_panic(expected = "was not interned in the latest revision for its durability")]
fn displaced_memo_cannot_expose_unvalidated_interned_data() {
    let (db, input) = displaced_memo();
    let value = run_consumer(&db, input).unwrap();
    salsa::with_session(&db, |session| {
        let value = session.slotted(session.attach::<Value<'static>>(value).unwrap());
        assert_eq!(Value::value_in(value, session), 1);
    })
    .unwrap();
}

#[test]
#[should_panic(expected = "was not interned in the latest revision for its durability")]
fn displaced_memo_cannot_expose_unvalidated_interned_memos() {
    let (db, input) = displaced_memo();
    let value = run_consumer(&db, input).unwrap();
    // Borrowing a memo must check the key's validity even without reading its fields.
    salsa::with_session(&db, |session| {
        payload::in_session(session, session.attach::<Value<'static>>(value).unwrap());
    })
    .unwrap();
}

fn run_consumer(db: &TestDb, input: Input) -> Option<salsa::Detached<Value<'static>, TestDb>> {
    salsa::with_session(db, |session| {
        consumer::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap()
}

fn displaced_memo() -> (TestDb, Input) {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session
            .detach(Input::new_in(session, false).key())
            .to_db(&db)
            .unwrap()
    })
    .unwrap();
    let run = |db: &TestDb| {
        salsa::with_session(db, |session| {
            let input = session.adopt(input).unwrap();
            outer::in_session(session, input);
            recursive_reader::in_session(session, input);
            consumer::in_session(session, input);
        })
        .unwrap();
    };
    run(&db);

    // Verification forms a temporary cycle that displaces the producer's memo.
    input.set_enabled(&mut db).to(true);
    salsa::with_session(&db, |session| {
        let input = session.adopt(input).unwrap();
        consumer::in_session(session, input);
        producer::in_session(session, input);
    })
    .unwrap();

    // The cached consumer retains a value that the producer no longer validates.
    db.synthetic_write(salsa::Durability::LOW);

    (db, input)
}

#[salsa::tracked(returns(ref))]
fn payload<'db, 'b>(
    _query: &salsa::Query<'db, 'b, impl Needs>,
    _value: salsa::Branded<'db, 'b, Value<'db>>,
) -> String {
    String::from("payload")
}

#[salsa::tracked(returns(copy))]
fn consumer<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Option<salsa::Detached<Value<'static>, TestDb>> {
    *producer::in_query(query, input)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| true)]
fn recursive_reader<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> bool {
    producer::in_query(query, input).is_some()
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| None)]
fn producer<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Option<salsa::Detached<Value<'static>, TestDb>> {
    condition::in_query(query, input);
    let present = *recursive_reader::in_query(query, input);

    // Both outcomes intern a value, so this does not depend on missing changed_at updates.
    let value = Value::new_in(query, u32::from(present));
    present.then(|| query.detach(value.key()))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| false)]
fn condition<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> bool {
    !*outer::in_query(query, input)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| false)]
fn outer<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> bool {
    if *condition::in_query(query, input) {
        dependency::in_query(query, input);
    }
    true
}

#[salsa::tracked(returns(copy))]
fn dependency<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) {
    if Input::enabled_in(query.slotted(input), query) {
        recursive_reader::in_query(query, input);
    }
}
