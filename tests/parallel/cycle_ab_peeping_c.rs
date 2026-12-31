//! Test a specific cycle scenario:
//!
//! Thread T1 calls A which calls B which calls A.
//!
//! Thread T2 calls C which calls B.
//!
//! The trick is that the call from Thread T2 comes before B has reached a fixed point.
//! We want to be sure that C sees the final value (and blocks until it is complete).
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
const MID: CycleValue = CycleValue(5);
const MAX: CycleValue = CycleValue(10);

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let b_value = *query_b::in_query(query)?;

    // When we reach the mid point, signal stage 1 (unblocking T2)
    // and then wait for T2 to signal stage 2.
    if b_value == MID {
        query.db().signal(1);
        query.db().wait_for(2);
    }

    Ok(b_value)
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, CycleValue>>,
) -> CycleValue {
    MIN
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let a_value = *query_a::in_query(query)?;

    Ok(CycleValue(a_value.0 + 1).min(MAX))
}

#[salsa::tracked(returns(copy))]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<CycleValue, salsa::Stopped> {
    // Wait until T1 has reached MID then execute `query_b`.
    // This should block and (due to the configuration on our database) signal stage 2.
    query.db().wait_for(1);

    Ok(*query_b::in_query(query)?)
}

#[test_log::test]
fn the_test() {
    crate::sync::check(|| {
        let (db_t1, mut db_t1_outside) = Knobs::open();

        let db_t2 = db_t1.clone();
        let mut db_t2_outside = db_t1_outside.another();
        db_t2.signal_on_will_block(2);

        let t1 = thread::spawn(move || {
            let _span = tracing::debug_span!("t1", thread_id = ?thread::current().id()).entered();
            ask!(db_t1_outside, &db_t1, query_a)
        });
        let t2 = thread::spawn(move || {
            let _span = tracing::debug_span!("t2", thread_id = ?thread::current().id()).entered();

            ask!(db_t2_outside, &db_t2, query_c)
        });

        let (r_t1, r_t2) = (t1.join().unwrap(), t2.join().unwrap());

        assert_eq!((r_t1, r_t2), (MAX, MAX));
    });
}
