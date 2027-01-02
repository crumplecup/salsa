//! Tests that code using the builder's durability methods compiles.

use salsa::{Durability, Setter};
use test_log::test;

trait Needs: salsa::Database + salsa::Has<N> + salsa::Has<add3> + salsa::Has<add> {}

#[salsa::db(jars(N, add3, add))]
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
struct N {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn add3<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    a: salsa::Branded<'db, 'b, N>,
    b: salsa::Branded<'db, 'b, N>,
    c: salsa::Branded<'db, 'b, N>,
) -> Result<u32, salsa::Stopped> {
    Ok(*add::in_query(query, a, b)? + N::value_in(query.slotted(c), query))
}

#[salsa::tracked(returns(copy))]
fn add<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    a: salsa::Branded<'db, 'b, N>,
    b: salsa::Branded<'db, 'b, N>,
) -> Result<u32, salsa::Stopped> {
    Ok(N::value_in(query.slotted(a), query) + N::value_in(query.slotted(b), query))
}

/// The entry from outside a query: the arguments are found live in the session, and it interns them.
fn run(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    a: salsa::Detached<N, TestDb>,
    b: salsa::Detached<N, TestDb>,
    c: salsa::Detached<N, TestDb>,
) -> u32 {
    outside
        .session(db, |session| {
            let [a, b, c] = [a, b, c].map(|key| session.attach(key).unwrap());
            add3::in_session(session, a, b, c).unwrap()
        })
        .unwrap()
}

#[test]
fn durable_to_less_durable() {
    let (mut db, mut outside) = TestDb::open();

    let [a, b, c] = outside
        .session(&db, |session| {
            [11, 22, 33].map(|value| {
                let input = N::builder(value)
                    .value_durability(Durability::HIGH)
                    .new_in(session);
                session.detach(input.key())
            })
        })
        .unwrap()
        .map(|detached| detached);

    // Here, `add3` invokes `add(a, b)`, which yields 33.
    assert_eq!(run(&mut outside, &db, a, b, c), 66);

    N::set_value(&mut outside, a, &mut db)
        .unwrap()
        .with_durability(Durability::LOW)
        .to(11);

    // Here, `add3` invokes `add`, which *still* yields 33, but which
    // is no longer of high durability. Since value didn't change, we might
    // preserve `add3` unchanged, not noticing that it is no longer
    // of high durability.

    assert_eq!(run(&mut outside, &db, a, b, c), 66);

    // In that case, we would not get the correct result here, when
    // 'a' changes *again*.

    N::set_value(&mut outside, a, &mut db).unwrap().to(22);

    assert_eq!(run(&mut outside, &db, a, b, c), 77);
}
