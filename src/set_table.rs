//! The table of sets of an ingredient, as it is saved: most of the bytes of a workspace's dependencies.
//!
//! A set is a list of runs, `(start, length)` over the positions of the list of edges (see `flatten::SavedSets`), and
//! a table is the sets of an ingredient in the order the memos first reached them. As MessagePack writes them, a run is three
//! bytes or more (`92 start length`) and a set of a thousand runs is three thousand. Two things are
//! true of the sets that these are saved from, and a layout is made of what is true of what it holds:
//!
//! * the numbers of a run are close to those of the run before it (the edges of a crate are listed together), so what a
//!   run says is the distance from the end of the one before and its length, which are a byte each more often than not;
//! * the sets of memos that reach through the same queries start the same way: a set is very often the runs of an
//!   earlier set, and a few more. The sets of `for_body` of the workspace of rust-analyzer are 4.7 million runs, and
//!   in 57% of them the run is not the start of an earlier set.
//!
//! So a table is saved as one value of bytes, in which each set is either of its own, or the first runs of a set that
//! is `back` places before it and then runs of its own:
//!
//! ```text
//! table  = PACKED, count, set*count
//! set    = 0, runs                        // of its own
//!        | back, prefix, runs             // the first `prefix` runs of the set `back` before this one, and these
//! runs   = count, (gap, length)*count     // `gap` is the distance from the end of the run before, or from 0
//! ```
//!
//! each number as a variable-length unsigned (seven bits to a byte, the high bit set where one follows). Where a set
//! is the first runs of an earlier one, the gap of its first run of its own is from the end of the last of those.
//!
//! The parent of a set is the earliest set that starts as it does for the most runs, found by walking the runs of
//! the sets so far as a tree, one step a run: a table is packed in time of the number of runs, and not of sets
//! times sets. It is a parent only if it saves more than it costs to say so.
//!
//! What reads a table takes this or the list of lists of pairs that MessagePack makes of it (every state saved before this
//! was), by whether it begins as a value of bytes or as a list. A table that is not packed is of runs that are not in
//! order, which a restore refuses in any case.

use serde::ser::{Serialize, Serializer};

use crate::hash::FxHashMap;

static PACKING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether the tables of the states that are saved are packed, which they are unless this says not: to measure what packing is
/// worth, in one binary, the same state is saved either way. What reads a state takes either.
pub fn set_packing(enabled: bool) {
    PACKING.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// What a packed table begins with, to be told from any other format of one that is made later.
const PACKED: u8 = 1;

/// The sets of a table, written packed or as a list of lists, as a state's entries are: bytes of their own (see `blob`)
/// are packed, and a format that a person reads is given the lists.
pub(crate) struct Table<'a> {
    pub(crate) sets: &'a [Vec<(u32, u32)>],
    pub(crate) packed: bool,
}

impl Serialize for Table<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if self.packed
            && PACKING.load(std::sync::atomic::Ordering::Relaxed)
            && let Some(bytes) = pack(self.sets)
        {
            return serializer.serialize_bytes(&bytes);
        }
        self.sets.serialize(serializer)
    }
}

pub(crate) fn put(out: &mut Vec<u8>, mut number: u64) {
    while number >= 0x80 {
        out.push((number & 0x7f) as u8 | 0x80);
        number >>= 7;
    }
    out.push(number as u8);
}

/// How many bytes `number` is.
pub(crate) fn width(number: u64) -> usize {
    (64 - (number | 1).leading_zeros() as usize).div_ceil(7)
}

/// A signed distance as an unsigned number that is small where the distance is: 0, -1, 1, -2 are 0, 1, 2, 3.
pub(crate) fn zigzag(distance: i64) -> u64 {
    ((distance << 1) ^ (distance >> 63)) as u64
}

pub(crate) fn unzigzag(number: u64) -> i64 {
    (number >> 1) as i64 ^ -((number & 1) as i64)
}

pub(crate) fn get(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut number = 0u64;
    for shift in (0..70).step_by(7) {
        let byte = *bytes.get(*at)?;
        *at += 1;
        number |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(number);
        }
    }
    None
}

/// The packed table, or `None` where the runs of a set are not in order (they are written as they are).
pub(crate) fn pack(table: &[Vec<(u32, u32)>]) -> Option<Vec<u8>> {
    let runs: usize = table.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(runs.min(1 << 24) * 2 + table.len() * 3 + 16);
    out.push(PACKED);
    put(&mut out, table.len() as u64);

    // The runs of the sets so far as a tree: a node is a run after the runs of its parent, and is the first set that went
    // through it. The root is node 0.
    let mut steps: FxHashMap<(u32, u32, u32), u32> = FxHashMap::default();
    let mut owner: Vec<u32> = vec![0];

    for (index, set) in table.iter().enumerate() {
        let mut end = 0u64;
        for &(start, length) in set {
            if u64::from(start) < end {
                return None;
            }
            end = u64::from(start) + u64::from(length);
        }

        let mut node = 0u32;
        let mut shared = 0;
        for &(start, length) in set {
            let Some(&next) = steps.get(&(node, start, length)) else {
                break;
            };
            node = next;
            shared += 1;
        }
        let parent = owner[node as usize] as usize;
        for &(start, length) in &set[shared..] {
            let next = owner.len() as u32;
            owner.push(index as u32);
            steps.insert((node, start, length), next);
            node = next;
        }

        // The parent is of use if the runs it says are more bytes than it takes to say it.
        let mut of_parent = 0;
        if shared > 0 {
            let back = index - parent;
            let mut end = 0u64;
            let mut said = 0;
            for &(start, length) in &set[..shared] {
                said += width(u64::from(start) - end) + width(u64::from(length));
                end = u64::from(start) + u64::from(length);
            }
            if said > width(back as u64) + width(shared as u64) {
                of_parent = shared;
                put(&mut out, back as u64);
                put(&mut out, shared as u64);
            }
        }
        if of_parent == 0 {
            put(&mut out, 0);
        }
        let own = &set[of_parent..];
        put(&mut out, own.len() as u64);
        let mut end = if of_parent == 0 {
            0
        } else {
            let (start, length) = set[of_parent - 1];
            u64::from(start) + u64::from(length)
        };
        for &(start, length) in own {
            put(&mut out, u64::from(start) - end);
            put(&mut out, u64::from(length));
            end = u64::from(start) + u64::from(length);
        }
    }
    Some(out)
}

/// The sets of a packed table, or `None` for bytes that are not one.
pub(crate) fn unpack(bytes: &[u8]) -> Option<Vec<Vec<(u32, u32)>>> {
    let (&format, rest) = bytes.split_first()?;
    if format != PACKED {
        return None;
    }
    let mut at = 0;
    let count = usize::try_from(get(rest, &mut at)?).ok()?;
    // A set is at least two bytes, so a count that the bytes cannot hold is a damaged table, and is not made room for.
    if count > (rest.len() - at) / 2 {
        return None;
    }
    let mut sets: Vec<Vec<(u32, u32)>> = Vec::with_capacity(count);
    for _ in 0..count {
        let back = usize::try_from(get(rest, &mut at)?).ok()?;
        let mut set;
        let mut end = 0u64;
        if back == 0 {
            set = Vec::new();
        } else {
            let parent = sets.get(sets.len().checked_sub(back)?)?;
            let prefix = usize::try_from(get(rest, &mut at)?).ok()?;
            let kept = parent.get(..prefix).filter(|kept| !kept.is_empty())?;
            let (start, length) = *kept.last()?;
            end = u64::from(start) + u64::from(length);
            set = Vec::with_capacity(prefix);
            set.extend_from_slice(kept);
        }
        let own = usize::try_from(get(rest, &mut at)?).ok()?;
        // A run is two bytes at least.
        if own > (rest.len() - at) / 2 {
            return None;
        }
        set.reserve_exact(own);
        for _ in 0..own {
            let start = end.checked_add(get(rest, &mut at)?)?;
            let length = get(rest, &mut at)?;
            set.push((u32::try_from(start).ok()?, u32::try_from(length).ok()?));
            end = start + length;
        }
        sets.push(set);
    }
    (at == rest.len()).then_some(sets)
}

/// The sets of a table that is a value of bytes of MessagePack (`bin 8`, `16` or `32`), or `None` for any other value.
pub(crate) fn unpack_value(value: &[u8]) -> Option<Vec<Vec<(u32, u32)>>> {
    let (&tag, rest) = value.split_first()?;
    let (length, rest) = match tag {
        0xc4 => (usize::from(*rest.first()?), rest.get(1..)?),
        0xc5 => (
            usize::from(u16::from_be_bytes(rest.get(..2)?.try_into().ok()?)),
            rest.get(2..)?,
        ),
        0xc6 => (
            usize::try_from(u32::from_be_bytes(rest.get(..4)?.try_into().ok()?)).ok()?,
            rest.get(4..)?,
        ),
        _ => return None,
    };
    unpack(rest.get(..length).filter(|_| rest.len() == length)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lists(table: &[Vec<(u32, u32)>]) -> Vec<u8> {
        rmp_serde::to_vec(table).unwrap()
    }

    fn value(table: &[Vec<(u32, u32)>]) -> Vec<u8> {
        rmp_serde::to_vec(&Table {
            sets: table,
            packed: true,
        })
        .unwrap()
    }

    /// Sets that start as an earlier one does, as the sets of memos that read through the same queries.
    fn crate_like() -> Vec<Vec<(u32, u32)>> {
        let base: Vec<(u32, u32)> = (0..40).map(|n| (n * 100, 7 + n % 3)).collect();
        let mut table = vec![base.clone()];
        for n in 1..60u32 {
            let mut set = base[..(n as usize % 40) + 1].to_vec();
            set.push((5000 + n * 10, 3));
            set.push((9000 + n * 10, 1));
            table.push(set);
        }
        table.push(Vec::new());
        table.push(vec![(0, 1)]);
        table.push(vec![(u32::MAX - 5, 5)]);
        table
    }

    #[test]
    fn a_packed_table_is_the_same_sets_and_a_third_of_the_bytes_of_the_lists() {
        let table = crate_like();
        let packed = value(&table);
        assert_eq!(unpack_value(&packed).unwrap(), table);
        let lists = lists(&table);
        assert!(
            packed.len() * 3 < lists.len(),
            "{} bytes packed, {} as lists",
            packed.len(),
            lists.len()
        );
    }

    #[test]
    fn sets_that_share_nothing_are_each_their_own() {
        let table: Vec<Vec<(u32, u32)>> = (0..50u32)
            .map(|n| vec![(n * 3 + 1, 1), (1000 + n, 2)])
            .collect();
        let bytes = pack(&table).unwrap();
        assert_eq!(unpack(&bytes).unwrap(), table);
    }

    #[test]
    fn an_empty_table_and_empty_sets_are_a_table() {
        for table in [
            vec![],
            vec![vec![]],
            vec![vec![], vec![], vec![(3, 4)], vec![]],
        ] {
            assert_eq!(unpack_value(&value(&table)).unwrap(), table);
        }
    }

    #[test]
    fn runs_that_are_not_in_order_are_written_as_lists() {
        let table = vec![vec![(10, 5), (12, 1)]];
        assert!(pack(&table).is_none());
        let value = value(&table);
        assert_eq!(
            value,
            lists(&table),
            "what a restore refuses is not made to look like what it reads"
        );
        assert!(unpack_value(&value).is_none());
    }

    #[test]
    fn a_parent_is_not_taken_where_it_costs_more_than_it_says() {
        // A first run in common is two bytes, and saying the parent is two.
        let table = vec![vec![(1, 1), (50, 1)], vec![(1, 1), (60, 1)]];
        let bytes = pack(&table).unwrap();
        assert_eq!(unpack(&bytes).unwrap(), table);
        assert_eq!(bytes.len(), 1 + 1 + (1 + 1 + 4) + (1 + 1 + 4), "{bytes:?}");
    }

    #[test]
    fn what_is_not_a_packed_table_is_not_read_as_one() {
        let table = crate_like();
        let bytes = pack(&table).unwrap();
        for cut in 0..bytes.len().min(300) {
            // Whatever is made of a table by cutting it short is not the table.
            if let Some(read) = unpack(&bytes[..cut]) {
                assert_ne!(read, table);
            }
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(unpack(&longer).is_none(), "bytes after the sets");
        let mut other = bytes;
        other[0] = 2;
        assert!(unpack(&other).is_none(), "a format that is not this");

        // A parent that is not there, a prefix that is longer than the parent, an empty one, and a number that is not a u32.
        assert!(unpack(&[PACKED, 1, 1, 1, 0]).is_none());
        assert!(unpack(&[PACKED, 2, 0, 1, 0, 1, 1, 9, 0]).is_none());
        assert!(unpack(&[PACKED, 2, 0, 1, 0, 1, 1, 0, 0]).is_none());
        assert!(unpack(&[PACKED, 1, 0, 1, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f, 1]).is_none());
        assert!(
            unpack(&[
                PACKED, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f
            ])
            .is_none()
        );
    }

    #[test]
    fn the_lists_are_read_as_they_were_and_not_taken_for_a_table() {
        let table = crate_like();
        assert!(unpack_value(&lists(&table)).is_none());
    }

    #[test]
    fn a_distance_is_small_where_it_is_and_comes_back() {
        for distance in [
            0i64,
            -1,
            1,
            -2,
            2,
            63,
            -64,
            i64::from(u32::MAX),
            -i64::from(u32::MAX),
            i64::MAX,
            i64::MIN,
        ] {
            assert_eq!(unzigzag(zigzag(distance)), distance);
        }
        assert_eq!([0, -1, 1, -2].map(zigzag), [0, 1, 2, 3]);
    }

    #[test]
    fn a_number_is_as_many_bytes_as_it_is_said_to_be() {
        for number in [
            0u64,
            1,
            127,
            128,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX >> 1,
        ] {
            let mut out = Vec::new();
            put(&mut out, number);
            assert_eq!(out.len(), width(number), "{number}");
            let mut at = 0;
            assert_eq!(get(&out, &mut at), Some(number));
            assert_eq!(at, out.len());
        }
    }
}
