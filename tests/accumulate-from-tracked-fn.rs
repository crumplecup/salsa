#![cfg(feature = "accumulator")]

//! Accumulate values from within a tracked function.
//! Then mutate the values so that the tracked function re-executes.
//! Check that we accumulate the appropriate, new values.

use expect_test::expect;
use salsa::{Accumulator, Branded, Query, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<List>
    + salsa::Has<Integers>
    + salsa::Has<compute>
{
}

#[salsa::db(jars(List, Integers, compute))]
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

#[salsa::input(debug)]
struct List {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    next: Option<salsa::Detached<List, TestDb>>,
}

#[salsa::accumulator]
#[derive(Copy, Clone, Debug)]
struct Integers(u32);

#[salsa::tracked(returns(copy))]
fn compute<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<(), salsa::Stopped> {
    let slot = query.slotted(input);
    let (value, next) = (List::value_in(slot, query), List::next_in(slot, query));
    eprintln!("{:?}(value={value:?}, next={next:?})", slot.id());
    let result = if let Some(next) = next {
        let next = query.attach(next).unwrap();
        let next_integers = compute::accumulated_in::<Integers, _>(query, next).unwrap();
        eprintln!("{next_integers:?}");
        let v = value + next_integers.iter().map(|a| a.0).sum::<u32>();
        eprintln!("input={value:?} v={v:?}");
        v
    } else {
        value
    };
    Integers(result).accumulate_in(query);
    eprintln!("pushed result {result:?}");
    Ok(())
}

#[test]
fn test1() {
    let (mut db, mut outside) = TestDb::open();

    let [l0, l1] = outside
        .session(&db, |session| {
            let made = List::new_in(session, 1, None).key();
            let l0 = session.detach(made);
            let l1 = List::new_in(session, 10, Some(l0));
            [l0, session.detach(l1.key())]
        })
        .unwrap();
    let accumulated = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let l1 = session.attach(l1).unwrap();
                compute::in_session(session, l1).unwrap();
                compute::accumulated_in::<Integers, _>(session, l1)
                    .unwrap()
                    .into_iter()
                    .copied()
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };

    expect![[r#"
        [
            Integers(
                11,
            ),
            Integers(
                1,
            ),
        ]
    "#]]
    .assert_debug_eq(&accumulated(&mut outside, &db));

    List::set_value(&mut outside, l0, &mut db).unwrap().to(2);
    expect![[r#"
        [
            Integers(
                12,
            ),
            Integers(
                2,
            ),
        ]
    "#]]
    .assert_debug_eq(&accumulated(&mut outside, &db));
}
