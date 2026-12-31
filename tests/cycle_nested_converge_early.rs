//! A nested cycle where the inner cycle (`query_b`) stops depending on the outer cycle (`query_a`) after one iteration.

use common::LogDatabase;
use expect_test::expect;

mod common;

trait Needs:
    salsa::Database
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
{
}

common::execute_validate_logger_database!(jars(query_a, query_b, query_c, query_d));

impl Needs for ExecuteValidateLoggerDatabase {}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
struct CycleValue(u32);

impl std::ops::Add for CycleValue {
    type Output = Self;

    fn add(self, other: CycleValue) -> CycleValue {
        CycleValue(self.0 + other.0)
    }
}

const MIN: CycleValue = CycleValue(0);
const MAX: CycleValue = CycleValue(3);

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let b = *query_b::in_query(query)?;
    let c = *query_d::in_query(query)?;

    Ok((b + c).min(MAX))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let c_value = *query_c::in_query(query)?;

    Ok(if c_value == CycleValue(0) {
        *query_a::in_query(query)? + CycleValue(1)
    } else {
        c_value
    })
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let b_value = *query_b::in_query(query)?;

    Ok(if b_value == CycleValue(0) {
        *query_d::in_query(query)?
    } else {
        b_value
    })
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let a_value = *query_a::in_query(query)?;

    Ok(if a_value == CycleValue(0) {
        *query_c::in_query(query)?
    } else {
        a_value
    })
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, CycleValue>>,
) -> CycleValue {
    MIN
}

#[test]
fn the_test() {
    let (db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let result = outside
        .session(&db, |session| query_a::in_session(session).unwrap())
        .unwrap();

    assert_eq!(result, MAX);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: query_a(Id(0)) })",
            "salsa_event(WillExecute { database_key: query_b(Id(80)) })",
            "salsa_event(WillExecute { database_key: query_c(Id(100)) })",
            "salsa_event(WillExecute { database_key: query_d(Id(180)) })",
            "salsa_event(WillIterateCycle { database_key: query_a(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: query_b(Id(80)) })",
            "salsa_event(WillExecute { database_key: query_c(Id(100)) })",
            "salsa_event(DidFinalizeCycle { database_key: query_b(Id(80)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: query_d(Id(180)) })",
            "salsa_event(WillIterateCycle { database_key: query_a(Id(0)), iteration: 2 })",
            "salsa_event(WillExecute { database_key: query_d(Id(180)) })",
            "salsa_event(WillIterateCycle { database_key: query_a(Id(0)), iteration: 3 })",
            "salsa_event(WillExecute { database_key: query_d(Id(180)) })",
            "salsa_event(DidFinalizeCycle { database_key: query_a(Id(0)), iteration: 3 })",
        ]"#]]);
}
