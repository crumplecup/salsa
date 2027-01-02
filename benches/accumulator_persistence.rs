//! Measures persisting accumulated values, and collecting them from a restored
//! database without running the queries that accumulated them.
//!
//! Every benchmark uses the same workload: `cells` persisted inputs, a
//! persisted check of each that accumulates a diagnostic for every fourth
//! cell, and a persisted root that runs every check. `collect_live` is the
//! baseline for collecting the same diagnostics from a database that computed
//! them.
//!
//! A plain `main` and one case to a process (a storage is one to a process): a case that restores reads a file that `snapshot` wrote.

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

/// One case to a process, as a storage is one to a process: the case, the number of cells, and for a case that restores the file that
/// `snapshot` wrote in a process before it. The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on
/// to count the timed part alone.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cells = || -> usize {
        args.get(1)
            .expect("a number of cells")
            .parse()
            .expect("cells is a number")
    };
    let file = || args.get(2).expect("a file").as_str();
    let read = || std::fs::read(file()).expect("the state is read");
    match args.first().map(String::as_str).expect("a case") {
        "snapshot" => std::fs::write(file(), {
            let (mut db, mut outside) = computed(cells());
            save_whole(&mut outside, &mut db)
        })
        .expect("written"),
        "save" => save(cells()),
        "restore" => restore(&read()),
        "collect_live" => collect_live(cells()),
        "collect_after_restore" => collect_after_restore(cells(), &read()),
        other => panic!("unknown case {other}"),
    }
}

/// What is counted of a case: its set-up is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

/// Serializes a computed database with its accumulated diagnostics.
///
/// ```text
/// setup: run every check
/// timed: snapshot (memos, contributions, diagnostics) -> MessagePack bytes
/// ```
fn save(cells: usize) {
    let (mut db, mut outside) = computed(cells);
    timed(|| black_box(save_whole(&mut outside, &mut db)));
}

/// Restores a snapshot with accumulated diagnostics into an empty database.
///
/// ```text
/// setup: read the snapshot
/// timed: MessagePack bytes -> empty database
/// ```
fn restore(saved: &[u8]) {
    let (mut db, mut outside) = TestDb::open();
    timed(|| {
        salsa::PersistenceExt::try_deserialize(
            &mut db,
            &mut outside,
            &mut rmp_serde::Deserializer::new(black_box(saved)),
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
fn collect_live(cells: usize) {
    let (db, mut outside) = computed(cells);
    timed(|| assert_eq!(collect(&mut outside, &db), cells.div_ceil(4)));
}

/// Collects the diagnostics of a restored database for the first time.
///
/// ```text
/// setup: restore
/// timed: collect root's diagnostics (verify and decode)
/// ```
///
/// The restored contributions are walked and their diagnostics decoded. No
/// check runs again.
fn collect_after_restore(cells: usize, saved: &[u8]) {
    let (db, mut outside) = restore_whole(saved);
    timed(|| {
        let checked = CHECKED.load(Ordering::Relaxed);
        let diagnostics = collect(&mut outside, &db);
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
    cells: Vec<salsa::Detached<Cell, TestDb>>,
}

#[salsa::accumulator(persist)]
#[derive(serde::Serialize, serde::Deserialize)]
struct Diagnostic(String);

/// How many times `check` ran, so benchmarks can assert what they reuse.
static CHECKED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn check<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<usize, salsa::Stopped> {
    CHECKED.fetch_add(1, Ordering::Relaxed);
    let value = Cell::value_in(query.slotted(cell), query);
    if value.is_multiple_of(4) {
        Diagnostic(format!("cell {value} is a multiple of four")).accumulate_in(query);
    }
    Ok(value)
}

#[salsa::tracked(returns(copy), persist)]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)
        .iter()
        .map(|&cell| {
            {
                let arg = query.attach(cell).unwrap();
                check::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .sum::<Result<_, salsa::Stopped>>()
}

fn computed(cells: usize) -> (TestDb, salsa::Outside<TestDb>) {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let cells = (0..cells)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            Sheet::new_in(session, cells).unwrap();
            root::in_session(session).unwrap();
        })
        .unwrap();
    (db, outside)
}

fn collect(outside: &mut salsa::Outside<TestDb>, db: &TestDb) -> usize {
    outside
        .session(black_box(db), |session| {
            root::accumulated_in::<Diagnostic, _>(session)
                .unwrap()
                .len()
        })
        .unwrap()
}

fn save_whole(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Vec<u8> {
    db.verify_persisted_memos(outside);
    rmp_serde::to_vec(&db.as_serialize(outside)).expect("the database saves")
}

fn restore_whole(saved: &[u8]) -> (TestDb, salsa::Outside<TestDb>) {
    let (mut db, mut outside) = TestDb::open();
    salsa::PersistenceExt::try_deserialize(
        &mut db,
        &mut outside,
        &mut rmp_serde::Deserializer::new(saved),
    )
    .expect("the snapshot restores");
    (db, outside)
}
