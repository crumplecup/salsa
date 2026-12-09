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
//! `restore_read` restores the chunks the trees read need and reads them: nothing runs, whatever
//! the layout. `restore_missing` leaves out some of those chunks, and what they held is run again.
//! `whole` is the same without cutting, as a restore does without chunks.
//!
//! Before the timed run, for each layout and read, how many memos are decoded and how many are
//! read is printed to stderr.
//!
//! Database-owning benchmarks use single-iteration samples to avoid batching multiple databases.

use std::fmt;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Database;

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
/// Of every thousand trees, how many are read: the first ones.
const READS: [usize; 3] = [10, 100, 1000];

#[derive(Clone, Copy)]
struct Case {
    shape: Shape,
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
        if self.restored != 100 {
            write!(f, " restored {}%", self.restored)?;
        }
        Ok(())
    }
}

fn cases(restored: &[usize], reads: &[usize], layouts: &[Layout]) -> Vec<Case> {
    let mut cases = Vec::new();
    for shape in SHAPES {
        for &layout in layouts {
            for &read in reads {
                for &restored in restored {
                    cases.push(Case {
                        shape,
                        layout,
                        read,
                        restored,
                    });
                }
            }
        }
    }
    cases
}

fn main() {
    for shape in SHAPES {
        let saved = Saved::new(shape);
        for layout in LAYOUTS {
            for read in READS {
                let case = Case {
                    shape,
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
                    "{:>6} {:>9?} read {:>5}%: {:>4} chunks, {:>6} memos decoded for {:>6} read ({:.1}x)",
                    shape.name,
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
    divan::main();
}

/// Restoring the memos of the trees read, whole.
#[divan::bench(args = SHAPES, sample_count = SAMPLES, sample_size = 1)]
fn whole(bencher: divan::Bencher, shape: &Shape) {
    let saved = Saved::new(*shape);
    bencher
        .with_inputs(|| (salsa::DatabaseImpl::default(), saved.everything()))
        .bench_local_refs(|(db, segments)| {
            let ran = RAN.load(Ordering::Relaxed);
            restore(db, &saved.header, segments);
            black_box(read_trees(db, TREES));
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
        });
}

/// Restoring the chunks that reading some of the trees needs, and reading them.
#[divan::bench(args = cases(&[100], &READS, &LAYOUTS), sample_count = SAMPLES, sample_size = 1)]
fn restore_read(bencher: divan::Bencher, case: &Case) {
    let saved = Saved::new(case.shape);
    let trees = TREES * case.read / 1000;
    bencher
        .with_inputs(|| (salsa::DatabaseImpl::default(), saved.segments_for(case)))
        .bench_local_refs(|(db, segments)| {
            let ran = RAN.load(Ordering::Relaxed);
            restore(db, &saved.header, segments);
            black_box(read_trees(db, trees));
            assert_eq!(RAN.load(Ordering::Relaxed), ran);
        });
}

/// Restoring some of the chunks the reads need, and reading: the others run again.
#[divan::bench(args = cases(&[50, 0], &[100], &[Layout::Aligned]), sample_count = SAMPLES, sample_size = 1)]
fn restore_missing(bencher: divan::Bencher, case: &Case) {
    let saved = Saved::new(case.shape);
    let trees = TREES * case.read / 1000;
    bencher
        .with_inputs(|| (salsa::DatabaseImpl::default(), saved.segments_for(case)))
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
fn total(db: &dyn Database, node: Node) -> usize {
    RAN.fetch_add(1, Ordering::Relaxed);
    node.children(db)
        .iter()
        .map(|&child| total(db, child))
        .fold(node.value(db), usize::wrapping_add)
}

fn build(db: &mut salsa::DatabaseImpl, shape: Shape) {
    fn grow(db: &mut salsa::DatabaseImpl, shape: Shape, level: usize, next: &mut usize) -> Node {
        let children = if level == shape.depth {
            Vec::new()
        } else {
            (0..shape.fanout)
                .map(|_| grow(db, shape, level + 1, next))
                .collect()
        };
        *next += 1;
        Node::new(db, *next, children)
    }
    let mut next = 0;
    let roots = (0..TREES).map(|_| grow(db, shape, 0, &mut next)).collect();
    Forest::new(db, roots);
}

fn read_trees(db: &dyn Database, count: usize) -> usize {
    let roots = Forest::get(db).roots(db);
    (0..count)
        .map(|tree| total(db, black_box(roots[tree])))
        .fold(0, usize::wrapping_add)
}

#[inline(never)]
fn restore(db: &mut salsa::DatabaseImpl, header: &[u8], segments: &[(u32, Vec<u8>)]) {
    let header: salsa::SegmentHeader = rmp_serde::from_slice(header).expect("the header restores");
    let mut restore = <dyn Database>::begin_restore(db, header).expect("the manifest is valid");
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
    fn new(shape: Shape) -> Self {
        let mut db = salsa::DatabaseImpl::default();
        build(&mut db, shape);
        black_box(read_trees(&db, TREES));
        let db: &mut dyn Database = &mut db;
        db.verify_persisted_memos();
        let mut header = Vec::new();
        let mut segments = Vec::new();
        let mut memos = None;
        db.save_segments::<rmp_serde::encode::Error>(
            |part| rmp_serde::encode::write(&mut header, part),
            |segment, part| {
                let mut bytes = Vec::new();
                rmp_serde::encode::write(&mut bytes, part)?;
                if segment.name == "total" {
                    memos = Some((segments.len(), segment.index, bytes));
                } else {
                    segments.push((segment.index, bytes));
                }
                Ok(())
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
        Self {
            shape,
            header,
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
        let size = self.shape.nodes();
        let trees = TREES * case.read / 1000;
        let mut chunks: Vec<usize> = (0..trees * size)
            .map(|memo| self.chunk_of(case, memo))
            .collect();
        chunks.sort_unstable();
        chunks.dedup();
        (chunks, trees * size)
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
