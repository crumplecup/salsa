#![cfg(feature = "salsa_unstable")]

//! Tests for the SIEVE eviction policy.

mod common;
use common::LogDatabase;

use salsa::Database as _;
use test_log::test;

trait Needs: salsa::Database + LogDatabase + salsa::Has<MyInput> + salsa::Has<read> {}

common::logger_database!(jars(MyInput, read));

impl Needs for LoggerDatabase {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy), eviction(policy = sieve, capacity = 2))]
fn read<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    this: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(this), query);
    query.db().push_log(format!("read({field})"));
    Ok(field)
}

fn new_inputs(db: &LoggerDatabase) -> [MyInput; 3] {
    salsa::with_session(db, |session| {
        [0, 1, 2].map(|field| {
            session
                .detach(MyInput::new_in(session, field).key())
                .to_db(db)
        })
    })
    .unwrap()
}

fn read_of(db: &LoggerDatabase, input: MyInput) -> u32 {
    salsa::with_session(db, |session| {
        read::in_session(session, session.adopt(input).unwrap()).unwrap()
    })
    .unwrap()
}

#[test]
fn sieve_wraps_to_the_oldest_visited_entry() {
    let mut db = LoggerDatabase::default();
    let [a, b, c] = new_inputs(&db);

    read_of(&db, a);
    read_of(&db, b);
    read_of(&db, b);
    read_of(&db, a);
    read_of(&db, c);
    db.assert_logs_len(3);

    // Both entries get a second chance. The hand wraps to A before C joins the queue.
    db.trigger_eviction();
    read_of(&db, b);
    db.assert_logs_len(0);
    read_of(&db, a);
    db.assert_logs_len(1);
}

#[test]
fn sieve_skips_stale_pending_evictions() {
    let mut db = LoggerDatabase::default();
    let [a, b, c] = new_inputs(&db);

    read_of(&db, a);
    read_of(&db, b);
    read_of(&db, c);

    // C displaced A. Reading A before the sweep re-admits it and displaces B.
    read_of(&db, a);
    db.assert_logs_len(3);

    db.synthetic_write(salsa::Durability::HIGH);
    read_of(&db, a);
    db.assert_logs_len(0);
    read_of(&db, b);
    db.assert_logs_len(1);
}
