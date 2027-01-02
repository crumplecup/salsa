//! A link that a running query holds by proof (a handle in a value it read, or an argument its key names) is opened with nothing
//! looked at, because what made the link retains its slot and is verified before the query is. Slots are reused around it here: the
//! answers are always the values the inputs name, and a debug build asserts, where a link is opened, that its slot is retained.

use salsa::Setter;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SameShard(u32);
impl std::hash::Hash for SameShard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(revisions = 1)]
struct Value<'db> {
    value: SameShard,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<producer>
    + salsa::Has<churn>
    + salsa::Has<consumer>
    + salsa::Has<pair>
    + salsa::Has<caller>
{
}

#[salsa::db(jars(Input, Value<'static>, producer, churn, consumer, pair, caller))]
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

/// Interns inside a query, which is what makes a value that can be reused, and hands out a link to it.
#[salsa::tracked(returns(copy))]
fn producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::By<producer>>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Value<'static>, TestDb, salsa::By<producer>>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok({
        let made = Value::new_made(query, SameShard(value));
        query.detach_made(&made)
    })
}

/// Interns values that nothing reads, so that slots are reused.
#[salsa::tracked(returns(copy))]
fn churn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Value::new_in(query, SameShard(1_000 + value));
    Ok(value)
}

/// Opens the link that `producer` gave: a handle in a value that this query read.
#[salsa::tracked(returns(copy))]
fn consumer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let held = producer::in_query(query, input)?;
    let value = query.slotted(query.open::<Value<'_>>(held));
    Ok(Value::value_in(value, query).0)
}

/// Two arguments: the interned value is kept in the key, and opened again from it where the query runs.
#[salsa::tracked(returns(copy))]
fn pair<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    value: salsa::Branded<'db, 'b, Value<'db>>,
    plus: u32,
) -> Result<u32, salsa::Stopped> {
    Ok(Value::value_in(query.slotted(value), query).0 + plus)
}

#[salsa::tracked(returns(copy))]
fn caller<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let held = producer::in_query(query, input)?;
    let value = query.open::<Value<'_>>(held);
    Ok(*pair::in_query(query, value, 3)?)
}

#[test]
fn held_links_are_retained_whatever_is_reused_around_them() {
    let (mut db, mut outside) = TestDb::open();
    let (input, other) = outside
        .session(&db, |session| {
            (
                {
                    let made = Input::new_in(session, 0).key();
                    session.detach(made)
                },
                {
                    let made = Input::new_in(session, 0).key();
                    session.detach(made)
                },
            )
        })
        .unwrap();
    let ask = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
        outside
            .session(db, |session| {
                let input = session.attach(input).unwrap();
                (
                    consumer::in_session(session, input).unwrap(),
                    caller::in_session(session, input).unwrap(),
                )
            })
            .unwrap()
    };
    let churn = |outside: &mut salsa::Outside<TestDb>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(other).unwrap();
                    churn::in_session(session, arg)
                }
                .unwrap();
            })
            .unwrap();
    };

    assert_eq!(ask(&mut outside, &db), (0, 3));
    for step in 1..60u32 {
        // The input changes every third revision; the others only churn the interner, with the queries cached or verified.
        if step % 3 == 0 {
            Input::set_value(&mut outside, input, &mut db)
                .unwrap()
                .to(step);
        }
        Input::set_value(&mut outside, other, &mut db)
            .unwrap()
            .to(step);
        // Some revisions are not asked in at all: the slots of what the queries hold go unretained, and are reused.
        if (4..7).contains(&(step % 10)) {
            churn(&mut outside, &db);
            continue;
        }
        // Churn before the asks in some revisions, after in the others: the slots are reused with the queries not yet verified.
        if step % 2 == 0 {
            churn(&mut outside, &db);
            let want = step - step % 3;
            assert_eq!(ask(&mut outside, &db), (want, want + 3), "step {step}");
        } else {
            let want = step - step % 3;
            assert_eq!(ask(&mut outside, &db), (want, want + 3), "step {step}");
            churn(&mut outside, &db);
        }
    }
}
