#![cfg(feature = "accumulator")]

//! Demonstrates the workaround of wrapping calls to
//! `accumulated` in a tracked function to get better
//! reuse.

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
    + salsa::Has<accumulated>
{
}

common::logger_database!(jars(List, Integers, compute, accumulated));

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct List {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    next: Option<salsa::Detached<List, LoggerDatabase>>,
}

#[salsa::accumulator]
#[derive(Copy, Clone, Debug)]
struct Integers(u32);

#[salsa::tracked(returns(copy))]
fn compute<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<u32, salsa::Stopped> {
    let input = query.slotted(input);
    query.db().push_log(format!("compute({:?})", input.id()));

    // always pushes 0
    Integers(0).accumulate_in(query);

    // return value changes
    Ok(if let Some(next) = List::next_in(input, query) {
        let next_integers = {
            let arg = query.attach(next).unwrap();
            accumulated::in_query(query, arg)
        }?;
        List::value_in(input, query) + next_integers.iter().sum::<u32>()
    } else {
        List::value_in(input, query)
    })
}

#[salsa::tracked(returns(ref))]
fn accumulated<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<Vec<u32>, salsa::Stopped> {
    query
        .db()
        .push_log(format!("accumulated({:?})", input.id()));
    Ok(compute::accumulated_in::<Integers, _>(query, input)
        .unwrap()
        .into_iter()
        .map(|a| a.0)
        .collect())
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
                {
                    let arg = session.attach(l2).unwrap();
                    compute::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), 2);
    db.assert_logs(expect![[r#"
        [
            "compute(Id(1))",
            "accumulated(Id(0))",
            "compute(Id(0))",
        ]"#]]);

    // When we mutate `l1`, we should re-execute `compute` for `l1`,
    // and we re-execute accumulated for `l1`, but we do NOT re-execute
    // `compute` for `l2`.
    List::set_value(&mut outside, l1, &mut db).unwrap().to(2);
    assert_eq!(run(&mut outside, &db), 2);
    db.assert_logs(expect![[r#"
        [
            "accumulated(Id(0))",
            "compute(Id(0))",
        ]"#]]);
}
