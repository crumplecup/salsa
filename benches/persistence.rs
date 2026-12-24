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
//! Database-owning benchmarks use single-iteration samples to avoid batching
//! multiple databases, and 20 samples to keep their setup cost bounded.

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

/// Serializes a fully computed database as one snapshot.
///
/// ```text
/// setup: compute every memo
/// timed: snapshot -> MessagePack bytes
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

/// Serializes a fully computed database as a header and one segment per
/// ingredient.
///
/// ```text
/// setup: compute every memo
/// timed: header, segment, segment, ... -> MessagePack bytes
/// ```
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn save_segments(bencher: divan::Bencher, cells: usize) {
    bencher
        .with_inputs(|| computed(cells))
        .bench_local_refs(|db| {
            let saved = save_segmented(db);
            black_box(saved);
        });
}

/// Saves a restored database again without reading any of its memos.
///
/// ```text
/// setup: compute -> save -> restore
/// timed: snapshot -> MessagePack bytes (values still encoded)
/// ```
///
/// Values that were never decoded are written back as the bytes they were
/// read from, so this measures the snapshot structure without value encoding.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn save_restored_unread(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher
        .with_inputs(|| restore_whole(&saved))
        .bench_local_refs(|db| {
            let bytes = save_whole(db);
            assert_eq!(bytes.len(), saved.len());
            black_box(bytes);
        });
}

/// Restores a whole snapshot into an empty database.
///
/// ```text
/// setup: compute -> save
/// timed: MessagePack bytes -> empty database
/// ```
///
/// Restoring decodes keys, dependencies and revisions, but not memo values.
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

/// Restores a segmented snapshot transactionally into an empty database.
///
/// ```text
/// setup: compute -> save segments
/// timed: begin -> segment, segment, ... -> commit
/// ```
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn restore_segments(bencher: divan::Bencher, cells: usize) {
    let saved = save_segmented(&mut computed(cells));
    bencher
        .with_inputs(TestDb::default)
        .bench_local_refs(|db| restore_segmented_into(db, black_box(&saved)));
}

/// Reads every rendered cell of a database that computed them.
///
/// ```text
/// setup: compute every memo
/// timed: read render(0) render(1) ... (cached)
/// ```
///
/// The baseline for `first_read_after_restore`.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn read_live(bencher: divan::Bencher, cells: usize) {
    bencher
        .with_inputs(|| computed(cells))
        .bench_local_refs(|db| {
            let total = read_all(db);
            black_box(total);
        });
}

/// Reads every rendered cell of a restored database for the first time.
///
/// ```text
/// setup: compute -> save -> restore
/// timed: read render(0) render(1) ... (verify and decode each)
/// ```
///
/// Each read verifies the restored memo against the restored inputs and
/// decodes its value. No query runs again.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn first_read_after_restore(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher
        .with_inputs(|| restore_whole(&saved))
        .bench_local_refs(|db| {
            let rendered = RENDERED.load(Ordering::Relaxed);
            let total = read_all(db);
            assert_eq!(RENDERED.load(Ordering::Relaxed), rendered);
            black_box(total);
        });
}

/// Verifies every persisted memo of a restored database whose inputs are
/// unchanged.
///
/// ```text
/// setup: compute -> save -> restore
/// timed: verify every persisted memo (all unchanged)
/// ```
///
/// A host runs this before saving again. Nothing is decoded and no query runs.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn verify_after_restore(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher
        .with_inputs(|| restore_whole(&saved))
        .bench_local_refs(|db| {
            let rendered = RENDERED.load(Ordering::Relaxed);
            salsa::PersistenceExt::verify_persisted_memos(black_box(db));
            assert_eq!(RENDERED.load(Ordering::Relaxed), rendered);
        });
}

/// Verifies every persisted memo of a restored database after one input
/// changed.
///
/// ```text
/// setup: compute -> save -> restore -> edit cell 0
/// timed: verify every persisted memo (render(0) and the summary run again)
/// ```
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn verify_after_edit(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher
        .with_inputs(|| restored_with_edit(&saved))
        .bench_local_refs(|db| {
            let rendered = RENDERED.load(Ordering::Relaxed);
            salsa::PersistenceExt::verify_persisted_memos(black_box(db));
            assert_eq!(RENDERED.load(Ordering::Relaxed), rendered + 1);
        });
}

/// Verifies the same edited database by flattening what each memo read
/// first, then verifying the rest.
///
/// ```text
/// setup: compute -> save -> restore -> edit cell 0
/// timed: verify by closure -> verify the rest
/// ```
///
/// Flattened verification compares each memo against the inputs it reads,
/// without walking the queries in between.
#[divan::bench(args = CELLS, sample_count = 20, sample_size = 1)]
fn verify_by_closure_after_edit(bencher: divan::Bencher, cells: usize) {
    let saved = save_whole(&mut computed(cells));
    bencher
        .with_inputs(|| restored_with_edit(&saved))
        .bench_local_refs(|db| {
            let rendered = RENDERED.load(Ordering::Relaxed);
            let db = black_box(db);
            db.verify_persisted_memos_by_closure_part(0, 1);
            db.verify_persisted_memos();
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
    cells: Vec<Cell>,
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> String {
    RENDERED.fetch_add(1, Ordering::Relaxed);
    let width = Style::width_in(Style::get_in(query).unwrap(), query);
    format!("{:>width$}", Cell::value_in(query.slotted(cell), query))
}

#[salsa::tracked(returns(copy), persist)]
fn summary<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> usize {
    Sheet::cells_in(Sheet::get_in(query).unwrap(), query)
        .iter()
        .map(|&cell| render::in_query(query, query.adopt(cell).unwrap()).len())
        .sum()
}

fn computed(cells: usize) -> TestDb {
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        Style::new_in(session, 32);
        let cells = (0..cells)
            .map(|value| {
                session
                    .detach(Cell::new_in(session, value).key())
                    .to_db(&db)
                    .unwrap()
            })
            .collect();
        Sheet::new_in(session, cells);
    })
    .unwrap();
    let summary = salsa::with_session(&db, |session| summary::in_session(session)).unwrap();
    assert_eq!(summary, read_all(&db));
    db
}

fn read_all(db: &TestDb) -> usize {
    salsa::with_session(db, |session| {
        Sheet::cells_in(Sheet::get_in(session).unwrap(), session)
            .iter()
            .map(|&cell| render::in_session(session, session.adopt(black_box(cell)).unwrap()).len())
            .sum()
    })
    .unwrap()
}

fn restored_with_edit(saved: &[u8]) -> TestDb {
    let mut db = restore_whole(saved);
    let cell = salsa::with_session(&db, |session| {
        Sheet::cells_in(Sheet::get_in(session).unwrap(), session)[0]
    })
    .unwrap();
    cell.set_value(&mut db).to(usize::MAX);
    db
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

/// A header and each ingredient, as the bytes files would hold.
struct Segments {
    header: Vec<u8>,
    segments: Vec<(u32, Vec<u8>)>,
}

fn save_segmented(db: &mut TestDb) -> Segments {
    db.verify_persisted_memos();
    let mut header = Vec::new();
    let mut segments = Vec::new();
    db.save_segments(&mut BytesSink {
        header: &mut header,
        segments: &mut segments,
    })
    .expect("the database saves");
    Segments { header, segments }
}

fn restore_segmented_into(db: &mut TestDb, saved: &Segments) {
    let header: salsa::SegmentHeader =
        rmp_serde::from_slice(&saved.header).expect("the header restores");
    let mut restore =
        salsa::PersistenceExt::begin_restore(db, header).expect("the manifest is valid");
    for (index, bytes) in &saved.segments {
        restore
            .restore_segment(*index, &mut rmp_serde::Deserializer::new(bytes.as_slice()))
            .expect("the segment restores");
    }
    restore.commit().expect("the snapshot commits");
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
