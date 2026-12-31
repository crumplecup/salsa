// Shuttle doesn't like panics inside of its runtime.
#![cfg(not(shuttle))]

//! Test for panic in cycle recovery function, in cross-thread cycle.
use crate::setup::KnobsDatabase;

trait Needs: salsa::Database + KnobsDatabase + salsa::Has<query_a> + salsa::Has<query_b> {}

crate::setup::knobs!(jars(query_a, query_b));

impl Needs for Knobs {}

#[salsa::tracked(returns(copy), cycle_fn=cycle_fn, cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    query.db().signal(1);
    query.db().wait_for(2);
    Ok(*query_b::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_fn=cycle_fn, cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    query.db().wait_for(1);
    query.db().signal(2);
    Ok(*query_a::in_query(query)? + 1)
}

fn cycle_fn(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, u32>,
    _value: u32,
) -> u32 {
    panic!("cancel!")
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
) -> u32 {
    0
}

#[test]
fn execute() {
    let (db, mut db_outside) = Knobs::open();

    let db_t1 = db.clone();
    let mut db_t1_outside = db_outside.another();
    let t1 = std::thread::spawn(move || ask!(db_t1_outside, &db_t1, query_a));

    let db_t2 = db.clone();
    let mut db_t2_outside = db_outside.another();
    let t2 = std::thread::spawn(move || ask!(db_t2_outside, &db_t2, query_b));

    // The main thing here is that we don't deadlock.
    let (r1, r2) = (t1.join(), t2.join());
    assert!(r1.is_err());
    assert!(r2.is_err());
}
