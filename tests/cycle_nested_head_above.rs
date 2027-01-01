//! Queries that recover from cycles, nested in the cycle of an outer head, that do not make a cycle of their own in a later lap of it.
//!
//! The memo of an earlier lap is in the round of `a` when `b` and `d` run again, and it is what the lap starts from. It does not say that
//! the lap made a cycle: a query is the head of a cycle when what a read of it was given is read again in the lap, or, when it started from
//! none, when a reader put its starting value in its own round. Here nothing does either, so each is driven by `a` alone, a member of the
//! cycle of `a`, which finishes it, and none goes round a lap of its own.
//!
//! - `b` makes a cycle with `c` only in the first lap of `a`. Its memo in the round above names `b`, as a head that completed, so a read of
//!   `b` would be given it as the head that is running, and none reads it: `c` is not asked.
//! - `d` is a member of the cycle of `a` in every lap. Its memo in the round above names `a` and not `d`, so nothing is given it as the
//!   head that is running, and `d` starts from none, though a round above holds a memo of it.

use common::LogDatabase;
use expect_test::expect;

mod common;

trait Needs: salsa::Database + salsa::Has<a> + salsa::Has<b> + salsa::Has<c> + salsa::Has<d> {}

common::execute_validate_logger_database!(jars(a, b, c, d));

impl Needs for ExecuteValidateLoggerDatabase {}

/// The outer head: one more than `b` or `d`, up to 2, so that it goes round while they grow and then agrees with itself.
#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    let from_b = *b::in_query(query)?;
    let from_d = *d::in_query(query)?;
    Ok((from_b.max(from_d) + 1).min(2))
}

/// The inner head: a cycle with `c` while `a` is at its first value, and a member of the cycle of `a` after.
#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    let from_a = *a::in_query(query)?;
    Ok(if from_a == 0 {
        *c::in_query(query)?
    } else {
        from_a
    })
}

/// A member of the cycle of `a` in every lap: it reads `a`, and nothing reads it but `a`.
#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    Ok(*a::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    Ok(*b::in_query(query)?)
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _previous: Option<salsa::Provisional<'_, u8>>,
) -> u8 {
    0
}

#[test]
fn a_lap_that_does_not_read_the_head_does_not_make_it_one() {
    let (db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let result = outside
        .session(&db, |session| a::in_session(session).unwrap())
        .unwrap();

    assert_eq!(result, 2);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: a(Id(0)) })",
            "salsa_event(WillExecute { database_key: b(Id(80)) })",
            "salsa_event(WillExecute { database_key: c(Id(100)) })",
            "salsa_event(WillExecute { database_key: d(Id(180)) })",
            "salsa_event(WillIterateCycle { database_key: a(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: b(Id(80)) })",
            "salsa_event(WillExecute { database_key: d(Id(180)) })",
            "salsa_event(WillIterateCycle { database_key: a(Id(0)), iteration: 2 })",
            "salsa_event(WillExecute { database_key: b(Id(80)) })",
            "salsa_event(WillExecute { database_key: d(Id(180)) })",
            "salsa_event(DidFinalizeCycle { database_key: a(Id(0)), iteration: 2 })",
        ]"#]]);
}
