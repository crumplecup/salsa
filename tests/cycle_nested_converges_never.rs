//! A nested cycle where the inner cycle (`query_c`) never converges but `query_a` only depends on it in the first iteration.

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

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let b = *query_b::in_query(query)?;

    tracing::info!("query_b: {b:?}");
    Ok(if b < CycleValue(1) {
        *query_c::in_query(query)?
    } else {
        b
    })
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_a::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let a_value = *query_a::in_query(query)?;
    let d_value = *query_d::in_query(query)?;

    Ok(a_value + d_value + CycleValue(1))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_c::in_query(query)?)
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

    assert_eq!(result, CycleValue(1));

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: query_a(Id(0)) })",
            "salsa_event(WillExecute { database_key: query_b(Id(80)) })",
            "salsa_event(WillExecute { database_key: query_c(Id(100)) })",
            "salsa_event(WillExecute { database_key: query_d(Id(180)) })",
            "salsa_event(WillIterateCycle { database_key: query_a(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: query_b(Id(80)) })",
            "salsa_event(DidFinalizeCycle { database_key: query_a(Id(0)), iteration: 1 })",
        ]"#]]);
}
