//! Instruction counts of what a restored workspace costs where its memos refer to sets.
//!
//! A saved workspace of rust-analyzer is mostly sets (90% of `body_fingerprint`, 80% of `trait_impl_key`, a quarter of `for_body`):
//! a memo that reads through queries that are not saved refers to a set of the edges it reaches. The shape here is a memo that
//! reads a scatter of inputs through such a query, so each memo's set is many runs and the table is most of what the ingredient
//! saves.
//!
//! Run each case under callgrind and read instructions, not time (`--toggle-collect='*restore_sets::timed_*'`, then
//! `--bench "<case>" --sample-count 1 --sample-size 1`); the machine this is developed on does not resolve small times.
//!
//! * `restore`: building the database from the file.
//! * `certify_current`: showing memos valid that are already so.
//! * `resave_unchanged`: saving onto the file the database was restored from, when everything was read and nothing changed.
//! * `resave_one_edit`: the same after one input a memo reads was written and every memo read again.

use std::hint::black_box;
use std::path::{Path, PathBuf};

use salsa::container::{SaveStats, SavedFile, save};
use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Has<Node>
    + salsa::Has<Nodes>
    + salsa::Has<reach>
    + salsa::Has<member>
    + salsa::Has<group_sum>
    + salsa::Has<wide_reach>
    + salsa::Has<wide>
    + salsa::Has<plain>
{
}

impl Needs for Db {}

const NODES: usize = 8_000;
const MEMOS: usize = 60_000;
const SCATTER: usize = 40;
const CURRENT: usize = 100_000;
/// A group of inputs that many memos reach through a query that is not saved, and how many memos: a set of thousands of edges that is
/// a run or two, as the sets of the memos of a crate are the files of the crate.
const GROUP: usize = 4_000;
const WIDE: usize = 2_000;
const SAMPLES: u32 = 3;

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Nodes {
    #[returns(ref)]
    all: Vec<Node>,
}

/// What `member` reads through: not saved, so that what `member` is saved as reading is the edges this reaches, as a set.
#[salsa::tracked(returns(copy))]
fn reach(db: &impl Needs, nodes: Nodes, own: usize) -> usize {
    let nodes = nodes.all(db);
    // The scatter of the inputs all the memos share, and one that is its own: a write to that changes one memo.
    nodes[NODES + own].value(db)
        + (0..SCATTER)
            .map(|k| nodes[(own * 7919 + k * k * 31 + k * 977) % NODES].value(db))
            .sum::<usize>()
}

#[salsa::tracked(returns(copy), persist)]
fn member(db: &impl Needs, nodes: Nodes, own: usize) -> usize {
    reach(db, nodes, own) + 1
}

/// What `wide` reads through: every input of the group.
#[salsa::tracked(returns(copy))]
fn group_sum(db: &impl Needs, nodes: Nodes) -> usize {
    // Read in an order that is not the order the inputs were made in, so the numbers a save gives edges as it reaches them are not in the
    // order of their keys, as in a workspace.
    let all = nodes.all(db);
    (0..GROUP)
        .map(|at| all[(at * 2_731) % GROUP].value(db))
        .sum()
}

#[salsa::tracked(returns(copy))]
fn wide_reach(db: &impl Needs, nodes: Nodes, own: usize) -> usize {
    group_sum(db, nodes) + nodes.all(db)[GROUP + own].value(db)
}

#[salsa::tracked(returns(copy), persist)]
fn wide(db: &impl Needs, nodes: Nodes, own: usize) -> usize {
    wide_reach(db, nodes, own) + 1
}

#[salsa::tracked(returns(copy), persist)]
fn plain(db: &impl Needs, nodes: Nodes, own: usize) -> usize {
    nodes.all(db)[own % NODES].value(db) + own
}

#[salsa::db(jars(Node, Nodes, reach, member, group_sum, wide_reach, wide, plain))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

fn directory(case: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("salsa-restore-sets-{}-{case}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

/// A database with every `member` made.
fn built() -> (Db, Nodes) {
    let db = Db::default();
    let all: Vec<Node> = (0..NODES + MEMOS).map(|n| Node::new(&db, n)).collect();
    let nodes = Nodes::new(&db, all);
    for own in 0..MEMOS {
        member(&db, nodes, own);
    }
    (db, nodes)
}

/// A database with every `member` made, and the file it is saved to.
fn saved(case: &str) -> (Db, Nodes, PathBuf) {
    let path = directory(case).join("db.saved");
    let (mut db, nodes) = built();
    let stats = save(&mut db, b"", None, &path).unwrap();
    let it = stats
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap();
    eprintln!(
        "{case}: `member` is {} bytes, {} of them sets",
        it.bytes, it.table
    );
    (db, nodes, path)
}

fn restored(path: &Path) -> (SavedFile, Db) {
    let file = SavedFile::open(path).unwrap();
    let mut db = Db::default();
    file.restore(&mut db, &|_| true).unwrap();
    (file, db)
}

fn main() {
    divan::main();
}

#[inline(never)]
fn timed_restore(file: &SavedFile) -> Db {
    let mut db = Db::default();
    file.restore(&mut db, &|_| true).unwrap();
    db
}

#[inline(never)]
fn timed_certify(db: &mut Db) -> u64 {
    db.certify_unchanged_memos().memos
}

#[inline(never)]
fn timed_save(db: &mut Db, file: &SavedFile, path: &Path) -> SaveStats {
    save(db, b"", Some(file), path).unwrap()
}

#[inline(never)]
fn timed_save_cold(db: &mut Db, path: &Path) -> SaveStats {
    save(db, b"", None, path).unwrap()
}

#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn restore(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| SavedFile::open(&saved("restore").2).unwrap())
        .bench_local_refs(|file| {
            black_box(timed_restore(file));
        });
}

#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn certify_current(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = Db::default();
            let all: Vec<Node> = (0..NODES).map(|n| Node::new(&db, n)).collect();
            let nodes = Nodes::new(&db, all);
            for own in 0..CURRENT {
                plain(&db, nodes, own);
            }
            db
        })
        .bench_local_refs(|db| {
            assert!(timed_certify(db) as usize >= CURRENT);
        });
}

/// The same, from a file whose tables of sets are lists, as every state was that was saved before they were packed.
#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn restore_unpacked(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            salsa::set_packing(false);
            let file = SavedFile::open(&saved("restore_unpacked").2).unwrap();
            salsa::set_packing(true);
            file
        })
        .bench_local_refs(|file| {
            black_box(timed_restore(file));
        });
}

/// A save of every `member`, whose sets are the table that is most of the file: what packing the table costs a save.
#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn save_members(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| (built().0, directory("save_members").join("db.saved")))
        .bench_local_refs(|(db, path)| {
            black_box(timed_save_cold(db, path));
        });
}

/// The same, with the tables of sets as lists.
#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn save_members_unpacked(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            (
                built().0,
                directory("save_members_unpacked").join("db.saved"),
            )
        })
        .bench_local_refs(|(db, path)| {
            salsa::set_packing(false);
            black_box(timed_save_cold_unpacked(db, path));
            salsa::set_packing(true);
        });
}

/// The same save as `save_cold`, with the tables of sets as lists.
#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn save_cold_unpacked(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = Db::default();
            let all: Vec<Node> = (0..GROUP + WIDE).map(|n| Node::new(&db, n)).collect();
            let nodes = Nodes::new(&db, all);
            for own in 0..WIDE {
                wide(&db, nodes, own);
            }
            (db, directory("save_cold_unpacked").join("db.saved"))
        })
        .bench_local_refs(|(db, path)| {
            salsa::set_packing(false);
            black_box(timed_save_cold_unpacked(db, path));
            salsa::set_packing(true);
        });
}

#[inline(never)]
fn timed_save_cold_unpacked(db: &mut Db, path: &Path) -> SaveStats {
    save(db, b"", None, path).unwrap()
}

/// A save of what was made from nothing: every memo's dependencies are made into sets.
#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn save_cold(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = Db::default();
            let all: Vec<Node> = (0..GROUP + WIDE).map(|n| Node::new(&db, n)).collect();
            let nodes = Nodes::new(&db, all);
            for own in 0..WIDE {
                wide(&db, nodes, own);
            }
            (db, directory("save_cold").join("db.saved"))
        })
        .bench_local_refs(|(db, path)| {
            black_box(timed_save_cold(db, path));
        });
}

/// A save after an input that every memo reaches was written (with the value it had): every memo is verified again and none is
/// computed again, and each is saved with the wide set it was restored with.
#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn wide_edit(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let path = directory("wide_edit").join("db.saved");
            let mut db = Db::default();
            let all: Vec<Node> = (0..GROUP + WIDE).map(|n| Node::new(&db, n)).collect();
            let nodes = Nodes::new(&db, all);
            for own in 0..WIDE {
                wide(&db, nodes, own);
            }
            save(&mut db, b"", None, &path).unwrap();
            let (file, mut db) = restored(&path);
            Nodes::get(&db).all(&db)[1].set_value(&mut db).to(1);
            for own in 0..WIDE {
                wide(&db, nodes, own);
            }
            (db, file, path)
        })
        .bench_local_refs(|(db, file, path)| {
            black_box(timed_save(db, file, path));
        });
}

/// What a host does: restore, read what it reads, and save onto the file.
fn resave(bencher: divan::Bencher, case: &str, edit: bool) {
    bencher
        .with_inputs(|| {
            let (_, nodes, path) = saved(case);
            let (file, mut db) = restored(&path);
            if edit {
                Nodes::get(&db).all(&db)[NODES + 17]
                    .set_value(&mut db)
                    .to(5);
            }
            for own in 0..MEMOS {
                member(&db, nodes, own);
            }
            (db, file, path)
        })
        .bench_local_refs(|(db, file, path)| {
            let stats = timed_save(db, file, path);
            let it = stats
                .ingredients
                .iter()
                .find(|it| it.name == "member")
                .unwrap();
            eprintln!("saved `member`: {it:?}");
            black_box(stats);
        });
}

#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn resave_unchanged(bencher: divan::Bencher) {
    resave(bencher, "resave_unchanged", false);
}

#[divan::bench(sample_count = SAMPLES, sample_size = 1)]
fn resave_one_edit(bencher: divan::Bencher) {
    resave(bencher, "resave_one_edit", true);
}
