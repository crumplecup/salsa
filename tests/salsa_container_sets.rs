#![cfg(all(feature = "persistence", feature = "inventory"))]

//! What a save after a small change writes of the sets that memos refer to.
//!
//! The shape is that of a rust-analyzer workspace as a saved one measures it: a memo that reads through a query that reads a
//! great many inputs refers to a set of all of them, and each memo has also something of its own, so there are as many
//! sets as memos, each a long run shared with the others and a few edges that are not. The sets are most of what the memos
//! save (90% of `body_fingerprint`, 80% of `trait_impl_key`).

use std::path::Path;
use std::sync::Mutex;

use salsa::container::{SaveStats, SavedFile, save};
use salsa::{Database, Setter, Storage};

const GROUP: usize = 400;
const MEMBERS: usize = 20_000;

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Group {
    #[returns(ref)]
    nodes: Vec<Node>,
}

/// Reads every input of the group.
#[salsa::tracked(returns(copy), persist)]
fn group_sum(db: &dyn Database) -> usize {
    Group::get(db).nodes(db).iter().map(|n| n.value(db)).sum()
}

/// Reads the group through `group_sum`, and a node of its own.
#[salsa::tracked(returns(copy), persist)]
fn member(db: &dyn Database, own: Node) -> usize {
    group_sum(db) + own.value(db)
}

#[salsa::db]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl Database for Db {}

static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn written(stats: &SaveStats) -> String {
    let it = stats
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap_or_else(|| panic!("`member` is saved: {stats:?}"));
    format!(
        "`member`: {} bytes, {} of them sets, {} copied, so {} written",
        it.bytes,
        it.table,
        it.reused,
        it.bytes - it.reused
    )
}

fn amount_written(stats: &SaveStats) -> u64 {
    let it = stats
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap();
    it.bytes - it.reused
}

fn restored(path: &Path) -> (SavedFile, Db) {
    let file = SavedFile::open(path).unwrap();
    let mut db = Db::default();
    file.restore(&mut db, &|_| true).unwrap();
    (file, db)
}

#[test]
fn the_sets_of_memos_are_not_written_again_after_no_change_a_new_memo_or_a_new_revision() {
    let _exclusive = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let directory =
        std::env::temp_dir().join(format!("salsa-container-sets-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let paths: Vec<_> = (1..=4)
        .map(|n| directory.join(format!("{n}.saved")))
        .collect();

    let mut db = Db::default();
    let group: Vec<Node> = (0..GROUP).map(|n| Node::new(&db, n)).collect();
    Group::new(&db, group);
    let members: Vec<Node> = (0..MEMBERS).map(|n| Node::new(&db, n)).collect();
    for &node in &members {
        member(&db, node);
    }
    let made = save(&mut db, b"", None, &paths[0]).unwrap();
    eprintln!("first save:     {}", written(&made));

    // Nothing changed, and every memo is read as a host reads them.
    let (file, mut db) = restored(&paths[0]);
    for &node in &members {
        member(&db, node);
    }
    let again = save(&mut db, b"", Some(&file), &paths[1]).unwrap();
    eprintln!("nothing changed: {}", written(&again));

    // One new memo, and so one new set.
    let (file, mut db) = restored(&paths[1]);
    let extra = Node::new(&db, 7);
    member(&db, extra);
    let one_new = save(&mut db, b"", Some(&file), &paths[2]).unwrap();
    eprintln!("one new memo:   {}", written(&one_new));

    // An input that nothing reads is changed, so there is a new revision and no memo's value changes: each memo that is read
    // is verified in it, and says what it said.
    let (file, mut db) = restored(&paths[2]);
    let unrelated = Node::new(&db, 0);
    unrelated.set_value(&mut db).to(5);
    for &node in &members {
        member(&db, node);
    }
    let verified = save(&mut db, b"", Some(&file), &paths[3]).unwrap();
    eprintln!(
        "a new revision, nothing a memo reads changed: {}",
        written(&verified)
    );

    assert!(amount_written(&again) < 100_000, "{}", written(&again));
    assert!(amount_written(&one_new) < 100_000, "{}", written(&one_new));
    assert!(
        amount_written(&verified) < 100_000,
        "{}",
        written(&verified)
    );
    std::fs::remove_dir_all(directory).ok();
}
