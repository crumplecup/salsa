#![cfg(feature = "persistence")]

//! A database saved as a file of chunks, and restored from it.
//!
//! The database is many nodes and a memo for each, enough that a memo ingredient is several chunks.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::container::{SaveMode, SavedFile, save};
use salsa::{Database, Setter, Storage};

trait Needs: salsa::Database + salsa::Has<Node> + salsa::Has<All> + salsa::Has<double> {}

impl Needs for Db {}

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
fn double<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    Node::value_in(query.slotted(node), query) * 2
}

#[salsa::db(jars(Node, All, double))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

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
    salsa::with_session(&db, |session| {
        let nodes = (0..NODES)
            .map(|n| {
                session
                    .detach(Node::new_in(session, n).key())
                    .to_db(&db)
                    .unwrap()
            })
            .collect();
        All::new_in(session, nodes);
    })
    .unwrap();
    db
}

/// Every node, in the order that they were made.
fn nodes(db: &Db) -> Vec<Node> {
    salsa::with_session(db, |session| {
        All::nodes_in(All::get_in(session).unwrap(), session).clone()
    })
    .unwrap()
}

/// What every node says, and so that everything is read.
fn answers(db: &Db) -> Vec<usize> {
    salsa::with_session(db, |session| {
        All::nodes_in(All::get_in(session).unwrap(), session)
            .iter()
            .map(|&node| double::in_session(session, session.adopt(node).unwrap()))
            .collect()
    })
    .unwrap()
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
    drop(db);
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
    drop(db);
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
    drop(db);
    let mut db = restored(&again);
    assert_eq!(answers(&db), expected());
    assert_eq!(RAN.load(Ordering::Relaxed), ran);
    let cloned = save(&mut db, b"", Some(&again), &third).unwrap();
    // A save to another path is the last file cloned and written onto: it has all that the last had, and what is written is the
    // header, the index and the trailer.
    assert_eq!(cloned.mode, SaveMode::Cloned);
    assert!(cloned.bytes_written < 100_000, "{cloned:?}");
    assert_eq!(
        std::fs::metadata(&third).unwrap().len() - std::fs::metadata(&second).unwrap().len(),
        cloned.bytes_written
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
    drop(db);
    let mut db = restored(&file);
    let node = nodes(&db)[NODES / 2];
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
    drop(db);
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
    drop(db);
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
    drop(db);
    let mut db = restored(&file);
    answers(&db);
    save(&mut db, b"second", Some(&file), &path).unwrap();
    assert_eq!(SavedFile::open(&path).unwrap().host().unwrap(), b"second");
    drop(db);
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

/// A file saved onto, `generations` times, each with one node changed: the file and what each save wrote.
fn appended_generations(
    directory: &std::path::Path,
    generations: usize,
) -> (PathBuf, Vec<salsa::container::SaveStats>, Vec<usize>) {
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    let mut stats = vec![save(&mut db, b"", None, &path).unwrap()];
    let mut want = expected();
    let mut sizes = vec![std::fs::metadata(&path).unwrap().len() as usize];
    drop(db);
    for generation in 1..=generations {
        let file = SavedFile::open(&path).unwrap();
        let mut db = restored(&file);
        let node = nodes(&db)[generation * 7];
        node.set_value(&mut db).to(1_000 + generation);
        want[generation * 7] = (1_000 + generation) * 2;
        assert_eq!(answers(&db), want, "generation {generation}");
        stats.push(save(&mut db, b"", Some(&file), &path).unwrap());
        sizes.push(std::fs::metadata(&path).unwrap().len() as usize);
    }
    (path, stats, sizes)
}

#[test]
fn a_save_onto_the_file_it_was_restored_from_writes_only_what_changed() {
    let _exclusive = exclusive();
    let directory = directory("append");
    let (path, stats, sizes) = appended_generations(&directory, 3);
    let whole = stats[0].bytes;
    for (generation, made) in stats.iter().enumerate().skip(1) {
        assert_eq!(
            made.mode,
            SaveMode::Appended,
            "generation {generation}: {made:?}"
        );
        // One node of sixty thousand changed: a chunk of it, and the memo chunk of it, and the header and index.
        assert!(
            made.bytes_written * 5 < whole,
            "generation {generation} wrote {} of {whole}: {made:?}",
            made.bytes_written
        );
        // The input is cut into chunks as the memos are, and the ones that nothing wrote are not written again: of the thousands of
        // entries, the run that has the one that changed.
        let node = made
            .ingredients
            .iter()
            .find(|i| i.name == "Node")
            .expect("the input is saved");
        assert!(node.chunks > 3, "{node:?}");
        assert!(
            node.chunks_reused + 2 >= node.chunks,
            "generation {generation}: {node:?}"
        );
        // The file is the file before, and what was written.
        assert_eq!(
            sizes[generation] - sizes[generation - 1],
            made.bytes_written as usize
        );
    }
    // What is read from it is the last save, and nothing runs for it.
    let ran = RAN.load(Ordering::Relaxed);
    let db = restored(&SavedFile::open(&path).unwrap());
    let mut want = expected();
    for generation in 1..=3 {
        want[generation * 7] = (1_000 + generation) * 2;
    }
    assert_eq!(answers(&db), want);
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_save_that_did_not_finish_leaves_the_state_before_it() {
    let _exclusive = exclusive();
    let directory = directory("unfinished");
    let (path, _, sizes) = appended_generations(&directory, 2);
    let mut want = expected();
    want[7] = 1_001 * 2;
    want[14] = 1_002 * 2;
    let mut want_before = expected();
    want_before[7] = 1_001 * 2;

    // The last save was cut off after most of what it wrote: the file is as the save before it left it, and its end is not a trailer.
    let bytes = std::fs::read(&path).unwrap();
    let cut = sizes[1] + (sizes[2] - sizes[1]) * 3 / 4;
    std::fs::write(&path, &bytes[..cut]).unwrap();
    let before = SavedFile::open(&path).expect("the save before is found");
    assert_eq!(answers(&restored(&before)), want_before);

    // Or it is whole and has bytes after it that nothing wrote.
    std::fs::write(&path, &bytes).unwrap();
    let mut with_garbage = bytes.clone();
    with_garbage.extend_from_slice(b"not what a save wrote, not even a little");
    std::fs::write(&path, &with_garbage).unwrap();
    let after = SavedFile::open(&path).expect("the save is found before what follows it");
    assert_eq!(answers(&restored(&after)), want);

    // A save onto it cuts what follows the last whole save off, and is whole.
    let mut db = restored(&after);
    let node = nodes(&db)[21];
    node.set_value(&mut db).to(77);
    let made = save(&mut db, b"", Some(&after), &path).unwrap();
    assert_eq!(made.mode, SaveMode::Appended);
    assert_eq!(
        std::fs::metadata(&path).unwrap().len() as usize,
        sizes[2] + made.bytes_written as usize,
        "the garbage is not carried"
    );
    want[21] = 154;
    drop(db);
    assert_eq!(answers(&restored(&SavedFile::open(&path).unwrap())), want);
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_file_with_much_of_it_dead_is_written_whole_again() {
    let _exclusive = exclusive();
    let directory = directory("dead");
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    let first = save(&mut db, b"", None, &path).unwrap();
    // Every node changes, so what each save writes of the memos is a file's worth, and what it leaves is dead.
    let mut modes = Vec::new();
    drop(db);
    for generation in 1..=6 {
        let file = SavedFile::open(&path).unwrap();
        let mut db = restored(&file);
        for (n, node) in nodes(&db).into_iter().enumerate() {
            node.set_value(&mut db).to(n + generation);
        }
        answers(&db);
        let made = save(&mut db, b"", Some(&file), &path).unwrap();
        modes.push(made.mode);
        assert!(
            made.bytes < first.bytes * 3,
            "the file does not grow without end: generation {generation} is {} of {}",
            made.bytes,
            first.bytes
        );
    }
    assert!(modes.contains(&SaveMode::Whole), "{modes:?}");
    assert!(modes.contains(&SaveMode::Appended), "{modes:?}");
    let want: Vec<usize> = (0..NODES).map(|n| (n + 6) * 2).collect();
    assert_eq!(answers(&restored(&SavedFile::open(&path).unwrap())), want);
    std::fs::remove_dir_all(directory).ok();
}
