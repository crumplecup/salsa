#![cfg(feature = "accumulator")]

use salsa::{Accumulator, Branded, Database, Durability, Query};
use test_log::test;

trait Needs:
    salsa::Database + salsa::Has<MyInput> + salsa::Has<Log> + salsa::Has<push_log> + salsa::Has<outer>
{
}

#[salsa::db(jars(MyInput, Log, push_log, outer))]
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
struct MyInput {
    #[returns(copy)]
    value: u32,
}

#[salsa::accumulator]
#[derive(Debug)]
struct Log(#[allow(dead_code)] u32);

#[salsa::tracked(returns(copy))]
fn push_log<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    Log(MyInput::value_in(query.slotted(input), query)).accumulate_in(query);
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn outer<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    push_log::in_query(query, input)?;
    Ok(())
}

#[test]
fn retain_dependency_edge_to_never_change_query_with_accumulated_values() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            session.detach(
                MyInput::builder(10)
                    .durability(Durability::NEVER_CHANGE)
                    .new_in(session)
                    .key(),
            )
        })
        .unwrap();
    let accumulated = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                outer::accumulated_in::<Log, _>(session, session.attach::<MyInput>(input).unwrap())
                    .unwrap()
                    .into_iter()
                    .map(|log| log.0)
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };

    assert_eq!(accumulated(&mut outside, &db), [10]);

    db.synthetic_write(&mut outside, Durability::LOW);

    assert_eq!(accumulated(&mut outside, &db), [10]);
}
