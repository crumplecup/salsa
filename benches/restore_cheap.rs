//! Measures leaving cheap queries out of a snapshot: whether a memo that costs less to run than to
//! restore is better not saved.
//!
//! A tree is a root over `WIDTH` leaves. `leaf` of a leaf is a memo that reads its input, which costs
//! next to nothing; `total` of a root sums its leaves. The same program is built twice: with
//! `leaf` persisted, so a snapshot holds a memo for every leaf, and with `leaf` not persisted, so
//! it holds the roots' memos only, whose dependencies are saved as the inputs the leaves read.
//!
//! * `restore_read`: restore, and read every root. Nothing runs in either build;
//! * `restore_edit`: restore, change one leaf of some of the trees, and read every root. Each
//!   changed tree runs its root again, which reads every leaf: the saved ones are verified, the
//!   unsaved ones run;
//! * `scratch`: compute everything from nothing;
//! * `scratch_work`: the same with the leaves not saved, each doing `WORK` rounds of arithmetic: what
//!   it costs to run a leaf, to put beside what it costs to restore one (`restore_read` with the leaves
//!   saved less the leaves left out, over the number of leaves), and the work a leaf has to do for saving
//!   it to be worth it.
//!
//! A plain `main` and one case to a process (a storage is one to a process); the size of a snapshot is printed to stderr by `snapshot`.

use salsa::PersistenceExt;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Node>
    + salsa::Has<Forest>
    + salsa::Has<leaf_saved>
    + salsa::Has<leaf_left>
    + salsa::Has<total_saved>
    + salsa::Has<total_left>
{
}

#[salsa::db(jars(Node, Forest, leaf_saved, leaf_left, total_saved, total_left))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const TREES: usize = 512;
const WIDTH: usize = 63;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Leaves {
    Saved,
    Left,
}

/// How many rounds a leaf does now.
static WORK: AtomicUsize = AtomicUsize::new(0);

/// What a leaf computes: its value mixed `WORK` times.
#[inline(never)]
fn mix(value: usize) -> usize {
    let mut x = value;
    for _ in 0..WORK.load(Ordering::Relaxed) {
        x = black_box(x)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
            .rotate_left(23)
            ^ 0x5851_f42d;
    }
    x
}

/// One case to a process, as a storage is one to a process: the case and what it takes, and for a case that restores the file that
/// `snapshot` wrote in a process before it. `LEAVES` is `saved` or `left`, `CHANGED` of every thousand trees, `ROUNDS` the arithmetic a
/// leaf does. The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let leaves = |at: usize| match args.get(at).map(String::as_str) {
        Some("saved") => Leaves::Saved,
        Some("left") => Leaves::Left,
        other => panic!("leaves are `saved` or `left`, not {other:?}"),
    };
    let number = |at: usize| -> usize {
        args.get(at)
            .expect("a number")
            .parse()
            .expect("an argument is not a number")
    };
    let file = |at: usize| args.get(at).expect("a file").as_str();
    let (mut db, mut outside) = TestDb::open();
    match args.first().map(String::as_str).expect("a case") {
        "snapshot" => {
            let leaves = leaves(1);
            build(&mut outside, &mut db);
            black_box(read_trees(&mut outside, &db, leaves));
            let bytes = save(&mut outside, &mut db);
            eprintln!("{leaves:?}: snapshot {} bytes", bytes.len());
            std::fs::write(file(2), bytes).expect("the state is written");
        }
        "scratch" => {
            let leaves = leaves(1);
            timed(|| black_box(compute(&mut outside, &mut db, leaves)));
        }
        "scratch_work" => {
            WORK.store(number(1), Ordering::Relaxed);
            timed(|| black_box(compute(&mut outside, &mut db, Leaves::Left)));
        }
        "restore_read" => {
            let (leaves, snapshot) = (leaves(1), std::fs::read(file(2)).expect("read"));
            timed(|| {
                let ran = RAN.load(Ordering::Relaxed);
                restore(&mut outside, &mut db, &snapshot);
                black_box(read_restored(&mut outside, &db, leaves));
                assert_eq!(RAN.load(Ordering::Relaxed), ran);
            });
        }
        "restore_edit" => {
            let (leaves, changed) = (leaves(1), number(2));
            let snapshot = std::fs::read(file(3)).expect("read");
            timed(|| {
                restore(&mut outside, &mut db, &snapshot);
                // Upstream salsa needs the functions called once before a restored database is edited.
                black_box(read_trees(&mut outside, &db, leaves));
                let ran = RAN.load(Ordering::Relaxed);
                let edited = edit(&mut outside, &mut db, changed);
                black_box(read_trees(&mut outside, &db, leaves));
                let ran = RAN.load(Ordering::Relaxed) - ran;
                // Every changed tree runs its root, and the leaf that changed; with the leaves not
                // saved, it runs the other leaves too.
                let expected = match leaves {
                    Leaves::Saved => 2 * edited,
                    Leaves::Left => (1 + WIDTH) * edited,
                };
                assert_eq!(ran, expected);
            });
        }
        other => panic!("unknown case {other}"),
    }
}

/// What is counted of a case: its set-up is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
    #[returns(ref)]
    children: Vec<salsa::Detached<Node, TestDb>>,
}

#[salsa::input(persist, singleton)]
struct Forest {
    #[returns(ref)]
    roots: Vec<salsa::Detached<Node, TestDb>>,
}

/// How many times a query ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn leaf_saved<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    Ok(mix(Node::value_in(query.slotted(node), query)))
}

#[salsa::tracked(returns(copy))]
fn leaf_left<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    Ok(mix(Node::value_in(query.slotted(node), query)))
}

#[salsa::tracked(returns(copy), persist)]
fn total_saved<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    Node::children_in(query.slotted(node), query)
        .iter()
        .try_fold(0, |all: usize, &child| {
            {
                let arg = query.attach(child).unwrap();
                leaf_saved::in_query(query, arg)
            }
            .map(|value| all.wrapping_add(*value))
        })
}

#[salsa::tracked(returns(copy), persist)]
fn total_left<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    Node::children_in(query.slotted(node), query)
        .iter()
        .try_fold(0, |all: usize, &child| {
            {
                let arg = query.attach(child).unwrap();
                leaf_left::in_query(query, arg)
            }
            .map(|value| all.wrapping_add(*value))
        })
}

/// Builds the forest and reads every root: what `scratch` measures, in a function of its own so that a
/// profiler can pick it out from the snapshots `main` makes.
#[inline(never)]
fn compute(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, leaves: Leaves) -> usize {
    build(outside, db);
    read_trees(outside, db, leaves)
}

/// Reads every root of a restored database, in a function of its own for the same reason.
#[inline(never)]
fn read_restored(outside: &mut salsa::Outside<TestDb>, db: &TestDb, leaves: Leaves) -> usize {
    read_trees(outside, db, leaves)
}

#[inline(never)]
fn build(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) {
    outside
        .session(&*db, |session| {
            let mut next = 0;
            let roots = (0..TREES)
                .map(|_| {
                    let children = (0..WIDTH)
                        .map(|_| {
                            next += 1;
                            {
                                let made = Node::new_in(session, next, Vec::new()).key();
                                session.detach(made)
                            }
                        })
                        .collect();
                    next += 1;
                    {
                        let made = Node::new_in(session, next, children).key();
                        session.detach(made)
                    }
                })
                .collect();
            Forest::new_in(session, roots).unwrap();
        })
        .unwrap();
}

#[inline(never)]
fn read_trees(outside: &mut salsa::Outside<TestDb>, db: &TestDb, leaves: Leaves) -> usize {
    outside
        .session(db, |session| {
            Forest::roots_in(Forest::get_in(session).unwrap(), session)
                .iter()
                .map(|&root| {
                    let root = session.attach(black_box(root)).unwrap();
                    match leaves {
                        Leaves::Saved => total_saved::in_session(session, root).unwrap(),
                        Leaves::Left => total_left::in_session(session, root).unwrap(),
                    }
                })
                .fold(0, usize::wrapping_add)
        })
        .unwrap()
}

/// Changes the first leaf of `changed` of every thousand trees, spread evenly, and says how many.
fn edit(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, changed: usize) -> usize {
    let stride = 1000 / changed;
    let leaves: Vec<(salsa::Detached<Node, TestDb>, usize)> = outside
        .session(&*db, |session| {
            let roots = Forest::roots_in(Forest::get_in(session).unwrap(), session);
            roots
                .iter()
                .step_by(stride)
                .map(|&root| {
                    let made = session.attach(root).unwrap();
                    let root = session.slotted(made);
                    let leaf = Node::children_in(root, session)[0];
                    let value = Node::value_in(
                        {
                            let made = session.attach(leaf).unwrap();
                            session.slotted(made)
                        },
                        session,
                    );
                    (leaf, value)
                })
                .collect()
        })
        .unwrap();
    let mut edited = 0;
    for (leaf, value) in leaves {
        Node::set_value(outside, leaf, db)
            .unwrap()
            .to(value + 1_000_000);
        edited += 1;
    }
    edited
}

fn save(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb) -> Vec<u8> {
    rmp_serde::to_vec(&db.as_serialize(outside)).expect("the database saves")
}

#[inline(never)]
fn restore(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, snapshot: &[u8]) {
    salsa::PersistenceExt::deserialize(
        db,
        outside,
        &mut rmp_serde::Deserializer::from_read_ref(snapshot),
    )
    .expect("the snapshot restores");
}
