//! Measures persisting accumulated values, and collecting them from a restored
//! database without running the queries that accumulated them.
//!
//! Every benchmark uses the same workload: `cells` persisted inputs, a
//! persisted check of each that accumulates a diagnostic for every fourth
//! cell, and a persisted root that runs every check. `collect_live` is the
//! baseline for collecting the same diagnostics from a database that computed
//! them.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching
//! multiple databases, and 20 samples to keep their setup cost bounded.

use salsa::PersistenceExt;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Accumulator;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Sheet>
    + salsa::Has<Diagnostic>
    + salsa::Has<check>
    + salsa::Has<root>
{
}

#[salsa::db(jars(Cell, Sheet, Diagnostic, check, root))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const CELLS: &[usize] = &[256, 2_048];

fn main() {
    divan::main();
}

/// Serializes a computed database with its accumulated diagnostics.
///
/// ```text
/// setup: run every check
/// timed: snapshot (memos, contributions, diagnostics) -> MessagePack bytes
/// ```
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn save(bencher: divan::Bencher, cells: usize) {
    bencher
        .with_inputs(|| computed(cells))
        .bench_local_refs(|db| {
            let bytes = save_whole(db);
            black_box(bytes);
        });
}

/// Restores a snapshot with accumulated diagnostics into an empty database.
///
/// ```text
/// setup: run every check -> save
/// timed: MessagePack bytes -> empty database
/// ```
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn restore(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        salsa::PersistenceExt::try_deserialize(
            db,
            &mut rmp_serde::Deserializer::new(black_box(saved.as_slice())),
        )
        .expect("the snapshot restores");
    });
}

/// Collects the diagnostics of a database that computed them.
///
/// ```text
/// setup: run every check
/// timed: collect root's diagnostics (cached)
/// ```
///
/// The baseline for `collect_after_restore`.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn collect_live(bencher: divan::Bencher, cells: usize) {
    bencher
        .with_inputs(|| computed(cells))
        .bench_local_refs(|db| {
            let diagnostics = collect(db);
            assert_eq!(diagnostics, cells.div_ceil(4));
        });
}

/// Collects the diagnostics of a restored database for the first time.
///
/// ```text
/// setup: run every check -> save -> restore
/// timed: collect root's diagnostics (verify and decode)
/// ```
///
/// The restored contributions are walked and their diagnostics decoded. No
/// check runs again.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn collect_after_restore(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher
        .with_inputs(|| restore_whole(&saved))
        .bench_local_refs(|db| {
            let checked = CHECKED.load(Ordering::Relaxed);
            let diagnostics = collect(db);
            assert_eq!(diagnostics, cells.div_ceil(4));
            assert_eq!(CHECKED.load(Ordering::Relaxed), checked);
        });
}

#[salsa::input(persist)]
struct Cell {
    #[returns(copy)]
    value: usize,
}

/// Every cell of the workload.
#[salsa::input(persist, singleton)]
struct Sheet {
    #[returns(ref)]
    cells: Vec<Cell>,
}

#[salsa::accumulator(persist)]
#[derive(serde::Serialize, serde::Deserialize)]
struct Diagnostic(String);

/// How many times `check` ran, so benchmarks can assert what they reuse.
static CHECKED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn check<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> usize {
    CHECKED.fetch_add(1, Ordering::Relaxed);
    let value = Cell::value_in(query.slotted(cell), query);
    if value.is_multiple_of(4) {
        Diagnostic(format!("cell {value} is a multiple of four")).accumulate_in(query);
    }
    value
}

#[salsa::tracked(returns(copy), persist)]
fn root<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> usize {
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)
        .iter()
        .map(|&cell| *check::in_query(query, query.adopt(cell).unwrap()))
        .sum()
}

fn computed(cells: usize) -> TestDb {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let cells = (0..cells)
            .map(|value| {
                session
                    .detach(Cell::new_in(session, value).key())
                    .to_db(&db)
                    .unwrap()
            })
            .collect();
        Sheet::new_in(session, cells);
        root::in_session(session);
    })
    .unwrap();
    db
}

fn collect(db: &TestDb) -> usize {
    salsa::with_session(black_box(db), |session| {
        root::accumulated_in::<Diagnostic, _>(session).len()
    })
    .unwrap()
}

fn save_whole(db: &mut TestDb) -> Vec<u8> {
    db.verify_persisted_memos();
    rmp_serde::to_vec(&db.as_serialize()).expect("the database saves")
}

fn restore_whole(saved: &[u8]) -> TestDb {
    let mut db = TestDb::default();
    salsa::PersistenceExt::try_deserialize(&mut db, &mut rmp_serde::Deserializer::new(saved))
        .expect("the snapshot restores");
    db
}
