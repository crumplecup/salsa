//! What the door of a session costs: adopting a struct that was made elsewhere.
//!
//! A plain `main`, so that callgrind sees only the adoptions: `adopt_all` is the function to `--toggle-collect`, and the difference
//! between two numbers of `ROUNDS` (the first argument, default 1) is the cost of the adoptions in the difference.

use std::hint::black_box;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Node<'static>>
    + salsa::Has<node_of>
{
}

#[salsa::db(jars(Cell, Node<'static>, node_of))]
#[derive(Clone)]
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

const CELLS: usize = 256;

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked]
struct Node<'db> {
    value: usize,
}

#[salsa::tracked(returns(copy))]
fn node_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<salsa::Detached<Node<'static>, TestDb>, salsa::Stopped> {
    let value = Cell::value_in(query.slotted(cell), query);
    Ok({
        let made = Node::new_in(query, value).key();
        query.detach(made)
    })
}

#[inline(never)]
fn adopt_all(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cells: &[salsa::Detached<Cell, TestDb>],
    nodes: &[salsa::Detached<Node<'static>, TestDb>],
    rounds: usize,
) -> usize {
    outside
        .session(db, |session| {
            let mut sum = 0;
            for _ in 0..rounds {
                for &cell in cells {
                    let key = session.attach::<Cell>(black_box(cell)).unwrap();
                    sum += session.detach(key).id().index() as usize;
                }
                for &node in nodes {
                    let key = session.attach::<Node<'static>>(black_box(node)).unwrap();
                    sum += session.detach(key).id().index() as usize;
                }
            }
            sum
        })
        .unwrap()
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let (db, mut outside) = TestDb::open();
    let cells: Vec<salsa::Detached<Cell, TestDb>> = outside
        .session(&db, |session| {
            (0..CELLS)
                .map(|i| {
                    let made = Cell::new_in(session, i).key();
                    session.detach(made)
                })
                .collect()
        })
        .unwrap();
    let nodes: Vec<salsa::Detached<Node<'static>, TestDb>> = outside
        .session(&db, |session| {
            cells
                .iter()
                .map(|&cell| node_of::in_session(session, session.attach(cell).unwrap()).unwrap())
                .collect()
        })
        .unwrap();
    black_box(adopt_all(&mut outside, &db, &cells, &nodes, rounds));
}
