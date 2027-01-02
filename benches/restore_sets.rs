//! Instruction counts of what a restored workspace costs where its memos refer to sets.
//!
//! A saved workspace of rust-analyzer is mostly sets (90% of `body_fingerprint`, 80% of `trait_impl_key`, a quarter of `for_body`):
//! a memo that reads through queries that are not saved refers to a set of the edges it reaches. The shape here is a memo that
//! reads a scatter of inputs through such a query, so each memo's set is many runs and the table is most of what the ingredient
//! saves.
//!
//! Run each case under callgrind and read instructions, not time (`--toggle-collect='*restore_sets::timed_*'`); the machine this is
//! developed on does not resolve small times. A plain `main` and one case to a process (a storage is one to a process).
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

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Nodes {
    #[returns(ref)]
    all: Vec<salsa::Detached<Node, Db>>,
}

/// What `member` reads through: not saved, so that what `member` is saved as reading is the edges this reaches, as a set.
#[salsa::tracked(returns(copy))]
fn reach<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> Result<usize, salsa::Stopped> {
    let nodes = Nodes::all_in(query.slotted(nodes), query);
    let mut read = |at: usize| {
        Node::value_in(
            {
                let made = query.attach(nodes[at]).unwrap();
                query.slotted(made)
            },
            query,
        )
    };
    // The scatter of the inputs all the memos share, and one that is its own: a write to that changes one memo.
    Ok(read(NODES + own)
        + (0..SCATTER)
            .map(|k| read((own * 7919 + k * k * 31 + k * 977) % NODES))
            .sum::<usize>())
}

#[salsa::tracked(returns(copy), persist)]
fn member<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> Result<usize, salsa::Stopped> {
    Ok(*reach::in_query(query, nodes, own)? + 1)
}

/// What `wide` reads through: every input of the group.
#[salsa::tracked(returns(copy))]
fn group_sum<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
) -> Result<usize, salsa::Stopped> {
    // Read in an order that is not the order the inputs were made in, so the numbers a save gives edges as it reaches them are not in the
    // order of their keys, as in a workspace.
    let all = Nodes::all_in(query.slotted(nodes), query);
    Ok((0..GROUP)
        .map(|at| {
            Node::value_in(
                {
                    let made = query.attach(all[(at * 2_731) % GROUP]).unwrap();
                    query.slotted(made)
                },
                query,
            )
        })
        .sum())
}

#[salsa::tracked(returns(copy))]
fn wide_reach<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> Result<usize, salsa::Stopped> {
    let own_node = Nodes::all_in(query.slotted(nodes), query)[GROUP + own];
    Ok(*group_sum::in_query(query, nodes)?
        + Node::value_in(
            {
                let made = query.attach(own_node).unwrap();
                query.slotted(made)
            },
            query,
        ))
}

#[salsa::tracked(returns(copy), persist)]
fn wide<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> Result<usize, salsa::Stopped> {
    Ok(*wide_reach::in_query(query, nodes, own)? + 1)
}

#[salsa::tracked(returns(copy), persist)]
fn plain<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    nodes: salsa::Branded<'db, 'b, Nodes>,
    own: usize,
) -> Result<usize, salsa::Stopped> {
    let at = Nodes::all_in(query.slotted(nodes), query)[own % NODES];
    Ok(Node::value_in(
        {
            let made = query.attach(at).unwrap();
            query.slotted(made)
        },
        query,
    ) + own)
}

/// The set of `count` inputs, as the plain handle that the cases keep.
fn new_nodes(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    count: usize,
) -> salsa::Detached<Nodes, Db> {
    outside
        .session(db, |session| {
            let all: Vec<salsa::Detached<Node, Db>> = (0..count)
                .map(|n| {
                    let made = Node::new_in(session, n).key();
                    session.detach(made)
                })
                .collect();
            {
                let made = Nodes::new_in(session, all).unwrap().key();
                session.detach(made)
            }
        })
        .unwrap()
}

/// Asks `ask` for each `own` below `count`, in one session.
fn each(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    nodes: salsa::Detached<Nodes, Db>,
    count: usize,
    ask: impl for<'db, 'b> Fn(
        &mut salsa::Session<'db, 'b, '_, Db, salsa::Outer>,
        salsa::Branded<'db, 'b, Nodes>,
        usize,
    ),
) {
    outside
        .session(db, |session| {
            let nodes = session.attach(nodes).unwrap();
            for own in 0..count {
                ask(session, nodes, own);
            }
        })
        .unwrap();
}

#[salsa::db(jars(Node, Nodes, reach, member, group_sum, wide_reach, wide, plain))]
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

/// A database with every `member` made.
fn built() -> (Db, salsa::Detached<Nodes, Db>, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    let nodes = new_nodes(&mut outside, &db, NODES + MEMOS);
    each(&mut outside, &db, nodes, MEMOS, |session, nodes, own| {
        member::in_session(session, nodes, own).unwrap();
    });
    (db, nodes, outside)
}

/// The input at `at` of the set that the database holds.
fn node_at(outside: &mut salsa::Outside<Db>, db: &Db, at: usize) -> salsa::Detached<Node, Db> {
    outside
        .session(db, |session| {
            Nodes::all_in(Nodes::get_in(session).unwrap(), session)[at]
        })
        .unwrap()
}

/// The set of inputs that a restored database holds, as the plain handle that `each` takes.
fn nodes_of(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Nodes, Db> {
    outside
        .session(db, |session| {
            session.detach(Nodes::get_in(session).unwrap().key())
        })
        .unwrap()
}

/// What a host opens: the state file, and the database restored from it.
fn restored(path: &Path) -> (SavedFile, Db, salsa::Outside<Db>) {
    let file = SavedFile::open(path).unwrap();
    let (mut db, mut outside) = Db::open();
    file.restore(&mut outside, &mut db, &|_| true).unwrap();
    (file, db, outside)
}

/// One case to a process, as a storage is one to a process; the case, and the state file it takes, which `snapshot_members` or
/// `snapshot_wide` wrote in a process before it (a case that saves works on a copy of it). The whole process is counted, the set-up
/// with it; the `timed_*` functions are what a profiler toggles on to count the case alone.
///
/// * `snapshot_members FILE [unpacked]`, `snapshot_wide FILE`: build a database and save it;
/// * `restore FILE`, `restore_unpacked FILE`, `resave_unchanged FILE`, `resave_one_edit FILE`, `wide_edit FILE`;
/// * `certify_current`, `save_members`, `save_members_unpacked`, `save_cold`, `save_cold_unpacked`: build and save, or certify.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file = || PathBuf::from(args.get(1).expect("a file"));
    match args.first().map(String::as_str).expect("a case") {
        "snapshot_members" => {
            let (mut db, _, mut outside) = built();
            let packing = if args.get(2).map(String::as_str) == Some("unpacked") {
                salsa::Packing::Lists
            } else {
                salsa::Packing::Packed
            };
            salsa::set_packing(&mut outside, &mut db, packing);
            let stats = save(&mut outside, &mut db, b"", None, &file()).unwrap();
            let it = stats
                .ingredients
                .iter()
                .find(|it| it.name == "member")
                .unwrap();
            eprintln!("`member` is {} bytes, {} of them sets", it.bytes, it.table);
        }
        "snapshot_wide" => {
            let (mut db, _, mut outside) = wide_built();
            save(&mut outside, &mut db, b"", None, &file()).unwrap();
        }
        "restore" => {
            let file = SavedFile::open(&file()).unwrap();
            black_box(timed_restore(&file));
        }
        "restore_unpacked" => {
            // What reads a state takes either, so the file is what was saved unpacked.
            let file = SavedFile::open(&file()).unwrap();
            black_box(timed_restore(&file));
        }
        "certify_current" => {
            let (db, mut outside) = Db::open();
            let nodes = new_nodes(&mut outside, &db, NODES);
            each(&mut outside, &db, nodes, CURRENT, |session, nodes, own| {
                plain::in_session(session, nodes, own).unwrap();
            });
            let mut db = db;
            assert!(timed_certify(&mut outside, &mut db) as usize >= CURRENT);
        }
        "save_members" => {
            let (mut db, _, mut outside) = built();
            black_box(timed_save_cold(&mut outside, &mut db, &scratch_file()));
        }
        "save_members_unpacked" => {
            let (mut db, _, mut outside) = built();
            salsa::set_packing(&mut outside, &mut db, salsa::Packing::Lists);
            black_box(timed_save_cold_unpacked(
                &mut outside,
                &mut db,
                &scratch_file(),
            ));
        }
        "save_cold" => {
            let (mut db, _, mut outside) = wide_built();
            black_box(timed_save_cold(&mut outside, &mut db, &scratch_file()));
        }
        "save_cold_unpacked" => {
            let (mut db, _, mut outside) = wide_built();
            salsa::set_packing(&mut outside, &mut db, salsa::Packing::Lists);
            black_box(timed_save_cold_unpacked(
                &mut outside,
                &mut db,
                &scratch_file(),
            ));
        }
        "wide_edit" => {
            // A save after an input that every memo reaches was written (with the value it had): every memo is verified again and
            // none is computed again, and each is saved with the wide set it was restored with.
            let path = copy_of(&file());
            let (saved, mut db, mut outside) = restored(&path);
            let nodes = nodes_of(&mut outside, &db);
            let hoisted0 = node_at(&mut outside, &db, 1);
            Node::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            each(&mut outside, &db, nodes, WIDE, |session, nodes, own| {
                wide::in_session(session, nodes, own).unwrap();
            });
            black_box(timed_save(&mut outside, &mut db, &saved, &path));
        }
        "resave_unchanged" => resave(&file(), false),
        "resave_one_edit" => resave(&file(), true),
        other => panic!("unknown case {other}"),
    }
}

/// A database with every `wide` made.
fn wide_built() -> (Db, salsa::Detached<Nodes, Db>, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    let nodes = new_nodes(&mut outside, &db, GROUP + WIDE);
    each(&mut outside, &db, nodes, WIDE, |session, nodes, own| {
        wide::in_session(session, nodes, own).unwrap();
    });
    (db, nodes, outside)
}

/// Where a case that builds a database saves it.
fn scratch_file() -> PathBuf {
    let directory = std::env::temp_dir().join(format!("salsa-restore-sets-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    directory.join("db.saved")
}

/// A copy of the state file, which a case that saves onto it can have, so that every run starts from the same file.
fn copy_of(file: &Path) -> PathBuf {
    let copy = scratch_file();
    std::fs::copy(file, &copy).unwrap();
    copy
}

/// What a host does: restore, read what it reads, and save onto the file.
fn resave(file: &Path, edit: bool) {
    let path = copy_of(file);
    let (saved, mut db, mut outside) = restored(&path);
    let nodes = nodes_of(&mut outside, &db);
    if edit {
        let hoisted0 = node_at(&mut outside, &db, NODES + 17);
        Node::set_value(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(5);
    }
    each(&mut outside, &db, nodes, MEMOS, |session, nodes, own| {
        member::in_session(session, nodes, own).unwrap();
    });
    let stats = timed_save(&mut outside, &mut db, &saved, &path);
    let it = stats
        .ingredients
        .iter()
        .find(|it| it.name == "member")
        .unwrap();
    eprintln!("saved `member`: {it:?}");
    black_box(stats);
}

#[inline(never)]
fn timed_restore(file: &SavedFile) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    file.restore(&mut outside, &mut db, &|_| true).unwrap();
    (db, outside)
}

#[inline(never)]
fn timed_certify(outside: &mut salsa::Outside<Db>, db: &mut Db) -> u64 {
    db.certify_unchanged_memos(outside).memos
}

#[inline(never)]
fn timed_save(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    file: &SavedFile,
    path: &Path,
) -> SaveStats {
    save(outside, db, b"", Some(file), path).unwrap()
}

#[inline(never)]
fn timed_save_cold(outside: &mut salsa::Outside<Db>, db: &mut Db, path: &Path) -> SaveStats {
    save(outside, db, b"", None, path).unwrap()
}

#[inline(never)]
fn timed_save_cold_unpacked(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    path: &Path,
) -> SaveStats {
    save(outside, db, b"", None, path).unwrap()
}
