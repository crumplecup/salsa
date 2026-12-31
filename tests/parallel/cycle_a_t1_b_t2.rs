//! Test a specific cycle scenario:
//!
//! ```text
//! Thread T1          Thread T2
//! ---------          ---------
//!    |                  |
//!    v                  |
//! query_a()             |
//!  ^  |                 v
//!  |  +------------> query_b()
//!  |                    |
//!  +--------------------+
//! ```

use crate::KnobsDatabase;
use crate::sync::thread;

trait Needs: salsa::Database + KnobsDatabase + salsa::Has<query_a> + salsa::Has<query_b> {}

crate::setup::knobs!(jars(query_a, query_b));

impl Needs for Knobs {}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
struct CycleValue(u32);

const MIN: CycleValue = CycleValue(0);
const MAX: CycleValue = CycleValue(3);

// Signal 1: T1 has entered `query_a`
// Signal 2: T2 has entered `query_b`

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    query.db().signal(1);

    // Wait for Thread T2 to enter `query_b` before we continue.
    query.db().wait_for(2);

    Ok(*query_b::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    // Wait for Thread T1 to enter `query_a` before we continue.
    query.db().wait_for(1);

    query.db().signal(2);

    let a_value = *query_a::in_query(query)?;
    Ok(CycleValue(a_value.0 + 1).min(MAX))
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
        tracing::debug!("Starting new run");
        let (db_t1, mut db_t1_outside) = Knobs::open();
        let db_t2 = db_t1.clone();
        let mut db_t2_outside = db_t1_outside.another();

        let t1 = thread::spawn(move || {
            let _span = tracing::debug_span!("t1", thread_id = ?thread::current().id()).entered();
            ask!(db_t1_outside, &db_t1, query_a)
        });
        let t2 = thread::spawn(move || {
            let _span = tracing::debug_span!("t2", thread_id = ?thread::current().id()).entered();
            ask!(db_t2_outside, &db_t2, query_b)
        });

        let (r_t1, r_t2) = (t1.join().unwrap(), t2.join().unwrap());

        assert_eq!((r_t1, r_t2), (MAX, MAX));
    });
}
