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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> salsa::Detached<Node<'static>, TestDb> {
    let value = Cell::value_in(query.slotted(cell), query);
    query.detach(Node::new_in(query, value).key())
}

#[inline(never)]
fn adopt_all(db: &impl Needs, cells: &[Cell], nodes: &[Node<'_>], rounds: usize) -> usize {
    salsa::with_session(db, |session| {
        let mut sum = 0;
        for _ in 0..rounds {
            for &cell in cells {
                let key = session.adopt(black_box(cell)).unwrap();
                sum += session.detach(key).id().index() as usize;
            }
            for &node in nodes {
                let key = session.adopt(black_box(node)).unwrap();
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
    let db = TestDb::default();
    let cells: Vec<Cell> = salsa::with_session(&db, |session| {
        (0..CELLS)
            .map(|i| {
                session
                    .detach(Cell::new_in(session, i).key())
                    .to_db(&db)
                    .unwrap()
            })
            .collect()
    })
    .unwrap();
    let nodes: Vec<Node<'_>> = salsa::with_session(&db, |session| {
        cells
            .iter()
            .map(|&cell| {
                node_of::in_session(session, session.adopt(cell).unwrap())
                    .to_db(&db)
                    .unwrap()
            })
            .collect()
    })
    .unwrap();
    black_box(adopt_all(&db, &cells, &nodes, rounds));
}
