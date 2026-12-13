#![cfg(all(feature = "persistence", feature = "inventory"))]

//! A database saved as a file of chunks, and restored from it.
//!
//! The database is many nodes and a memo for each, enough that a memo ingredient is several chunks.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::container::{SavedFile, save};
use salsa::{Database, Setter, Storage};

const NODES: usize = 60_000;

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct All {
    #[returns(ref)]
    nodes: Vec<Node>,
}

/// How many times `double` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn double(db: &dyn Database, node: Node) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    node.value(db) * 2
}

#[salsa::db]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl Database for Db {}

/// The tests count what ran, which is of the whole process.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn exclusive() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn directory(test: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("salsa-container-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn live() -> Db {
    let db = Db::default();
    let nodes = (0..NODES).map(|n| Node::new(&db, n)).collect();
    All::new(&db, nodes);
    db
}

/// What every node says, and so that everything is read.
fn answers(db: &dyn Database) -> Vec<usize> {
    All::get(db)
        .nodes(db)
        .iter()
        .map(|&node| double(db, node))
        .collect()
}

fn expected() -> Vec<usize> {
    (0..NODES).map(|n| n * 2).collect()
}

fn restored(file: &SavedFile) -> Db {
    let mut db = Db::default();
    file.restore(&mut db, &|_| true).expect("the file restores");
    db
}

#[test]
fn a_restored_database_answers_as_it_was_saved_and_runs_nothing() {
    let _exclusive = exclusive();
    let directory = directory("round_trip");
    let path = directory.join("db.saved");
    let mut db = live();
    assert_eq!(answers(&db), expected());
    let stats = save(&mut db, b"the host", None, &path).expect("the database saves");
    assert!(stats.chunks > 2, "the memos are cut into chunks: {stats:?}");
    assert_eq!(stats.chunks_reused, 0);

    let file = SavedFile::open(&path).expect("the file opens");
    assert_eq!(file.host().unwrap(), b"the host");
    let ran = RAN.load(Ordering::Relaxed);
    let restored = restored(&file);
    assert_eq!(answers(&restored), expected());
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_save_after_a_restore_copies_what_nothing_changed() {
    let _exclusive = exclusive();
    let directory = directory("reuse");
    let (first, second, third) = (
        directory.join("1.saved"),
        directory.join("2.saved"),
        directory.join("3.saved"),
    );
    let mut db = live();
    answers(&db);
    let written = save(&mut db, b"", None, &first).unwrap();

    let file = SavedFile::open(&first).unwrap();
    let mut db = restored(&file);
    assert_eq!(answers(&db), expected());
    let ran = RAN.load(Ordering::Relaxed);
    let stats = save(&mut db, b"", Some(&file), &second).unwrap();
    assert_eq!(RAN.load(Ordering::Relaxed), ran);
    assert_eq!(
        stats.chunks_reused, stats.chunks,
        "everything is as it was: {stats:?}"
    );
    assert!(
        stats.bytes_reused > written.bytes / 2,
        "{stats:?} of {written:?}"
    );

    // What was copied is as good as what was written.
    let again = SavedFile::open(&second).unwrap();
    let mut db = restored(&again);
    assert_eq!(answers(&db), expected());
    assert_eq!(RAN.load(Ordering::Relaxed), ran);
    save(&mut db, b"", Some(&again), &third).unwrap();
    assert_eq!(
        std::fs::metadata(&second).unwrap().len(),
        std::fs::metadata(&third).unwrap().len()
    );
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_save_after_a_change_writes_what_changed_and_copies_the_rest() {
    let _exclusive = exclusive();
    let directory = directory("change");
    let (first, second) = (directory.join("1.saved"), directory.join("2.saved"));
    let mut db = live();
    answers(&db);
    save(&mut db, b"", None, &first).unwrap();

    let file = SavedFile::open(&first).unwrap();
    let mut db = restored(&file);
    let node = All::get(&db).nodes(&db)[NODES / 2];
    node.set_value(&mut db).to(7);
    let mut want = expected();
    want[NODES / 2] = 14;
    assert_eq!(answers(&db), want);
    let stats = save(&mut db, b"", Some(&file), &second).unwrap();
    assert!(
        stats.chunks_reused > 0,
        "most chunks are as they were: {stats:?}"
    );
    assert!(
        stats.chunks_reused < stats.chunks,
        "the chunk of what changed is written: {stats:?}"
    );

    let again = SavedFile::open(&second).unwrap();
    let ran = RAN.load(Ordering::Relaxed);
    let db = restored(&again);
    assert_eq!(answers(&db), want);
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_chunk_that_is_not_restored_is_run_again_when_it_is_read() {
    let _exclusive = exclusive();
    let directory = directory("skip");
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    save(&mut db, b"", None, &path).unwrap();

    let file = SavedFile::open(&path).unwrap();
    let mut db = Db::default();
    let stats = file
        .restore(&mut db, &|chunk| {
            assert!(chunk.skippable, "{chunk:?}");
            assert_eq!(chunk.ingredient, "double");
            // Every other one, and not the first, which has what the memos refer to: it is not asked.
            chunk.number % 2 == 1
        })
        .unwrap();
    assert!(
        stats.chunks_skipped > 0 && stats.chunks_restored > 0,
        "{stats:?}"
    );
    let skipped_memos: u64 = file
        .chunks()
        .filter(|chunk| chunk.skippable && chunk.number % 2 == 0)
        .map(|chunk| chunk.entries)
        .sum();

    let ran = RAN.load(Ordering::Relaxed);
    assert_eq!(answers(&db), expected());
    assert_eq!(
        RAN.load(Ordering::Relaxed) - ran,
        skipped_memos as usize,
        "what was left out is what ran again"
    );
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_file_that_is_not_whole_is_refused() {
    let _exclusive = exclusive();
    let directory = directory("damaged");
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    save(&mut db, b"", None, &path).unwrap();
    let bytes = std::fs::read(&path).unwrap();

    let damaged = directory.join("damaged.saved");
    for length in [0, 7, 24, bytes.len() / 2, bytes.len() - 1] {
        std::fs::write(&damaged, &bytes[..length]).unwrap();
        assert!(
            SavedFile::open(&damaged).is_err(),
            "{length} of {} bytes",
            bytes.len()
        );
    }
    std::fs::write(&damaged, b"not a saved database at all, not even a little").unwrap();
    assert!(SavedFile::open(&damaged).is_err());
    // The end of the file says the index is somewhere else.
    let mut lying = bytes.clone();
    let at = lying.len() - 16;
    lying[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    std::fs::write(&damaged, &lying).unwrap();
    assert!(SavedFile::open(&damaged).is_err());
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_database_is_saved_over_the_file_it_was_restored_from() {
    let _exclusive = exclusive();
    let directory = directory("over");
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    save(&mut db, b"first", None, &path).unwrap();

    let file = SavedFile::open(&path).unwrap();
    let mut db = restored(&file);
    answers(&db);
    save(&mut db, b"second", Some(&file), &path).unwrap();
    assert_eq!(SavedFile::open(&path).unwrap().host().unwrap(), b"second");
    let db = restored(&SavedFile::open(&path).unwrap());
    assert_eq!(answers(&db), expected());
    // Nothing is left beside it: not what was written, and not the file that was replaced.
    let mut names: Vec<_> = std::fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["db.saved"]);
    std::fs::remove_dir_all(directory).ok();
}
