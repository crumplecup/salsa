// Shuttle doesn't like panics inside of its runtime.
#![cfg(not(shuttle))]

//! A nested cycle through a query that cannot recover, `query_c`, which threads ask from several ends at once: it converges
//! whichever is asked first, since a query of the cycle that can recover is entered before it.
use crate::KnobsDatabase;
use crate::process;
use crate::sync::thread;

trait Needs:
    salsa::Database
    + KnobsDatabase
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
    + salsa::Has<query_e>
{
}

crate::setup::knobs!(jars(query_a, query_b, query_c, query_d, query_e));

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

#[salsa::tracked(returns(copy))]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<CycleValue, salsa::Stopped> {
    let d_value = *query_d::in_query(query)?;

    Ok(if d_value > CycleValue(0) {
        let e_value = *query_e::in_query(query)?;
        let b_value = *query_b::in_query(query)?;
        CycleValue(d_value.0.max(e_value.0).max(b_value.0))
    } else {
        let a_value = *query_a::in_query(query)?;
        CycleValue(d_value.0.max(a_value.0))
    })
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_b::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_e<'db, 'b>(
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

/// What a thread asks, which is the value the cycle converges to.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session))
            .unwrap()
            .unwrap()
    };
}

fn run() {
    tracing::debug!("Starting new run");
    let (db_t1, mut db_t1_outside) = Knobs::open();
    let db_t2 = db_t1.clone();
    let mut db_t2_outside = db_t1_outside.another();
    let db_t3 = db_t1.clone();
    let mut db_t3_outside = db_t1_outside.another();
    let db_t4 = db_t1.clone();
    let mut db_t4_outside = db_t1_outside.another();

    let t1 = thread::spawn(move || {
        let _span = tracing::debug_span!("t1", thread_id = ?thread::current().id()).entered();
        db_t1.wait_for(1);
        ask!(db_t1_outside, &db_t1, query_a)
    });
    let t2 = thread::spawn(move || {
        let _span = tracing::debug_span!("t2", thread_id = ?thread::current().id()).entered();
        db_t2.wait_for(1);
        ask!(db_t2_outside, &db_t2, query_b)
    });
    let t3 = thread::spawn(move || {
        let _span = tracing::debug_span!("t3", thread_id = ?thread::current().id()).entered();
        db_t3.signal(2);
        ask!(db_t3_outside, &db_t3, query_d)
    });

    assert_eq!(t1.join().unwrap(), MAX);
    assert_eq!(t2.join().unwrap(), MAX);
    assert_eq!(t3.join().unwrap(), MAX);

    // And so does asking for the query that cannot recover, afterwards.
    assert_eq!(ask!(db_t4_outside, &db_t4, query_c), MAX);
}

#[test_log::test]
fn the_test() {
    // Each run is a race on a database that has not seen the others, so each is in a process of its own.
    let count = if cfg!(miri) { 1 } else { 200 };
    let runs: Vec<()> = vec![(); count];
    process::each(&process::exact(module_path!(), "the_test"), &runs, |()| {
        run()
    });
}
