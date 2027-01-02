#![cfg(feature = "persistence")]

//! The values of memos that share parts as rows of a table (see `salsa::rows`).
//!
//! Each memo is a tree whose big subtrees are the same in most memos, as the types of the variables of a program are: a value
//! that is written in full for each is a file of the same bytes over and over.

#[path = "common/process.rs"]
mod process;

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::container::{SavedFile, save};
use salsa::rows::{self, RowId, RowReader, RowWriter};
use salsa::{Database, Persist, Setter, Storage};
use serde::{Deserialize as _, Serialize as _};

trait Needs:
    salsa::Database + salsa::Identity<Is = Db> + salsa::Has<Node> + salsa::Has<All> + salsa::Has<shape>
{
}

impl Needs for Db {}

const NODES: usize = 3_000;
/// How many different big subtrees there are.
const SHAPES: usize = 12;

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: u32,
}

#[salsa::input(persist, singleton)]
struct All {
    #[returns(ref)]
    nodes: Vec<salsa::Detached<Node, Db>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tree {
    Leaf(u32),
    Pair(Arc<(Tree, Tree)>),
}

/// How a tree is written: a node that is a row is its number, and a node that is not (nothing gave a table, or it has none) is
/// its two sides.
#[derive(serde::Serialize, serde::Deserialize)]
enum Wire {
    Leaf(u32),
    Pair(Box<Wire>, Box<Wire>),
    Row(u32),
}

/// What a pair is, to the table that remembers what a save decided of it.
struct PairKind;

/// How many times a save had nothing decided of a pair it met, and how many pairs it met.
static UNDECIDED: AtomicUsize = AtomicUsize::new(0);
static MET: AtomicUsize = AtomicUsize::new(0);

fn write(tree: &Tree, rows: &RowWriter<'_>) -> Wire {
    match tree {
        Tree::Leaf(n) => Wire::Leaf(*n),
        Tree::Pair(pair) => {
            MET.fetch_add(1, Ordering::Relaxed);
            let address = Arc::as_ptr(pair) as usize;
            match rows.known::<PairKind>(address) {
                rows::Known::Row(row) => return Wire::Row(row.get()),
                rows::Known::Unknown => {
                    UNDECIDED.fetch_add(1, Ordering::Relaxed);
                }
                rows::Known::Inline | rows::Known::NoRows => {}
            }
            let node = Wire::Pair(
                Box::new(write(&pair.0, rows)),
                Box::new(write(&pair.1, rows)),
            );
            let bytes = rmp_serde::to_vec(&node).unwrap();
            let row = rows.intern(&bytes);
            rows.remember::<PairKind>(address, row);
            match row {
                Some(row) => Wire::Row(row.get()),
                None => node,
            }
        }
    }
}

fn read(wire: Wire, rows: &RowReader<'_>) -> Result<Tree, String> {
    Ok(match wire {
        Wire::Leaf(n) => Tree::Leaf(n),
        Wire::Pair(left, right) => Tree::Pair(Arc::new((read(*left, rows)?, read(*right, rows)?))),
        Wire::Row(number) => {
            let node = rows
                .read(RowId::new(number), |bytes| {
                    rmp_serde::from_slice::<Wire>(bytes).map_err(|error| error.to_string())
                })
                .ok_or_else(|| format!("row {number} is not in the table"))??;
            read(node, rows)?
        }
    })
}

/// How many trees were decoded.
static DECODED: AtomicUsize = AtomicUsize::new(0);

impl Persist for Tree {
    fn held<H: salsa::Holds>(&self, _: &mut H) {}

    fn save<S: serde::Serializer>(
        &self,
        rows: &RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        write(self, rows).serialize(serializer)
    }

    fn load<'de, D: serde::Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        DECODED.fetch_add(1, Ordering::Relaxed);
        let wire = Wire::deserialize(deserializer)?;
        read(wire, rows).map_err(serde::de::Error::custom)
    }
}

/// A tree of `depth` levels whose leaves count from `seed`.
fn grow(depth: u32, seed: u32) -> Tree {
    if depth == 0 {
        Tree::Leaf(seed)
    } else {
        Tree::Pair(Arc::new((grow(depth - 1, seed), grow(depth - 1, seed + 1))))
    }
}

/// How many times `shape` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

/// A big subtree that is one of a few, and a leaf that is the node's own.
#[salsa::tracked(returns(clone), persist)]
fn shape<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<Tree, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    let value = Node::value_in(query.slotted(node), query);
    Ok(Tree::Pair(Arc::new((
        BIG[value as usize % SHAPES].clone(),
        Tree::Leaf(value),
    ))))
}

/// The big subtrees, each held once: a memo that names one names the same subtree, at one address, as the memos of its twins do.
static BIG: std::sync::LazyLock<Vec<Tree>> =
    std::sync::LazyLock::new(|| (0..SHAPES as u32).map(|n| grow(5, n)).collect());

#[salsa::db(jars(Node, All, shape))]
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

/// The directory of a test: every process of the test finds it by the name.
fn directory(test: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("salsa-rows-{test}"));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn live() -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            let nodes = (0..NODES as u32)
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

fn answers(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<Tree> {
    outside
        .session(db, |session| {
            All::nodes_in(All::get_in(session).unwrap(), session)
                .iter()
                .map(|&node| shape::in_session(session, session.attach(node).unwrap()).unwrap())
                .collect()
        })
        .unwrap()
}

/// The nodes, as the database holds them.
fn nodes(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<salsa::Detached<Node, Db>> {
    outside
        .session(db, |session| {
            All::nodes_in(All::get_in(session).unwrap(), session).clone()
        })
        .unwrap()
}

/// What `shape` gives for the node.
fn shape_of(outside: &mut salsa::Outside<Db>, db: &Db, node: salsa::Detached<Node, Db>) -> Tree {
    outside
        .session(db, |session| {
            shape::in_session(session, session.attach(node).unwrap()).unwrap()
        })
        .unwrap()
}

fn expected() -> Vec<Tree> {
    (0..NODES as u32)
        .map(|value| {
            Tree::Pair(Arc::new((
                grow(5, value % SHAPES as u32),
                Tree::Leaf(value),
            )))
        })
        .collect()
}

fn restored(file: &SavedFile) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    file.restore(&mut outside, &mut db, &|_| true)
        .expect("the file restores");
    (db, outside)
}

/// What a value takes where it is written in full: what the file would be without rows.
fn in_full(trees: &[Tree]) -> usize {
    trees
        .iter()
        .map(|tree| {
            rmp_serde::to_vec(&write(tree, &RowWriter::into_nothing()))
                .unwrap()
                .len()
        })
        .sum()
}

fn rows_bytes(stats: &salsa::container::SaveStats) -> u64 {
    stats
        .ingredients
        .iter()
        .find(|ingredient| ingredient.name == "rows")
        .map_or(0, |ingredient| ingredient.bytes - ingredient.reused)
}

#[test]
fn values_that_share_parts_are_saved_as_rows_and_restore_as_they_were() {
    const TEST: &str = "values_that_share_parts_are_saved_as_rows_and_restore_as_they_were";
    process::across_restart(
        TEST,
        || {
            let directory = directory("round_trip");
            let path = directory.join("db.saved");
            let (mut db, mut outside) = live();
            assert_eq!(answers(&mut outside, &db), expected());
            let stats = save(&mut outside, &mut db, b"", None, &path).expect("the database saves");
            assert!(
                stats
                    .ingredients
                    .iter()
                    .any(|ingredient| ingredient.name == "rows"),
                "the table is saved: {stats:?}"
            );
            let full = in_full(&expected());
            assert!(
                (stats.bytes as usize) < full / 3,
                "{} bytes saved for values that are {full} bytes in full",
                stats.bytes
            );

            (directory, path)
        },
        |(directory, path)| {
            let file = SavedFile::open(&path).expect("the file opens");
            let ran = RAN.load(Ordering::Relaxed);
            let (db, mut outside) = restored(&file);
            assert_eq!(answers(&mut outside, &db), expected());
            assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
            std::fs::remove_dir_all(directory).ok();
        },
    );
}

#[test]
fn a_save_of_what_nothing_changed_writes_no_rows_and_keeps_the_table() {
    const TEST: &str = "a_save_of_what_nothing_changed_writes_no_rows_and_keeps_the_table";
    let directory = directory("resave");
    let (first, second) = (directory.join("1.saved"), directory.join("2.saved"));
    // The first process saves; the second restores that and saves again; the third restores that.
    process::across_restarts::<()>(TEST, 3, |stage, _| match stage {
        0 => {
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            let written = save(&mut outside, &mut db, b"", None, &first).unwrap();
            assert!(rows_bytes(&written) > 0);
        }
        1 => {
            let file = SavedFile::open(&first).unwrap();
            let (mut db, mut outside) = restored(&file);
            assert_eq!(answers(&mut outside, &db), expected());
            let stats = save(&mut outside, &mut db, b"", Some(&file), &second).unwrap();
            assert_eq!(rows_bytes(&stats), 0, "no row is new: {stats:?}");
        }
        _ => {
            let (db, mut outside) = restored(&SavedFile::open(&second).unwrap());
            assert_eq!(answers(&mut outside, &db), expected());
        }
    });
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn an_edit_adds_the_rows_it_makes_and_leaves_the_rest_where_they_are() {
    const TEST: &str = "an_edit_adds_the_rows_it_makes_and_leaves_the_rest_where_they_are";
    let directory = directory("edit");
    let (first, second, third) = (
        directory.join("1.saved"),
        directory.join("2.saved"),
        directory.join("3.saved"),
    );
    let mut want = expected();
    want[NODES / 2] = Tree::Pair(Arc::new((
        grow(5, 1_000_000 % SHAPES as u32),
        Tree::Leaf(1_000_000),
    )));
    // What the rows of the first save came to, carried to the process that compares what an edit adds with it.
    process::across_restarts::<u64>(TEST, 4, |stage, written| match stage {
        0 => {
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            rows_bytes(&save(&mut outside, &mut db, b"", None, &first).unwrap())
        }
        1 => {
            let written = written.unwrap();
            let file = SavedFile::open(&first).unwrap();
            let (mut db, mut outside) = restored(&file);
            let node = nodes(&mut outside, &db)[NODES / 2];
            // A value no other has, so its subtree is a row that is new.
            Node::set_value(&mut outside, node, &mut db)
                .unwrap()
                .to(1_000_000);
            assert_eq!(answers(&mut outside, &db), want);
            let stats = save(&mut outside, &mut db, b"", Some(&file), &second).unwrap();
            let new_rows = rows_bytes(&stats);
            assert!(
                new_rows > 0 && new_rows < written / 20,
                "only the row of the leaf that is new is added: {new_rows} bytes of {written}"
            );
            written
        }
        2 => {
            // What was not edited names rows of the file it was restored from, which the file after has as they were.
            let again = SavedFile::open(&second).unwrap();
            let mut want = want.clone();
            let (mut db, mut outside) = restored(&again);
            assert_eq!(answers(&mut outside, &db), want);
            assert_eq!(RAN.load(Ordering::Relaxed), 0, "nothing ran again");

            // And a save after it, which has rows of three saves, restores as well.
            let node = nodes(&mut outside, &db)[3];
            Node::set_value(&mut outside, node, &mut db)
                .unwrap()
                .to(2_000_000);
            want[3] = Tree::Pair(Arc::new((
                grow(5, 2_000_000 % SHAPES as u32),
                Tree::Leaf(2_000_000),
            )));
            assert_eq!(answers(&mut outside, &db), want);
            save(&mut outside, &mut db, b"", Some(&again), &third).unwrap();
            written.unwrap()
        }
        _ => {
            let mut want = want.clone();
            want[3] = Tree::Pair(Arc::new((
                grow(5, 2_000_000 % SHAPES as u32),
                Tree::Leaf(2_000_000),
            )));
            let last = SavedFile::open(&third).unwrap();
            let (db, mut outside) = restored(&last);
            assert_eq!(answers(&mut outside, &db), want);
            written.unwrap()
        }
    });
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn what_is_saved_twice_is_the_same_bytes() {
    const TEST: &str = "what_is_saved_twice_is_the_same_bytes";
    let directory = directory("same");
    // Each save is of a storage of its own, so of a process of its own.
    process::each(TEST, &["1.saved", "2.saved"], |name| {
        let (mut db, mut outside) = live();
        answers(&mut outside, &db);
        save(&mut outside, &mut db, b"", None, &directory.join(name)).unwrap();
    });
    assert_eq!(
        std::fs::read(directory.join("1.saved")).unwrap(),
        std::fs::read(directory.join("2.saved")).unwrap()
    );
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn memos_that_are_decoded_on_many_threads_at_once_read_the_same_rows() {
    const TEST: &str = "memos_that_are_decoded_on_many_threads_at_once_read_the_same_rows";
    process::across_restart(
        TEST,
        || {
            let directory = directory("threads");
            let path = directory.join("db.saved");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            save(&mut outside, &mut db, b"", None, &path).unwrap();

            (directory, path)
        },
        |(directory, path)| {
            let file = SavedFile::open(&path).unwrap();
            let (db, mut outside) = restored(&file);
            let want = expected();
            std::thread::scope(|scope| {
                for thread in 0..6 {
                    let db = db.clone();
                    let mut outside = outside.another();
                    let want = &want;
                    scope.spawn(move || {
                        let nodes = nodes(&mut outside, &db);
                        for (at, node) in nodes.iter().enumerate().skip(thread).step_by(6) {
                            assert_eq!(shape_of(&mut outside, &db, *node), want[at], "node {at}");
                        }
                    });
                }
            });
            std::fs::remove_dir_all(directory).ok();
        },
    );
}

#[test]
fn a_value_is_written_in_full_where_there_is_no_table() {
    let none = RowWriter::into_nothing();
    assert_eq!(none.intern(b"anything"), None);
    let tree = grow(3, 1);
    let mut bytes = Vec::new();
    tree.save(&none, &mut rmp_serde::Serializer::new(&mut bytes))
        .unwrap();
    let table = rows::RowTable::new();
    let again = Tree::load(
        &RowReader::of_table(&table),
        &mut rmp_serde::Deserializer::from_read_ref(&bytes),
    )
    .unwrap();
    assert_eq!(again, tree);
    assert!(bytes.len() > 20, "the whole tree is in it");
}

#[test]
fn a_save_with_rows_turned_off_writes_the_values_in_full_and_restores_as_any_other() {
    const TEST: &str =
        "a_save_with_rows_turned_off_writes_the_values_in_full_and_restores_as_any_other";
    let directory = directory("off");
    let (with, without) = (
        directory.join("with.saved"),
        directory.join("without.saved"),
    );
    // One save with rows and one without, each of a storage of its own; then the one without is restored.
    process::across_restarts::<u64>(TEST, 3, |stage, _| match stage {
        0 => {
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            save(&mut outside, &mut db, b"", None, &with).unwrap();
            0
        }
        1 => {
            let (mut db, mut outside) = live();
            salsa::set_rows(&mut outside, &mut db, salsa::Rows::InFull);
            answers(&mut outside, &db);
            let stats = save(&mut outside, &mut db, b"", None, &without).unwrap();
            assert_eq!(rows_bytes(&stats), 0, "no row was made: {stats:?}");
            assert!(
                std::fs::metadata(&without).unwrap().len()
                    > 2 * std::fs::metadata(&with).unwrap().len(),
                "the values are in full"
            );
            0
        }
        _ => {
            let (db, mut outside) = restored(&SavedFile::open(&without).unwrap());
            assert_eq!(answers(&mut outside, &db), expected());
            0
        }
    });
    std::fs::remove_dir_all(directory).ok();
}

/// How a storage saves is a value of the storage, which the host chooses with the exclusive access to it: the same storage saves packed,
/// and then as lists once it is told to, and a storage that was not told saves as it did.
#[test]
fn how_a_storage_saves_its_tables_is_chosen_by_the_host_and_is_the_storages_own() {
    let directory = directory("packing");
    let (mut db, mut outside) = live();
    assert_eq!(answers(&mut outside, &db), expected());
    let table_bytes = |stats: &salsa::container::SaveStats| {
        stats.ingredients.iter().map(|it| it.table).sum::<u64>()
    };

    let packed = save(&mut outside, &mut db, b"", None, &directory.join("a.saved")).unwrap();
    salsa::set_packing(&mut outside, &mut db, salsa::Packing::Lists);
    let lists = save(&mut outside, &mut db, b"", None, &directory.join("b.saved")).unwrap();
    salsa::set_packing(&mut outside, &mut db, salsa::Packing::Packed);
    let again = save(&mut outside, &mut db, b"", None, &directory.join("c.saved")).unwrap();

    assert!(table_bytes(&packed) > 0, "the fixture has tables of sets");
    // A table of this size is no smaller packed (a value of bytes says what it is), so what is shown is that the choice was followed.
    assert_ne!(
        table_bytes(&lists),
        table_bytes(&packed),
        "the tables were written another way"
    );
    assert_eq!(table_bytes(&again), table_bytes(&packed));
    std::fs::remove_dir_all(directory).ok();
}

/// What the host chose of how a storage saves is of the storage and not of the state in it: a restore that replaces the state leaves it.
#[test]
fn how_a_storage_saves_is_kept_when_a_restore_replaces_its_state() {
    let directory = directory("kept");
    let (mut db, mut outside) = live();
    assert_eq!(answers(&mut outside, &db), expected());
    let table_bytes = |stats: &salsa::container::SaveStats| {
        stats.ingredients.iter().map(|it| it.table).sum::<u64>()
    };
    let file = directory.join("a.saved");
    let packed = save(&mut outside, &mut db, b"", None, &file).unwrap();
    salsa::set_packing(&mut outside, &mut db, salsa::Packing::Lists);
    let lists = save(&mut outside, &mut db, b"", None, &directory.join("b.saved")).unwrap();
    assert_ne!(table_bytes(&packed), table_bytes(&lists));

    SavedFile::open(&file)
        .unwrap()
        .restore(&mut outside, &mut db, &|_| true)
        .expect("the file restores");
    assert_eq!(answers(&mut outside, &db), expected());
    let after = save(&mut outside, &mut db, b"", None, &directory.join("c.saved")).unwrap();
    assert_eq!(
        table_bytes(&after),
        table_bytes(&lists),
        "the tables are still written as lists"
    );
    std::fs::remove_dir_all(directory).ok();
}

/// What a save decided of the parts it met is of the save: the parts that are met again in it are found, and the next save has
/// nothing decided (the things are not where they were, and it is not held for the millions of them there are).
#[test]
fn what_a_save_decided_of_the_parts_it_met_is_found_in_the_save_and_gone_with_it() {
    let directory = directory("decided");
    let (mut db, mut outside) = live();
    assert_eq!(answers(&mut outside, &db), expected());

    let (met, undecided) = (
        MET.load(Ordering::Relaxed),
        UNDECIDED.load(Ordering::Relaxed),
    );
    save(
        &mut outside,
        &mut db,
        b"",
        None,
        &directory.join("first.saved"),
    )
    .expect("the database saves");
    let (met_first, undecided_first) = (
        MET.load(Ordering::Relaxed) - met,
        UNDECIDED.load(Ordering::Relaxed) - undecided,
    );
    assert!(
        undecided_first > 0 && undecided_first < met_first,
        "{undecided_first} of {met_first} pairs were new to the save"
    );

    let (met, undecided) = (
        MET.load(Ordering::Relaxed),
        UNDECIDED.load(Ordering::Relaxed),
    );
    save(
        &mut outside,
        &mut db,
        b"",
        None,
        &directory.join("second.saved"),
    )
    .expect("the database saves");
    let undecided_second = UNDECIDED.load(Ordering::Relaxed) - undecided;
    assert_eq!(
        undecided_second,
        undecided_first,
        "{} pairs met",
        MET.load(Ordering::Relaxed) - met
    );
    std::fs::remove_dir_all(directory).ok();
}
