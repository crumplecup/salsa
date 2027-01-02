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
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument, and its number, where it has one, the second.
//! The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.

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

const BASE: usize = 1;
const FLIPPED: usize = 2;

/// Flips the setting and back, running every query each way.
///
/// ```text
/// setup: read every report at the base setting
/// timed: set flipped -> read all (run all) -> set base -> read all (run all)
/// ```
fn flip_by_running_again(keys: usize) {
    let mut state = computed(keys);
    let (db, outside, setting, items) = &mut state;
    timed(|| {
        let reported = REPORTED.load(Ordering::Relaxed);
        Setting::set_value(outside, *setting, db)
            .unwrap()
            .to(FLIPPED);
        assert_eq!(read_all(outside, db, items), expected(items.len(), FLIPPED));
        Setting::set_value(outside, *setting, db).unwrap().to(BASE);
        assert_eq!(read_all(outside, db, items), expected(items.len(), BASE));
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
fn record_layer(keys: usize) {
    let mut state = computed(keys);
    let (db, outside, setting, items) = &mut state;
    timed(|| {
        let layer = record_flip(outside, db, *setting, items);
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
fn flip_by_swapping_layer(keys: usize) {
    let mut state = {
        let (mut db, mut outside, setting, items) = computed(keys);
        let layer = record_flip(&mut outside, &mut db, setting, &items);
        (db, outside, setting, items, Some(layer))
    };
    let (db, outside, setting, items, layer) = &mut state;
    timed(|| {
        let reported = REPORTED.load(Ordering::Relaxed);
        Setting::set_value(outside, *setting, db)
            .unwrap()
            .to(FLIPPED);
        let base = swap(outside, db, layer.take().unwrap());
        assert_eq!(read_all(outside, db, items), expected(items.len(), FLIPPED));
        Setting::set_value(outside, *setting, db).unwrap().to(BASE);
        *layer = Some(swap(outside, db, base));
        assert_eq!(read_all(outside, db, items), expected(items.len(), BASE));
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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item>,
) -> Result<usize, salsa::Stopped> {
    Ok(Item::value_in(query.slotted(item), query)
        * Setting::value_in(Setting::get_in(query).unwrap(), query))
}

/// How many times `report` ran, so benchmarks can assert what they reuse.
static REPORTED: AtomicUsize = AtomicUsize::new(0);

/// The expensive work downstream of the setting, which a layer spares.
#[salsa::tracked(returns(ref))]
fn report<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    item: salsa::Branded<'db, 'b, Item>,
) -> Result<String, salsa::Stopped> {
    REPORTED.fetch_add(1, Ordering::Relaxed);
    Ok(render(*scaled::in_query(query, item)?))
}

fn render(scaled: usize) -> String {
    (0..16).map(|line| format!("{line}: {scaled}\n")).collect()
}

/// A database, its token, the setting and the items that read it.
type Computed = (
    TestDb,
    salsa::Outside<TestDb>,
    salsa::Detached<Setting, TestDb>,
    Vec<salsa::Detached<Item, TestDb>>,
);

fn computed(keys: usize) -> Computed {
    let (db, mut outside) = TestDb::open();
    let (setting, items) = outside
        .session(&db, |session| {
            let made = Setting::new_in(session, BASE).unwrap().key();
            let setting = session.detach(made);
            // Start at one: an item scaled to zero by either setting would be reused anyway.
            let items: Vec<_> = (1..=keys)
                .map(|value| {
                    let made = Item::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            (setting, items)
        })
        .unwrap();
    assert_eq!(read_all(&mut outside, &db, &items), expected(keys, BASE));
    (db, outside, setting, items)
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
                    report::in_session(session, session.attach(black_box(item)).unwrap())
                        .unwrap()
                        .len()
                })
                .sum()
        })
        .unwrap()
}

fn expected(keys: usize, setting: usize) -> usize {
    (1..=keys).map(|value| render(value * setting).len()).sum()
}

fn record_flip(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    setting: salsa::Detached<Setting, TestDb>,
    items: &[salsa::Detached<Item, TestDb>],
) -> MemoLayer<TestDb> {
    salsa::Database::record_memo_layer(db, outside);
    Setting::set_value(outside, setting, db)
        .unwrap()
        .to(FLIPPED);
    assert_eq!(read_all(outside, db, items), expected(items.len(), FLIPPED));
    Setting::set_value(outside, setting, db).unwrap().to(BASE);
    salsa::Database::end_memo_layer(db, outside)
}

fn swap(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    layer: MemoLayer<TestDb>,
) -> MemoLayer<TestDb> {
    salsa::Database::swap_memo_layer(db, outside, black_box(layer))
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
        "flip_by_running_again" => flip_by_running_again(number(1)),
        "record_layer" => record_layer(number(1)),
        "flip_by_swapping_layer" => flip_by_swapping_layer(number(1)),
        other => panic!("unknown case {other}"),
    }
}
