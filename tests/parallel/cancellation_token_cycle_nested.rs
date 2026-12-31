// Shuttle doesn't like panics inside of its runtime.
#![cfg(not(shuttle))]

//! Test for cancellation with deeply nested cycles across multiple threads.
//!
//! These tests verify that local cancellation is disabled during cycle iteration,
//! allowing multi-threaded cycles to complete successfully before cancellation
//! can take effect.
use salsa::Database;

use crate::setup::KnobsDatabase;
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
    + salsa::Has<query_h>
{
}

crate::setup::knobs!(jars(
    query_a, query_b, query_c, query_d, query_e, query_f, query_h
));

impl Needs for Knobs {}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
struct CycleValue(u32);

const MIN: CycleValue = CycleValue(0);
const MAX: CycleValue = CycleValue(3);

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_b::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let c_value = *query_c::in_query(query)?;
    Ok(CycleValue(c_value.0 + 1).min(MAX))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    let d_value = *query_d::in_query(query)?;
    let e_value = *query_e::in_query(query)?;
    let b_value = *query_b::in_query(query)?;
    let a_value = *query_a::in_query(query)?;
    Ok(CycleValue(
        d_value.0.max(e_value.0).max(b_value.0).max(a_value.0),
    ))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_c::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_e<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_c::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn query_f<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<CycleValue, salsa::Stopped> {
    let c = *query_c::in_query(query)?;
    // this should trigger cancellation again
    *query_h::in_query(query)?;
    Ok(c)
}

#[salsa::tracked(returns(copy))]
fn query_h<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<(), salsa::Stopped> {
    let _ = query;
    Ok(())
}

fn initial(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, CycleValue>>,
) -> CycleValue {
    query.db().signal(1);
    query.db().wait_for(6);
    MIN
}

/// Test that a multi-threaded cycle completes successfully even when
/// cancellation is requested during the cycle.
///
/// This test is similar to cycle_nested_deep but adds cancellation during
/// the cycle to verify that cancellation is properly deferred.
#[test]
fn multi_threaded_cycle_completes_despite_cancellation() {
    let (db, mut db_outside) = Knobs::open();
    let db_t1 = db.clone();
    let mut db_t1_outside = db_outside.another();
    let db_t2 = db.clone();
    let mut db_t2_outside = db_outside.another();
    let db_t3 = db.clone();
    let mut db_t3_outside = db_outside.another();
    let db_t4 = db.clone();
    let mut db_t4_outside = db_outside.another();
    let db_t5 = db.clone();
    let mut db_t5_outside = db_outside.another();
    let db_signaler = db;

    let token_t1 = db_t1.cancellation_token();
    let token_t2 = db_t2.cancellation_token();
    let token_t3 = db_t3.cancellation_token();
    let token_t5 = db_t5.cancellation_token();

    // Thread 1: Runs the main cycle, will have cancellation requested during it
    let t1 = thread::spawn(move || ask_cancellable!(db_t1_outside, &db_t1, query_a));

    // Wait for t1 to start the cycle
    db_signaler.wait_for(1);

    // Spawn t2 and wait for it to block on the cycle
    db_signaler.signal_on_will_block(2);
    let t2 = thread::spawn(move || ask_cancellable!(db_t2_outside, &db_t2, query_b));
    db_signaler.wait_for(2);

    // Spawn t3 and wait for it to block on the cycle
    db_signaler.signal_on_will_block(3);
    let t3 = thread::spawn(move || ask_cancellable!(db_t3_outside, &db_t3, query_d));
    db_signaler.wait_for(3);

    // Spawn t4 - doesn't get cancelled
    db_signaler.signal_on_will_block(4);
    let t4 = thread::spawn(move || ask_cancellable!(db_t4_outside, &db_t4, query_e));
    db_signaler.wait_for(4);

    // Spawn t5 - doesn't get cancelled
    db_signaler.signal_on_will_block(5);
    let t5 = thread::spawn(move || ask_cancellable!(db_t5_outside, &db_t5, query_f));
    db_signaler.wait_for(5);

    // Request cancellation while t2 and t3 are blocked on the cycle
    // This should be deferred until after the cycle completes
    token_t1.cancel();
    token_t2.cancel();
    token_t3.cancel();
    token_t5.cancel();

    // Let t1 continue - the cycle should still complete because
    // cancellation is disabled during fixpoint iteration
    db_signaler.signal(6);

    // All threads should complete successfully
    let r_t1 = t1.join().unwrap().unwrap();
    let r_t2 = t2.join().unwrap().unwrap();
    let r_t3 = t3.join().unwrap().unwrap();
    let r_t4 = t4.join().unwrap().unwrap();

    let r_t5 = t5.join().unwrap();

    // All should get MAX because cycles defer cancellation
    assert_eq!(r_t1, MAX, "t1 should get MAX");
    assert_eq!(r_t2, MAX, "t2 should get MAX");
    assert_eq!(r_t3, MAX, "t3 should get MAX");
    assert_eq!(r_t4, MAX, "t4 should get MAX");
    assert!(
        matches!(r_t5, Err(salsa::Cancelled::Local)),
        "t5 should be cancelled as its blocked on the cycle, not participating in it and calling an uncomputed query after"
    );
}
