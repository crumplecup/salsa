//! What `specify` costs, with and without the proof of a running query: a query makes `STRUCTS` tracked structs and specifies a value
//! for each, in the plain way (`new` and `specify`, which look for the running query and for the struct in what it made) and in the way
//! that has the proofs (`new_in` and `specify_in`, which look for neither).
//!
//! A plain `main`, so that callgrind sees only the queries: `produce_plain` and `produce_in` are the functions to `--toggle-collect`, and
//! the difference between two numbers of rounds (the second argument) is the cost of the rounds in the difference. The first argument is
//! `plain` or `in`.

use std::hint::black_box;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Has<Cell>
    + salsa::Has<Node<'static>>
    + salsa::Has<extra>
    + salsa::Has<produce_plain>
    + salsa::Has<produce_in>
{
}

#[salsa::db(jars(Cell, Node<'static>, extra, produce_plain, produce_in))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const STRUCTS: usize = 64;

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked]
struct Node<'db> {
    value: usize,
}

#[salsa::tracked(returns(copy), specify)]
fn extra<'db>(_db: &'db impl Needs, _node: Node<'db>) -> usize {
    0
}

#[salsa::tracked(returns(copy))]
fn produce_plain(db: &impl Needs, cell: Cell) -> usize {
    let mut sum = 0;
    for i in 0..STRUCTS {
        let node = Node::new(db, cell.value(db) + i);
        extra::specify(db, node, i);
        sum += i;
    }
    sum
}

#[salsa::tracked(returns(copy))]
fn produce_in(db: &impl Needs, cell: Cell) -> usize {
    salsa::with_query(db, |query| {
        let mut sum = 0;
        for i in 0..STRUCTS {
            let made = Node::new_in(query, cell.value(db) + i);
            extra::specify_in(query, made, i);
            sum += i;
        }
        sum
    })
    .unwrap()
}

fn main() {
    let mut args = std::env::args().skip(1);
    let which = args.next().unwrap_or_else(|| "plain".to_string());
    let rounds: usize = args.next().and_then(|it| it.parse().ok()).unwrap_or(1);
    let mut db = TestDb::default();
    let cell = Cell::new(&db, 0);
    let mut sum = 0;
    for round in 0..rounds {
        cell.set_value(&mut db).to(round);
        sum += if which == "in" {
            produce_in(&db, black_box(cell))
        } else {
            produce_plain(&db, black_box(cell))
        };
    }
    black_box(sum);
}
