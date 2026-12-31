// Shuttle doesn't like panics inside of its runtime.
#![cfg(not(shuttle))]

//! A pending write must not leave reusable provisional memos behind.
//!
//! `cycle_a` and `cycle_b` establish a fixpoint cycle. The test interrupts that cycle
//! with an explicit cancellation that does not advance the revision. The retry must start from a
//! fresh cycle initial value.

use salsa::{Cancelled, Database};

use crate::setup::KnobsDatabase;
use crate::sync::thread;

trait Needs:
    salsa::Database
    + KnobsDatabase
    + salsa::Has<Input>
    + salsa::Has<cycle_a>
    + salsa::Has<cycle_b>
    + salsa::Has<cancellation_point>
{
}

crate::setup::knobs!(jars(Input, cycle_a, cycle_b, cancellation_point));

impl Needs for Knobs {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_fn = cycle_fn, cycle_initial = cycle_initial)]
fn cycle_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = *cycle_b::in_query(query, input)?;

    query.db().signal(1);
    query.db().wait_for(2);
    cancellation_point::in_query(query, input)?;

    Ok(value)
}

#[salsa::tracked(returns(copy), cycle_fn = cycle_fn, cycle_initial = cycle_initial)]
fn cycle_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = *cycle_a::in_query(query, input)?;
    Ok(value
        .saturating_add(1)
        .min(Input::value_in(query.slotted(input), query)))
}

#[salsa::tracked]
fn cancellation_point<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<(), salsa::Stopped> {
    Input::value_in(query.slotted(input), query);
    Ok(())
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
    _input: Input,
) -> u32 {
    0
}

fn cycle_fn(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    _last_provisional_value: salsa::Provisional<'_, u32>,
    value: u32,
    _input: Input,
) -> u32 {
    value
}

#[test]
fn same_revision_cancellation_leaves_fixpoint_cycle_reusable() {
    let (db, mut db_outside) = Knobs::open();
    let db_writer = db.clone();
    let mut db_writer_outside = db_outside.another();
    let db_t1 = db.clone();
    let mut db_t1_outside = db_outside.another();
    let db_waiter = db.clone();
    let _db_waiter_outside = db_outside.another();
    let input = make!(db_outside, &db, Input, 3);

    db.signal_on_did_cancel(2);
    drop(db);

    let t1 = thread::spawn(move || ask_cancellable!(db_t1_outside, &db_t1, cycle_a, input));

    db_waiter.wait_for(1);
    drop(db_waiter);

    let t2 = thread::spawn({
        let mut db_writer = db_writer;
        move || {
            db_writer.trigger_cancellation(&mut db_writer_outside);
            db_writer
        }
    });

    assert!(matches!(t1.join().unwrap(), Err(Cancelled::PendingWrite)));

    let db_after = t2.join().unwrap();

    assert_eq!(ask!(db_outside, &db_after, cycle_a, input), 3);
}
