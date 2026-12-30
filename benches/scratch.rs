//! What a handle's scratch costs to reach, against the thread-local it replaces.
//!
//! RA asks for its solver cache once for each goal it solves, so the cost of reaching a handle's
//! [`Scratch`](salsa::Scratch) is paid millions of times. `handle_scratch` is that call; `tls_cell` is the
//! same work on a thread-local cell, which is what the cache was kept in.

use std::cell::RefCell;
use std::hint::black_box;

use salsa::ScratchExt;

#[salsa::db(jars(), scratch(Cache))]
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

/// Times the cache is reached in one run.
const CALLS: usize = 4096;

fn main() {
    divan::main();
}

struct Cache;

impl salsa::Scratch for Cache {
    type At<'db> = u64;
}

thread_local! {
    static CELL: RefCell<u64> = const { RefCell::new(0) };
}

#[divan::bench]
fn handle_scratch(bencher: divan::Bencher) {
    let (db, _outside) = TestDb::open();
    let db = &db;
    bencher.bench_local(|| {
        for _ in 0..CALLS {
            db.with_scratch::<Cache, _>(|n| {
                *n = n.wrapping_add(1);
                black_box(*n)
            });
        }
    });
}

#[divan::bench]
fn tls_cell(bencher: divan::Bencher) {
    bencher.bench_local(|| {
        for _ in 0..CALLS {
            CELL.with_borrow_mut(|n| {
                *n = n.wrapping_add(1);
                black_box(*n)
            });
        }
    });
}
