//! What the table of rows costs when saves and reads happen on many threads at once, as time: a lock that every thread takes does
//! not show in instructions, and shows here as work that does not get faster, or slower, as threads are added.
//!
//! Each thread does the same number of operations on rows that are all there already (what a save of a workspace meets again and
//! again), so the time should stay about the same from one thread to eight. Run with `cargo bench --bench rows_threads`.

use std::sync::Arc;
use std::thread;

use salsa::rows::{self, Known, RowId, RowTable, Scope};

fn main() {
    divan::main();
}

const ROWS: usize = 4_096;
const OPS: usize = 200_000;
const THREADS: [usize; 3] = [1, 4, 8];

/// What a save decided something of: only the address matters.
struct Kind;

fn address(n: usize) -> usize {
    0x10_0000 + n * 16
}

fn text(n: usize) -> Vec<u8> {
    format!("a row of bytes that is long enough to be one {n:08}").into_bytes()
}

/// A table with `ROWS` rows, and what a save decided of a thing at each address of them.
fn prepared() -> (Arc<RowTable>, Vec<RowId>, Vec<Vec<u8>>) {
    let table = RowTable::new();
    let texts: Vec<Vec<u8>> = (0..ROWS).map(text).collect();
    let rows = {
        let _writing = Scope::writing(&table);
        texts
            .iter()
            .enumerate()
            .map(|(n, bytes)| {
                let row = rows::intern(bytes).expect("a table is given");
                rows::remember::<Kind>(address(n), Some(row));
                row
            })
            .collect()
    };
    (table, rows, texts)
}

fn on_threads(threads: usize, work: impl Fn() + Sync) {
    thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(&work);
        }
    });
}

/// A thread that meets a row that is there, as every save does for each type, name and path that a value names again.
#[divan::bench(args = THREADS)]
fn intern_row_that_is_there(bencher: divan::Bencher, threads: usize) {
    let (table, _, texts) = prepared();
    bencher.bench_local(|| {
        on_threads(threads, || {
            let _writing = Scope::writing(&table);
            for op in 0..OPS {
                divan::black_box(rows::intern(&texts[op % ROWS]));
            }
        });
    });
}

/// What a save decided of a thing, asked of each thing that a value names.
#[divan::bench(args = THREADS)]
fn known_thing_that_was_decided(bencher: divan::Bencher, threads: usize) {
    let (table, _, _) = prepared();
    bencher.bench_local(|| {
        on_threads(threads, || {
            let _writing = Scope::writing(&table);
            for op in 0..OPS {
                let known = rows::known::<Kind>(address(op % ROWS));
                assert!(matches!(known, Known::Row(_)));
                divan::black_box(known);
            }
        });
    });
}

/// A row that many values name, made into what it stands for once and cloned after, as every read of a value does.
#[divan::bench(args = THREADS)]
fn cached_row_that_was_made(bencher: divan::Bencher, threads: usize) {
    let (table, rows, _) = prepared();
    {
        let _reading = Scope::reading(&table);
        for &row in &rows {
            rows::cached(row, |bytes| Some(bytes.len()));
        }
    }
    bencher.bench_local(|| {
        on_threads(threads, || {
            let _reading = Scope::reading(&table);
            for op in 0..OPS {
                divan::black_box(rows::cached(rows[op % ROWS], |bytes| Some(bytes.len())));
            }
        });
    });
}

const NEW: usize = 20_000;

/// Rows that nothing has made, as a cold save meets every one of them: each thread makes its own.
#[divan::bench(args = THREADS)]
fn intern_rows_that_are_new(bencher: divan::Bencher, threads: usize) {
    bencher
        .with_inputs(RowTable::new)
        .bench_local_values(|table| {
            thread::scope(|scope| {
                for thread in 0..threads {
                    let table = &table;
                    scope.spawn(move || {
                        let _writing = Scope::writing(table);
                        for n in 0..NEW {
                            let bytes = format!(
                                "a new row that is long enough: thread {thread} number {n:08}"
                            );
                            divan::black_box(rows::intern(bytes.as_bytes()));
                        }
                    });
                }
            });
            table
        });
}

/// What a save does to a thing that nothing has decided of: ask, make its row, and say what it decided.
#[divan::bench(args = THREADS)]
fn decide_things_that_are_new(bencher: divan::Bencher, threads: usize) {
    bencher
        .with_inputs(RowTable::new)
        .bench_local_values(|table| {
            thread::scope(|scope| {
                for thread in 0..threads {
                    let table = &table;
                    scope.spawn(move || {
                        let _writing = Scope::writing(table);
                        for n in 0..NEW {
                            let address = (thread + 1) << 32 | (n * 16);
                            if rows::known::<Kind>(address) == Known::Unknown {
                                let bytes = format!(
                                    "a thing that is long enough: thread {thread} number {n:08}"
                                );
                                let row = rows::intern(bytes.as_bytes());
                                rows::remember::<Kind>(address, row);
                            }
                        }
                    });
                }
            });
            table
        });
}
