//! Measures restoring only the chunks of a snapshot that a read needs, and what a chunk that was
//! not restored costs.
//!
//! A saved memo ingredient is a map whose entries the tool that stores it can cut into chunks, and
//! a restore can be given only some of them: a memo that was not restored is run again when
//! something reads it. So what matters is how much of what is decoded is used (the read
//! amplification of a layout), and what the memos that were not decoded cost to compute.
//!
//! The database is the forest of `restore_shape`: `TREES` trees, each a memo per node, with the
//! nodes of a tree created in a run, so that the memos of a tree are a run of the map. The inputs
//! are always restored whole. The layouts cut the memos into chunks of the size of a tree:
//!
//! * `aligned`: a chunk is one tree, so reading a tree needs exactly one chunk;
//! * `straddled`: the cuts are half a tree off, so a tree is in two chunks;
//! * `shuffled`: a memo is in a chunk at random, so a tree is in as many chunks as it has memos.
//!
//! The chunks are cut as the memos are saved, in order, and what a read needs is the chunks of the memos
//! of its trees. The memos of a tree are made one after the other, or, `interleaved`, a node of
//! every tree at a time, so that the ids of a tree are far apart: saved in the order of their ids they
//! would be, and saved next to the memos they read (see `chunks::dependency_order`) they are not.
//!
//! `restore_read` restores the chunks the trees read need and reads them: nothing runs, whatever
//! the layout. `restore_missing` leaves out some of those chunks, and what they held is run again.
//! `whole` is the same without cutting, as a restore does without chunks.
//!
//! `amplification` prints, for a layout and read, how many memos are decoded and how many are read.
//!
//! A plain `main` and one case to a process (a storage is one to a process).

use salsa::PersistenceExt;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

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

impl Shape {
    /// Nodes in a tree of this shape.
    fn nodes(self) -> usize {
        (0..=self.depth)
            .map(|level| self.fanout.pow(level as u32))
            .sum()
    }
}

const SHAPES: [Shape; 3] = [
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
        name: "chain",
        fanout: 1,
        depth: 63,
    },
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layout {
    Aligned,
    Straddled,
    Shuffled,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
enum Creation {
    /// A tree is made, then the next.
    Together,
    /// The first node of every tree, then the second of every tree, and so on.
    Interleaved,
}

#[derive(Clone, Copy)]
struct Case {
    layout: Layout,
    read: usize,
    /// Of every hundred chunks the reads need, how many are restored.
    restored: usize,
}

/// One case to a process, as a storage is one to a process. `snapshot` builds and saves a forest and writes what a case needs of it to
/// a file; the other cases read it in a process of their own. `SHAPE` is `wide`, `bushy` or `chain`, `CREATION` is `together` or
/// `interleaved`, `LAYOUT` is `aligned`, `straddled` or `shuffled`, `READ` is of every thousand trees how many are read, and `RESTORED`
/// of every hundred chunks that are needed how many are restored. The whole process is counted, the set-up with it.
///
/// * `snapshot SHAPE CREATION FILE`;
/// * `whole FILE`: restores the memos whole and reads every tree;
/// * `restore_read LAYOUT READ FILE`: restores the chunks the trees read need, and reads them;
/// * `restore_missing RESTORED FILE`: the same for 100 of every thousand trees, aligned, with some of the chunks left out;
/// * `amplification LAYOUT READ FILE`: prints how many memos are decoded and how many are read.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let word = |at: usize| args.get(at).expect("an argument").as_str();
    let number = |at: usize| -> usize { word(at).parse().expect("a number") };
    let layout = |at: usize| match word(at) {
        "aligned" => Layout::Aligned,
        "straddled" => Layout::Straddled,
        "shuffled" => Layout::Shuffled,
        other => panic!("unknown layout {other}"),
    };
    let load = |at: usize| -> Saved {
        rmp_serde::from_slice(&std::fs::read(word(at)).expect("the state is read"))
            .expect("the state decodes")
    };
    let (mut db, mut outside) = TestDb::open();
    match word(0) {
        "snapshot" => {
            let shape = SHAPES
                .iter()
                .position(|shape| shape.name == word(1))
                .unwrap_or_else(|| panic!("unknown shape {}", word(1)));
            let creation = match word(2) {
                "together" => Creation::Together,
                "interleaved" => Creation::Interleaved,
                other => panic!("unknown creation {other}"),
            };
            let saved = Saved::new(&mut outside, db, shape, creation);
            std::fs::write(word(3), rmp_serde::to_vec(&saved).expect("encoded")).expect("written");
        }
        "whole" => {
            let saved = load(1);
            let segments = saved.everything();
            let ran = RAN.load(Ordering::Relaxed);
            timed_restore(&mut outside, &mut db, &saved.header, &segments, TREES);
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
        }
        "restore_read" | "restore_missing" => {
            let saved = load(if word(0) == "restore_read" { 3 } else { 2 });
            let (layout, read, restored) = if word(0) == "restore_read" {
                (layout(1), number(2), 100)
            } else {
                (Layout::Aligned, 100, number(1))
            };
            let case = saved.case(layout, read, restored);
            let trees = TREES * read / 1000;
            let segments = saved.segments_for(&case);
            let ran = RAN.load(Ordering::Relaxed);
            timed_restore(&mut outside, &mut db, &saved.header, &segments, trees);
            if word(0) == "restore_read" {
                assert_eq!(RAN.load(Ordering::Relaxed), ran);
            }
        }
        "amplification" => {
            let saved = load(3);
            let case = saved.case(layout(1), number(2), 100);
            let (chunks, needed) = saved.chunks_for(&case);
            let decoded: usize = chunks
                .iter()
                .map(|&chunk| saved.chunk_len(&case, chunk))
                .sum();
            eprintln!(
                "{:>6} {:>11?} {:>9?} read {:>5}%: {:>4} chunks, {:>6} memos decoded for {:>6} read ({:.1}x)",
                saved.shape().name,
                saved.creation,
                case.layout,
                case.read as f64 / 10.0,
                chunks.len(),
                decoded,
                needed,
                decoded as f64 / needed as f64,
            );
        }
        other => panic!("unknown case {other}"),
    }
}

/// What a case counts: restoring, and reading `trees` trees.
#[inline(never)]
fn timed_restore(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    header: &[u8],
    segments: &[(u32, Vec<u8>)],
    trees: usize,
) {
    restore(outside, db, header, segments);
    black_box(read_trees(outside, db, trees));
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

/// What a tree is made of, in the order its nodes are made: for each node, which of the earlier ones are its children.
fn plan(shape: Shape) -> Vec<Vec<usize>> {
    fn grow(shape: Shape, level: usize, plan: &mut Vec<Vec<usize>>) -> usize {
        let children = if level == shape.depth {
            Vec::new()
        } else {
            (0..shape.fanout)
                .map(|_| grow(shape, level + 1, plan))
                .collect()
        };
        plan.push(children);
        plan.len() - 1
    }
    let mut plan = Vec::new();
    grow(shape, 0, &mut plan);
    plan
}

/// Makes the forest, and says what each node of each tree is called.
fn build(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    shape: Shape,
    creation: Creation,
) -> Vec<Vec<u64>> {
    let plan = plan(shape);
    let order: Vec<(usize, usize)> = match creation {
        Creation::Together => (0..TREES)
            .flat_map(|tree| (0..plan.len()).map(move |node| (tree, node)))
            .collect(),
        Creation::Interleaved => (0..plan.len())
            .flat_map(|node| (0..TREES).map(move |tree| (tree, node)))
            .collect(),
    };
    let nodes = outside
        .session(&*db, |session| {
            let mut nodes: Vec<Vec<salsa::Detached<Node, TestDb>>> = vec![Vec::new(); TREES];
            for (value, (tree, node)) in order.into_iter().enumerate() {
                let children = plan[node].iter().map(|&child| nodes[tree][child]).collect();
                let made = Node::new_in(session, value, children).key();
                let made = session.detach(made);
                nodes[tree].push(made);
            }
            let roots = nodes.iter().map(|tree| tree[plan.len() - 1]).collect();
            Forest::new_in(session, roots).unwrap();
            nodes
        })
        .unwrap();
    nodes
        .iter()
        .map(|tree| tree.iter().map(|node| node.id().as_bits()).collect())
        .collect()
}

fn read_trees(outside: &mut salsa::Outside<TestDb>, db: &TestDb, count: usize) -> usize {
    outside
        .session(db, |session| {
            let roots = Forest::roots_in(Forest::get_in(session).unwrap(), session);
            (0..count)
                .map(|tree| {
                    {
                        let arg = session.attach(black_box(roots[tree])).unwrap();
                        total::in_session(session, arg)
                    }
                    .unwrap()
                })
                .fold(0, usize::wrapping_add)
        })
        .unwrap()
}

#[inline(never)]
fn restore(
    outside: &mut salsa::Outside<TestDb>,
    db: &mut TestDb,
    header: &[u8],
    segments: &[(u32, Vec<u8>)],
) {
    let header: salsa::SegmentHeader = rmp_serde::from_slice(header).expect("the header restores");
    let restore =
        salsa::PersistenceExt::begin_restore(db, outside, header).expect("the manifest is valid");
    let mut step = restore.step();
    let _restoration = loop {
        match step {
            salsa::RestoreStep::Segment(expected) => {
                let (_, bytes) = segments
                    .iter()
                    .find(|(index, _)| *index == expected.index())
                    .expect("the segment is saved");
                step = expected
                    .restore(&mut rmp_serde::Deserializer::new(bytes.as_slice()))
                    .expect("the segment restores")
                    .step();
            }
            salsa::RestoreStep::Complete(complete) => break complete.commit(),
        }
    };
}

/// A database saved as segments, with the memos' segment cut into its entries.
#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    /// Which of `SHAPES`.
    shape: usize,
    creation: Creation,
    header: Vec<u8>,
    /// The tree each entry is a memo of, by its position among the entries as they were saved.
    tree_of: Vec<usize>,
    /// Every segment but the memos', in the order they restore, with the index of the memos'.
    segments: Vec<(u32, Vec<u8>)>,
    memos: usize,
    /// The memos' segment: its entries as byte ranges, the ones that are not memos first.
    memo_bytes: Vec<u8>,
    special: Vec<(usize, usize)>,
    entries: Vec<(usize, usize)>,
    /// Where the memos' segment goes among the others.
    position: usize,
}

impl Saved {
    fn shape(&self) -> Shape {
        SHAPES[self.shape]
    }

    /// A case of this forest.
    fn case(&self, layout: Layout, read: usize, restored: usize) -> Case {
        Case {
            layout,
            read,
            restored,
        }
    }

    fn new(
        outside: &mut salsa::Outside<TestDb>,
        mut db: TestDb,
        shape: usize,
        creation: Creation,
    ) -> Self {
        let shape = SHAPES[shape];
        let nodes = build(outside, &mut db, shape, creation);
        let tree_by_id: std::collections::HashMap<u64, usize> = nodes
            .iter()
            .enumerate()
            .flat_map(|(tree, ids)| ids.iter().map(move |&id| (id, tree)))
            .collect();
        black_box(read_trees(outside, &db, TREES));
        let db = &mut db;
        db.verify_persisted_memos(outside);
        let mut header = Vec::new();
        let mut segments = Vec::new();
        let mut memos = None;
        db.save_segments(
            outside,
            &mut MemoSink {
                header: &mut header,
                segments: &mut segments,
                memos: &mut memos,
            },
        )
        .expect("the database saves");
        let (position, index, memo_bytes) = memos.expect("the memos are saved");
        segments.insert(position, (index, Vec::new()));
        let (count, mut at) = map_header(&memo_bytes);
        let mut special = Vec::new();
        let mut entries = Vec::new();
        for _ in 0..count {
            let start = at;
            let key_end = skip(&memo_bytes, at);
            let is_special = matches!(&memo_bytes[start..key_end], [b, rest @ ..]
                if (0xa0..=0xbf).contains(b) && (rest.starts_with(b"universe") || rest.starts_with(b"sets")));
            at = skip(&memo_bytes, key_end);
            if is_special {
                special.push((start, at));
            } else {
                entries.push((start, at));
            }
        }
        assert_eq!(at, memo_bytes.len());
        assert_eq!(entries.len(), TREES * shape.nodes());
        // A memo is keyed "ingredient:id", a short string.
        let tree_of = entries
            .iter()
            .map(|&(start, _)| {
                let key_end = skip(&memo_bytes, start);
                let key = std::str::from_utf8(&memo_bytes[start + 1..key_end]).expect("a text key");
                let id: u64 = key
                    .split_once(':')
                    .expect("ingredient:id")
                    .1
                    .parse()
                    .expect("an id");
                tree_by_id[&id]
            })
            .collect();
        Self {
            shape: SHAPES
                .iter()
                .position(|each| each.name == shape.name)
                .expect("a shape"),
            creation,
            header,
            tree_of,
            segments,
            memos: entries.len(),
            memo_bytes,
            special,
            entries,
            position,
        }
    }

    /// The chunk each memo is in.
    fn chunk_of(&self, case: &Case, memo: usize) -> usize {
        let size = self.shape().nodes();
        match case.layout {
            Layout::Aligned => memo / size,
            Layout::Straddled => (memo + size / 2) / size,
            Layout::Shuffled => {
                // A fixed permutation of the memos: a multiplier coprime with their number.
                let step = 0x9e37_79b1_usize | 1;
                ((memo * step) % self.memos) / size
            }
        }
    }

    fn chunk_len(&self, case: &Case, chunk: usize) -> usize {
        (0..self.memos)
            .filter(|&memo| self.chunk_of(case, memo) == chunk)
            .count()
    }

    /// The chunks the trees a case reads need, and how many memos those trees have.
    fn chunks_for(&self, case: &Case) -> (Vec<usize>, usize) {
        let trees = TREES * case.read / 1000;
        let mut chunks: Vec<usize> = (0..self.memos)
            .filter(|&memo| self.tree_of[memo] < trees)
            .map(|memo| self.chunk_of(case, memo))
            .collect();
        chunks.sort_unstable();
        chunks.dedup();
        (chunks, trees * self.shape().nodes())
    }

    /// Every segment, the memos' whole.
    fn everything(&self) -> Vec<(u32, Vec<u8>)> {
        let mut segments = self.segments.clone();
        segments[self.position].1 = self.memo_bytes.clone();
        segments
    }

    /// The segments with the memos of the chunks a case restores.
    fn segments_for(&self, case: &Case) -> Vec<(u32, Vec<u8>)> {
        let (needed, _) = self.chunks_for(case);
        let restored = needed.len() * case.restored / 100;
        let wanted: std::collections::HashSet<usize> = needed.into_iter().take(restored).collect();
        let kept: Vec<(usize, usize)> = self
            .special
            .iter()
            .copied()
            .chain(
                self.entries
                    .iter()
                    .enumerate()
                    .filter(|&(memo, _)| wanted.contains(&self.chunk_of(case, memo)))
                    .map(|(_, &range)| range),
            )
            .collect();
        let mut bytes = Vec::new();
        write_map_header(&mut bytes, kept.len());
        for (start, end) in kept {
            bytes.extend_from_slice(&self.memo_bytes[start..end]);
        }
        let mut segments = self.segments.clone();
        segments[self.position].1 = bytes;
        segments
    }
}

/// The entries of a MessagePack map, and where they start.
fn map_header(bytes: &[u8]) -> (usize, usize) {
    match bytes[0] {
        byte @ 0x80..=0x8f => ((byte & 0x0f) as usize, 1),
        0xde => (u16::from_be_bytes([bytes[1], bytes[2]]) as usize, 3),
        0xdf => (
            u32::from_be_bytes([bytes[1], bytes[2], bytes[3], bytes[4]]) as usize,
            5,
        ),
        byte => panic!("not a map: {byte:#x}"),
    }
}

fn write_map_header(bytes: &mut Vec<u8>, count: usize) {
    if count < 16 {
        bytes.push(0x80 | count as u8);
    } else if count < 1 << 16 {
        bytes.push(0xde);
        bytes.extend_from_slice(&(count as u16).to_be_bytes());
    } else {
        bytes.push(0xdf);
        bytes.extend_from_slice(&(count as u32).to_be_bytes());
    }
}

/// Where the MessagePack value at `at` ends.
fn skip(bytes: &[u8], at: usize) -> usize {
    let be = |from: usize, length: usize| {
        bytes[from..from + length]
            .iter()
            .fold(0usize, |number, &byte| number << 8 | byte as usize)
    };
    let many = |mut at: usize, count: usize| {
        for _ in 0..count {
            at = skip(bytes, at);
        }
        at
    };
    match bytes[at] {
        0x00..=0x7f | 0xe0..=0xff | 0xc0 | 0xc2 | 0xc3 => at + 1,
        byte @ 0x80..=0x8f => many(at + 1, 2 * (byte & 0x0f) as usize),
        byte @ 0x90..=0x9f => many(at + 1, (byte & 0x0f) as usize),
        byte @ 0xa0..=0xbf => at + 1 + (byte & 0x1f) as usize,
        0xc4 | 0xd9 => at + 2 + be(at + 1, 1),
        0xc5 | 0xda => at + 3 + be(at + 1, 2),
        0xc6 | 0xdb => at + 5 + be(at + 1, 4),
        0xca | 0xce | 0xd2 => at + 5,
        0xcb | 0xcf | 0xd3 => at + 9,
        0xcc | 0xd0 => at + 2,
        0xcd | 0xd1 => at + 3,
        0xdc => many(at + 3, be(at + 1, 2)),
        0xdd => many(at + 5, be(at + 1, 4)),
        0xde => many(at + 3, 2 * be(at + 1, 2)),
        0xdf => many(at + 5, 2 * be(at + 1, 4)),
        byte => panic!("unsupported MessagePack type {byte:#x}"),
    }
}

/// Collects the header and each ingredient as MessagePack, and sets the memos of `total` apart.
struct MemoSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
    memos: &'a mut Option<(usize, u32, Vec<u8>)>,
}

impl salsa::SegmentSink for MemoSink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        rmp_serde::encode::write(self.header, part)
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        let mut bytes = Vec::new();
        rmp_serde::encode::write(&mut bytes, part)?;
        if segment.name == "total" {
            *self.memos = Some((self.segments.len(), segment.index, bytes));
        } else {
            self.segments.push((segment.index, bytes));
        }
        Ok(())
    }
}
