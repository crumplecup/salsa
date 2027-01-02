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
//! `allocations` counts the allocations of restoring and of reading everything after it, and prints them to stderr. They are exact, where
//! times are not.
//!
//! It uses the session forms, which upstream salsa does not have: it measures this fork only.
//!
//! A plain `main` and one case to a process (a storage is one to a process).

use salsa::PersistenceExt;
use std::alloc::{GlobalAlloc, Layout, System};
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

/// One case to a process, as a storage is one to a process: the case, the shape's name, and what the case takes. `READ` is of every
/// thousand trees, how many are read, `SPREAD` is `spread` or `first`, and `FILE` is what `snapshot` wrote in a process before. The
/// whole process is counted, the set-up with it; `timed_scratch` and `timed_restored` are what a profiler can toggle on.
///
/// * `snapshot SHAPE FILE`, `scratch SHAPE`, `restore_read SHAPE READ SPREAD FILE`;
/// * `allocations SHAPE FILE`: counts the allocations of restoring and of reading everything after it, and prints them.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let shape = || {
        let name = args.get(1).expect("a shape").as_str();
        *SHAPES
            .iter()
            .find(|shape| shape.name == name)
            .unwrap_or_else(|| panic!("unknown shape {name}"))
    };
    match args.first().map(String::as_str).expect("a case") {
        "snapshot" => {
            let bytes = snapshot(shape());
            eprintln!("{}: snapshot {} bytes", shape().name, bytes.len());
            std::fs::write(args.get(2).expect("a file"), bytes).expect("written");
        }
        "scratch" => {
            let shape = shape();
            let (mut db, mut outside) = TestDb::open();
            let ran = RAN.load(Ordering::Relaxed);
            black_box(timed_scratch(&mut outside, &mut db, shape));
            assert_eq!(RAN.load(Ordering::Relaxed) - ran, TREES * nodes(shape));
        }
        "restore_read" => {
            let trees = TREES
                * args
                    .get(2)
                    .expect("a read")
                    .parse::<usize>()
                    .expect("a number")
                / 1000;
            let spread = args.get(3).map(String::as_str) == Some("spread");
            let snapshot = std::fs::read(args.get(4).expect("a file")).expect("read");
            let (mut db, mut outside) = TestDb::open();
            let ran = RAN.load(Ordering::Relaxed);
            black_box(timed_restored(
                &mut outside,
                &mut db,
                &snapshot,
                trees,
                spread,
            ));
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
        }
        "allocations" => {
            let shape = shape();
            let snapshot = std::fs::read(args.get(2).expect("a file")).expect("read");
            let (mut db, mut outside) = TestDb::open();
            let restoring = counting(|| restore(&mut outside, &mut db, &snapshot));
            let reading = counting(|| {
                black_box(read_trees(&mut outside, &db, TREES, false));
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
        other => panic!("unknown case {other}"),
    }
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

/// How many times `total` ran.
static RAN: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn total<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<usize, salsa::Stopped> {
    RAN.fetch_add(1, Ordering::Relaxed);
    let node = query.slotted(node);
    Node::children_in(node, query)
        .iter()
        .try_fold(Node::value_in(node, query), |all, &child| {
            {
                let arg = query.attach(child).unwrap();
                total::in_query(query, arg)
            }
            .map(|value| all.wrapping_add(*value))
        })
}

/// Nodes in a tree of this shape.
fn nodes(shape: Shape) -> usize {
    (0..=shape.depth)
        .map(|level| shape.fanout.pow(level as u32))
        .sum()
}

fn build(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, shape: Shape) {
    fn grow(
        session: &mut salsa::Session<'_, '_, '_, TestDb, salsa::Outer>,
        shape: Shape,
        level: usize,
        next: &mut usize,
    ) -> salsa::Detached<Node, TestDb> {
        let children = if level == shape.depth {
            Vec::new()
        } else {
            (0..shape.fanout)
                .map(|_| grow(session, shape, level + 1, next))
                .collect()
        };
        *next += 1;
        {
            let made = Node::new_in(session, *next, children).key();
            session.detach(made)
        }
    }
    outside
        .session(&*db, |session| {
            let mut next = 0;
            let roots = (0..TREES)
                .map(|_| grow(session, shape, 0, &mut next))
                .collect();
            Forest::new_in(session, roots).unwrap();
        })
        .unwrap();
}

/// The totals of `count` trees: the first ones, or ones spread evenly.
fn read_trees(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    count: usize,
    spread: bool,
) -> usize {
    outside
        .session(db, |session| {
            let roots = Forest::roots_in(Forest::get_in(session).unwrap(), session);
            let stride = if spread && count > 0 {
                TREES / count
            } else {
                1
            };
            (0..count)
                .map(|tree| {
                    let root = session.attach(black_box(roots[tree * stride])).unwrap();
                    total::in_session(session, root).unwrap()
                })
                .fold(0, usize::wrapping_add)
        })
        .unwrap()
}

/// A database that computed everything, as the bytes that restore it.
fn snapshot(shape: Shape) -> Vec<u8> {
    let (mut db, mut outside) = TestDb::open();
    build(&mut outside, &mut db, shape);
    black_box(read_trees(&mut outside, &db, TREES, false));
    let db = &mut db;
    rmp_serde::to_vec(&db.as_serialize(&mut outside)).expect("the database saves")
}

/// What `scratch` times, in a function of its own so that a profiler can pick it out from what is built around it.
#[inline(never)]
fn timed_scratch(outside: &mut salsa::Outside<TestDb>, db: &mut TestDb, shape: Shape) -> usize {
    build(outside, db, shape);
    read_trees(outside, db, TREES, false)
}

/// What `restore_read` times.
#[inline(never)]
fn timed_restored(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    snapshot: &[u8],
    trees: usize,
    spread: bool,
) -> usize {
    restore(outside, db, snapshot);
    read_trees(outside, db, trees, spread)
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
