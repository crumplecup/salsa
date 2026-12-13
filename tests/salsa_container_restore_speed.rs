#![cfg(all(feature = "persistence", feature = "inventory"))]

//! How fast the sets that memos refer to are restored.
//!
//! A saved workspace of rust-analyzer is mostly sets (90% of `body_fingerprint`, 80% of `trait_impl_key`, a quarter of
//! `for_body`), and a restore spent four times as long on a byte of them as on a byte of a memo: the table was read an element
//! at a time through the type erasure the ingredients are restored through, and the memos are read from bytes with the format
//! the host chose. The shape here is a memo that reads a scatter of inputs through a query that is not saved, so that each
//! memo's set is many runs and the table is most of what the ingredient saves.

use salsa::container::{SavedFile, save};
use salsa::{Database, Storage};

const NODES: usize = 30_000;
const MEMOS: usize = 20_000;
const SCATTER: usize = 300;

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
}

/// What `member` reads through: not saved, so that what `member` is saved as reading is the edges this reaches, as a set.
#[salsa::tracked(returns(copy))]
fn reach(db: &dyn Database, nodes: Nodes, own: usize) -> usize {
    let nodes = nodes.all(db);
    (0..SCATTER)
        .map(|k| nodes[(own * 7919 + k * k * 31 + k * 977) % NODES].value(db))
        .sum()
}

#[salsa::input(persist, singleton)]
struct Nodes {
    #[returns(ref)]
    all: Vec<Node>,
}

#[salsa::tracked(returns(copy), persist)]
fn member(db: &dyn Database, nodes: Nodes, own: usize) -> usize {
    reach(db, nodes, own) + 1
}

#[salsa::db]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

#[salsa::db]
impl Database for Db {}

#[test]
#[ignore = "a measure of time: run with --release"]
fn the_sets_of_a_table_are_restored_as_fast_as_the_memos_that_refer_to_them() {
    let directory =
        std::env::temp_dir().join(format!("salsa-restore-speed-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("db.saved");

    let mut db = Db::default();
    let all: Vec<Node> = (0..NODES).map(|n| Node::new(&db, n)).collect();
    let nodes = Nodes::new(&db, all);
    let expected: Vec<usize> = (0..MEMOS).map(|n| member(&db, nodes, n)).collect();
    let saved = save(&mut db, b"", None, &path).unwrap();
    let it = saved
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap();
    assert!(
        it.table * 2 > it.bytes,
        "the table is most of what is saved: {it:?}"
    );

    let file = SavedFile::open(&path).unwrap();
    let mut best = u64::MAX;
    let mut restored = Db::default();
    for _ in 0..3 {
        restored = Db::default();
        let stats = file.restore(&mut restored, &|_| true).unwrap();
        let it = stats
            .ingredients
            .iter()
            .find(|it| it.name == "member")
            .unwrap();
        best = best.min(it.decode_micros);
    }
    let megabytes = it.bytes as f64 / 1048576.0;
    let rate = megabytes / (best as f64 / 1e6);
    eprintln!(
        "`member`: {megabytes:.1} MB ({:.1} MB of sets) built in {:.0} ms: {rate:.0} MB/s",
        it.table as f64 / 1048576.0,
        best as f64 / 1000.0
    );
    assert_eq!(
        (0..MEMOS)
            .map(|n| member(&restored, nodes, n))
            .collect::<Vec<_>>(),
        expected
    );
    // A restore that is not held up by the type erasure builds at hundreds of megabytes a second.
    assert!(rate > 150.0, "{rate:.0} MB/s");
    std::fs::remove_dir_all(directory).ok();
}
