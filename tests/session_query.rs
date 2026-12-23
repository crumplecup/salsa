//! A query that makes a tracked struct gives back what names it with no borrow, and what it was given
//! is the proof that a query is running.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Detached, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Node<'static>>
    + salsa::Has<make_node>
    + salsa::Has<read_node>
    + salsa::Has<read_node_held>
    + salsa::Has<make_node_if_even>
    + salsa::Has<read_node_if_even>
{
}

#[salsa::db(jars(Cell, Node<'static>, make_node, read_node, read_node_held, make_node_if_even, read_node_if_even))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

static MADE: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

/// What rust-analyzer does with a lifetime-erased id: makes the struct and keeps the name of it as data.
#[salsa::tracked(returns(copy))]
fn make_node(db: &impl Needs, cell: Cell) -> Detached<Node<'static>, _> {
    salsa::with_query(db, |query| {
        MADE.fetch_add(1, Ordering::SeqCst);
        let node = Node::new_in(query, *cell.value(db) + 100);
        // It is read in the query that made it, from the slot that was kept.
        assert_eq!(
            *Node::weight_in(node.slotted(), query),
            *cell.value(db) + 100
        );
        query.detach(node.key())
    })
    .unwrap()
}

/// A query that finds it again, for the database it is running with, and reads it.
#[salsa::tracked(returns(copy))]
fn read_node(db: &impl Needs, cell: Cell) -> u32 {
    let handle = make_node(db, cell);
    *handle.to_db(db).weight(db)
}

/// The same, with the handle left in the value that was read: what proves it live is that the query read it, and nothing is looked for.
#[salsa::tracked(returns(copy))]
fn read_node_held(db: &impl Needs, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        let held = make_node::in_query(query, key);
        let node = query.open::<Node<'_>>(held);
        *Node::weight_in(query.slotted(node), query)
    })
    .unwrap()
}

/// Makes the struct only while the cell is even: what it gives back is the handle, or nothing.
#[salsa::tracked(returns(copy))]
fn make_node_if_even(db: &impl Needs, cell: Cell) -> Option<Detached<Node<'static>, _>> {
    salsa::with_query(db, |query| {
        (*cell.value(db)).is_multiple_of(2).then(|| {
            let node = Node::new_in(query, *cell.value(db));
            query.detach(node.key())
        })
    })
    .unwrap()
}

/// Opens the handle in what it read, with no check, whenever there is one.
#[salsa::tracked(returns(copy))]
fn read_node_if_even(db: &impl Needs, cell: Cell) -> Option<u32> {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        let held = make_node_if_even::in_query(query, key);
        let held = held.some()?;
        let node = query.open::<Node<'_>>(held);
        Some(*Node::weight_in(query.slotted(node), query))
    })
    .unwrap()
}

/// What is read is never a struct that its maker stopped making: the maker's output changed, so the reader ran again.
#[test]
fn a_struct_that_its_maker_stopped_making_is_not_opened_by_what_read_it() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 2);
    assert_eq!(read_node_if_even(&db, cell), Some(2));
    for value in [3, 4, 5, 6, 8, 9] {
        cell.set_value(&mut db).to(value);
        let expected = u32::is_multiple_of(value, 2).then_some(value);
        assert_eq!(read_node_if_even(&db, cell), expected, "{value}");
    }
}

#[test]
fn a_handle_in_a_value_that_the_query_read_is_opened_with_no_check() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 5);
    assert_eq!(read_node_held(&db, cell), 105);
    cell.set_value(&mut db).to(8);
    assert_eq!(read_node_held(&db, cell), 108);
}

#[test]
fn a_query_makes_a_struct_and_gives_back_a_handle_that_is_found_again() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    let handle = make_node(&db, cell);

    // Found again with no session and no query, as the handle is data.
    let dyn_db = &db;
    assert_eq!(*handle.to_db(dyn_db).weight(dyn_db), 105);

    // And in a session, where it is a key.
    let got = salsa::with_session(dyn_db, |session| {
        let slot = session.slotted(session.attach::<Node<'_>>(handle).unwrap());
        *Node::weight_in(slot, session)
    })
    .unwrap();
    assert_eq!(got, 105);
}

#[test]
fn a_query_that_reads_what_another_made_is_run_again_when_its_input_changes() {
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 5);
    MADE.store(0, Ordering::SeqCst);
    assert_eq!(read_node(&db, cell), 105);
    assert_eq!(read_node(&db, cell), 105);
    assert_eq!(MADE.load(Ordering::SeqCst), 1, "the second read is cached");

    cell.set_value(&mut db).to(7);
    assert_eq!(read_node(&db, cell), 107);
    assert_eq!(MADE.load(Ordering::SeqCst), 2);
}

#[test]
fn a_query_is_not_what_a_plain_call_has() {
    let db = TestDb::default();
    assert_eq!(
        salsa::with_query(&db, |_query| ()),
        Err(salsa::NoQueryRunning)
    );
}
