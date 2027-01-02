#![cfg(feature = "accumulator")]

mod common;

use common::LogDatabase;
use salsa::{Accumulator, Branded, Query, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = LoggerDatabase>
    + LogDatabase
    + salsa::Has<List>
    + salsa::Has<Values>
    + salsa::Has<compute_single>
    + salsa::Has<compute>
{
}

common::logger_database!(jars(List, Values, compute_single, compute));

impl Needs for LoggerDatabase {}

#[salsa::input]
struct List {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    next: Option<salsa::Detached<List, LoggerDatabase>>,
}

#[salsa::accumulator]
struct Values(u32);

#[salsa::tracked(returns(copy))]
fn compute_single<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<(), salsa::Stopped> {
    Values(List::value_in(query.slotted(input), query)).accumulate_in(query);
    Ok(())
}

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

#[test]
fn shallow_verification_preserves_accumulated_values() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let (tail, head) = outside
        .session(&db, |session| {
            let made = List::new_in(session, 1, None).key();
            let tail = session.detach(made);
            let head = List::new_in(session, 10, Some(tail));
            (tail, session.detach(head.key()))
        })
        .unwrap();
    let values = |outside: &mut salsa::Outside<LoggerDatabase>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                let head = session.attach(head).unwrap();
                compute::accumulated_in::<Values, _>(session, head)
                    .unwrap()
                    .iter()
                    .map(|value| value.0)
                    .collect::<Vec<_>>()
            })
            .unwrap()
    };
    assert_eq!(values(&mut outside, &db), [10, 1]);

    List::set_value(&mut outside, head, &mut db).unwrap().to(11);
    outside
        .session(&db, |session| {
            {
                let arg = session.attach(tail).unwrap();
                compute_single::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();
    assert_eq!(values(&mut outside, &db), [11, 1]);
}
