//! Measures spilling persisted memo values to a store and reading them back.
//!
//! Every benchmark uses the same workload: `keys` persisted memos with string
//! values, and an in-memory store, so the measurements are Salsa's encoding,
//! bookkeeping and decoding rather than storage I/O. `read_resident` is the
//! baseline for reading the same values without spilling them.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching
//! multiple databases, and 20 samples to keep their setup cost bounded.

use std::collections::HashMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use salsa::{Database, SpillKey, SpillStore};

trait Needs:
    salsa::Database + salsa::Identity<Is = TestDb> + salsa::Has<Item> + salsa::Has<described>
{
}

#[salsa::db(jars(Item, described), spill(Arc<MemoryStore>))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const KEYS: &[usize] = &[256, 2_048];

fn main() {
    divan::main();
}

/// Writes every resident value to the store and drops it from memory.
///
/// ```text
/// setup: compute every memo
/// timed: spill -> encode, store, drop each value
/// ```
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn spill(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| computed(keys))
        .bench_local_refs(|(db, _)| {
            let report = db.spill_persisted();
            assert_eq!(report.written, keys as u64);
            black_box(report);
        });
}

/// Spills values that were read back since they were last spilled.
///
/// ```text
/// setup: compute -> spill -> read all back
/// timed: spill -> drop each value (the store already holds it)
/// ```
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn spill_again(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| {
            let (mut db, items) = computed(keys);
            db.spill_persisted();
            read_all(&db, &items);
            (db, items)
        })
        .bench_local_refs(|(db, _)| {
            let report = db.spill_persisted();
            assert_eq!((report.written, report.dropped_again), (0, keys as u64));
            black_box(report);
        });
}

/// Reads every value while it is still in memory.
///
/// ```text
/// setup: compute every memo
/// timed: read described(0) described(1) ... (resident)
/// ```
///
/// The baseline for `read_back`.
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn read_resident(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| computed(keys))
        .bench_local_refs(|(db, items)| {
            let total = read_all(db, items);
            black_box(total);
        });
}

/// Reads every value back from the store after spilling it.
///
/// ```text
/// setup: compute -> spill
/// timed: read described(0) described(1) ... (fetch and decode each)
/// ```
///
/// No query runs again.
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn read_back(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| {
            let (mut db, items) = computed(keys);
            db.spill_persisted();
            (db, items)
        })
        .bench_local_refs(|(db, items)| {
            let described = DESCRIBED.load(Ordering::Relaxed);
            let total = read_all(db, items);
            assert_eq!(DESCRIBED.load(Ordering::Relaxed), described);
            black_box(total);
        });
}

#[salsa::input(persist)]
struct Item {
    #[returns(copy)]
    value: usize,
}

/// How many times `described` ran, so benchmarks can assert what they reuse.
static DESCRIBED: AtomicUsize = AtomicUsize::new(0);

/// A value large enough that encoding and decoding it is a measurable part of
/// spilling and reading back.
#[salsa::tracked(returns(ref), persist)]
fn described<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    item: salsa::Branded<'db, 'b, Item>,
) -> String {
    DESCRIBED.fetch_add(1, Ordering::Relaxed);
    format!("{:>32}", Item::value_in(query.slotted(item), query))
}

/// Keeps spilled values in memory, so benchmarks measure Salsa rather than I/O.
#[derive(Default)]
struct MemoryStore {
    held: Mutex<HashMap<SpillKey, Vec<u8>>>,
}

impl SpillStore for MemoryStore {
    fn put(&self, key: SpillKey, bytes: &[u8]) {
        self.held.lock().unwrap().insert(key, bytes.to_vec());
    }

    fn get(&self, key: SpillKey) -> Option<Vec<u8>> {
        self.held.lock().unwrap().get(&key).cloned()
    }
}

fn computed(keys: usize) -> (TestDb, Vec<Item>) {
    let db = TestDb::default();
    let items: Vec<_> = salsa::with_session(&db, |session| {
        (0..keys)
            .map(|value| {
                session
                    .detach(Item::new_in(session, value).key())
                    .to_db(&db)
                    .unwrap()
            })
            .collect()
    })
    .unwrap();
    read_all(&db, &items);
    (db, items)
}

fn read_all(db: &TestDb, items: &[Item]) -> usize {
    salsa::with_session(db, |session| {
        items
            .iter()
            .map(|&item| {
                described::in_session(session, session.adopt(black_box(item)).unwrap()).len()
            })
            .sum()
    })
    .unwrap()
}
