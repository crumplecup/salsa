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
//! Before the timed run, the size of each snapshot is printed to stderr.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching multiple databases.

use salsa::PersistenceExt;
use std::fmt;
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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const TREES: usize = 512;
const WIDTH: usize = 63;
const SAMPLES: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Leaves {
    Saved,
    Left,
}

impl fmt::Debug for Leaves {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Leaves::Saved => "leaves saved",
            Leaves::Left => "leaves left out",
        })
    }
}

const BUILDS: [Leaves; 2] = [Leaves::Saved, Leaves::Left];

/// Rounds of arithmetic a leaf does, for `scratch_work`.
#[derive(Clone, Copy)]
struct Rounds(usize);

impl fmt::Debug for Rounds {
    /// Padded, so that no name is part of another and a filter can pick one.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:>6} rounds", self.0)
    }
}

const WORKS: [Rounds; 5] = [
    Rounds(0),
    Rounds(100),
    Rounds(300),
    Rounds(1_000),
    Rounds(10_000),
];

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

/// Which build, and of every thousand trees, how many have a leaf changed.
#[derive(Clone, Copy)]
struct Case {
    leaves: Leaves,
    changed: usize,
}

impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?}, {}% changed",
            self.leaves,
            self.changed as f64 / 10.0
        )
    }
}

const EDITS: [Case; 6] = [
    Case {
        leaves: Leaves::Saved,
        changed: 10,
    },
    Case {
        leaves: Leaves::Left,
        changed: 10,
    },
    Case {
        leaves: Leaves::Saved,
        changed: 100,
    },
    Case {
        leaves: Leaves::Left,
        changed: 100,
    },
    Case {
        leaves: Leaves::Saved,
        changed: 1000,
    },
    Case {
        leaves: Leaves::Left,
        changed: 1000,
    },
];

fn main() {
    for leaves in BUILDS {
        let snapshot = snapshot(leaves);
        eprintln!("{leaves:?}: snapshot {} bytes", snapshot.len());
    }
    divan::main();
}

#[divan::bench(args = BUILDS, sample_count = SAMPLES, sample_size = 1)]
fn scratch(bencher: divan::Bencher, leaves: &Leaves) {
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        black_box(compute(db, *leaves));
    });
}

#[divan::bench(args = WORKS, sample_count = SAMPLES, sample_size = 1)]
fn scratch_work(bencher: divan::Bencher, work: &Rounds) {
    WORK.store(work.0, Ordering::Relaxed);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        black_box(compute(db, Leaves::Left));
    });
    WORK.store(0, Ordering::Relaxed);
}

#[divan::bench(args = BUILDS, sample_count = SAMPLES, sample_size = 1)]
fn restore_read(bencher: divan::Bencher, leaves: &Leaves) {
    let snapshot = snapshot(*leaves);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RAN.load(Ordering::Relaxed);
        restore(db, &snapshot);
        black_box(read_restored(db, *leaves));
        assert_eq!(RAN.load(Ordering::Relaxed), ran);
    });
}

#[divan::bench(args = EDITS, sample_count = SAMPLES, sample_size = 1)]
fn restore_edit(bencher: divan::Bencher, case: &Case) {
    let snapshot = snapshot(case.leaves);
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        restore(db, &snapshot);
        // Upstream salsa needs the functions called once before a restored database is edited.
        black_box(read_trees(db, case.leaves));
        let ran = RAN.load(Ordering::Relaxed);
        let edited = edit(db, case.changed);
        black_box(read_trees(db, case.leaves));
        let ran = RAN.load(Ordering::Relaxed) - ran;
        // Every changed tree runs its root, and the leaf that changed; with the leaves not
        // saved, it runs the other leaves too.
        let expected = match case.leaves {
            Leaves::Saved => 2 * edited,
            Leaves::Left => (1 + WIDTH) * edited,
        };
        assert_eq!(ran, expected);
    });
}

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: usize,
    #[returns(ref)]
    children: Vec<Node>,
}

#[salsa::input(persist, singleton)]
struct Forest {
    #[returns(ref)]
    roots: Vec<Node>,
}

/// How many times a query ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn leaf_saved<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    mix(Node::value_in(query.slotted(node), query))
}

#[salsa::tracked(returns(copy))]
fn leaf_left<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    mix(Node::value_in(query.slotted(node), query))
}

#[salsa::tracked(returns(copy), persist)]
fn total_saved<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    Node::children_in(query.slotted(node), query)
        .iter()
        .map(|&child| *leaf_saved::in_query(query, query.adopt(child).unwrap()))
        .fold(0, usize::wrapping_add)
}

#[salsa::tracked(returns(copy), persist)]
fn total_left<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    Node::children_in(query.slotted(node), query)
        .iter()
        .map(|&child| *leaf_left::in_query(query, query.adopt(child).unwrap()))
        .fold(0, usize::wrapping_add)
}

/// Builds the forest and reads every root: what `scratch` measures, in a function of its own so that a
/// profiler can pick it out from the snapshots `main` makes.
#[inline(never)]
fn compute(db: &mut TestDb, leaves: Leaves) -> usize {
    build(db);
    read_trees(db, leaves)
}

/// Reads every root of a restored database, in a function of its own for the same reason.
#[inline(never)]
fn read_restored(db: &TestDb, leaves: Leaves) -> usize {
    read_trees(db, leaves)
}

#[inline(never)]
fn build(db: &mut TestDb) {
    salsa::with_session(&*db, |session| {
        let mut next = 0;
        let roots = (0..TREES)
            .map(|_| {
                let children = (0..WIDTH)
                    .map(|_| {
                        next += 1;
                        session
                            .detach(Node::new_in(session, next, Vec::new()).key())
                            .to_db(session.db())
                            .unwrap()
                    })
                    .collect();
                next += 1;
                session
                    .detach(Node::new_in(session, next, children).key())
                    .to_db(session.db())
                    .unwrap()
            })
            .collect();
        Forest::new_in(session, roots);
    })
    .unwrap();
}

#[inline(never)]
fn read_trees(db: &TestDb, leaves: Leaves) -> usize {
    salsa::with_session(db, |session| {
        Forest::roots_in(Forest::get_in(session).unwrap(), session)
            .iter()
            .map(|&root| {
                let root = session.adopt(black_box(root)).unwrap();
                match leaves {
                    Leaves::Saved => total_saved::in_session(session, root),
                    Leaves::Left => total_left::in_session(session, root),
                }
            })
            .fold(0, usize::wrapping_add)
    })
    .unwrap()
}

/// Changes the first leaf of `changed` of every thousand trees, spread evenly, and says how many.
fn edit(db: &mut TestDb, changed: usize) -> usize {
    let stride = 1000 / changed;
    let leaves: Vec<(Node, usize)> = salsa::with_session(&*db, |session| {
        let roots = Forest::roots_in(Forest::get_in(session).unwrap(), session);
        roots
            .iter()
            .step_by(stride)
            .map(|&root| {
                let root = session.slotted(session.adopt(root).unwrap());
                let leaf = Node::children_in(root, session)[0];
                let value = Node::value_in(session.slotted(session.adopt(leaf).unwrap()), session);
                (leaf, value)
            })
            .collect()
    })
    .unwrap();
    let mut edited = 0;
    for (leaf, value) in leaves {
        leaf.set_value(db).to(value + 1_000_000);
        edited += 1;
    }
    edited
}

fn snapshot(leaves: Leaves) -> Vec<u8> {
    let mut db = TestDb::default();
    build(&mut db);
    black_box(read_trees(&db, leaves));
    let db = &mut db;
    rmp_serde::to_vec(&db.as_serialize()).expect("the database saves")
}

#[inline(never)]
fn restore(db: &mut TestDb, snapshot: &[u8]) {
    salsa::PersistenceExt::deserialize(db, &mut rmp_serde::Deserializer::from_read_ref(snapshot))
        .expect("the snapshot restores");
}
