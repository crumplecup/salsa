//! What a restore and a verify cost when the saved state is walked edge by edge, and nothing else.
//!
//! A plain `main`, for callgrind, and one storage to a process: `edge_walk save FILE` builds the sheet, reads every row and writes
//! the state to FILE; `edge_walk restore FILE` restores it into a new process and reads every row again, so each memo is verified
//! through the edges it was saved with (flattening them, and asking the ingredient of each edge who owns its key's page). The
//! function to `--toggle-collect` is `timed_restored`; the save is not counted.

use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::PersistenceExt;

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

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("`save` or `restore`");
    let path = args.next().expect("a file");
    let (mut db, mut outside) = TestDb::open();
    match mode.as_str() {
        "save" => {
            build_and_read(&mut outside, &mut db, 0, ROWS);
            std::fs::write(&path, save(&mut outside, &mut db)).expect("the state is written");
        }
        "restore" => {
            let snapshot = std::fs::read(&path).expect("the state is read");
            black_box(timed_restored(&mut outside, &mut db, &snapshot, ROWS));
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

fn save(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Vec<u8> {
    rmp_serde::to_vec(&db.as_serialize(outside)).expect("the database saves")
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

#[inline(never)]
fn restore(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, snapshot: &[u8]) {
    salsa::PersistenceExt::deserialize(
        db,
        outside,
        &mut rmp_serde::Deserializer::from_read_ref(snapshot),
    )
    .expect("the snapshot restores");
}
