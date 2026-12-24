//! Measures what restoring a snapshot costs as a function of what is read afterwards, and of the
//! shape of what was saved.
//!
//! `persistence_gain` asks whether restoring beats starting over. This asks where the time of a
//! restore goes, so that work on it can be told from noise: a restore that decodes only what is
//! read costs in proportion to what is read, and one that decodes everything costs the same
//! however little is read.
//!
//! The database is a forest of `TREES` trees of about sixty nodes each. A node is an input, and
//! `total` of a node is a memo that reads the node and the `total` of each of its children, so
//! reading a tree reads, and verifies, every memo in it. The shapes differ in what a memo depends on:
//!
//! * `wide`: one level of 63 children, so a memo has 65 edges and the tree is one memo deep;
//! * `bushy`: 7 children and two levels, which is about the shape of real queries;
//! * `binary`: 2 children and five levels;
//! * `chain`: one child, 63 levels, so a memo has 3 edges and reading the top verifies a chain.
//!
//! Each benchmark restores a snapshot into a new database, then reads the totals of some of the
//! trees: none, 1%, 10%, half, or all of them, either the first ones or ones spread evenly. The
//! number of queries that ran is asserted to be none, so that what is measured is restoring and
//! verifying, never computing. `scratch` is the same database built and computed from nothing.
//!
//! Before the timed benchmarks, the allocations of restoring and of reading everything after it
//! are counted and printed to stderr. They are exact, where times are not.
//!
//! It uses the session forms, which upstream salsa does not have: it measures this fork only.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching multiple databases.

use salsa::PersistenceExt;
use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt;
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Node>
    + salsa::Has<Forest>
    + salsa::Has<total>
{
}

#[salsa::db(jars(Node, Forest, total))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const TREES: usize = 512;
const SAMPLES: u32 = 10;

#[derive(Clone, Copy)]
struct Shape {
    name: &'static str,
    fanout: usize,
    /// Levels below the root.
    depth: usize,
}

const SHAPES: [Shape; 4] = [
    Shape {
        name: "wide",
        fanout: 63,
        depth: 1,
    },
    Shape {
        name: "bushy",
        fanout: 7,
        depth: 2,
    },
    Shape {
        name: "binary",
        fanout: 2,
        depth: 5,
    },
    Shape {
        name: "chain",
        fanout: 1,
        depth: 63,
    },
];

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
    }
}

#[derive(Clone, Copy)]
struct Case {
    shape: Shape,
    /// Of every thousand trees, how many are read.
    read: usize,
    /// Whether the trees read are spread evenly, and not the first ones.
    spread: bool,
}

impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} read {}%", self.shape.name, self.read as f64 / 10.0)?;
        if self.spread {
            write!(f, " spread")?;
        }
        Ok(())
    }
}

const fn cases() -> [Case; 24] {
    let mut cases = [Case {
        shape: SHAPES[0],
        read: 0,
        spread: false,
    }; 24];
    let reads = [0, 10, 100, 500, 1000];
    let mut shape = 0;
    while shape < 4 {
        let mut read = 0;
        while read < 5 {
            cases[shape * 6 + read] = Case {
                shape: SHAPES[shape],
                read: reads[read],
                spread: false,
            };
            read += 1;
        }
        cases[shape * 6 + 5] = Case {
            shape: SHAPES[shape],
            read: 100,
            spread: true,
        };
        shape += 1;
    }
    cases
}

const CASES: [Case; 24] = cases();

fn main() {
    for shape in SHAPES {
        let snapshot = snapshot(shape);
        let mut db = TestDb::default();
        let restoring = counting(|| restore(&mut db, &snapshot));
        let reading = counting(|| {
            black_box(read_trees(&db, TREES, false));
        });
        eprintln!(
            "{:>7}: snapshot {:>8} bytes; restoring {:>7} allocations {:>9} bytes (peak {:>9}); \
             then reading everything {:>7} allocations {:>9} bytes",
            shape.name,
            snapshot.len(),
            restoring.allocations,
            restoring.bytes,
            restoring.peak,
            reading.allocations,
            reading.bytes,
        );
    }
    divan::main();
}

/// Everything computed from nothing: the baseline.
#[divan::bench(args = SHAPES, sample_count = SAMPLES, sample_size = 1)]
fn scratch(bencher: divan::Bencher, shape: &Shape) {
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RAN.load(Ordering::Relaxed);
        black_box(timed_scratch(db, *shape));
        assert_eq!(RAN.load(Ordering::Relaxed) - ran, TREES * nodes(*shape));
    });
}

/// Restored, and some of the trees read.
#[divan::bench(args = CASES, sample_count = SAMPLES, sample_size = 1)]
fn restore_read(bencher: divan::Bencher, case: &Case) {
    let snapshot = snapshot(case.shape);
    let trees = TREES * case.read / 1000;
    bencher.with_inputs(TestDb::default).bench_local_refs(|db| {
        let ran = RAN.load(Ordering::Relaxed);
        black_box(timed_restored(db, &snapshot, trees, case.spread));
        assert_eq!(RAN.load(Ordering::Relaxed), ran);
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

/// How many times `total` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn total<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    let node = query.slotted(node);
    Node::children_in(node, query)
        .iter()
        .map(|&child| *total::in_query(query, query.adopt(child).unwrap()))
        .fold(Node::value_in(node, query), usize::wrapping_add)
}

/// Nodes in a tree of this shape.
fn nodes(shape: Shape) -> usize {
    (0..=shape.depth)
        .map(|level| shape.fanout.pow(level as u32))
        .sum()
}

fn build(db: &mut TestDb, shape: Shape) {
    fn grow(
        session: &salsa::Session<'_, '_, TestDb>,
        shape: Shape,
        level: usize,
        next: &mut usize,
    ) -> Node {
        let children = if level == shape.depth {
            Vec::new()
        } else {
            (0..shape.fanout)
                .map(|_| grow(session, shape, level + 1, next))
                .collect()
        };
        *next += 1;
        session
            .detach(Node::new_in(session, *next, children).key())
            .to_db(session.db())
            .unwrap()
    }
    salsa::with_session(&*db, |session| {
        let mut next = 0;
        let roots = (0..TREES)
            .map(|_| grow(session, shape, 0, &mut next))
            .collect();
        Forest::new_in(session, roots);
    })
    .unwrap();
}

/// The totals of `count` trees: the first ones, or ones spread evenly.
fn read_trees(db: &TestDb, count: usize, spread: bool) -> usize {
    salsa::with_session(db, |session| {
        let roots = Forest::roots_in(Forest::get_in(session).unwrap(), session);
        let stride = if spread && count > 0 {
            TREES / count
        } else {
            1
        };
        (0..count)
            .map(|tree| {
                let root = session.adopt(black_box(roots[tree * stride])).unwrap();
                total::in_session(session, root)
            })
            .fold(0, usize::wrapping_add)
    })
    .unwrap()
}

/// A database that computed everything, as the bytes that restore it.
fn snapshot(shape: Shape) -> Vec<u8> {
    let mut db = TestDb::default();
    build(&mut db, shape);
    black_box(read_trees(&db, TREES, false));
    let db = &mut db;
    rmp_serde::to_vec(&db.as_serialize()).expect("the database saves")
}

/// What `scratch` times, in a function of its own so that a profiler can pick it out from what is built around it.
#[inline(never)]
fn timed_scratch(db: &mut TestDb, shape: Shape) -> usize {
    build(db, shape);
    read_trees(db, TREES, false)
}

/// What `restore_read` times.
#[inline(never)]
fn timed_restored(db: &mut TestDb, snapshot: &[u8], trees: usize, spread: bool) -> usize {
    restore(db, snapshot);
    read_trees(db, trees, spread)
}

#[inline(never)]
fn restore(db: &mut TestDb, snapshot: &[u8]) {
    salsa::PersistenceExt::deserialize(db, &mut rmp_serde::Deserializer::from_read_ref(snapshot))
        .expect("the snapshot restores");
}

/// What a closure allocated.
struct Allocated {
    allocations: usize,
    bytes: usize,
    /// The most that was live at once, above where it started.
    peak: usize,
}

fn counting(run: impl FnOnce()) -> Allocated {
    ALLOCATIONS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    LIVE.store(0, Ordering::Relaxed);
    PEAK.store(0, Ordering::Relaxed);
    COUNTING.store(true, Ordering::Relaxed);
    run();
    COUNTING.store(false, Ordering::Relaxed);
    Allocated {
        allocations: ALLOCATIONS.load(Ordering::Relaxed),
        bytes: BYTES.load(Ordering::Relaxed),
        peak: PEAK.load(Ordering::Relaxed),
    }
}

static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

/// The system allocator, counting while `counting` runs a closure.
struct Counting;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(layout.size(), Ordering::Relaxed);
            let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if COUNTING.load(Ordering::Relaxed) {
            LIVE.fetch_sub(
                layout.size().min(LIVE.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
        }
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Ordering::Relaxed) {
            ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(new_size, Ordering::Relaxed);
            let old = layout.size();
            let live = if new_size >= old {
                LIVE.fetch_add(new_size - old, Ordering::Relaxed) + (new_size - old)
            } else {
                LIVE.fetch_sub(
                    (old - new_size).min(LIVE.load(Ordering::Relaxed)),
                    Ordering::Relaxed,
                )
            };
            PEAK.fetch_max(live, Ordering::Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}
