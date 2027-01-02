#![cfg(feature = "persistence")]

//! A database saved as a file of chunks, and restored from it.
//!
//! The database is many nodes and a memo for each, enough that a memo ingredient is several chunks.

#[path = "common/process.rs"]
mod process;

use std::path::PathBuf;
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
    nodes: Vec<salsa::Detached<Node, Db>>,
}

/// How many times `double` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    Ok(Node::value_in(query.slotted(node), query) * 2)
}

#[salsa::db(jars(Node, All, double))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

/// An empty directory for the test, which the test's other processes find by the path that is carried to them.
fn directory(test: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("salsa-container-{test}"));
    std::fs::remove_dir_all(&directory).ok();
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn live() -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            let nodes = (0..NODES)
                .map(|n| {
                    let made = Node::new_in(session, n).key();
                    session.detach(made)
                })
                .collect();
            All::new_in(session, nodes).unwrap();
        })
        .unwrap();
    (db, outside)
}

/// Every node, in the order that they were made.
fn nodes(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<salsa::Detached<Node, Db>> {
    outside
        .session(db, |session| {
            All::nodes_in(All::get_in(session).unwrap(), session).clone()
        })
        .unwrap()
}

/// What every node says, and so that everything is read.
fn answers(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<usize> {
    outside
        .session(db, |session| {
            All::nodes_in(All::get_in(session).unwrap(), session)
                .iter()
                .map(|&node| double::in_session(session, session.attach(node).unwrap()).unwrap())
                .collect()
        })
        .unwrap()
}

fn expected() -> Vec<usize> {
    (0..NODES).map(|n| n * 2).collect()
}

fn restored(file: &SavedFile) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    file.restore(&mut outside, &mut db, &|_| true)
        .expect("the file restores");
    (db, outside)
}

#[test]
fn a_restored_database_answers_as_it_was_saved_and_runs_nothing() {
    const TEST: &str = "a_restored_database_answers_as_it_was_saved_and_runs_nothing";
    process::across_restart(
        TEST,
        || {
            let directory = directory("round_trip");
            let path = directory.join("db.saved");
            let (mut db, mut outside) = live();
            assert_eq!(answers(&mut outside, &db), expected());
            let stats =
                save(&mut outside, &mut db, b"the host", None, &path).expect("the database saves");
            assert!(stats.chunks > 2, "the memos are cut into chunks: {stats:?}");
            assert_eq!(stats.chunks_reused, 0);
            directory
        },
        |directory| {
            let file = SavedFile::open(&directory.join("db.saved")).expect("the file opens");
            assert_eq!(file.host().unwrap(), b"the host");
            let (restored, mut outside) = restored(&file);
            assert_eq!(answers(&mut outside, &restored), expected());
            assert_eq!(RAN.load(Ordering::Relaxed), 0, "nothing ran again");
            std::fs::remove_dir_all(directory).ok();
        },
    );
}

#[test]
fn a_save_after_a_restore_copies_what_nothing_changed() {
    const TEST: &str = "a_save_after_a_restore_copies_what_nothing_changed";
    // Three processes: one saves, one restores that and saves again, one restores that and saves to a third path.
    process::across_restarts::<(PathBuf, u64)>(TEST, 3, |stage, carried| match stage {
        0 => {
            let directory = directory("reuse");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            let written =
                save(&mut outside, &mut db, b"", None, &directory.join("1.saved")).unwrap();
            (directory, written.bytes)
        }
        1 => {
            let (directory, written) = carried.unwrap();
            let file = SavedFile::open(&directory.join("1.saved")).unwrap();
            let (mut db, mut outside) = restored(&file);
            assert_eq!(answers(&mut outside, &db), expected());
            let ran = RAN.load(Ordering::Relaxed);
            assert_eq!(ran, 0, "the restore ran nothing");
            let stats = save(
                &mut outside,
                &mut db,
                b"",
                Some(&file),
                &directory.join("2.saved"),
            )
            .unwrap();
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
            assert_eq!(
                stats.chunks_reused, stats.chunks,
                "everything is as it was: {stats:?}"
            );
            assert!(stats.bytes_reused > written / 2, "{stats:?} of {written:?}");
            (directory, written)
        }
        _ => {
            // What was copied is as good as what was written.
            let (directory, written) = carried.unwrap();
            let (second, third) = (directory.join("2.saved"), directory.join("3.saved"));
            let again = SavedFile::open(&second).unwrap();
            let (mut db, mut outside) = restored(&again);
            assert_eq!(answers(&mut outside, &db), expected());
            assert_eq!(RAN.load(Ordering::Relaxed), 0);
            let cloned = save(&mut outside, &mut db, b"", Some(&again), &third).unwrap();
            // A save to another path is the last file cloned and written onto: it has all that the last had, and what is written is the
            // header, the index and the trailer.
            assert_eq!(cloned.mode, SaveMode::Cloned);
            assert!(cloned.bytes_written < 100_000, "{cloned:?}");
            assert_eq!(
                std::fs::metadata(&third).unwrap().len()
                    - std::fs::metadata(&second).unwrap().len(),
                cloned.bytes_written
            );
            std::fs::remove_dir_all(&directory).ok();
            (directory, written)
        }
    });
}

#[test]
fn a_save_after_a_change_writes_what_changed_and_copies_the_rest() {
    const TEST: &str = "a_save_after_a_change_writes_what_changed_and_copies_the_rest";
    let mut want = expected();
    want[NODES / 2] = 14;
    process::across_restarts::<PathBuf>(TEST, 3, |stage, carried| match stage {
        0 => {
            let directory = directory("change");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            save(&mut outside, &mut db, b"", None, &directory.join("1.saved")).unwrap();
            directory
        }
        1 => {
            let directory = carried.unwrap();
            let file = SavedFile::open(&directory.join("1.saved")).unwrap();
            let (mut db, mut outside) = restored(&file);
            let node = nodes(&mut outside, &db)[NODES / 2];
            Node::set_value(&mut outside, node, &mut db).unwrap().to(7);
            assert_eq!(answers(&mut outside, &db), want);
            let stats = save(
                &mut outside,
                &mut db,
                b"",
                Some(&file),
                &directory.join("2.saved"),
            )
            .unwrap();
            assert!(
                stats.chunks_reused > 0,
                "most chunks are as they were: {stats:?}"
            );
            assert!(
                stats.chunks_reused < stats.chunks,
                "the chunk of what changed is written: {stats:?}"
            );
            directory
        }
        _ => {
            let directory = carried.unwrap();
            let (db, mut outside) = restored(&SavedFile::open(&directory.join("2.saved")).unwrap());
            assert_eq!(answers(&mut outside, &db), want);
            assert_eq!(RAN.load(Ordering::Relaxed), 0, "nothing ran again");
            std::fs::remove_dir_all(&directory).ok();
            directory
        }
    });
}

#[test]
fn a_chunk_that_is_not_restored_is_run_again_when_it_is_read() {
    const TEST: &str = "a_chunk_that_is_not_restored_is_run_again_when_it_is_read";
    process::across_restart(
        TEST,
        || {
            let directory = directory("skip");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            save(
                &mut outside,
                &mut db,
                b"",
                None,
                &directory.join("db.saved"),
            )
            .unwrap();
            directory
        },
        |directory| {
            let file = SavedFile::open(&directory.join("db.saved")).unwrap();
            let (mut db, mut outside) = Db::open();
            let (stats, restoration) = file
                .restore(&mut outside, &mut db, &|chunk| {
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
            assert_eq!(
                restoration.saved_at(),
                salsa::plumbing::current_revision(&db)
            );
            let skipped_memos: u64 = file
                .chunks()
                .filter(|chunk| chunk.skippable && chunk.number % 2 == 0)
                .map(|chunk| chunk.entries)
                .sum();

            assert_eq!(answers(&mut outside, &db), expected());
            assert_eq!(
                RAN.load(Ordering::Relaxed),
                skipped_memos as usize,
                "what was left out is what ran again"
            );
            std::fs::remove_dir_all(directory).ok();
        },
    );
}

#[test]
fn a_file_that_is_not_whole_is_refused() {
    let directory = directory("damaged");
    let path = directory.join("db.saved");
    let (mut db, mut outside) = live();
    answers(&mut outside, &db);
    save(&mut outside, &mut db, b"", None, &path).unwrap();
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
    const TEST: &str = "a_database_is_saved_over_the_file_it_was_restored_from";
    process::across_restarts::<PathBuf>(TEST, 3, |stage, carried| match stage {
        0 => {
            let directory = directory("over");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            save(
                &mut outside,
                &mut db,
                b"first",
                None,
                &directory.join("db.saved"),
            )
            .unwrap();
            directory
        }
        1 => {
            let directory = carried.unwrap();
            let path = directory.join("db.saved");
            let file = SavedFile::open(&path).unwrap();
            let (mut db, mut outside) = restored(&file);
            answers(&mut outside, &db);
            save(&mut outside, &mut db, b"second", Some(&file), &path).unwrap();
            assert_eq!(SavedFile::open(&path).unwrap().host().unwrap(), b"second");
            directory
        }
        _ => {
            let directory = carried.unwrap();
            let (db, mut outside) =
                restored(&SavedFile::open(&directory.join("db.saved")).unwrap());
            assert_eq!(answers(&mut outside, &db), expected());
            // Nothing is left beside it: not what was written, and not the file that was replaced.
            let mut names: Vec<_> = std::fs::read_dir(&directory)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            assert_eq!(names, ["db.saved"]);
            std::fs::remove_dir_all(&directory).ok();
            directory
        }
    });
}

/// What of a save the tests ask about.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Made {
    bytes: u64,
    bytes_written: u64,
    appended: bool,
    node_chunks: u64,
    node_chunks_reused: u64,
}

impl Made {
    fn of(stats: &salsa::container::SaveStats) -> Self {
        let node = stats.ingredients.iter().find(|i| i.name == "Node");
        Made {
            bytes: stats.bytes,
            bytes_written: stats.bytes_written,
            appended: stats.mode == SaveMode::Appended,
            node_chunks: node.map_or(0, |n| n.chunks),
            node_chunks_reused: node.map_or(0, |n| n.chunks_reused),
        }
    }
}

/// A file saved onto, one generation at a time, each in a process of its own: the file, what each save wrote, and its size after.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Generations {
    directory: PathBuf,
    made: Vec<Made>,
    sizes: Vec<usize>,
}

impl Generations {
    fn path(&self) -> PathBuf {
        self.directory.join("db.saved")
    }

    /// Stage 0 saves the first state, and stage `n` restores the file and saves it again with one node changed.
    fn stage(stage: usize, test: &str, carried: Option<Self>) -> Self {
        let mut want = expected();
        for generation in 1..stage {
            want[generation * 7] = (1_000 + generation) * 2;
        }
        let mut this = carried.unwrap_or_else(|| Generations {
            directory: directory(test),
            made: Vec::new(),
            sizes: Vec::new(),
        });
        let path = this.path();
        if stage == 0 {
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            this.made.push(Made::of(
                &save(&mut outside, &mut db, b"", None, &path).unwrap(),
            ));
        } else {
            let file = SavedFile::open(&path).unwrap();
            let (mut db, mut outside) = restored(&file);
            let node = nodes(&mut outside, &db)[stage * 7];
            Node::set_value(&mut outside, node, &mut db)
                .unwrap()
                .to(1_000 + stage);
            want[stage * 7] = (1_000 + stage) * 2;
            assert_eq!(answers(&mut outside, &db), want, "generation {stage}");
            this.made.push(Made::of(
                &save(&mut outside, &mut db, b"", Some(&file), &path).unwrap(),
            ));
        }
        this.sizes
            .push(std::fs::metadata(&path).unwrap().len() as usize);
        this
    }
}

#[test]
fn a_save_onto_the_file_it_was_restored_from_writes_only_what_changed() {
    const TEST: &str = "a_save_onto_the_file_it_was_restored_from_writes_only_what_changed";
    // The first process saves, the next three each restore the file and save onto it, and the last reads what that came to.
    let this = process::across_restarts::<Generations>(TEST, 5, |stage, carried| {
        if stage <= 3 {
            return Generations::stage(stage, TEST, carried);
        }
        let this = carried.unwrap();
        let whole = this.made[0].bytes;
        for (generation, made) in this.made.iter().enumerate().skip(1) {
            assert!(made.appended, "generation {generation}: {made:?}");
            // One node of sixty thousand changed: a chunk of it, and the memo chunk of it, and the header and index.
            assert!(
                made.bytes_written * 5 < whole,
                "generation {generation} wrote {} of {whole}: {made:?}",
                made.bytes_written
            );
            // The input is cut into chunks as the memos are, and the ones that nothing wrote are not written again: of the thousands of
            // entries, the run that has the one that changed.
            assert!(made.node_chunks > 3, "{made:?}");
            assert!(
                made.node_chunks_reused + 2 >= made.node_chunks,
                "generation {generation}: {made:?}"
            );
            // The file is the file before, and what was written.
            assert_eq!(
                this.sizes[generation] - this.sizes[generation - 1],
                made.bytes_written as usize
            );
        }
        // What is read from it is the last save, and nothing runs for it.
        let (db, mut outside) = restored(&SavedFile::open(&this.path()).unwrap());
        let mut want = expected();
        for generation in 1..=3 {
            want[generation * 7] = (1_000 + generation) * 2;
        }
        assert_eq!(answers(&mut outside, &db), want);
        assert_eq!(RAN.load(Ordering::Relaxed), 0, "nothing ran again");
        std::fs::remove_dir_all(&this.directory).ok();
        this
    });
    assert_eq!(this.made.len(), 4);
}

#[test]
fn a_save_that_did_not_finish_leaves_the_state_before_it() {
    const TEST: &str = "a_save_that_did_not_finish_leaves_the_state_before_it";
    let mut want = expected();
    want[7] = 1_001 * 2;
    want[14] = 1_002 * 2;
    let mut want_before = expected();
    want_before[7] = 1_001 * 2;
    // The first process saves and two more save onto it; then each of the damages is read in a process of its own.
    process::across_restarts::<Generations>(TEST, 7, |stage, carried| {
        if stage <= 2 {
            return Generations::stage(stage, TEST, carried);
        }
        let this = carried.unwrap();
        let path = this.path();
        let sizes = &this.sizes;
        let original = path.with_extension("whole");
        match stage {
            3 => {
                // The last save was cut off after most of what it wrote: the file is as the save before it left it, and its end is not a
                // trailer.
                std::fs::copy(&path, &original).unwrap();
                let bytes = std::fs::read(&path).unwrap();
                let cut = sizes[1] + (sizes[2] - sizes[1]) * 3 / 4;
                std::fs::write(&path, &bytes[..cut]).unwrap();
                let before = SavedFile::open(&path).expect("the save before is found");
                let (db, mut outside) = restored(&before);
                assert_eq!(answers(&mut outside, &db), want_before);
            }
            4 => {
                // Or it is whole and has bytes after it that nothing wrote.
                let mut with_garbage = std::fs::read(&original).unwrap();
                with_garbage.extend_from_slice(b"not what a save wrote, not even a little");
                std::fs::write(&path, &with_garbage).unwrap();
                let after =
                    SavedFile::open(&path).expect("the save is found before what follows it");
                let (db, mut outside) = restored(&after);
                assert_eq!(answers(&mut outside, &db), want);
            }
            5 => {
                // A save onto it cuts what follows the last whole save off, and is whole.
                let after = SavedFile::open(&path).unwrap();
                let (mut db, mut outside) = restored(&after);
                let node = nodes(&mut outside, &db)[21];
                Node::set_value(&mut outside, node, &mut db).unwrap().to(77);
                let made = save(&mut outside, &mut db, b"", Some(&after), &path).unwrap();
                assert_eq!(made.mode, SaveMode::Appended);
                assert_eq!(
                    std::fs::metadata(&path).unwrap().len() as usize,
                    sizes[2] + made.bytes_written as usize,
                    "the garbage is not carried"
                );
            }
            _ => {
                let mut want = want.clone();
                want[21] = 154;
                let (db, mut outside) = restored(&SavedFile::open(&path).unwrap());
                assert_eq!(answers(&mut outside, &db), want);
                std::fs::remove_dir_all(&this.directory).ok();
            }
        }
        this
    });
}

#[test]
fn a_file_with_much_of_it_dead_is_written_whole_again() {
    const TEST: &str = "a_file_with_much_of_it_dead_is_written_whole_again";
    /// What the generations so far came to.
    #[derive(Clone, serde::Serialize, serde::Deserialize)]
    struct Dead {
        directory: PathBuf,
        first_bytes: u64,
        whole: bool,
        appended: bool,
    }
    // The first process saves; each of six restores the file, changes every node, and saves onto it; the last reads what that came to.
    process::across_restarts::<Dead>(TEST, 8, |stage, carried| match stage {
        0 => {
            let directory = directory("dead");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            let first = save(
                &mut outside,
                &mut db,
                b"",
                None,
                &directory.join("db.saved"),
            )
            .unwrap();
            Dead {
                directory,
                first_bytes: first.bytes,
                whole: false,
                appended: false,
            }
        }
        1..=6 => {
            let mut dead = carried.unwrap();
            let path = dead.directory.join("db.saved");
            let file = SavedFile::open(&path).unwrap();
            let (mut db, mut outside) = restored(&file);
            // Every node changes, so what each save writes of the memos is a file's worth, and what it leaves is dead.
            for (n, node) in nodes(&mut outside, &db).into_iter().enumerate() {
                Node::set_value(&mut outside, node, &mut db)
                    .unwrap()
                    .to(n + stage);
            }
            answers(&mut outside, &db);
            let made = save(&mut outside, &mut db, b"", Some(&file), &path).unwrap();
            dead.whole |= made.mode == SaveMode::Whole;
            dead.appended |= made.mode == SaveMode::Appended;
            assert!(
                made.bytes < dead.first_bytes * 3,
                "the file does not grow without end: generation {stage} is {} of {}",
                made.bytes,
                dead.first_bytes
            );
            dead
        }
        _ => {
            let dead = carried.unwrap();
            assert!(dead.whole, "some save wrote the file whole again");
            assert!(dead.appended, "some save appended");
            let want: Vec<usize> = (0..NODES).map(|n| (n + 6) * 2).collect();
            let path = dead.directory.join("db.saved");
            let (db, mut outside) = restored(&SavedFile::open(&path).unwrap());
            assert_eq!(answers(&mut outside, &db), want);
            std::fs::remove_dir_all(&dead.directory).ok();
            dead
        }
    });
}
