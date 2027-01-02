#![cfg(all(feature = "persistence", feature = "macros"))]

//! A value that names rows is given the context of the save (and of the restore) in the call, and not found on the thread.
//!
//! The output of the query has no `Serialize` or `Deserialize`: it is `Persist`, derived from fields that are `Persist` (a `Tree`, which
//! writes its big subtrees as rows through the writer it is given), and so the derive is what carries the writer from the memo to the
//! tree that names the rows.

#[path = "common/process.rs"]
mod process;

use std::path::PathBuf;
use std::sync::Arc;

use salsa::container::{SavedFile, save};
use salsa::rows::{RowId, RowReader, RowWriter};
use salsa::{Database, Persist, Setter, Storage};
use serde::{Deserialize, Serialize};

trait Needs:
    salsa::Database + salsa::Identity<Is = Db> + salsa::Has<Node> + salsa::Has<All> + salsa::Has<shape>
{
}

impl Needs for Db {}

const NODES: usize = 1_500;
const SHAPES: usize = 12;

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

fn wire(tree: &Tree, rows: &RowWriter<'_>) -> Wire {
    match tree {
        Tree::Leaf(n) => Wire::Leaf(*n),
        Tree::Pair(pair) => {
            let address = Arc::as_ptr(pair) as usize;
            if let salsa::rows::Known::Row(row) = rows.known::<PairKind>(address) {
                return Wire::Row(row.get());
            }
            let node = Wire::Pair(Box::new(wire(&pair.0, rows)), Box::new(wire(&pair.1, rows)));
            let row = rows.intern(&rmp_serde::to_vec(&node).unwrap());
            rows.remember::<PairKind>(address, row);
            match row {
                Some(row) => Wire::Row(row.get()),
                None => node,
            }
        }
    }
}

fn tree(wire: Wire, rows: &RowReader<'_>) -> Result<Tree, String> {
    Ok(match wire {
        Wire::Leaf(n) => Tree::Leaf(n),
        Wire::Pair(left, right) => Tree::Pair(Arc::new((tree(*left, rows)?, tree(*right, rows)?))),
        Wire::Row(number) => {
            let node = rows
                .read(RowId::new(number), |bytes| {
                    rmp_serde::from_slice::<Wire>(bytes).map_err(|error| error.to_string())
                })
                .ok_or_else(|| format!("row {number} is not in the table"))??;
            tree(node, rows)?
        }
    })
}

impl Persist for Tree {
    fn held<H: salsa::Holds>(&self, _: &mut H) {}

    fn save<S: serde::Serializer>(
        &self,
        rows: &RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        wire(self, rows).serialize(serializer)
    }

    fn load<'de, D: serde::Deserializer<'de>>(
        rows: &RowReader<'_>,
        deserializer: D,
    ) -> Result<Self, D::Error> {
        tree(Wire::deserialize(deserializer)?, rows).map_err(serde::de::Error::custom)
    }
}

/// What the query returns: no serde, and `Persist` by the derive.
#[derive(Clone, Debug, PartialEq, Eq, Persist)]
struct Shaped {
    tree: Tree,
    label: String,
    parts: Vec<Option<Tree>>,
    kind: Kind,
    pair: (Tree, u8),
    #[persist(serde)]
    plain: std::collections::BTreeMap<u8, u8>,
    wrapped: Wrapped,
    marker: Marker,
    generic: Boxed<Tree>,
}

#[derive(Clone, Debug, PartialEq, Eq, Persist)]
struct Wrapped(Tree, u8);

#[derive(Clone, Debug, PartialEq, Eq, Persist)]
struct Marker;

#[derive(Clone, Debug, PartialEq, Eq, Persist)]
struct Boxed<T> {
    inner: Box<T>,
}

#[derive(Clone, Debug, PartialEq, Eq, Persist)]
enum Kind {
    Nothing,
    One(Tree),
    Two(u32, Tree),
    Three(Tree, Tree, u8),
    Named { tree: Tree, count: u8 },
}

fn grow(depth: u32, seed: u32) -> Tree {
    if depth == 0 {
        Tree::Leaf(seed)
    } else {
        Tree::Pair(Arc::new((grow(depth - 1, seed), grow(depth - 1, seed + 1))))
    }
}

static BIG: std::sync::LazyLock<Vec<Tree>> =
    std::sync::LazyLock::new(|| (0..SHAPES as u32).map(|n| grow(5, n)).collect());

fn big_again(value: u32) -> Tree {
    BIG[value as usize % SHAPES].clone()
}

fn shaped_of(value: u32) -> Shaped {
    let big = BIG[value as usize % SHAPES].clone();
    let kind = match value % 4 {
        0 => Kind::Nothing,
        1 => Kind::One(big.clone()),
        2 => Kind::Two(value, big.clone()),
        3 if value % 8 == 3 => Kind::Three(big.clone(), Tree::Leaf(value), 9),
        _ => Kind::Named {
            tree: big.clone(),
            count: (value % 200) as u8,
        },
    };
    Shaped {
        tree: Tree::Pair(Arc::new((big.clone(), Tree::Leaf(value)))),
        label: format!("node {value}"),
        parts: vec![Some(big.clone()), None, Some(Tree::Leaf(value))],
        kind,
        pair: (big, (value % 7) as u8),
        plain: std::collections::BTreeMap::from([(1, (value % 5) as u8)]),
        wrapped: Wrapped(big_again(value), 3),
        marker: Marker,
        generic: Boxed {
            inner: Box::new(big_again(value + 1)),
        },
    }
}

#[salsa::tracked(returns(clone), persist)]
fn shape<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    node: salsa::Branded<'db, 'b, Node>,
) -> Result<Shaped, salsa::Stopped> {
    Ok(shaped_of(Node::value_in(query.slotted(node), query)))
}

#[salsa::db(jars(Node, All, shape))]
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

fn directory(test: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("salsa-persist-{test}"));
    std::fs::remove_dir_all(&directory).ok();
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

fn live() -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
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
    (db, outside)
}

fn answers(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<Shaped> {
    outside
        .session(db, |session| {
            All::nodes_in(All::get_in(session).unwrap(), session)
                .iter()
                .map(|&node| shape::in_session(session, session.attach(node).unwrap()).unwrap())
                .collect()
        })
        .unwrap()
}

fn expected() -> Vec<Shaped> {
    (0..NODES as u32).map(shaped_of).collect()
}

fn restored(file: &SavedFile) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    file.restore(&mut outside, &mut db, &|_| true)
        .expect("the file restores");
    (db, outside)
}

#[test]
fn a_derived_value_is_given_the_context_and_restores_as_it_was() {
    const TEST: &str = "a_derived_value_is_given_the_context_and_restores_as_it_was";
    process::across_restart(
        TEST,
        || {
            let directory = directory("round_trip");
            let path = directory.join("db.saved");
            let (mut db, mut outside) = live();
            assert_eq!(answers(&mut outside, &db), expected());
            let stats = save(&mut outside, &mut db, b"", None, &path).expect("the database saves");
            assert!(
                stats
                    .ingredients
                    .iter()
                    .any(|ingredient| ingredient.name == "rows"),
                "the table is saved: {stats:?}"
            );

            // What the same values are where nothing names a row: a writer with no table.
            let none = RowWriter::into_nothing();
            let full: usize = expected()
                .iter()
                .map(|value| {
                    let mut bytes = Vec::new();
                    value
                        .save(&none, &mut rmp_serde::Serializer::new(&mut bytes))
                        .unwrap();
                    bytes.len()
                })
                .sum();
            assert!(
                (stats.bytes as usize) < full / 3,
                "{} bytes saved for values that are {full} bytes in full",
                stats.bytes
            );

            directory
        },
        |directory| {
            let file = SavedFile::open(&directory.join("db.saved")).expect("the file opens");
            let (db, mut outside) = restored(&file);
            assert_eq!(answers(&mut outside, &db), expected());
            std::fs::remove_dir_all(directory).ok();
        },
    );
}

#[test]
fn an_edit_after_a_restore_is_saved_and_restored() {
    const TEST: &str = "an_edit_after_a_restore_is_saved_and_restored";
    let mut want = expected();
    want[NODES / 2] = shaped_of(1_000_001);
    // Three processes: one saves; one restores that, edits, and saves onto it; one restores that.
    process::across_restarts::<PathBuf>(TEST, 3, |stage, carried| match stage {
        0 => {
            let directory = directory("edit");
            let (mut db, mut outside) = live();
            answers(&mut outside, &db);
            save(&mut outside, &mut db, b"", None, &directory.join("1.saved")).unwrap();
            directory
        }
        1 => {
            let directory = carried.unwrap();
            let file = SavedFile::open(&directory.join("1.saved")).unwrap();
            let (mut db, mut outside) = restored(&file);
            let node = outside
                .session(&db, |session| {
                    All::nodes_in(All::get_in(session).unwrap(), session)[NODES / 2]
                })
                .unwrap();
            Node::set_value(&mut outside, node, &mut db)
                .unwrap()
                .to(1_000_001);
            assert_eq!(answers(&mut outside, &db), want);
            save(
                &mut outside,
                &mut db,
                b"",
                Some(&file),
                &directory.join("2.saved"),
            )
            .unwrap();
            directory
        }
        _ => {
            let directory = carried.unwrap();
            let (db, mut outside) = restored(&SavedFile::open(&directory.join("2.saved")).unwrap());
            assert_eq!(answers(&mut outside, &db), want);
            std::fs::remove_dir_all(&directory).ok();
            directory
        }
    });
}
