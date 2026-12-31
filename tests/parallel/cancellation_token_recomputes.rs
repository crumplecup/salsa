// Shuttle doesn't like panics inside of its runtime.
#![cfg(not(shuttle))]

//! Test for cancellation when another query is blocked on the cancelled thread.
use salsa::{Cancelled, Database};

use crate::setup::KnobsDatabase;

trait Needs:
    salsa::Database + KnobsDatabase + salsa::Has<query_a> + salsa::Has<query_b> + salsa::Has<query_c>
{
}

crate::setup::knobs!(jars(query_a, query_b, query_c));

impl Needs for Knobs {}

#[salsa::tracked(returns(copy))]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query_b::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().signal(1);
    query.db().wait_for(3);
    Ok(*query_c::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn query_c<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(1)
}

#[test]
fn execute() {
    let (db, mut db_outside) = Knobs::open();
    let db2 = db.clone();
    let mut db2_outside = db_outside.another();
    let db_signaler = db.clone();
    let _db_signaler_outside = db_outside.another();
    let token = db.cancellation_token();

    let t1 = std::thread::spawn(move || ask_cancellable!(db_outside, &db, query_a));
    db_signaler.wait_for(1);
    db2.signal_on_will_block(2);
    let t2 = std::thread::spawn(move || ask_cancellable!(db2_outside, &db2, query_a));
    db_signaler.wait_for(2);
    token.cancel();
    db_signaler.signal(3);
    let (r1, r2) = (t1.join(), t2.join());
    let r1 = r1.unwrap();
    assert!(matches!(r1, Err(Cancelled::Local)), "{r1:?}");
    assert_eq!(r2.unwrap().unwrap(), 1);
}
