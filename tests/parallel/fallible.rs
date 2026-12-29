// Shuttle doesn't like panics inside of its runtime.
#![cfg(not(shuttle))]

//! A thread that waits on a query that panics is given the failure: it is not unwound, and it runs nothing.
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::setup::KnobsDatabase;

trait Needs: salsa::Database + KnobsDatabase + salsa::Has<slow_to_fail> {}

crate::setup::knobs!(jars(slow_to_fail));

impl Needs for Knobs {}

static RUNS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(clone))]
fn slow_to_fail<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> Result<u32, salsa::Failed> {
    RUNS.fetch_add(1, Ordering::SeqCst);
    // It holds the claim now, and fails only once the other thread is about to block on it.
    query.db().signal(1);
    query.db().wait_for(2);
    panic!("no answer")
}

#[test]
fn a_waiter_is_given_the_failure() {
    let db = Knobs::default();

    let db_t1 = db.clone();
    let db_t2 = db.clone();
    db_t2.signal_on_will_block(2);

    let ask =
        |db: &Knobs| salsa::with_session(db, |session| slow_to_fail::in_session(session)).unwrap();
    let t1 = std::thread::spawn(move || ask(&db_t1));
    let t2 = std::thread::spawn(move || {
        db_t2.wait_for(1);
        ask(&db_t2)
    });

    let first = t1.join().expect("the thread that ran it is not unwound");
    let waiter = t2.join().expect("the thread that waited is not unwound");
    assert_eq!(first.as_ref().unwrap_err().message(), "no answer");
    assert_eq!(waiter, first);
    assert_eq!(RUNS.load(Ordering::SeqCst), 1);
}
