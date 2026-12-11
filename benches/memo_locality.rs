//! Measures what the place of memos in memory costs when many of them are read again.
//!
//! The workload is two levels of persisted memos over persisted inputs: `rows` queries that each read
//! `WIDTH` `render` queries, one for each of the cells of its row. After a change that none of them
//! reads, every query is verified again by looking at the memos of the ones it read, which is a
//! chain of pointers from each row to its cells' memos, with nothing computed. With enough rows the
//! memos do not fit in a cache, so where each is in memory is what the pass costs.
//!
//! The same database is made three ways, and read the same way:
//!
//! * `ordered`: computed row by row, so a row's memos are allocated together;
//! * `shuffled`: computed in a random order of rows, so a row's memos are together but rows are
//!   not next to the rows they are next to in the graph;
//! * `restored`: computed ordered, saved, restored, and read once, as a host that starts from a
//!   saved state does.
//!
//! The change of `ordered` to `shuffled` is how much the order of allocation is worth.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching multiple databases.

use std::hint::black_box;

use salsa::{Database, Setter};

const ROWS: &[usize] = &[2_000, 20_000];
const WIDTH: usize = 8;
/// Changes of the input nothing reads, each followed by reading every row.
const PASSES: usize = 4;

fn main() {
    divan::main();
}

#[divan::bench(args = ROWS, sample_count = 20, sample_size = 1)]
fn ordered(bencher: divan::Bencher, rows: usize) {
    bencher
        .with_inputs(|| computed(rows, false))
        .bench_local_refs(|db| passes(db, rows));
}

#[divan::bench(args = ROWS, sample_count = 20, sample_size = 1)]
fn shuffled(bencher: divan::Bencher, rows: usize) {
    bencher
        .with_inputs(|| computed(rows, true))
        .bench_local_refs(|db| passes(db, rows));
}

#[divan::bench(args = ROWS, sample_count = 20, sample_size = 1)]
fn restored(bencher: divan::Bencher, rows: usize) {
    let saved = save(&mut computed(rows, false));
    bencher
        .with_inputs(|| {
            let mut db = salsa::DatabaseImpl::default();
            <dyn Database>::try_deserialize(&mut db, &mut rmp_serde::Deserializer::new(&saved[..]))
                .expect("the snapshot restores");
            // What is read once is decoded, and verified.
            read_rows(&db, rows);
            db
        })
        .bench_local_refs(|db| passes(db, rows));
}

#[salsa::input(persist)]
struct Cell {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist)]
struct Row {
    #[returns(copy)]
    first: usize,
}

/// Every cell, `WIDTH` for each row, and every row.
#[salsa::input(persist, singleton)]
struct Sheet {
    #[returns(ref)]
    cells: Vec<Cell>,
    #[returns(ref)]
    rows: Vec<Row>,
}

/// What changes, and what no query reads.
#[salsa::input(persist, singleton)]
struct Unrelated {
    #[returns(copy)]
    version: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn render(db: &dyn Database, cell: Cell) -> usize {
    cell.value(db) * 3
}

#[salsa::tracked(returns(copy), persist)]
fn row_sum(db: &dyn Database, row: Row) -> usize {
    let first = row.first(db);
    Sheet::get(db).cells(db)[first..first + WIDTH]
        .iter()
        .map(|&cell| render(db, cell))
        .sum()
}

fn computed(rows: usize, shuffled: bool) -> salsa::DatabaseImpl {
    let db = salsa::DatabaseImpl::default();
    Unrelated::new(&db, 0);
    let cells = (0..rows * WIDTH)
        .map(|value| Cell::new(&db, value))
        .collect();
    let row_inputs = (0..rows).map(|row| Row::new(&db, row * WIDTH)).collect();
    Sheet::new(&db, cells, row_inputs);
    if shuffled {
        let mut order: Vec<usize> = (0..rows).collect();
        // A fixed shuffle, so every sample is the same database.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        for i in (1..order.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            order.swap(i, (state % (i as u64 + 1)) as usize);
        }
        let sheet = Sheet::get(&db);
        for row in order {
            black_box(row_sum(&db, sheet.rows(&db)[row]));
        }
    } else {
        read_rows(&db, rows);
    }
    db
}

fn read_rows(db: &dyn Database, rows: usize) -> usize {
    let sheet = Sheet::get(db);
    (0..rows)
        .map(|row| row_sum(db, black_box(sheet.rows(db)[row])))
        .sum()
}

/// Change what nothing reads and read every row, which verifies each query by its memos.
fn passes(db: &mut salsa::DatabaseImpl, rows: usize) {
    for version in 1..=PASSES {
        Unrelated::get(db).set_version(db).to(version);
        black_box(read_rows(db, rows));
    }
}

fn save(db: &mut salsa::DatabaseImpl) -> Vec<u8> {
    let db: &mut dyn Database = db;
    db.verify_persisted_memos();
    rmp_serde::to_vec(&db.as_serialize()).expect("the database saves")
}
