//! Measures what the place of memos in memory costs when many of them are read again.
//!
//! The workload is two levels of persisted memos over persisted inputs: `rows` queries that each read
//! `WIDTH` `render` queries, one for each of the cells of its row. After a change that none of them
//! reads, every query is verified again by looking at the memos of the ones it read, which is a
//! chain of pointers from each row to its cells' memos, with nothing computed. With enough rows the
//! memos do not fit in a cache, so where each is in memory is what the pass costs.
//!
//! The same database is made three ways, and read the same way:
//!
//! * `ordered`: computed row by row, so a row's memos are allocated together;
//! * `shuffled`: computed in a random order of rows, so a row's memos are together but rows are
//!   not next to the rows they are next to in the graph;
//! * `restored`: computed ordered, saved, restored, and read once, as a host that starts from a
//!   saved state does.
//!
//! The change of `ordered` to `shuffled` is how much the order of allocation is worth.
//!
//! A plain `main` and one case to a process (a storage is one to a process): `restored` reads a file that `snapshot` wrote.

use salsa::PersistenceExt;
use std::hint::black_box;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Row>
    + salsa::Has<Sheet>
    + salsa::Has<Unrelated>
    + salsa::Has<render>
    + salsa::Has<row_sum>
{
}

#[salsa::db(jars(Cell, Row, Sheet, Unrelated, render, row_sum))]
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

const WIDTH: usize = 8;
/// Changes of the input nothing reads, each followed by reading every row.
const PASSES: usize = 4;

/// One case to a process, as a storage is one to a process: the case, the rows, and for `restored` the file that `snapshot` wrote in a
/// process before it. The whole process is counted, the set-up with it; `timed_passes` is what a profiler can toggle on to count the
/// passes alone.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rows: usize = args
        .get(1)
        .expect("a number of rows")
        .parse()
        .expect("rows is a number");
    let file = || args.get(2).expect("a file").as_str();
    match args.first().map(String::as_str).expect("a case") {
        "ordered" => {
            let (mut db, mut outside) = computed(rows, false);
            timed_passes(&mut outside, &mut db, rows)
        }
        "shuffled" => {
            let (mut db, mut outside) = computed(rows, true);
            timed_passes(&mut outside, &mut db, rows)
        }
        "snapshot" => {
            std::fs::write(file(), {
                let (mut db, mut outside) = computed(rows, false);
                save(&mut outside, &mut db)
            })
            .expect("written");
        }
        "restored" => {
            let saved = std::fs::read(file()).expect("the state is read");
            let (mut db, mut outside) = TestDb::open();
            salsa::PersistenceExt::try_deserialize(
                &mut db,
                &mut outside,
                &mut rmp_serde::Deserializer::new(&saved[..]),
            )
            .expect("the snapshot restores");
            // What is read once is decoded, and verified.
            read_rows(&mut outside, &db, rows);
            timed_passes(&mut outside, &mut db, rows);
        }
        other => panic!("unknown case {other}"),
    }
}

#[inline(never)]
fn timed_passes(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, rows: usize) {
    passes(outside, db, rows);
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

/// What changes, and what no query reads.
#[salsa::input(persist, singleton)]
struct Unrelated {
    #[returns(copy)]
    version: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn render<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    Ok(Cell::value_in(query.slotted(cell), query) * 3)
}

#[salsa::tracked(returns(copy), persist)]
fn row_sum<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    row: salsa::Branded<'db, 'b, Row>,
) -> Result<usize, salsa::Stopped> {
    let first = Row::first_in(query.slotted(row), query);
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)[first..first + WIDTH]
        .iter()
        .map(|&cell| {
            {
                let arg = query.attach(cell).unwrap();
                render::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .sum::<Result<_, salsa::Stopped>>()
}

fn computed(rows: usize, shuffled: bool) -> (TestDb, salsa::Outside<TestDb>) {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            Unrelated::new_in(session, 0).unwrap();
            let cells = (0..rows * WIDTH)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            let row_inputs = (0..rows)
                .map(|row| {
                    let made = Row::new_in(session, row * WIDTH).key();
                    session.detach(made)
                })
                .collect();
            Sheet::new_in(session, cells, row_inputs).unwrap();
        })
        .unwrap();
    if shuffled {
        let mut order: Vec<usize> = (0..rows).collect();
        // A fixed shuffle, so every sample is the same database.
        let mut state = 0x2545_f491_4f6c_dd1d_u64;
        for i in (1..order.len()).rev() {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            order.swap(i, (state % (i as u64 + 1)) as usize);
        }
        outside
            .session(&db, |session| {
                let sheet = Sheet::get_in(session).unwrap();
                for row in order {
                    let row = Sheet::rows_in(sheet, session)[row];
                    black_box(
                        {
                            let arg = session.attach(row).unwrap();
                            row_sum::in_session(session, arg)
                        }
                        .unwrap(),
                    );
                }
            })
            .unwrap();
    } else {
        read_rows(&mut outside, &db, rows);
    }
    (db, outside)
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
                .sum()
        })
        .unwrap()
}

/// Change what nothing reads and read every row, which verifies each query by its memos.
fn passes(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, rows: usize) {
    let unrelated = outside
        .session(&*db, |session| {
            session.detach(Unrelated::get_in(session).unwrap().key())
        })
        .unwrap();
    for version in 1..=PASSES {
        Unrelated::set_version(outside, unrelated, db)
            .unwrap()
            .to(version);
        black_box(read_rows(outside, db, rows));
    }
}

fn save(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Vec<u8> {
    db.verify_persisted_memos(outside);
    rmp_serde::to_vec(&db.as_serialize(outside)).expect("the database saves")
}
