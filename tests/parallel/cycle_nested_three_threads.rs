//! Test a nested-cycle scenario across three threads:
//!
//! ```text
//! Thread T1          Thread T2         Thread T3
//! ---------          ---------         ---------
//!    |                  |                  |
//!    v                  |                  |
//! query_a()             |                  |
//!  ^  |                 v                  |
//!  |  +------------> query_b()             |
//!  |                  ^   |                v
//!  |                  |   +------------> query_c()
//!  |                  |                    |
//!  +------------------+--------------------+
//!
//! ```
use crate::KnobsDatabase;
use crate::sync::thread;

trait Needs:
    salsa::Database + KnobsDatabase + salsa::Has<query_a> + salsa::Has<query_b> + salsa::Has<query_c>
{
}

crate::setup::knobs!(jars(query_a, query_b, query_c));

impl Needs for Knobs {}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
struct CycleValue(u32);

const MIN: CycleValue = CycleValue(0);
const MAX: CycleValue = CycleValue(3);

// Signal 1: T1 has entered `query_a`
// Signal 2: T2 has entered `query_b`
// Signal 3: T3 has entered `query_c`

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    query.db().signal(1);
    query.db().wait_for(3);

    Ok(*query_b::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    query.db().wait_for(1);
    query.db().signal(2);
    query.db().wait_for(3);

    let c_value = *query_c::in_query(query)?;
    Ok(CycleValue(c_value.0 + 1).min(MAX))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    query.db().wait_for(2);
    query.db().signal(3);

    let a_value = *query_a::in_query(query)?;
    let b_value = *query_b::in_query(query)?;
    Ok(CycleValue(a_value.0.max(b_value.0)))
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, CycleValue>>,
) -> CycleValue {
    MIN
}

#[test_log::test]
fn the_test() {
    crate::sync::check(|| {
        let (db_t1, mut db_t1_outside) = Knobs::open();
        let db_t2 = db_t1.clone();
        let mut db_t2_outside = db_t1_outside.another();
        let db_t3 = db_t1.clone();
        let mut db_t3_outside = db_t1_outside.another();

        let t1 = thread::spawn(move || {
            let _span = tracing::info_span!("t1", thread_id = ?thread::current().id()).entered();
            ask!(db_t1_outside, &db_t1, query_a)
        });
        let t2 = thread::spawn(move || {
            let _span = tracing::info_span!("t2", thread_id = ?thread::current().id()).entered();
            ask!(db_t2_outside, &db_t2, query_b)
        });
        let t3 = thread::spawn(move || {
            let _span = tracing::info_span!("t3", thread_id = ?thread::current().id()).entered();
            ask!(db_t3_outside, &db_t3, query_c)
        });

        let r_t1 = t1.join().unwrap();
        let r_t2 = t2.join().unwrap();
        let r_t3 = t3.join().unwrap();

        assert_eq!((r_t1, r_t2, r_t3), (MAX, MAX, MAX));
    });
}
