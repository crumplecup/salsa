//! What a cached query fetch costs, and nothing else.
//!
//! A plain `main`, so that callgrind sees only the fetch: `fetch_cached` is the function to
//! `--toggle-collect`, and the difference between two numbers of `ROUNDS` (the first argument,
//! default 1) is the cost of the fetches in the difference. Each round fetches the memo of
//! `ROOTS` queries that was made before, in the same revision, which is the path through the
//! ingredient cache, the table lookup, the slot, and the memo.

use std::hint::black_box;

const ROOTS: usize = 256;

#[salsa::input]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root(db: &dyn salsa::Database, input: Cell) -> usize {
    input.value(db) + 1
}

/// Makes the memos; kept out of `fetch_cached`, which is what is counted.
#[inline(never)]
fn warm(db: &salsa::DatabaseImpl, cells: &[Cell]) -> usize {
    cells.iter().map(|&cell| root(db, cell)).sum()
}

#[inline(never)]
fn fetch_cached(db: &salsa::DatabaseImpl, cells: &[Cell], rounds: usize) -> usize {
    let mut sum = 0;
    for _ in 0..rounds {
        for &cell in cells {
            sum += root(black_box(db), black_box(cell));
        }
    }
    sum
}

fn main() {
    let rounds: usize = std::env::args()
        .nth(1)
        .and_then(|it| it.parse().ok())
        .unwrap_or(1);
    let db = salsa::DatabaseImpl::default();
    let cells: Vec<Cell> = (0..ROOTS).map(|value| Cell::new(&db, value)).collect();
    let expected: usize = (0..ROOTS).map(|value| value + 1).sum();
    // Made once, so that every fetch that is counted is of a memo.
    assert_eq!(warm(&db, &cells), expected);
    assert_eq!(
        black_box(fetch_cached(&db, &cells, rounds)),
        expected * rounds
    );
}
