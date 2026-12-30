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

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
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

/// A new cell, as the database holds it.
fn cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            session.detach(Cell::new_in(session, value).key())
        })
        .unwrap()
}

/// What rust-analyzer does with a lifetime-erased id: makes the struct and keeps the name of it as data.
#[salsa::tracked(returns(copy))]
fn make_node<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs, salsa::By<make_node>>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<Detached<Node<'static>, TestDb, salsa::By<make_node>>, salsa::Stopped> {
    MADE.fetch_add(1, Ordering::SeqCst);
    let value = *Cell::value_in(query.slotted(cell), query);
    let node = Node::new_in(query, value + 100);
    // It is read in the query that made it, from the slot that was kept.
    assert_eq!(*Node::weight_in(node.slotted(), query), value + 100);
    Ok(query.detach_made(node))
}

/// A query that finds it again, for the database it is running with, and reads it.
#[salsa::tracked(returns(copy))]
fn read_node<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    let handle = *make_node::in_query(query, cell)?;
    let node = query.attach::<Node<'static>>(handle).unwrap();
    Ok(*Node::weight_in(query.slotted(node), query))
}

/// The same, with the handle left in the value that was read: what proves it live is that the query read it, and nothing is looked for.
#[salsa::tracked(returns(copy))]
fn read_node_held<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    let held = make_node::in_query(query, cell)?;
    let node = query.open::<Node<'_>>(held);
    Ok(*Node::weight_in(query.slotted(node), query))
}

/// Makes the struct only while the cell is even: what it gives back is the handle, or nothing.
#[salsa::tracked(returns(copy))]
fn make_node_if_even<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs, salsa::By<make_node_if_even>>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<Option<Detached<Node<'static>, TestDb, salsa::By<make_node_if_even>>>, salsa::Stopped> {
    let value = *Cell::value_in(query.slotted(cell), query);
    Ok(value.is_multiple_of(2).then(|| {
        let node = Node::new_in(query, value);
        query.detach_made(node)
    }))
}

/// Opens the handle in what it read, with no check, whenever there is one.
#[salsa::tracked(returns(copy))]
fn read_node_if_even<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<Option<u32>, salsa::Stopped> {
    let held = make_node_if_even::in_query(query, cell)?;
    let Some(held) = held.some() else {
        return Ok(None);
    };
    let node = query.open::<Node<'_>>(held);
    Ok(Some(*Node::weight_in(query.slotted(node), query)))
}

/// What a query that is keyed on a cell gives for it.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $cell:expr) => {{
        let cell = $cell;
        $outside
            .session($db, |session| {
                $query::in_session(session, session.attach(cell).unwrap()).unwrap()
            })
            .unwrap()
    }};
}

/// What is read is never a struct that its maker stopped making: the maker's output changed, so the reader ran again.
#[test]
fn a_struct_that_its_maker_stopped_making_is_not_opened_by_what_read_it() {
    let (mut db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 2);
    assert_eq!(ask!(outside, &db, read_node_if_even, cell), Some(2));
    for value in [3, 4, 5, 6, 8, 9] {
        Cell::set_value(cell, &mut db).to(value);
        let expected = u32::is_multiple_of(value, 2).then_some(value);
        assert_eq!(
            ask!(outside, &db, read_node_if_even, cell),
            expected,
            "{value}"
        );
    }
}

#[test]
fn a_handle_in_a_value_that_the_query_read_is_opened_with_no_check() {
    let (mut db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 5);
    assert_eq!(ask!(outside, &db, read_node_held, cell), 105);
    Cell::set_value(cell, &mut db).to(8);
    assert_eq!(ask!(outside, &db, read_node_held, cell), 108);
}

#[test]
fn a_query_makes_a_struct_and_gives_back_a_handle_that_is_found_again() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 5);
    let handle = ask!(outside, &db, make_node, cell);

    // Found again in a session, where it is a key.
    let got = outside
        .session(&db, |session| {
            let slot = session.slotted(session.attach::<Node<'_>>(handle).unwrap());
            *Node::weight_in(slot, session)
        })
        .unwrap();
    assert_eq!(got, 105);
}

#[test]
fn a_query_that_reads_what_another_made_is_run_again_when_its_input_changes() {
    let (mut db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 5);
    MADE.store(0, Ordering::SeqCst);
    assert_eq!(ask!(outside, &db, read_node, cell), 105);
    assert_eq!(ask!(outside, &db, read_node, cell), 105);
    assert_eq!(MADE.load(Ordering::SeqCst), 1, "the second read is cached");

    Cell::set_value(cell, &mut db).to(7);
    assert_eq!(ask!(outside, &db, read_node, cell), 107);
    assert_eq!(MADE.load(Ordering::SeqCst), 2);
}

#[test]
fn a_query_is_not_what_a_plain_call_has() {
    let (db, _outside) = TestDb::open();
    assert_eq!(
        salsa::with_query(&db, |_query| ()),
        Err(salsa::NoQueryRunning)
    );
}
