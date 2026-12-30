#![cfg(feature = "accumulator")]

mod common;

use common::LogDatabase;
use salsa::{Accumulator, Branded, Query, Setter};

trait Needs:
    salsa::Database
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
    next: Option<List>,
}

#[salsa::accumulator]
struct Values(u32);

#[salsa::tracked(returns(copy))]
fn compute_single<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<(), salsa::Stopped> {
    Values(List::value_in(query.slotted(input), query)).accumulate_in(query);
    Ok(())
}

#[salsa::tracked(returns(copy))]
fn compute<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, List>,
) -> Result<(), salsa::Stopped> {
    compute_single::in_query(query, input)?;
    if let Some(next) = List::next_in(query.slotted(input), query) {
        compute::in_query(query, query.adopt(next).unwrap())?;
    };
    Ok(())
}

#[test]
fn shallow_verification_preserves_accumulated_values() {
    let mut db = LoggerDatabase::default();
    let (tail, head) = salsa::with_session(&db, |session| {
        let tail = session.detach(List::new_in(session, 1, None).key());
        let head = List::new_in(session, 10, Some(tail.to_db(session.db())));
        (
            tail.to_db(session.db()),
            session.detach(head.key()).to_db(session.db()),
        )
    })
    .unwrap();
    let values = |db: &LoggerDatabase| {
        salsa::with_session(db, |session| {
            let head = session.adopt(head).unwrap();
            compute::accumulated_in::<Values, _>(session, head)
                .unwrap()
                .iter()
                .map(|value| value.0)
                .collect::<Vec<_>>()
        })
        .unwrap()
    };
    assert_eq!(values(&db), [10, 1]);

    List::set_value(head, &mut db).to(11);
    salsa::with_session(&db, |session| {
        compute_single::in_session(session, session.adopt(tail).unwrap()).unwrap();
    })
    .unwrap();
    assert_eq!(values(&db), [11, 1]);
}
