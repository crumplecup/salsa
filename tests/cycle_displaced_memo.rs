//! A provisional memo made while a cycle is verified does not displace the memo of its key: it is the cycle's, in its round, and in no slot.
//!
//! The producer's memo used to be replaced in its slot by the provisional memo of a temporary cycle that verifying the consumer formed, and
//! the interned value that the consumer kept was then retained by nothing, so attaching it was refused (`Unretained`). Now the producer's
//! memo stays where it is, and retains the value, so attaching it is accepted: what is retained is what a memo in a slot says it is.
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
    enabled: bool,
}

#[salsa::interned]
struct Value<'db> {
    #[returns(copy)]
    value: u32,
}

#[test]
fn a_provisional_memo_does_not_displace_the_memo_that_retains_interned_data() {
    let (db, input, mut outside) = displaced_memo();
    let value = run_consumer(&mut outside, &db, input).unwrap();
    outside
        .session(&db, |session| {
            assert_eq!(session.attach::<Value<'static>>(value).err(), None);
        })
        .unwrap();
}

#[test]
fn a_provisional_memo_does_not_displace_the_memo_that_retains_interned_memos() {
    let (db, input, mut outside) = displaced_memo();
    let value = run_consumer(&mut outside, &db, input).unwrap();
    // Borrowing a memo must have the key's slot retained, which it is by the memo that stayed in the producer's slot.
    outside
        .session(&db, |session| {
            assert_eq!(session.attach::<Value<'static>>(value).err(), None);
        })
        .unwrap();
}

fn run_consumer(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<Input, TestDb>,
) -> Option<salsa::Detached<Value<'static>, TestDb>> {
    outside
        .session(db, |session| {
            consumer::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn displaced_memo() -> (
    TestDb,
    salsa::Detached<Input, TestDb>,
    salsa::Outside<TestDb>,
) {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, false).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
        outside
            .session(db, |session| {
                let input = session.attach(input).unwrap();
                outer::in_session(session, input).unwrap();
                recursive_reader::in_session(session, input).unwrap();
                consumer::in_session(session, input).unwrap();
            })
            .unwrap();
    };
    run(&mut outside, &db);

    // Verification forms a temporary cycle, whose memos are in its round, and leaves the producer's where it is.
    Input::set_enabled(&mut outside, input, &mut db)
        .unwrap()
        .to(true);
    outside
        .session(&db, |session| {
            let input = session.attach(input).unwrap();
            consumer::in_session(session, input).unwrap();
            producer::in_session(session, input).unwrap();
        })
        .unwrap();

    // The cached consumer retains a value that the producer's memo retains as well.
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);

    (db, input, outside)
}

#[salsa::tracked(returns(ref))]
fn payload<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _value: salsa::Branded<'db, 'b, Value<'db>>,
) -> Result<String, salsa::Stopped> {
    Ok(String::from("payload"))
}

#[salsa::tracked(returns(copy))]
fn consumer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Value<'static>, TestDb>>, salsa::Stopped> {
    Ok(*producer::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| true)]
fn recursive_reader<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<bool, salsa::Stopped> {
    Ok(producer::in_query(query, input)?.is_some())
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| None)]
fn producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Value<'static>, TestDb>>, salsa::Stopped> {
    condition::in_query(query, input)?;
    let present = *recursive_reader::in_query(query, input)?;

    // Both outcomes intern a value, so this does not depend on missing changed_at updates.
    let value = Value::new_in(query, u32::from(present));
    Ok(present.then(|| query.detach(value.key())))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| false)]
fn condition<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<bool, salsa::Stopped> {
    Ok(!*outer::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| false)]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<bool, salsa::Stopped> {
    if *condition::in_query(query, input)? {
        dependency::in_query(query, input)?;
    }
    Ok(true)
}

#[salsa::tracked(returns(copy))]
fn dependency<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<(), salsa::Stopped> {
    if Input::enabled_in(query.slotted(input), query) {
        recursive_reader::in_query(query, input)?;
    };
    Ok(())
}
