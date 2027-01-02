//! What decoding the memos of a restored database costs when their values name rows, as instructions: the value reads the rows from the
//! context it is given. (Before the thread's scope was removed this measured it against the context in the call: -1.3% for the context
//! where a row is built where it is named, +0.8% where it is cached, of 48.8k instructions a memo.)
//!
//! A plain `main`, for callgrind: the mode is the first argument (`read`, or `cached` where a row is built once and cloned after) and `read_all` is the function to `--toggle-collect`. The database is
//! saved by `snapshot` in a process before it, and what is counted is the reading of every memo: each is decoded, and names a row of a big subtree that
//! most memos share.

use std::hint::black_box;
use std::sync::Arc;

use salsa::container::{SavedFile, save};
use salsa::rows::{self, RowId, RowReader, RowWriter};
use salsa::{Database, Persist, Storage};
use serde::{Deserialize, Serialize};

const NODES: usize = 2_000;
const SHAPES: usize = 12;

trait Needs:
    salsa::Database + salsa::Identity<Is = Db> + salsa::Has<Node> + salsa::Has<All> + salsa::Has<typed>
{
}

impl Needs for Db {}

#[salsa::input(persist)]
struct Node {
    #[returns(copy)]
    value: u32,
}

#[salsa::input(persist, singleton)]
struct All {
    #[returns(ref)]
    nodes: Vec<salsa::Detached<Node, Db>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Tree {
    Leaf(u32),
    Pair(Arc<(Tree, Tree)>),
}

#[derive(Serialize, Deserialize)]
enum Wire {
    Leaf(u32),
    Pair(Box<Wire>, Box<Wire>),
    Row(u32),
}

struct PairKind;

/// A tree as it is written, with the rows given by `intern` and `known`.
fn write(
    tree: &Tree,
    known: &impl Fn(usize) -> rows::Known,
    intern: &impl Fn(&[u8]) -> Option<RowId>,
    remember: &impl Fn(usize, Option<RowId>),
) -> Wire {
    match tree {
        Tree::Leaf(n) => Wire::Leaf(*n),
        Tree::Pair(pair) => {
            let address = Arc::as_ptr(pair) as usize;
            if let rows::Known::Row(row) = known(address) {
                return Wire::Row(row.get());
            }
            let node = Wire::Pair(
                Box::new(write(&pair.0, known, intern, remember)),
                Box::new(write(&pair.1, known, intern, remember)),
            );
            let row = intern(&rmp_serde::to_vec(&node).unwrap());
            remember(address, row);
            match row {
                Some(row) => Wire::Row(row.get()),
                None => node,
            }
        }
    }
}

/// A wire, read with `read` for the bytes of a row.
fn build(
    wire: Wire,
    read: &impl Fn(RowId, &mut dyn FnMut(&[u8]) -> Result<Wire, String>) -> Option<Result<Wire, String>>,
) -> Result<Tree, String> {
    Ok(match wire {
        Wire::Leaf(n) => Tree::Leaf(n),
        Wire::Pair(left, right) => {
            Tree::Pair(Arc::new((build(*left, read)?, build(*right, read)?)))
        }
        Wire::Row(number) => {
            let node = read(RowId::new(number), &mut |bytes| {
                rmp_serde::from_slice::<Wire>(bytes).map_err(|error| error.to_string())
            })
            .ok_or_else(|| format!("row {number} is not in the table"))??;
            build(node, read)?
        }
    })
}

/// A wire, with a row that is built once for the database and cloned after (what `cached` is for): `cached` finds or makes it.
fn build_cached(
    wire: Wire,
    cached: &impl Fn(RowId, &dyn Fn(&[u8]) -> Option<Tree>) -> Option<Tree>,
) -> Result<Tree, String> {
    Ok(match wire {
        Wire::Leaf(n) => Tree::Leaf(n),
        Wire::Pair(left, right) => Tree::Pair(Arc::new((
            build_cached(*left, cached)?,
            build_cached(*right, cached)?,
        ))),
        Wire::Row(number) => cached(RowId::new(number), &|bytes| {
            build_cached(rmp_serde::from_slice::<Wire>(bytes).ok()?, cached).ok()
        })
        .ok_or_else(|| format!("row {number} is not in the table"))?,
    })
}

/// The leaf that is given its context.
impl Persist for Tree {
    fn held<H: salsa::Holds>(&self, _: &mut H) {}

    fn save<S: serde::Serializer>(
        &self,
        rows: &RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        write(
            self,
            &|address| rows.known::<PairKind>(address),
            &|bytes| rows.intern(bytes),
            &|address, row| rows.remember::<PairKind>(address, row),
        )
        .serialize(serializer)
    }

    fn load<'de, D: serde::Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        let wire = Wire::deserialize(deserializer)?;
        if CACHED.load(std::sync::atomic::Ordering::Relaxed) {
            build_cached(wire, &|row, make| rows.cached(row, make))
        } else {
            build(wire, &|row, then| rows.read(row, then))
        }
        .map_err(serde::de::Error::custom)
    }
}

/// Whether a row is built once and cloned (`cached`), or built where it is named.
static CACHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn grow(depth: u32, seed: u32) -> Tree {
    if depth == 0 {
        Tree::Leaf(seed)
    } else {
        Tree::Pair(Arc::new((grow(depth - 1, seed), grow(depth - 1, seed + 1))))
    }
}

static BIG: std::sync::LazyLock<Vec<Tree>> =
    std::sync::LazyLock::new(|| (0..SHAPES as u32).map(|n| grow(5, n)).collect());

fn tree_of(value: u32) -> Tree {
    Tree::Pair(Arc::new((
        BIG[value as usize % SHAPES].clone(),
        Tree::Leaf(value),
    )))
}

#[salsa::tracked(returns(clone), persist)]
fn typed<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<Tree, salsa::Stopped> {
    Ok(tree_of(Node::value_in(query.slotted(node), query)))
}

#[salsa::db(jars(Node, All, typed))]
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

/// Reads every memo of the restored database: the function to `--toggle-collect`.
#[inline(never)]
fn read_all(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| {
            let nodes = All::nodes_in(All::get_in(session).unwrap(), session);
            let mut size = 0;
            for &node in nodes {
                let node = session.attach(node).unwrap();
                size += matches!(typed::in_session(session, node).unwrap(), Tree::Pair(_)) as usize;
            }
            size
        })
        .unwrap()
}

/// One case to a process, as a storage is one to a process: `snapshot FILE [cached]` saves the database, and `read FILE` or
/// `cached FILE` restores it in a process of its own and reads every memo.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mode = args.first().map(String::as_str).expect("a case");
    let path = std::path::PathBuf::from(args.get(1).expect("a file"));
    // `cached` builds a row once and clones it after.
    let cached = mode == "cached" || args.get(2).map(String::as_str) == Some("cached");
    CACHED.store(cached, std::sync::atomic::Ordering::Relaxed);
    let (mut db, mut outside) = Db::open();
    match mode {
        "snapshot" => {
            outside
                .session(&db, |session| {
                    let nodes = (0..NODES as u32)
                        .map(|n| {
                            let made = Node::new_in(session, n).key();
                            session.detach(made)
                        })
                        .collect();
                    All::new_in(session, nodes).unwrap();
                })
                .unwrap();
            read_all(&mut outside, &db);
            save(&mut outside, &mut db, b"", None, &path).expect("the database saves");
        }
        "read" | "cached" => {
            let file = SavedFile::open(&path).expect("the file opens");
            file.restore(&mut outside, &mut db, &|_| true)
                .expect("the file restores");
            let size = black_box(read_all(&mut outside, &db));
            assert_eq!(size, NODES);
        }
        other => panic!("unknown case {other}"),
    }
}
