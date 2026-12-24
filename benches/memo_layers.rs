//! Measures flipping a database between two settings by swapping memo layers,
//! against running the affected queries again.
//!
//! Every benchmark uses the same workload: `keys` cheap queries that each read
//! one setting, and an expensive report on each of them. A flip writes the
//! setting and reads every report; flipping back restores the setting and reads
//! them again. `flip_by_running_again` is the baseline.
//!
//! The cheap queries run again on every flip either way, because the setting
//! they read changed. A layer puts back the memos they had in the state being
//! flipped to, so each runs again to the value its memo already holds, and the
//! reports that read it are reused instead of running again.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching
//! multiple databases, and 20 samples to keep their setup cost bounded.

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{MemoLayer, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Setting>
    + salsa::Has<Item>
    + salsa::Has<scaled>
    + salsa::Has<report>
{
}

#[salsa::db(jars(Setting, Item, scaled, report))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const KEYS: &[usize] = &[256, 2_048];

const BASE: usize = 1;
const FLIPPED: usize = 2;

fn main() {
    divan::main();
}

/// Flips the setting and back, running every query each way.
///
/// ```text
/// setup: read every report at the base setting
/// timed: set flipped -> read all (run all) -> set base -> read all (run all)
/// ```
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn flip_by_running_again(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| computed(keys))
        .bench_local_refs(|(db, setting, items)| {
            let reported = REPORTED.load(Ordering::Relaxed);
            setting.set_value(db).to(FLIPPED);
            assert_eq!(read_all(db, items), expected(items.len(), FLIPPED));
            setting.set_value(db).to(BASE);
            assert_eq!(read_all(db, items), expected(items.len(), BASE));
            assert_eq!(REPORTED.load(Ordering::Relaxed), reported + 2 * items.len());
        });
}

/// Records the flipped state as a layer.
///
/// ```text
/// setup: read every report at the base setting
/// timed: record -> set flipped -> read all (run all) -> set base -> end layer
/// ```
///
/// The one-time cost of a layer: running the flipped queries while keeping the
/// memos they replace, then putting the base memos back.
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn record_layer(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| computed(keys))
        .bench_local_refs(|(db, setting, items)| {
            let layer = record_flip(db, *setting, items);
            black_box(layer);
        });
}

/// Flips the setting and back by swapping a recorded layer each way.
///
/// ```text
/// setup: read all -> record the flipped layer
/// timed: set flipped -> swap layer -> read all (run cheap queries)
///        set base    -> swap layer -> read all (run cheap queries)
/// ```
///
/// Swapping puts the other state's memos back in their slots, so the cheap
/// queries run again to the values their memos hold and no report runs again.
#[divan::bench(args = KEYS, sample_count = 20, sample_size = 1)]
fn flip_by_swapping_layer(bencher: divan::Bencher, keys: usize) {
    bencher
        .with_inputs(|| {
            let (mut db, setting, items) = computed(keys);
            let layer = record_flip(&mut db, setting, &items);
            (db, setting, items, Some(layer))
        })
        .bench_local_refs(|(db, setting, items, layer)| {
            let reported = REPORTED.load(Ordering::Relaxed);
            setting.set_value(db).to(FLIPPED);
            let base = swap(db, layer.take().unwrap());
            assert_eq!(read_all(db, items), expected(items.len(), FLIPPED));
            setting.set_value(db).to(BASE);
            *layer = Some(swap(db, base));
            assert_eq!(read_all(db, items), expected(items.len(), BASE));
            assert_eq!(REPORTED.load(Ordering::Relaxed), reported);
        });
}

#[salsa::input(singleton)]
struct Setting {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct Item {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
fn scaled<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    item: salsa::Branded<'db, 'b, Item>,
) -> usize {
    Item::value_in(query.slotted(item), query)
        * Setting::value_in(Setting::get_in(query).unwrap(), query)
}

/// How many times `report` ran, so benchmarks can assert what they reuse.
static REPORTED: AtomicUsize = AtomicUsize::new(0);

/// The expensive work downstream of the setting, which a layer spares.
#[salsa::tracked(returns(ref))]
fn report<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    item: salsa::Branded<'db, 'b, Item>,
) -> String {
    REPORTED.fetch_add(1, Ordering::Relaxed);
    render(*scaled::in_query(query, item))
}

fn render(scaled: usize) -> String {
    (0..16).map(|line| format!("{line}: {scaled}\n")).collect()
}

fn computed(keys: usize) -> (TestDb, Setting, Vec<Item>) {
    let db = TestDb::default();
    let (setting, items) = salsa::with_session(&db, |session| {
        let setting = session
            .detach(Setting::new_in(session, BASE).key())
            .to_db(&db)
            .unwrap();
        // Start at one: an item scaled to zero by either setting would be reused anyway.
        let items: Vec<_> = (1..=keys)
            .map(|value| {
                session
                    .detach(Item::new_in(session, value).key())
                    .to_db(&db)
                    .unwrap()
            })
            .collect();
        (setting, items)
    })
    .unwrap();
    assert_eq!(read_all(&db, &items), expected(keys, BASE));
    (db, setting, items)
}

fn read_all(db: &TestDb, items: &[Item]) -> usize {
    salsa::with_session(db, |session| {
        items
            .iter()
            .map(|&item| report::in_session(session, session.adopt(black_box(item)).unwrap()).len())
            .sum()
    })
    .unwrap()
}

fn expected(keys: usize, setting: usize) -> usize {
    (1..=keys).map(|value| render(value * setting).len()).sum()
}

fn record_flip(db: &mut TestDb, setting: Setting, items: &[Item]) -> MemoLayer<TestDb> {
    salsa::Database::record_memo_layer(db);
    setting.set_value(db).to(FLIPPED);
    assert_eq!(read_all(db, items), expected(items.len(), FLIPPED));
    setting.set_value(db).to(BASE);
    salsa::Database::end_memo_layer(db)
}

fn swap(db: &mut TestDb, layer: MemoLayer<TestDb>) -> MemoLayer<TestDb> {
    salsa::Database::swap_memo_layer(db, black_box(layer))
}
