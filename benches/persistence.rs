//! Measures saving and restoring a database, and what a restored database
//! costs until its memos are verified and read again.
//!
//! Every benchmark uses the same workload: `cells` persisted inputs, one
//! persisted memo rendering each cell to a string, and a persisted summary
//! that reads every rendered string. Snapshots use MessagePack, the binary
//! format persisted payloads are stored in.
//!
//! Restored memos keep their values as the bytes they were saved as until a
//! query reads them, so restoring, reading and saving again are measured
//! separately. `read_live` is the baseline for reading the same memos from a
//! database that computed them.
//!
//! A plain `main` and one case to a process (a storage is one to a process): a case that restores reads a file that `snapshot`
//! (or `snapshot_segments`) wrote in a process before it.

use salsa::PersistenceExt;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<Sheet>
    + salsa::Has<Style>
    + salsa::Has<render>
    + salsa::Has<summary>
{
}

#[salsa::db(jars(Cell, Sheet, Style, render, summary))]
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
/// `snapshot` or `snapshot_segments` wrote. The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to
/// count the timed part alone.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cells = || -> usize {
        args.get(1)
            .expect("a number of cells")
            .parse()
            .expect("cells is a number")
    };
    let file = || args.get(2).expect("a file").as_str();
    match args.first().map(String::as_str).expect("a case") {
        "snapshot" => std::fs::write(file(), {
            let (mut db, mut outside) = computed(cells());
            save_whole(&mut outside, &mut db)
        })
        .expect("written"),
        "snapshot_segments" => {
            let saved = {
                let (mut db, mut outside) = computed(cells());
                save_segmented(&mut outside, &mut db)
            };
            let bytes = rmp_serde::to_vec(&(saved.header, saved.segments)).expect("encoded");
            std::fs::write(file(), bytes).expect("written");
        }
        "save" => save(cells()),
        "save_segments" => save_segments(cells()),
        "save_restored_unread" => save_restored_unread(&read_file(file())),
        "restore" => restore(&read_file(file())),
        "restore_segments" => restore_segments(&read_segments(file())),
        "read_live" => read_live(cells()),
        "first_read_after_restore" => first_read_after_restore(&read_file(file())),
        "verify_after_restore" => verify_after_restore(&read_file(file())),
        "verify_after_edit" => verify_after_edit(&read_file(file())),
        "verify_by_closure_after_edit" => verify_by_closure_after_edit(&read_file(file())),
        other => panic!("unknown case {other}"),
    }
}

/// What is counted of a case: its set-up is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

fn read_file(file: &str) -> Vec<u8> {
    std::fs::read(file).expect("the state is read")
}

fn read_segments(file: &str) -> Segments {
    let (header, segments): (Vec<u8>, Vec<(u32, Vec<u8>)>) =
        rmp_serde::from_slice(&read_file(file)).expect("the segments decode");
    Segments { header, segments }
}

/// Serializes a fully computed database as one snapshot.
///
/// ```text
/// setup: compute every memo
/// timed: snapshot -> MessagePack bytes
/// ```
fn save(cells: usize) {
    let (mut db, mut outside) = computed(cells);
    timed(|| black_box(save_whole(&mut outside, &mut db)));
}

/// Serializes a fully computed database as a header and one segment per
/// ingredient.
///
/// ```text
/// setup: compute every memo
/// timed: snapshot -> header and segments
/// ```
fn save_segments(cells: usize) {
    let (mut db, mut outside) = computed(cells);
    timed(|| black_box(save_segmented(&mut outside, &mut db)));
}

/// Saves a restored database again without reading any of its memos.
///
/// ```text
/// setup: restore
/// timed: snapshot -> MessagePack bytes (values still encoded)
/// ```
fn save_restored_unread(saved: &[u8]) {
    let (mut db, mut outside) = restore_whole(saved);
    timed(|| {
        let bytes = save_whole(&mut outside, &mut db);
        assert_eq!(bytes.len(), saved.len());
        black_box(bytes);
    });
}

/// Restores a whole snapshot into an empty database.
///
/// ```text
/// setup: read the snapshot
/// timed: MessagePack bytes -> database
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

/// Restores a segmented snapshot transactionally into an empty database.
///
/// ```text
/// setup: read the segments
/// timed: header -> begin restore -> each segment -> commit
/// ```
fn restore_segments(saved: &Segments) {
    let (mut db, mut outside) = TestDb::open();
    timed(|| restore_segmented_into(&mut outside, &mut db, black_box(saved)));
}

/// Reads every rendered cell of a database that computed them.
///
/// ```text
/// setup: compute every memo
/// timed: read render(0) render(1) ... (cached)
/// ```
fn read_live(cells: usize) {
    let (db, mut outside) = computed(cells);
    timed(|| black_box(read_all(&mut outside, &db)));
}

/// Reads every rendered cell of a restored database for the first time.
///
/// ```text
/// setup: restore
/// timed: read render(0) render(1) ... (verify and decode each)
/// ```
fn first_read_after_restore(saved: &[u8]) {
    let (db, mut outside) = restore_whole(saved);
    timed(|| {
        let rendered = RENDERED.load(Ordering::Relaxed);
        let total = read_all(&mut outside, &db);
        assert_eq!(RENDERED.load(Ordering::Relaxed), rendered);
        black_box(total);
    });
}

/// Verifies every persisted memo of a restored database whose inputs are
/// unchanged.
///
/// ```text
/// setup: restore
/// timed: verify every persisted memo (none runs)
/// ```
fn verify_after_restore(saved: &[u8]) {
    let (db, mut outside) = restore_whole(saved);
    timed(|| {
        let rendered = RENDERED.load(Ordering::Relaxed);
        salsa::PersistenceExt::verify_persisted_memos(black_box(&db), &mut outside);
        assert_eq!(RENDERED.load(Ordering::Relaxed), rendered);
    });
}

/// Verifies every persisted memo of a restored database after one input
/// changed.
///
/// ```text
/// setup: restore -> edit cell 0
/// timed: verify every persisted memo (render(0) and the summary run again)
/// ```
fn verify_after_edit(saved: &[u8]) {
    let (db, mut outside) = restored_with_edit(saved);
    timed(|| {
        let rendered = RENDERED.load(Ordering::Relaxed);
        salsa::PersistenceExt::verify_persisted_memos(black_box(&db), &mut outside);
        assert_eq!(RENDERED.load(Ordering::Relaxed), rendered + 1);
    });
}

/// Verifies the same edited database by flattening what each memo read
/// first, then verifying the rest.
///
/// ```text
/// setup: restore -> edit cell 0
/// timed: verify by closure -> verify the rest
/// ```
///
/// Flattened verification compares each memo against the inputs it reads,
/// without walking the queries in between.
fn verify_by_closure_after_edit(saved: &[u8]) {
    let (db, mut outside) = restored_with_edit(saved);
    timed(|| {
        let rendered = RENDERED.load(Ordering::Relaxed);
        let db = black_box(&db);
        db.verify_persisted_memos_by_closure_part(&mut outside, 0, 1);
        db.verify_persisted_memos(&mut outside);
        assert_eq!(RENDERED.load(Ordering::Relaxed), rendered + 1);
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

/// An input every rendered cell reads, which rarely changes.
#[salsa::input(persist, singleton)]
struct Style {
    #[returns(copy)]
    width: usize,
}

/// How many times `render` ran, so benchmarks can assert what they reuse.
static RENDERED: AtomicUsize = AtomicUsize::new(0);

/// A value large enough that encoding and decoding it is a measurable part of
/// saving and reading.
#[salsa::tracked(returns(ref), persist)]
fn render<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<String, salsa::Stopped> {
    RENDERED.fetch_add(1, Ordering::Relaxed);
    let width = Style::width_in(Style::get_in(query).unwrap(), query);
    Ok(format!(
        "{:>width$}",
        Cell::value_in(query.slotted(cell), query)
    ))
}

#[salsa::tracked(returns(copy), persist)]
fn summary<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)
        .iter()
        .map(|&cell| {
            {
                let arg = query.attach(cell).unwrap();
                render::in_query(query, arg)
            }
            .map(|line| line.len())
        })
        .sum::<Result<_, salsa::Stopped>>()
}

fn computed(cells: usize) -> (TestDb, salsa::Outside<TestDb>) {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            Style::new_in(session, 32).unwrap();
            let cells = (0..cells)
                .map(|value| {
                    let made = Cell::new_in(session, value).key();
                    session.detach(made)
                })
                .collect();
            Sheet::new_in(session, cells).unwrap();
        })
        .unwrap();
    let summary = outside
        .session(&db, |session| summary::in_session(session).unwrap())
        .unwrap();
    assert_eq!(summary, read_all(&mut outside, &db));
    (db, outside)
}

fn read_all(outside: &mut salsa::Outside<TestDb>, db: &TestDb) -> usize {
    outside
        .session(db, |session| {
            Sheet::cells_in(Sheet::get_in(session).unwrap(), session)
                .iter()
                .map(|&cell| {
                    {
                        let arg = session.attach(black_box(cell)).unwrap();
                        render::in_session(session, arg)
                    }
                    .unwrap()
                    .len()
                })
                .sum()
        })
        .unwrap()
}

fn restored_with_edit(saved: &[u8]) -> (TestDb, salsa::Outside<TestDb>) {
    let (mut db, mut outside) = restore_whole(saved);
    let cell = outside
        .session(&db, |session| {
            Sheet::cells_in(Sheet::get_in(session).unwrap(), session)[0]
        })
        .unwrap();
    Cell::set_value(&mut outside, cell, &mut db)
        .unwrap()
        .to(usize::MAX);
    (db, outside)
}

fn save_whole(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Vec<u8> {
    db.verify_persisted_memos(&mut *outside);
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

/// A header and each ingredient, as the bytes files would hold.
struct Segments {
    header: Vec<u8>,
    segments: Vec<(u32, Vec<u8>)>,
}

fn save_segmented(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Segments {
    db.verify_persisted_memos(&mut *outside);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    db.save_segments(
        outside,
        &mut BytesSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .expect("the database saves");
    Segments { header, segments }
}

fn restore_segmented_into(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, saved: &Segments) {
    let header: salsa::SegmentHeader =
        rmp_serde::from_slice(&saved.header).expect("the header restores");
    let restore =
        salsa::PersistenceExt::begin_restore(db, outside, header).expect("the manifest is valid");
    let mut step = restore.step();
    let _restoration = loop {
        match step {
            salsa::RestoreStep::Segment(expected) => {
                let (_, bytes) = saved
                    .segments
                    .iter()
                    .find(|(index, _)| *index == expected.index())
                    .expect("the segment is saved");
                step = expected
                    .restore(&mut rmp_serde::Deserializer::new(bytes.as_slice()))
                    .expect("the segment restores")
                    .step();
            }
            salsa::RestoreStep::Complete(complete) => break complete.commit(),
        }
    };
}

/// Collects the header and each ingredient as the bytes MessagePack writes.
struct BytesSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
}

impl salsa::SegmentSink for BytesSink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        rmp_serde::encode::write(self.header, part)
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        let mut bytes = Vec::new();
        rmp_serde::encode::write(&mut bytes, part)?;
        self.segments.push((segment.index, bytes));
        Ok(())
    }
}
