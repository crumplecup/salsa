//! What claiming and releasing a query costs, with an execution that does nothing.
//!
//! A plain `main`, so that callgrind sees only the re-runs: `rerun` is the function to `--toggle-collect`, and the
//! difference between two numbers of `ROUNDS` (the first argument, default 1) is the cost of the re-runs in the
//! difference. Each round changes the input that every query reads, so each query is verified, claimed, executed (one
//! addition) and released again: the claim table is on the path of each, and the rest is the same for any claim table.

use std::hint::black_box;

use salsa::Setter;

trait Needs: salsa::Database + salsa::Has<Round> + salsa::Has<Cell> + salsa::Has<root> {}

#[salsa::db(jars(Round, Cell, root))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const ROOTS: usize = 256;

#[salsa::input]
struct Round {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root(db: &impl Needs, round: Round, input: Cell) -> usize {
    round.value(db) + input.value(db)
}

#[inline(never)]
fn rerun(db: &mut TestDb, round: Round, cells: &[Cell], rounds: usize) -> usize {
    let mut sum = 0;
    for r in 0..rounds {
        round.set_value(db).to(r + 1);
        for &cell in cells {
            sum += root(black_box(&*db), round, black_box(cell));
        }
    }
    sum
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let mut db = TestDb::default();
    let round = Round::new(&db, 0);
    let cells: Vec<Cell> = (0..ROOTS).map(|i| Cell::new(&db, i)).collect();
    for &cell in &cells {
        root(&db, round, cell);
    }
    black_box(rerun(&mut db, round, &cells, rounds));
}
