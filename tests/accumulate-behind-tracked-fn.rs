#![cfg(feature = "accumulator")]

//! Regression test for https://github.com/salsa-rs/salsa/issues/923.
//!
//! Accumulated values were silently dropped when a tracked fn that calls
//! another tracked fn (which does the actual accumulating) is re-used
//! without re-executing (its inputs haven't changed).

use expect_test::expect;
use salsa::{Accumulator, Branded, Query, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<List>
    + salsa::Has<Integers>
    + salsa::Has<compute>
    + salsa::Has<compute_single>
{
}

#[salsa::db(jars(List, Integers, compute, compute_single))]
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

#[allow(unused)]
#[salsa::accumulator]
#[derive(Copy, Clone, Debug)]
struct Integers(u32);

/// Outer tracked fn: iterates the list and delegates accumulation to `compute_single`.
#[salsa::tracked(returns(copy))]
fn compute<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<(), salsa::Stopped> {
    compute_single::in_query(query, input)?;
    if let Some(next) = List::next_in(query.slotted(input), query) {
        {
            let arg = query.attach(next).unwrap();
            compute::in_query(query, arg)
        }?;
    };
    Ok(())
}

/// Inner tracked fn: performs the actual accumulation.
#[salsa::tracked(returns(copy))]
fn compute_single<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<(), salsa::Stopped> {
    Integers(List::value_in(query.slotted(input), query)).accumulate_in(query);
    Ok(())
}

#[test]
fn accumulated_values_not_lost_after_partial_reuse() {
    let (mut db, mut outside) = TestDb::open();

    let l1 = outside
        .session(&db, |session| {
            let made = List::new_in(session, 1, None).key();
            let l0 = session.detach(made);
            let l1 = List::new_in(session, 10, Some(l0));
            session.detach(l1.key())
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
                10,
            ),
            Integers(
                1,
            ),
        ]
    "#]]
    .assert_debug_eq(&accumulated(&mut outside, &db));

    // Mutate l1; l0 is unchanged so compute(l0) / compute_single(l0) should be reused.
    // Reused memos must still report their accumulated values so callers don't skip them.
    List::set_value(&mut outside, l1, &mut db).unwrap().to(11);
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
}
