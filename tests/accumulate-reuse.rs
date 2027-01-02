#![cfg(feature = "accumulator")]

//! Accumulator re-use test.
//!
//! Tests behavior when a query's only inputs
//! are the accumulated values from another query.

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::{Accumulator, Branded, Query, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = LoggerDatabase>
    + LogDatabase
    + salsa::Has<List>
    + salsa::Has<Integers>
    + salsa::Has<compute>
{
}

common::logger_database!(jars(List, Integers, compute));

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct List {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    next: Option<salsa::Detached<List, LoggerDatabase>>,
}

#[salsa::accumulator]
struct Integers(u32);

#[salsa::tracked(returns(copy))]
fn compute<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<u32, salsa::Stopped> {
    let input = query.slotted(input);
    query
        .db()
        .push_log(format!("compute({:?})", input.key().id()));

    // always pushes 0
    Integers(0).accumulate_in(query);

    // return value changes
    Ok(if let Some(next) = List::next_in(input, query) {
        let next = query.attach(next).unwrap();
        let next_integers = compute::accumulated_in::<Integers, _>(query, next).unwrap();
        List::value_in(input, query) + next_integers.iter().map(|i| i.0).sum::<u32>()
    } else {
        List::value_in(input, query)
    })
}

#[test]
fn test1() {
    let (mut db, mut outside) = LoggerDatabase::open();

    let [l1, l2] = outside
        .session(&db, |session| {
            let made = List::new_in(session, 1, None).key();
            let l1 = session.detach(made);
            let l2 = List::new_in(session, 2, Some(l1));
            [l1, session.detach(l2.key())]
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                compute::in_session(session, session.attach(l2).unwrap()).unwrap()
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), 2);
    db.assert_logs(expect![[r#"
        [
            "compute(Id(1))",
            "compute(Id(0))",
        ]"#]]);

    // When we mutate `l1`, we should re-execute `compute` for `l1`,
    // but we should not have to re-execute `compute` for `l2`.
    // The only input for `compute(l1)` is the accumulated values from `l1`,
    // which have not changed.
    List::set_value(&mut outside, l1, &mut db).unwrap().to(2);
    assert_eq!(run(&mut outside, &db), 2);
    db.assert_logs(expect![[r#"
        [
            "compute(Id(1))",
            "compute(Id(0))",
        ]"#]]);
}
