//! Test for iteration count mismatch bug where cycle heads have different iteration counts
//!
//! This test aims to reproduce the scenario where:
//! 1. A memo has multiple cycle heads with different iteration counts
//! 2. When validating, iteration counts mismatch causes re-execution
//! 3. After re-execution, the memo still has the same mismatched iteration counts

use crate::KnobsDatabase;
use crate::sync::thread;

trait Needs:
    salsa::Database
    + KnobsDatabase
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
    + salsa::Has<query_e>
    + salsa::Has<query_f>
{
}

crate::setup::knobs!(jars(query_a, query_b, query_c, query_d, query_e, query_f));

impl Needs for Knobs {}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
struct CycleValue(u32);

const MIN: CycleValue = CycleValue(0);
const MAX: CycleValue = CycleValue(5);

// Query A: First cycle head - will iterate multiple times
#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let b = *query_b::in_query(query)?;
    Ok(CycleValue(b.0 + 1).min(MAX))
}

// Query B: Depends on C and D, creating complex dependencies
#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let c = *query_c::in_query(query)?;
    let d = *query_d::in_query(query)?;
    Ok(CycleValue(c.0.max(d.0) + 1).min(MAX))
}

// Query C: Creates a cycle back to A
#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let a = *query_a::in_query(query)?;
    // Also depends on E to create more complex cycle structure
    let e = *query_e::in_query(query)?;
    Ok(CycleValue(a.0.max(e.0)))
}

// Query D: Part of a separate cycle with E
#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let e = *query_e::in_query(query)?;
    Ok(CycleValue(e.0 + 1).min(MAX))
}

// Query E: Depends back on D and F
#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_e<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let d = *query_d::in_query(query)?;
    let f = *query_f::in_query(query)?;
    Ok(CycleValue(d.0.max(f.0) + 1).min(MAX))
}

// Query F: Creates another cycle that might have different iteration count
#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_f<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    // Create a cycle that depends on earlier queries
    let b = *query_b::in_query(query)?;
    let e = *query_e::in_query(query)?;
    Ok(CycleValue(b.0.max(e.0)))
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, CycleValue>>,
) -> CycleValue {
    MIN
}

#[test_log::test]
fn test_iteration_mismatch() {
    crate::sync::check(|| {
        tracing::debug!("Starting new run");
        let (db_t1, mut db_t1_outside) = Knobs::open();
        let db_t2 = db_t1.clone();
        let mut db_t2_outside = db_t1_outside.another();
        let db_t3 = db_t1.clone();
        let mut db_t3_outside = db_t1_outside.another();
        let db_t4 = db_t1.clone();
        let mut db_t4_outside = db_t1_outside.another();

        // Thread 1: Starts with query_a - main cycle head
        let t1 = thread::spawn(move || {
            let _span = tracing::debug_span!("t1", thread_id = ?thread::current().id()).entered();
            ask!(db_t1_outside, &db_t1, query_a)
        });

        // Thread 2: Starts with query_d - separate cycle that will have different iteration
        let t2 = thread::spawn(move || {
            let _span = tracing::debug_span!("t2", thread_id = ?thread::current().id()).entered();
            ask!(db_t2_outside, &db_t2, query_d)
        });

        // Thread 3: Starts with query_f after others have started
        let t3 = thread::spawn(move || {
            let _span = tracing::debug_span!("t3", thread_id = ?thread::current().id()).entered();
            ask!(db_t3_outside, &db_t3, query_f)
        });

        // Thread 4: Queries b which depends on multiple cycles
        let t4 = thread::spawn(move || {
            let _span = tracing::debug_span!("t4", thread_id = ?thread::current().id()).entered();
            ask!(db_t4_outside, &db_t4, query_b)
        });

        let r_t1 = t1.join().unwrap();
        let r_t2 = t2.join().unwrap();
        let r_t3 = t3.join().unwrap();
        let r_t4 = t4.join().unwrap();

        // All queries should converge to the same value
        assert_eq!(r_t1, r_t2);
        assert_eq!(r_t2, r_t3);
        assert_eq!(r_t3, r_t4);

        // They should have computed a non-initial value
        assert!(r_t1.0 > MIN.0);
    });
}
