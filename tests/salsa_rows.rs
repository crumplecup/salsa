#![cfg(feature = "persistence")]

//! The values of memos that share parts as rows of a table (see `salsa::rows`).
//!
//! Each memo is a tree whose big subtrees are the same in most memos, as the types of the variables of a program are: a value
//! that is written in full for each is a file of the same bytes over and over.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use salsa::container::{SavedFile, save};
use salsa::rows::{self, RowId, RowReader, RowWriter};
use salsa::{Database, Persist, Setter, Storage};
use serde::{Deserialize as _, Serialize as _};

trait Needs: salsa::Database + salsa::Has<Node> + salsa::Has<All> + salsa::Has<shape> {}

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
    nodes: Vec<Node>,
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
fn shape(db: &impl Needs, node: Node) -> Tree {
    RAN.fetch_add(1, Ordering::Relaxed);
    let value = node.value(db);
    Tree::Pair(Arc::new((
        BIG[value as usize % SHAPES].clone(),
        Tree::Leaf(value),
    )))
}

/// The big subtrees, each held once: a memo that names one names the same subtree, at one address, as the memos of its twins do.
static BIG: std::sync::LazyLock<Vec<Tree>> =
    std::sync::LazyLock::new(|| (0..SHAPES as u32).map(|n| grow(5, n)).collect());

#[salsa::db(jars(Node, All, shape))]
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
    let directory = std::env::temp_dir().join(format!("salsa-rows-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn live() -> Db {
    let db = Db::default();
    let nodes = (0..NODES as u32).map(|n| Node::new(&db, n)).collect();
    All::new(&db, nodes);
    db
}

fn answers(db: &impl Needs) -> Vec<Tree> {
    All::get(db)
        .nodes(db)
        .iter()
        .map(|&node| shape(db, node))
        .collect()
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

fn restored(file: &SavedFile) -> Db {
    let mut db = Db::default();
    file.restore(&mut db, &|_| true).expect("the file restores");
    db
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
    let _exclusive = exclusive();
    let directory = directory("round_trip");
    let path = directory.join("db.saved");
    let mut db = live();
    assert_eq!(answers(&db), expected());
    let stats = save(&mut db, b"", None, &path).expect("the database saves");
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

    let file = SavedFile::open(&path).expect("the file opens");
    let ran = RAN.load(Ordering::Relaxed);
    let db = restored(&file);
    assert_eq!(answers(&db), expected());
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

/// Says nothing is held: the walk is made for what it does and does not decode.
struct Nothing;

impl salsa::Tracer for Nothing {
    fn mark(&mut self, _: usize) {}
}

/// A memo that was restored and not read is only bytes, and bytes hold no handle: the walk of the handles does not decode it. (It
/// would decode the whole restored database to say that it holds nothing, and the decode of a value needs the database to be
/// attached to the thread, which the collection that makes the walk has no query to do.)
#[test]
fn the_walk_of_the_handles_does_not_decode_a_memo_that_nothing_has_read() {
    let _exclusive = exclusive();
    let directory = directory("walk");
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    save(&mut db, b"", None, &path).expect("the database saves");

    let file = SavedFile::open(&path).expect("the file opens");
    let mut db = restored(&file);
    let decoded = DECODED.load(Ordering::Relaxed);
    salsa::Database::trace_handles(&mut db, &mut Nothing);
    assert_eq!(
        DECODED.load(Ordering::Relaxed),
        decoded,
        "the walk decoded a memo"
    );
    let ran = RAN.load(Ordering::Relaxed);
    assert_eq!(answers(&db), expected());
    assert!(DECODED.load(Ordering::Relaxed) > decoded, "reading decodes");
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn a_save_of_what_nothing_changed_writes_no_rows_and_keeps_the_table() {
    let _exclusive = exclusive();
    let directory = directory("resave");
    let (first, second) = (directory.join("1.saved"), directory.join("2.saved"));
    let mut db = live();
    answers(&db);
    let written = save(&mut db, b"", None, &first).unwrap();
    assert!(rows_bytes(&written) > 0);

    let file = SavedFile::open(&first).unwrap();
    let mut db = restored(&file);
    assert_eq!(answers(&db), expected());
    let stats = save(&mut db, b"", Some(&file), &second).unwrap();
    assert_eq!(rows_bytes(&stats), 0, "no row is new: {stats:?}");

    let again = SavedFile::open(&second).unwrap();
    let db = restored(&again);
    assert_eq!(answers(&db), expected());
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn an_edit_adds_the_rows_it_makes_and_leaves_the_rest_where_they_are() {
    let _exclusive = exclusive();
    let directory = directory("edit");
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
    let node = All::get(&db).nodes(&db)[NODES / 2];
    // A value no other has, so its subtree is a row that is new.
    node.set_value(&mut db).to(1_000_000);
    let mut want = expected();
    want[NODES / 2] = Tree::Pair(Arc::new((
        grow(5, 1_000_000 % SHAPES as u32),
        Tree::Leaf(1_000_000),
    )));
    assert_eq!(answers(&db), want);
    let stats = save(&mut db, b"", Some(&file), &second).unwrap();
    let new_rows = rows_bytes(&stats);
    assert!(
        new_rows > 0 && new_rows < rows_bytes(&written) / 20,
        "only the row of the leaf that is new is added: {new_rows} bytes of {}",
        rows_bytes(&written)
    );

    // What was not edited names rows of the file it was restored from, which the file after has as they were.
    let again = SavedFile::open(&second).unwrap();
    let ran = RAN.load(Ordering::Relaxed);
    let mut db = restored(&again);
    assert_eq!(answers(&db), want);
    assert_eq!(RAN.load(Ordering::Relaxed), ran, "nothing ran again");

    // And a save after it, which has rows of three saves, restores as well.
    let node = All::get(&db).nodes(&db)[3];
    node.set_value(&mut db).to(2_000_000);
    want[3] = Tree::Pair(Arc::new((
        grow(5, 2_000_000 % SHAPES as u32),
        Tree::Leaf(2_000_000),
    )));
    assert_eq!(answers(&db), want);
    save(&mut db, b"", Some(&again), &third).unwrap();
    let last = SavedFile::open(&third).unwrap();
    assert_eq!(answers(&restored(&last)), want);
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn what_is_saved_twice_is_the_same_bytes() {
    let _exclusive = exclusive();
    let directory = directory("same");
    let (first, second) = (directory.join("1.saved"), directory.join("2.saved"));
    for path in [&first, &second] {
        let mut db = live();
        answers(&db);
        save(&mut db, b"", None, path).unwrap();
    }
    assert_eq!(
        std::fs::read(&first).unwrap(),
        std::fs::read(&second).unwrap()
    );
    std::fs::remove_dir_all(directory).ok();
}

#[test]
fn memos_that_are_decoded_on_many_threads_at_once_read_the_same_rows() {
    let _exclusive = exclusive();
    let directory = directory("threads");
    let path = directory.join("db.saved");
    let mut db = live();
    answers(&db);
    save(&mut db, b"", None, &path).unwrap();

    let file = SavedFile::open(&path).unwrap();
    let db = restored(&file);
    let want = expected();
    std::thread::scope(|scope| {
        for thread in 0..6 {
            let db = db.clone();
            let want = &want;
            scope.spawn(move || {
                let nodes = All::get(&db).nodes(&db).clone();
                for (at, node) in nodes.iter().enumerate().skip(thread).step_by(6) {
                    assert_eq!(shape(&db, *node), want[at], "node {at}");
                }
            });
        }
    });
    std::fs::remove_dir_all(directory).ok();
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
    let _exclusive = exclusive();
    let directory = directory("off");
    let (with, without) = (
        directory.join("with.saved"),
        directory.join("without.saved"),
    );
    let mut db = live();
    answers(&db);
    save(&mut db, b"", None, &with).unwrap();
    rows::set_writing(false);
    let mut db = live();
    answers(&db);
    let stats = save(&mut db, b"", None, &without);
    rows::set_writing(true);
    let stats = stats.unwrap();
    assert_eq!(rows_bytes(&stats), 0, "no row was made: {stats:?}");
    assert!(
        std::fs::metadata(&without).unwrap().len() > 2 * std::fs::metadata(&with).unwrap().len(),
        "the values are in full"
    );
    assert_eq!(
        answers(&restored(&SavedFile::open(&without).unwrap())),
        expected()
    );
    std::fs::remove_dir_all(directory).ok();
}

/// What a save decided of the parts it met is of the save: the parts that are met again in it are found, and the next save has
/// nothing decided (the things are not where they were, and it is not held for the millions of them there are).
#[test]
fn what_a_save_decided_of_the_parts_it_met_is_found_in_the_save_and_gone_with_it() {
    let _exclusive = exclusive();
    let directory = directory("decided");
    let mut db = live();
    assert_eq!(answers(&db), expected());

    let (met, undecided) = (
        MET.load(Ordering::Relaxed),
        UNDECIDED.load(Ordering::Relaxed),
    );
    save(&mut db, b"", None, &directory.join("first.saved")).expect("the database saves");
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
    save(&mut db, b"", None, &directory.join("second.saved")).expect("the database saves");
    let undecided_second = UNDECIDED.load(Ordering::Relaxed) - undecided;
    assert_eq!(
        undecided_second,
        undecided_first,
        "{} pairs met",
        MET.load(Ordering::Relaxed) - met
    );
    std::fs::remove_dir_all(directory).ok();
}
