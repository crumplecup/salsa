//! The slots of the pools of edges that a workload loses: a list in a pool is given back when the memo that holds it is retired or its
//! edges are replaced, and a workload that does neither loses nothing.

use std::hint::black_box;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Tick>
    + salsa::Has<Cells>
    + salsa::Has<middle>
    + salsa::Has<top>
    + salsa::Has<Field>
    + salsa::Has<Made<'static>>
    + salsa::Has<final_result>
    + salsa::Has<make>
    + salsa::Has<double>
    + salsa::Has<doubled>
{
}

#[salsa::db(jars(Cell, Tick, Cells, middle, top, Field, Made<'static>, final_result, make, double, doubled))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

/// Few enough that the edges of `top` are kept in a pool.
const MIDDLE: usize = 4;

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Tick {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Cells {
    #[returns(ref)]
    list: Vec<salsa::Detached<Cell, TestDb>>,
}

#[salsa::tracked(returns(copy))]
fn middle<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> usize {
    Cell::value_in(query.slotted(cell), query) + 1
}

/// Reads the tick, so that it runs again each round.
#[salsa::tracked(returns(copy))]
fn top<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cells: salsa::Branded<'db, 'b, Cells>,
    tick: salsa::Branded<'db, 'b, Tick>,
) -> usize {
    Tick::value_in(query.slotted(tick), query)
        + Cells::list_in(query.slotted(cells), query)
            .iter()
            .map(|&cell| *middle::in_query(query, query.attach(cell).unwrap()))
            .sum::<usize>()
}

fn set_up() -> (TestDb, Cells, Tick) {
    set_up_with(MIDDLE)
}

fn set_up_with(count: usize) -> (TestDb, Cells, Tick) {
    let db = TestDb::default();
    let (cells, tick) = salsa::with_session(&db, |session| {
        let list = (0..count)
            .map(|value| session.detach(Cell::new_in(session, value).key()))
            .collect();
        let cells = session
            .detach(Cells::new_in(session, list).key())
            .to_db(&db);
        let tick = session.detach(Tick::new_in(session, 0).key()).to_db(&db);
        (cells, tick)
    })
    .unwrap();
    (db, cells, tick)
}

fn fetch(db: &TestDb, cells: Cells, tick: Tick) -> usize {
    salsa::with_session(black_box(db), |session| {
        top::in_session(
            session,
            session.adopt(black_box(cells)).unwrap(),
            session.adopt(black_box(tick)).unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn a_query_that_runs_again_each_revision_loses_no_slot() {
    let (mut db, cells, tick) = set_up();
    let before = salsa::lost_slots();
    for round in 0..20 {
        tick.set_value(&mut db).to(round + 1);
        black_box(fetch(&db, cells, tick));
    }
    let lost = salsa::lost_slots() - before;
    println!("lost after 20 revisions of a query that runs again: {lost}");
    assert_eq!(lost, 0);
}

/// More edges than a slot of the pools holds: the list is one boxed slice in a pool of its own, buried when the query runs again and
/// dropped when the next revision begins.
#[test]
fn a_query_with_a_long_list_that_runs_again_each_revision_loses_no_slot() {
    let (mut db, cells, tick) = set_up_with(40);
    let before = salsa::lost_slots();
    for round in 0..20 {
        tick.set_value(&mut db).to(round + 1);
        black_box(fetch(&db, cells, tick));
    }
    let lost = salsa::lost_slots() - before;
    println!("lost after 20 revisions of a query with a long list: {lost}");
    assert_eq!(lost, 0);
}

/// A query that reads only what never changes keeps no edges once it has run: the list it was made with is replaced by none.
#[test]
fn a_query_that_never_changes_gives_its_slot_back_when_it_drops_its_edges() {
    let db = TestDb::default();
    let before = salsa::lost_slots();
    let cells: Vec<Cell> = salsa::with_session(&db, |session| {
        (0..8)
            .map(|value| {
                let cell = Cell::builder(value)
                    .durability(salsa::Durability::NEVER_CHANGE)
                    .new_in(session);
                session.detach(cell.key()).to_db(&db)
            })
            .collect()
    })
    .unwrap();
    salsa::with_session(&db, |session| {
        for cell in cells {
            black_box(middle::in_session(session, session.adopt(cell).unwrap()));
        }
    })
    .unwrap();
    let lost = salsa::lost_slots() - before;
    println!("lost after 8 queries that never change: {lost}");
    assert_eq!(lost, 0);
}

#[salsa::input]
struct Field {
    #[returns(copy)]
    count: u32,
}

#[salsa::tracked]
struct Made<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(clone))]
fn make<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Field>,
) -> Vec<salsa::Detached<Made<'static>, TestDb>> {
    (0..Field::count_in(query.slotted(input), query))
        .map(|i| Made::new_in(query, i))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|made| query.detach(made.slotted().key()))
        .collect()
}

#[salsa::tracked(returns(copy))]
fn doubled<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    made: salsa::Branded<'db, 'b, Made<'db>>,
) -> u32 {
    Made::field_in(query.slotted(made), query) * 2
}

/// Reads a query, so that its memo has an edge, which is kept in a pool.
#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    made: salsa::Branded<'db, 'b, Made<'db>>,
) -> u32 {
    *doubled::in_query(query, made)
}

#[salsa::tracked(returns(copy))]
fn final_result<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Field>,
) -> u32 {
    make::in_query(query, input)
        .iter()
        .map(|made| *double::in_query(query, query.attach::<Made<'static>>(*made).unwrap()))
        .sum()
}

/// The memo of a query on a tracked struct that is not made again is discarded with the struct: its list goes back to the pool.
#[test]
fn a_memo_discarded_with_its_tracked_struct_gives_its_slot_back() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Field::new_in(session, 3).key()).to_db(&db)
    })
    .unwrap();
    let run = |db: &TestDb| {
        salsa::with_session(db, |session| {
            final_result::in_session(session, session.adopt(input).unwrap())
        })
        .unwrap()
    };
    assert_eq!(run(&db), 2 + 4);
    let before = salsa::lost_slots();
    input.set_count(&mut db).to(2);
    assert_eq!(run(&db), 2);
    let lost = salsa::lost_slots() - before;
    println!("lost after a tracked struct was discarded: {lost}");
    assert_eq!(lost, 0);
}

/// The ids of the tracked structs that a query made are its extra data, which is a slot of a pool of its own (a memo of no edges keeps
/// only that): when the query runs again, the slot of the memo that is replaced is given back with the memo.
#[test]
fn a_query_that_makes_tracked_structs_loses_no_slot_for_its_extra_data() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Field::new_in(session, 3).key()).to_db(&db)
    })
    .unwrap();
    let run = |db: &TestDb| {
        salsa::with_session(db, |session| {
            make::in_session(session, session.adopt(input).unwrap()).len()
        })
        .unwrap()
    };
    assert_eq!(run(&db), 3);
    let before = salsa::lost_slots();
    for count in [4, 2, 5, 1, 3, 6, 2, 2, 7, 0, 3] {
        input.set_count(&mut db).to(count);
        assert_eq!(run(&db), count as usize);
    }
    let lost = salsa::lost_slots() - before;
    println!("lost after 11 revisions of a query that makes tracked structs: {lost}");
    assert_eq!(lost, 0);
}
