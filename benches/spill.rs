//! Measures spilling persisted memo values to a store and reading them back.
//!
//! Every benchmark uses the same workload: `keys` persisted memos with string
//! values, and an in-memory store, so the measurements are Salsa's encoding,
//! bookkeeping and decoding rather than storage I/O. `read_resident` is the
//! baseline for reading the same values without spilling them.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching
//! multiple databases, and 20 samples to keep their setup cost bounded.
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument, and its number, where it has one, the second.
//! The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.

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

/// Writes every resident value to the store and drops it from memory.
///
/// ```text
/// setup: compute every memo
/// timed: spill -> encode, store, drop each value
/// ```
fn spill(keys: usize) {
    let mut state = computed(keys);
    let (db, _items, outside) = &mut state;
    timed(|| {
        let report = db.spill_persisted(outside);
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
fn spill_again(keys: usize) {
    let mut state = {
        let (mut db, items, mut outside) = computed(keys);
        db.spill_persisted(&mut outside);
        read_all(&mut outside, &db, &items);
        (db, items, outside)
    };
    let (db, _items, outside) = &mut state;
    timed(|| {
        let report = db.spill_persisted(outside);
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
fn read_resident(keys: usize) {
    let mut state = computed(keys);
    let (db, items, outside) = &mut state;
    timed(|| {
        let total = read_all(outside, db, items);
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
fn read_back(keys: usize) {
    let mut state = {
        let (mut db, items, mut outside) = computed(keys);
        db.spill_persisted(&mut outside);
        (db, items, outside)
    };
    let (db, items, outside) = &mut state;
    timed(|| {
        let described = DESCRIBED.load(Ordering::Relaxed);
        let total = read_all(outside, db, items);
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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item>,
) -> Result<String, salsa::Stopped> {
    DESCRIBED.fetch_add(1, Ordering::Relaxed);
    Ok(format!(
        "{:>32}",
        Item::value_in(query.slotted(item), query)
    ))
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

fn computed(
    keys: usize,
) -> (
    TestDb,
    Vec<salsa::Detached<Item, TestDb>>,
    salsa::Outside<TestDb>,
) {
    let (db, mut outside) = TestDb::open();
    let items: Vec<_> = outside
        .session(&db, |session| {
            (0..keys)
                .map(|value| {
                    let made = Item::new_in(session, value).key();
                    session.detach(made)
                })
                .collect()
        })
        .unwrap();
    read_all(&mut outside, &db, &items);
    (db, items, outside)
}

fn read_all(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    items: &[salsa::Detached<Item, TestDb>],
) -> usize {
    outside
        .session(db, |session| {
            items
                .iter()
                .map(|&item| {
                    described::in_session(session, session.attach(black_box(item)).unwrap())
                        .unwrap()
                        .len()
                })
                .sum()
        })
        .unwrap()
}

/// What is counted of a case: its setup is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

/// One case to a process, as one storage is: the first argument is the case, and the second, where it has one, a number.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize| -> usize {
        args.get(at)
            .unwrap_or_else(|| panic!("argument {at} is missing"))
            .parse()
            .unwrap_or_else(|_| panic!("argument {at} is not a number"))
    };
    match args.first().map(String::as_str).expect("a case") {
        "spill" => spill(number(1)),
        "spill_again" => spill_again(number(1)),
        "read_resident" => read_resident(number(1)),
        "read_back" => read_back(number(1)),
        other => panic!("unknown case {other}"),
    }
}
