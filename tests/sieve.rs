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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    this: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(this), query);
    query.db().push_log(format!("read({field})"));
    Ok(field)
}

fn new_inputs(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
) -> [salsa::Detached<MyInput, LoggerDatabase>; 3] {
    outside
        .session(db, |session| {
            [0, 1, 2].map(|field| {
                let made = MyInput::new_in(session, field).key();
                session.detach(made)
            })
        })
        .unwrap()
}

fn read_of(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<MyInput, LoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            read::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn sieve_wraps_to_the_oldest_visited_entry() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let [a, b, c] = new_inputs(&mut outside, &db);

    read_of(&mut outside, &db, a);
    read_of(&mut outside, &db, b);
    read_of(&mut outside, &db, b);
    read_of(&mut outside, &db, a);
    read_of(&mut outside, &db, c);
    db.assert_logs_len(3);

    // Both entries get a second chance. The hand wraps to A before C joins the queue.
    db.trigger_eviction(&mut outside);
    read_of(&mut outside, &db, b);
    db.assert_logs_len(0);
    read_of(&mut outside, &db, a);
    db.assert_logs_len(1);
}

#[test]
fn sieve_skips_stale_pending_evictions() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let [a, b, c] = new_inputs(&mut outside, &db);

    read_of(&mut outside, &db, a);
    read_of(&mut outside, &db, b);
    read_of(&mut outside, &db, c);

    // C displaced A. Reading A before the sweep re-admits it and displaces B.
    read_of(&mut outside, &db, a);
    db.assert_logs_len(3);

    db.synthetic_write(&mut outside, salsa::Changeable::HIGH);
    read_of(&mut outside, &db, a);
    db.assert_logs_len(0);
    read_of(&mut outside, &db, b);
    db.assert_logs_len(1);
}
