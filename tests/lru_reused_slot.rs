#![cfg(feature = "salsa_unstable")]

//! A tracked struct slot that is freed and reused gets a new `Id` generation. The LRU must
//! track the slot, otherwise the stale entry evicts the memo of the slot's new, live occupant.

mod common;
use common::LogDatabase;

use salsa::{Database as _, Setter as _};
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = LoggerDatabase>
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<Node<'static>>
    + salsa::Has<make>
    + salsa::Has<eval>
{
}

common::logger_database!(jars(MyInput, Node<'static>, make, eval));

impl Needs for LoggerDatabase {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
struct Node<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<Node<'static>, LoggerDatabase>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = Node::new_in(query, field).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy), lru = 2)]
fn eval<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<u32, salsa::Stopped> {
    let value = Node::value_in(query.slotted(node), query);
    query.db().push_log(format!("eval({value})"));
    Ok(value)
}

/// What `eval` gives for the node that `make` gives for the input.
fn run(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<MyInput, LoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            let node = make::in_session(session, session.attach(input).unwrap()).unwrap();
            eval::in_session(session, session.attach::<Node<'static>>(node).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn lru_does_not_evict_live_value_through_stale_generation() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 1).key();
            session.detach(made)
        })
        .unwrap();

    // Each change replaces the node; the third reuses the first node's slot.
    for value in 1..=3 {
        MyInput::set_field(&mut outside, input, &mut db)
            .unwrap()
            .to(value);
        assert_eq!(run(&mut outside, &db, input), value);
    }
    db.clear_logs();

    // Only one node is live and the capacity is two, so nothing may be evicted.
    db.trigger_eviction(&mut outside);
    assert_eq!(run(&mut outside, &db, input), 3);
    db.assert_logs_len(0);
}
