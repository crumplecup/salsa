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
//! Before the timed run, for each layout and read, how many memos are decoded and how many are
//! read is printed to stderr.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching multiple databases.

use salsa::PersistenceExt;
use std::fmt;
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

impl Shape {
    /// Nodes in a tree of this shape.
    fn nodes(self) -> usize {
        (0..=self.depth)
            .map(|level| self.fanout.pow(level as u32))
            .sum()
    }
}

impl fmt::Display for Shape {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name)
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

const LAYOUTS: [Layout; 3] = [Layout::Aligned, Layout::Straddled, Layout::Shuffled];
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Creation {
    /// A tree is made, then the next.
    Together,
    /// The first node of every tree, then the second of every tree, and so on.
    Interleaved,
}

/// Of every thousand trees, how many are read: the first ones.
const READS: [usize; 3] = [10, 100, 1000];

#[derive(Clone, Copy)]
struct Case {
    shape: Shape,
    creation: Creation,
    layout: Layout,
    read: usize,
    /// Of every hundred chunks the reads need, how many are restored.
    restored: usize,
}

impl fmt::Debug for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:?} read {}%",
            self.shape.name,
            self.layout,
            self.read as f64 / 10.0
        )?;
        if self.creation == Creation::Interleaved {
            write!(f, " interleaved")?;
        }
        if self.restored != 100 {
            write!(f, " restored {}%", self.restored)?;
        }
        Ok(())
    }
}

fn cases(
    creations: &[Creation],
    restored: &[usize],
    reads: &[usize],
    layouts: &[Layout],
) -> Vec<Case> {
    let mut cases = Vec::new();
    for shape in SHAPES {
        for &creation in creations {
            for &layout in layouts {
                for &read in reads {
                    for &restored in restored {
                        cases.push(Case {
                            shape,
                            creation,
                            layout,
                            read,
                            restored,
                        });
                    }
                }
            }
        }
    }
    cases
}

/// The cases of `restore_read`: every layout of memos made together, and the layout that lines the
/// chunks up with the trees for memos made interleaved.
fn read_cases() -> Vec<Case> {
    let mut cases = cases(&[Creation::Together], &[100], &READS, &LAYOUTS);
    cases.extend(self::cases(
        &[Creation::Interleaved],
        &[100],
        &READS,
        &[Layout::Aligned],
    ));
    cases
}

fn main() {
    for shape in SHAPES {
        for creation in [Creation::Together, Creation::Interleaved] {
            let saved = Saved::new(shape, creation);
            let layouts: &[Layout] = match creation {
                Creation::Together => &LAYOUTS,
                Creation::Interleaved => &[Layout::Aligned],
            };
            for &layout in layouts {
                for read in READS {
                    let case = Case {
                        shape,
                        creation,
                        layout,
                        read,
                        restored: 100,
                    };
                    let (chunks, needed) = saved.chunks_for(&case);
                    let decoded: usize = chunks
                        .iter()
                        .map(|&chunk| saved.chunk_len(&case, chunk))
                        .sum();
                    eprintln!(
                        "{:>6} {:>11?} {:>9?} read {:>5}%: {:>4} chunks, {:>6} memos decoded for {:>6} read ({:.1}x)",
                        shape.name,
                        creation,
                        layout,
                        read as f64 / 10.0,
                        chunks.len(),
                        decoded,
                        needed,
                        decoded as f64 / needed as f64,
                    );
                }
            }
        }
    }
    divan::main();
}

/// Restoring the memos of the trees read, whole.
#[divan::bench(args = SHAPES, sample_count = SAMPLES, sample_size = 1)]
fn whole(bencher: divan::Bencher, shape: &Shape) {
    let saved = Saved::new(*shape, Creation::Together);
    bencher
        .with_inputs(|| (TestDb::default(), saved.everything()))
        .bench_local_refs(|(db, segments)| {
            let ran = RAN.load(Ordering::Relaxed);
            restore(db, &saved.header, segments);
            black_box(read_trees(db, TREES));
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
        });
}

/// Restoring the chunks that reading some of the trees needs, and reading them.
#[divan::bench(args = read_cases(), sample_count = SAMPLES, sample_size = 1)]
fn restore_read(bencher: divan::Bencher, case: &Case) {
    let saved = Saved::new(case.shape, case.creation);
    let trees = TREES * case.read / 1000;
    bencher
        .with_inputs(|| (TestDb::default(), saved.segments_for(case)))
        .bench_local_refs(|(db, segments)| {
            let ran = RAN.load(Ordering::Relaxed);
            restore(db, &saved.header, segments);
            black_box(read_trees(db, trees));
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
        });
}

/// Restoring some of the chunks the reads need, and reading: the others run again.
#[divan::bench(args = cases(&[Creation::Together], &[50, 0], &[100], &[Layout::Aligned]), sample_count = SAMPLES, sample_size = 1)]
fn restore_missing(bencher: divan::Bencher, case: &Case) {
    let saved = Saved::new(case.shape, case.creation);
    let trees = TREES * case.read / 1000;
    bencher
        .with_inputs(|| (TestDb::default(), saved.segments_for(case)))
        .bench_local_refs(|(db, segments)| {
            restore(db, &saved.header, segments);
            black_box(read_trees(db, trees));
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
fn build(db: &mut TestDb, shape: Shape, creation: Creation) -> Vec<Vec<u64>> {
    use salsa::plumbing::AsId;
    let plan = plan(shape);
    let order: Vec<(usize, usize)> = match creation {
        Creation::Together => (0..TREES)
            .flat_map(|tree| (0..plan.len()).map(move |node| (tree, node)))
            .collect(),
        Creation::Interleaved => (0..plan.len())
            .flat_map(|node| (0..TREES).map(move |tree| (tree, node)))
            .collect(),
    };
    let nodes = salsa::with_session(&*db, |session| {
        let mut nodes: Vec<Vec<Node>> = vec![Vec::new(); TREES];
        for (value, (tree, node)) in order.into_iter().enumerate() {
            let children = plan[node].iter().map(|&child| nodes[tree][child]).collect();
            let made = session
                .detach(Node::new_in(session, value, children).key())
                .to_db(session.db())
                .unwrap();
            nodes[tree].push(made);
        }
        let roots = nodes.iter().map(|tree| tree[plan.len() - 1]).collect();
        Forest::new_in(session, roots);
        nodes
    })
    .unwrap();
    nodes
        .iter()
        .map(|tree| tree.iter().map(|node| node.as_id().as_bits()).collect())
        .collect()
}

fn read_trees(db: &TestDb, count: usize) -> usize {
    salsa::with_session(db, |session| {
        let roots = Forest::roots_in(Forest::get_in(session).unwrap(), session);
        (0..count)
            .map(|tree| total::in_session(session, session.adopt(black_box(roots[tree])).unwrap()))
            .fold(0, usize::wrapping_add)
    })
    .unwrap()
}

#[inline(never)]
fn restore(db: &mut TestDb, header: &[u8], segments: &[(u32, Vec<u8>)]) {
    let header: salsa::SegmentHeader = rmp_serde::from_slice(header).expect("the header restores");
    let mut restore =
        salsa::PersistenceExt::begin_restore(db, header).expect("the manifest is valid");
    for (index, bytes) in segments {
        restore
            .restore_segment(*index, &mut rmp_serde::Deserializer::new(bytes.as_slice()))
            .expect("the segment restores");
    }
    restore.commit().expect("the snapshot commits");
}

/// A database saved as segments, with the memos' segment cut into its entries.
struct Saved {
    shape: Shape,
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
    fn new(shape: Shape, creation: Creation) -> Self {
        let mut db = TestDb::default();
        let nodes = build(&mut db, shape, creation);
        let tree_by_id: std::collections::HashMap<u64, usize> = nodes
            .iter()
            .enumerate()
            .flat_map(|(tree, ids)| ids.iter().map(move |&id| (id, tree)))
            .collect();
        black_box(read_trees(&db, TREES));
        let db = &mut db;
        db.verify_persisted_memos();
        let mut header = Vec::new();
        let mut segments = Vec::new();
        let mut memos = None;
        db.save_segments(&mut MemoSink {
            header: &mut header,
            segments: &mut segments,
            memos: &mut memos,
        })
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
            shape,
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
        let size = self.shape.nodes();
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
        (chunks, trees * self.shape.nodes())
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
