//! Measures what persistence buys: starting from a saved state against starting over.
//!
//! The other persistence benchmarks measure what each step of saving and restoring costs. This one
//! asks the question that justifies them, whether restoring a snapshot and verifying it is faster than
//! computing the same answers again, and it asks it as a function of what a query costs to run,
//! which is what decides it: a query that is cheaper than restoring its memo is not worth saving.
//!
//! Every benchmark starts from an empty database, as a new process does, and ends with the answer of
//! every row (or of a tenth of them) read, so each is the time to the same result:
//!
//! * `scratch`: build the inputs and compute everything, which is what a program without
//!   persistence does, and what upstream salsa does;
//! * `restore_unchanged`: restore the snapshot and read everything;
//! * `restore_then_edit`: restore, change some of the cells, and read everything: only what
//!   read a changed cell runs again. At every cell changed, nothing is reused and this is the cost
//!   of having restored for nothing;
//! * `restore_partial` and `scratch_partial`: read a tenth of the rows only, so that what is not
//!   read is not decoded, and not computed;
//! * `live_incremental`: the same edit on a database that never left memory, which is what a
//!   restored one can come at best to.
//!
//! The snapshot is bytes in memory: reading a file is not measured.
//!
//! It uses the session forms, which upstream salsa does not have, so it measures this fork only.
//!
//! A query costs `work` steps of arithmetic, each about a nanosecond. The number of times queries ran is
//! asserted, so that what a benchmark reuses is checked, not assumed.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching multiple databases.

use salsa::PersistenceExt;
use std::fmt;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Row>
    + salsa::Has<Sheet>
    + salsa::Has<Settings>
    + salsa::Has<render>
    + salsa::Has<row_sum>
{
}

#[salsa::db(jars(Cell, Row, Sheet, Settings, render, row_sum))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const ROWS: usize = 2_000;
const WIDTH: usize = 8;
const CELLS: usize = ROWS * WIDTH;
/// Steps of arithmetic a `render` costs: free, about a microsecond, and about twenty.
const WORKS: &[usize] = &[0, 1_000, 20_000];
const SAMPLES: u32 = 10;

fn main() {
    for &work in WORKS {
        let snapshot = snapshot(work);
        eprintln!(
            "work {work:>6}: snapshot {} bytes for {CELLS} cells and {ROWS} rows",
            snapshot.len()
        );
    }
    divan::main();
}

/// A cost of a query, and how much of the cells change.
#[derive(Clone, Copy)]
struct Case {
    work: usize,
    /// Of every thousand cells, how many are changed.
    changed: usize,
}

impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "work {} changed {}%", self.work, self.changed / 10)
    }
}

const CASES: &[Case] = &[
    Case {
        work: 0,
        changed: 10,
    },
    Case {
        work: 0,
        changed: 100,
    },
    Case {
        work: 0,
        changed: 1000,
    },
    Case {
        work: 1_000,
        changed: 10,
    },
    Case {
        work: 1_000,
        changed: 100,
    },
    Case {
        work: 1_000,
        changed: 1000,
    },
    Case {
        work: 20_000,
        changed: 10,
    },
    Case {
        work: 20_000,
        changed: 100,
    },
    Case {
        work: 20_000,
        changed: 1000,
    },
];

/// Everything computed from nothing: the baseline.
#[divan::bench(args = WORKS, sample_count = SAMPLES, sample_size = 1)]
fn scratch(bencher: divan::Bencher, work: usize) {
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RENDERED.load(Ordering::Relaxed);
        let sum = timed_scratch(db, work, ROWS);
        assert_eq!(RENDERED.load(Ordering::Relaxed) - ran, CELLS);
        black_box(sum);
    });
}

/// A tenth of the rows computed from nothing.
#[divan::bench(args = WORKS, sample_count = SAMPLES, sample_size = 1)]
fn scratch_partial(bencher: divan::Bencher, work: usize) {
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RENDERED.load(Ordering::Relaxed);
        let sum = timed_scratch(db, work, ROWS / 10);
        assert_eq!(RENDERED.load(Ordering::Relaxed) - ran, CELLS / 10);
        black_box(sum);
    });
}

/// Restored, and nothing changed.
#[divan::bench(args = WORKS, sample_count = SAMPLES, sample_size = 1)]
fn restore_unchanged(bencher: divan::Bencher, work: usize) {
    let snapshot = snapshot(work);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RENDERED.load(Ordering::Relaxed);
        let sum = timed_restored(db, &snapshot, ROWS);
        assert_eq!(RENDERED.load(Ordering::Relaxed), ran);
        black_box(sum);
    });
}

/// Restored, and a tenth of the rows read: the rest are not decoded.
#[divan::bench(args = WORKS, sample_count = SAMPLES, sample_size = 1)]
fn restore_partial(bencher: divan::Bencher, work: usize) {
    let snapshot = snapshot(work);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RENDERED.load(Ordering::Relaxed);
        let sum = timed_restored(db, &snapshot, ROWS / 10);
        assert_eq!(RENDERED.load(Ordering::Relaxed), ran);
        black_box(sum);
    });
}

/// Restored, some cells changed, and everything read.
#[divan::bench(args = CASES, sample_count = SAMPLES, sample_size = 1)]
fn restore_then_edit(bencher: divan::Bencher, case: &Case) {
    let snapshot = snapshot(case.work);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RENDERED.load(Ordering::Relaxed);
        let (sum, edited) = timed_restored_edit(db, &snapshot, case.changed);
        assert_eq!(RENDERED.load(Ordering::Relaxed) - ran, edited);
        black_box(sum);
    });
}

/// The same edit on a database that never left memory.
#[divan::bench(args = CASES, sample_count = SAMPLES, sample_size = 1)]
fn live_incremental(bencher: divan::Bencher, case: &Case) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            build_and_read(&mut db, case.work, ROWS);
            db
        })
        .bench_local_refs(|db| {
            let ran = RENDERED.load(Ordering::Relaxed);
            let (sum, edited) = timed_edit(db, case.changed);
            assert_eq!(RENDERED.load(Ordering::Relaxed) - ran, edited);
            black_box(sum);
        });
}

/// What saving costs: the bytes of a database that computed everything.
#[divan::bench(args = WORKS, sample_count = SAMPLES, sample_size = 1)]
fn save_all(bencher: divan::Bencher, work: usize) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            build_and_read(&mut db, work, ROWS);
            db
        })
        .bench_local_refs(|db| {
            black_box(save(db));
        });
}

/// The sizes the next two run over, in rows of `WIDTH` cells.
const SCALES: &[usize] = &[2_000, 10_000, 40_000];

/// Starting over, with free queries, as the database grows: what the machinery of computing costs.
#[divan::bench(args = SCALES, sample_count = 5, sample_size = 1)]
fn scale_scratch(bencher: divan::Bencher, rows: usize) {
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        black_box(build_and_read_rows(db, 0, rows, rows));
    });
}

/// Restoring, as the database grows, with the same free queries: what it costs a memo to be restored.
#[divan::bench(args = SCALES, sample_count = 5, sample_size = 1)]
fn scale_restore(bencher: divan::Bencher, rows: usize) {
    let mut db = TestDb::default();
    build_and_read_rows(&mut db, 0, rows, rows);
    let snapshot = save(&mut db);
    drop(db);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        restore(db, &snapshot);
        black_box(read_rows(db, rows));
    });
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

/// What a `render` costs.
#[salsa::input(persist, singleton)]
struct Settings {
    #[returns(copy)]
    work: usize,
}

/// How many times `render` ran, so benchmarks can assert what they reuse.
static RENDERED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn render<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> usize {
    RENDERED.fetch_add(1, Ordering::Relaxed);
    let mut hash = Cell::value_in(query.slotted(cell), query) as u64;
    for step in 0..Settings::work_in(Settings::get_in(query).unwrap(), query) as u64 {
        hash = black_box(hash.rotate_left(5) ^ step.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    }
    hash as usize >> 8
}

#[salsa::tracked(returns(copy), persist)]
fn row_sum<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    row: salsa::Branded<'db, 'b, Row>,
) -> usize {
    let first = Row::first_in(query.slotted(row), query);
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)[first..first + WIDTH]
        .iter()
        .map(|&cell| *render::in_query(query, query.adopt(cell).unwrap()))
        .fold(0, usize::wrapping_add)
}

/// The inputs of a new database, and the answers of the first `rows` rows.
fn build_and_read(db: &mut TestDb, work: usize, rows: usize) -> usize {
    build_and_read_rows(db, work, ROWS, rows)
}

/// A sheet of `total` rows, and the answers of the first `read` of them.
fn build_and_read_rows(db: &mut TestDb, work: usize, total: usize, read: usize) -> usize {
    salsa::with_session(&*db, |session| {
        Settings::new_in(session, work);
        let cells = (0..total * WIDTH)
            .map(|value| {
                session
                    .detach(Cell::new_in(session, value).key())
                    .to_db(session.db())
                    .unwrap()
            })
            .collect();
        let row_inputs = (0..total)
            .map(|row| {
                session
                    .detach(Row::new_in(session, row * WIDTH).key())
                    .to_db(session.db())
                    .unwrap()
            })
            .collect();
        Sheet::new_in(session, cells, row_inputs);
    })
    .unwrap();
    read_rows(db, read)
}

fn read_rows(db: &TestDb, rows: usize) -> usize {
    salsa::with_session(db, |session| {
        let sheet = Sheet::get_in(session).unwrap();
        (0..rows)
            .map(|row| {
                let row = Sheet::rows_in(sheet, session)[row];
                row_sum::in_session(session, session.adopt(black_box(row)).unwrap())
            })
            .fold(0, usize::wrapping_add)
    })
    .unwrap()
}

/// Changes `changed` of every thousand cells, spread evenly, and says how many.
fn edit(db: &mut TestDb, changed: usize) -> usize {
    let stride = 1000 / changed;
    let cells: Vec<(Cell, usize)> = salsa::with_session(&*db, |session| {
        Sheet::cells_in(Sheet::get_in(session).unwrap(), session)
            .iter()
            .step_by(stride)
            .map(|&cell| {
                let value = Cell::value_in(session.slotted(session.adopt(cell).unwrap()), session);
                (cell, value)
            })
            .collect()
    })
    .unwrap();
    let mut edited = 0;
    for (cell, value) in cells {
        cell.set_value(db).to(value + 1_000_000);
        edited += 1;
    }
    edited
}

/// A database that computed everything, as the bytes that restore it.
fn snapshot(work: usize) -> Vec<u8> {
    let mut db = TestDb::default();
    build_and_read(&mut db, work, ROWS);
    save(&mut db)
}

fn save(db: &mut TestDb) -> Vec<u8> {
    rmp_serde::to_vec(&db.as_serialize()).expect("the database saves")
}

/// What `scratch` times, in a function of its own so that a profiler can pick it out from what is built around it.
#[inline(never)]
fn timed_scratch(db: &mut TestDb, work: usize, rows: usize) -> usize {
    build_and_read(db, work, rows)
}

/// What `restore_unchanged` and `restore_partial` time.
#[inline(never)]
fn timed_restored(db: &mut TestDb, snapshot: &[u8], rows: usize) -> usize {
    restore(db, snapshot);
    read_rows(db, rows)
}

/// What `restore_then_edit` times: the restore, the edit, and reading everything.
#[inline(never)]
fn timed_restored_edit(db: &mut TestDb, snapshot: &[u8], changed: usize) -> (usize, usize) {
    restore(db, snapshot);
    // Upstream salsa cannot run a query again after a restore until the function has been called
    // by the program, which a restored database that verifies its memos never does for the queries
    // below the ones it reads: it panics on "calling `init`". Every build calls each of the two
    // functions once first, which is a tenth of a percent of what is read.
    black_box(read_rows(db, 1));
    black_box(salsa::with_session(&*db, |session| {
        let cell = Sheet::cells_in(Sheet::get_in(session).unwrap(), session)[0];
        render::in_session(session, session.adopt(cell).unwrap())
    }))
    .unwrap();
    let edited = edit(db, changed);
    (read_rows(db, ROWS), edited)
}

/// What `live_incremental` times: the edit and reading everything.
#[inline(never)]
fn timed_edit(db: &mut TestDb, changed: usize) -> (usize, usize) {
    let edited = edit(db, changed);
    (read_rows(db, ROWS), edited)
}

#[inline(never)]
fn restore(db: &mut TestDb, snapshot: &[u8]) {
    salsa::PersistenceExt::deserialize(db, &mut rmp_serde::Deserializer::from_read_ref(snapshot))
        .expect("the snapshot restores");
}
