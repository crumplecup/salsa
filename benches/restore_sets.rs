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
    + salsa::Identity<Is = Db>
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
fn reach<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> usize {
    let nodes = Nodes::all_in(query.slotted(nodes), query);
    let read = |at: usize| Node::value_in(query.slotted(query.adopt(nodes[at]).unwrap()), query);
    // The scatter of the inputs all the memos share, and one that is its own: a write to that changes one memo.
    read(NODES + own)
        + (0..SCATTER)
            .map(|k| read((own * 7919 + k * k * 31 + k * 977) % NODES))
            .sum::<usize>()
}

#[salsa::tracked(returns(copy), persist)]
fn member<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> usize {
    *reach::in_query(query, nodes, own) + 1
}

/// What `wide` reads through: every input of the group.
#[salsa::tracked(returns(copy))]
fn group_sum<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
) -> usize {
    // Read in an order that is not the order the inputs were made in, so the numbers a save gives edges as it reaches them are not in the
    // order of their keys, as in a workspace.
    let all = Nodes::all_in(query.slotted(nodes), query);
    (0..GROUP)
        .map(|at| {
            Node::value_in(
                query.slotted(query.adopt(all[(at * 2_731) % GROUP]).unwrap()),
                query,
            )
        })
        .sum()
}

#[salsa::tracked(returns(copy))]
fn wide_reach<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> usize {
    let own_node = Nodes::all_in(query.slotted(nodes), query)[GROUP + own];
    *group_sum::in_query(query, nodes)
        + Node::value_in(query.slotted(query.adopt(own_node).unwrap()), query)
}

#[salsa::tracked(returns(copy), persist)]
fn wide<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> usize {
    *wide_reach::in_query(query, nodes, own) + 1
}

#[salsa::tracked(returns(copy), persist)]
fn plain<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> usize {
    let at = Nodes::all_in(query.slotted(nodes), query)[own % NODES];
    Node::value_in(query.slotted(query.adopt(at).unwrap()), query) + own
}

/// The set of `count` inputs, as the plain handle that the cases keep.
fn new_nodes(db: &Db, count: usize) -> Nodes {
    salsa::with_session(db, |session| {
        let all: Vec<Node> = (0..count)
            .map(|n| {
                session
                    .detach(Node::new_in(session, n).key())
                    .to_db(db)
                    .unwrap()
            })
            .collect();
        session
            .detach(Nodes::new_in(session, all).key())
            .to_db(db)
            .unwrap()
    })
    .unwrap()
}

/// Asks `ask` for each `own` below `count`, in one session.
fn each(
    db: &Db,
    nodes: Nodes,
    count: usize,
    ask: impl for<'db, 'b> Fn(&salsa::Session<'db, 'b, Db>, salsa::Branded<'db, 'b, Nodes>, usize),
) {
    salsa::with_session(db, |session| {
        let nodes = session.adopt(nodes).unwrap();
        for own in 0..count {
            ask(session, nodes, own);
        }
    })
    .unwrap();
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
    let nodes = new_nodes(&db, NODES + MEMOS);
    each(&db, nodes, MEMOS, |session, nodes, own| {
        member::in_session(session, nodes, own);
    });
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

/// The input at `at` of the set that the database holds.
fn node_at(db: &Db, at: usize) -> Node {
    salsa::with_session(db, |session| {
        Nodes::all_in(Nodes::get_in(session).unwrap(), session)[at]
    })
    .unwrap()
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
            let nodes = new_nodes(&db, NODES);
            each(&db, nodes, CURRENT, |session, nodes, own| {
                plain::in_session(session, nodes, own);
            });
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
            let nodes = new_nodes(&db, GROUP + WIDE);
            each(&db, nodes, WIDE, |session, nodes, own| {
                wide::in_session(session, nodes, own);
            });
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
            let nodes = new_nodes(&db, GROUP + WIDE);
            each(&db, nodes, WIDE, |session, nodes, own| {
                wide::in_session(session, nodes, own);
            });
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
            let nodes = new_nodes(&db, GROUP + WIDE);
            each(&db, nodes, WIDE, |session, nodes, own| {
                wide::in_session(session, nodes, own);
            });
            save(&mut db, b"", None, &path).unwrap();
            // Only one storage of a type is alive: the database that was saved ends before the one that is restored.
            drop(db);
            let (file, mut db) = restored(&path);
            node_at(&db, 1).set_value(&mut db).to(1);
            each(&db, nodes, WIDE, |session, nodes, own| {
                wide::in_session(session, nodes, own);
            });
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
                node_at(&db, NODES + 17).set_value(&mut db).to(5);
            }
            each(&db, nodes, MEMOS, |session, nodes, own| {
                member::in_session(session, nodes, own);
            });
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
