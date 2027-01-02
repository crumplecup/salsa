//! Measures what persistence buys: starting from a saved state against starting over.
//!
//! The other persistence benchmarks measure what each step of saving and restoring costs. This one
//! asks the question that justifies them, whether restoring a snapshot and verifying it is faster than
//! computing the same answers again, and it asks it as a function of what a query costs to run,
//! which is what decides it: a query that is cheaper than restoring its memo is not worth saving.
//!
//! A plain `main` and one case to a process (a storage is one to a process): the mode is the first argument, and
//! the functions to `--toggle-collect` are `timed_*` and `save`. Every case starts from an empty database, as a new
//! process does, and ends with the answer of every row (or of a tenth of them) read, so each is the cost to the same result:
//!
//! * `scratch WORK`: build the inputs and compute everything, which is what a program without persistence
//!   does, and what upstream salsa does;
//! * `snapshot WORK FILE`: compute everything and write the state to FILE (not counted: the cases below read it);
//! * `restore_unchanged WORK FILE`: restore the snapshot and read everything;
//! * `restore_then_edit WORK CHANGED FILE`: restore, change some of the cells, and read everything: only what
//!   read a changed cell runs again. At every cell changed, nothing is reused and this is the cost
//!   of having restored for nothing;
//! * `restore_partial WORK FILE` and `scratch_partial WORK`: read a tenth of the rows only, so that what is not
//!   read is not decoded, and not computed;
//! * `live_incremental WORK CHANGED`: the same edit on a database that never left memory, which is what a
//!   restored one can come at best to;
//! * `save_all WORK`: what saving costs, the bytes of a database that computed everything;
//! * `scale_scratch ROWS`, `scale_snapshot ROWS FILE` and `scale_restore ROWS FILE`: starting over, and restoring, with
//!   free queries as the database grows: what the machinery costs.
//!
//! `CHANGED` is of every thousand cells. It uses the session forms, which upstream salsa does not have, so it measures
//! this fork only.

use salsa::PersistenceExt;
use salsa::Setter;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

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

const ROWS: usize = 2_000;
const WIDTH: usize = 8;
const CELLS: usize = ROWS * WIDTH;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize| -> usize {
        args.get(at)
            .unwrap_or_else(|| panic!("argument {at} is missing"))
            .parse()
            .unwrap_or_else(|_| panic!("argument {at} is not a number"))
    };
    let file = |at: usize| args.get(at).unwrap_or_else(|| panic!("a file is missing"));
    let (mut db, mut outside) = TestDb::open();
    let ran = RENDERED.load(Ordering::Relaxed);
    let rendered = || RENDERED.load(Ordering::Relaxed) - ran;
    match args.first().map(String::as_str).expect("a mode") {
        "scratch" => {
            black_box(timed_scratch(&mut outside, &mut db, number(1), ROWS));
            assert_eq!(rendered(), CELLS);
        }
        "scratch_partial" => {
            black_box(timed_scratch(&mut outside, &mut db, number(1), ROWS / 10));
            assert_eq!(rendered(), CELLS / 10);
        }
        "snapshot" => {
            build_and_read(&mut outside, &mut db, number(1), ROWS);
            std::fs::write(file(2), save(&mut outside, &mut db)).expect("the state is written");
        }
        "scale_snapshot" => {
            let rows = number(1);
            build_and_read_rows(&mut outside, &mut db, 0, rows, rows);
            std::fs::write(file(2), save(&mut outside, &mut db)).expect("the state is written");
        }
        "restore_unchanged" => {
            let snapshot = std::fs::read(file(2)).expect("the state is read");
            black_box(timed_restored(&mut outside, &mut db, &snapshot, ROWS));
            assert_eq!(rendered(), 0);
        }
        "restore_partial" => {
            let snapshot = std::fs::read(file(2)).expect("the state is read");
            black_box(timed_restored(&mut outside, &mut db, &snapshot, ROWS / 10));
            assert_eq!(rendered(), 0);
        }
        "restore_then_edit" => {
            let snapshot = std::fs::read(file(3)).expect("the state is read");
            let ran = RENDERED.load(Ordering::Relaxed);
            let (sum, edited) = timed_restored_edit(&mut outside, &mut db, &snapshot, number(2));
            assert_eq!(RENDERED.load(Ordering::Relaxed) - ran, edited);
            black_box(sum);
        }
        "live_incremental" => {
            build_and_read(&mut outside, &mut db, number(1), ROWS);
            let ran = RENDERED.load(Ordering::Relaxed);
            let (sum, edited) = timed_edit(&mut outside, &mut db, number(2));
            assert_eq!(RENDERED.load(Ordering::Relaxed) - ran, edited);
            black_box(sum);
        }
        "save_all" => {
            build_and_read(&mut outside, &mut db, number(1), ROWS);
            black_box(save(&mut outside, &mut db));
        }
        "scale_scratch" => {
            let rows = number(1);
            black_box(build_and_read_rows(&mut outside, &mut db, 0, rows, rows));
        }
        "scale_restore" => {
            let rows = number(1);
            let snapshot = std::fs::read(file(2)).expect("the state is read");
            restore(&mut outside, &mut db, &snapshot);
            black_box(read_rows(&mut outside, &db, rows));
        }
        other => panic!("unknown mode {other}"),
    }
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
    cells: Vec<salsa::Detached<Cell, TestDb>>,
    #[returns(ref)]
    rows: Vec<salsa::Detached<Row, TestDb>>,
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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    RENDERED.fetch_add(1, Ordering::Relaxed);
    let mut hash = Cell::value_in(query.slotted(cell), query) as u64;
    for step in 0..Settings::work_in(Settings::get_in(query).unwrap(), query) as u64 {
        hash = black_box(hash.rotate_left(5) ^ step.wrapping_mul(0x9e37_79b9_7f4a_7c15));
    }
    Ok(hash as usize >> 8)
}

#[salsa::tracked(returns(copy), persist)]
fn row_sum<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    row: salsa::Branded<'db, 'b, Row>,
) -> Result<usize, salsa::Stopped> {
    let first = Row::first_in(query.slotted(row), query);
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)[first..first + WIDTH]
        .iter()
        .try_fold(0, |all: usize, &cell| {
            {
                let arg = query.attach(cell).unwrap();
                render::in_query(query, arg)
            }
            .map(|value| all.wrapping_add(*value))
        })
}

/// The inputs of a new database, and the answers of the first `rows` rows.
fn build_and_read(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    work: usize,
    rows: usize,
) -> usize {
    build_and_read_rows(outside, db, work, ROWS, rows)
}

/// A sheet of `total` rows, and the answers of the first `read` of them.
fn build_and_read_rows(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    work: usize,
    total: usize,
    read: usize,
) -> usize {
    outside
        .session(&*db, |session| {
            Settings::new_in(session, work).unwrap();
            let cells = (0..total * WIDTH)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            let row_inputs = (0..total)
                .map(|row| {
                    let made = Row::new_in(session, row * WIDTH).key();
                    session.detach(made)
                })
                .collect();
            Sheet::new_in(session, cells, row_inputs).unwrap();
        })
        .unwrap();
    read_rows(outside, db, read)
}

fn read_rows(outside: &mut salsa::Outside<TestDb>, db: &TestDb, rows: usize) -> usize {
    outside
        .session(db, |session| {
            let sheet = Sheet::get_in(session).unwrap();
            (0..rows)
                .map(|row| {
                    let row = Sheet::rows_in(sheet, session)[row];
                    {
                        let arg = session.attach(black_box(row)).unwrap();
                        row_sum::in_session(session, arg)
                    }
                    .unwrap()
                })
                .fold(0, usize::wrapping_add)
        })
        .unwrap()
}

/// Changes `changed` of every thousand cells, spread evenly, and says how many.
fn edit(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, changed: usize) -> usize {
    let stride = 1000 / changed;
    let cells: Vec<(salsa::Detached<Cell, TestDb>, usize)> = outside
        .session(&*db, |session| {
            Sheet::cells_in(Sheet::get_in(session).unwrap(), session)
                .iter()
                .step_by(stride)
                .map(|&cell| {
                    let value = Cell::value_in(
                        {
                            let made = session.attach(cell).unwrap();
                            session.slotted(made)
                        },
                        session,
                    );
                    (cell, value)
                })
                .collect()
        })
        .unwrap();
    let mut edited = 0;
    for (cell, value) in cells {
        Cell::set_value(outside, cell, db)
            .unwrap()
            .to(value + 1_000_000);
        edited += 1;
    }
    edited
}

#[inline(never)]
fn save(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Vec<u8> {
    rmp_serde::to_vec(&db.as_serialize(outside)).expect("the database saves")
}

/// What `scratch` times, in a function of its own so that a profiler can pick it out from what is built around it.
#[inline(never)]
fn timed_scratch(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    work: usize,
    rows: usize,
) -> usize {
    build_and_read(outside, db, work, rows)
}

/// What `restore_unchanged` and `restore_partial` time.
#[inline(never)]
fn timed_restored(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    snapshot: &[u8],
    rows: usize,
) -> usize {
    restore(outside, db, snapshot);
    read_rows(outside, db, rows)
}

/// What `restore_then_edit` times: the restore, the edit, and reading everything.
#[inline(never)]
fn timed_restored_edit(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    snapshot: &[u8],
    changed: usize,
) -> (usize, usize) {
    restore(outside, db, snapshot);
    // Upstream salsa cannot run a query again after a restore until the function has been called
    // by the program, which a restored database that verifies its memos never does for the queries
    // below the ones it reads: it panics on "calling `init`". Every build calls each of the two
    // functions once first, which is a tenth of a percent of what is read.
    black_box(read_rows(outside, db, 1));
    black_box(outside.session(&*db, |session| {
        let cell = Sheet::cells_in(Sheet::get_in(session).unwrap(), session)[0];
        {
            let arg = session.attach(cell).unwrap();
            render::in_session(session, arg)
        }
        .unwrap()
    }))
    .unwrap();
    let edited = edit(outside, db, changed);
    (read_rows(outside, db, ROWS), edited)
}

/// What `live_incremental` times: the edit and reading everything.
#[inline(never)]
fn timed_edit(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    changed: usize,
) -> (usize, usize) {
    let edited = edit(outside, db, changed);
    (read_rows(outside, db, ROWS), edited)
}

#[inline(never)]
fn restore(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, snapshot: &[u8]) {
    salsa::PersistenceExt::deserialize(
        db,
        outside,
        &mut rmp_serde::Deserializer::from_read_ref(snapshot),
    )
    .expect("the snapshot restores");
}
