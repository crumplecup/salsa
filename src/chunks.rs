//! Saving an ingredient as the chunks the state it was restored from had, where nothing in them changed.
//!
//! A saved ingredient is a map whose entries are cut into chunks (by the tool that writes the state; Salsa
//! does not know where). The tool tells Salsa how the last state cut each ingredient, as [`PlannedChunk`]s:
//! the key of the first entry of a chunk, how many entries it has, and a digest of their keys. When the
//! memos of a run of entries that is a chunk of the plan are all as the state restored them, and the keys
//! are the ones the chunk had, the run is not flattened or encoded: the ingredient writes one entry whose
//! key says which chunk it stands for ([`REUSED_PREFIX`]), and the tool takes that chunk from the last state.

/// How the state a database was restored from cut one ingredient's entries into a chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedChunk {
    /// The key of the chunk's first entry.
    pub first_key: String,
    /// How many entries the chunk has.
    pub entries: u64,
    /// The digest of their keys, in order (see [`key_digest`]).
    pub keys: u64,
}

/// The start of the key of an entry that stands for a chunk of the plan: the chunk's number follows.
pub const REUSED_PREFIX: &str = "\0reused:";

/// A digest of a run of keys: the same for the same keys in the same order, on every machine.
pub fn key_digest<'a>(keys: impl IntoIterator<Item = &'a str>) -> u64 {
    keys.into_iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |digest, key| {
            let digest = key.bytes().fold(digest, |digest, byte| {
                (digest ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
            });
            (digest ^ 0xff).wrapping_mul(0x0100_0000_01b3)
        })
}

/// The key a host reads for an entry whose key is a number (an entry of an input, by its id): the hex of the bytes the number is
/// encoded as, which is what the container names a key that is not text.
pub(crate) fn number_key(number: u64) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    // MessagePack writes an unsigned number as the fewest bytes it fits in: a byte of its own below 128, else a marker and the number.
    let (marker, width) = match number {
        0..=0x7f => (None, 1),
        0x80..=0xff => (Some(0xcc), 1),
        0x100..=0xffff => (Some(0xcd), 2),
        0x1_0000..=0xffff_ffff => (Some(0xce), 4),
        _ => (Some(0xcf), 8),
    };
    let mut key = String::with_capacity(2 * (width + 1));
    let mut push = |byte: u8| {
        key.push(HEX[usize::from(byte >> 4)] as char);
        key.push(HEX[usize::from(byte & 0xf)] as char);
    };
    if let Some(marker) = marker {
        push(marker);
    }
    let bytes = number.to_be_bytes();
    for &byte in &bytes[8 - width..] {
        push(byte);
    }
    key
}

/// The order to save a set of entries in, so that each one is followed by the ones it reads: an
/// entry that is read again is read with the entries it reads, and a tool that cuts the entries into
/// chunks as they come puts them in the same chunk, as one cache line holds the fields of one value.
///
/// Entries are numbered by their position in `ids` order, a number in `0..count`; `id` says what each is
/// called, and `reads_of` says, for an entry, what it reads of the entries (by name; what is not one
/// of them is ignored). The order is that of walking from every entry nothing reads, in the order of
/// `id`, to what it reads, in the order it reads them, and to what that reads, each entry where the
/// walk first reaches it; then from whatever is left, which only a cycle leaves, in the order of `id`.
///
/// It is a function of the entries and what they read, and of nothing else, so that the same state
/// is saved in the same order whether its entries were made by this run or restored from the last
/// (see [`PlannedChunk`]), and an entry that is added or removed moves only the entries of its walk.
pub(crate) fn dependency_order(
    count: usize,
    id: impl Fn(usize) -> u64,
    reads_of: impl Fn(usize, &mut dyn FnMut(u64)),
) -> Vec<usize> {
    let position: crate::hash::FxHashMap<u64, usize> = (0..count).map(|i| (id(i), i)).collect();
    // What each reads, as positions: the reads of entry `n` are `reads[start[n]..start[n + 1]]`.
    let mut targets: Vec<usize> = Vec::new();
    let mut start: Vec<usize> = Vec::with_capacity(count + 1);
    let mut read = vec![false; count];
    for entry in 0..count {
        start.push(targets.len());
        reads_of(entry, &mut |name| {
            if let Some(&child) = position.get(&name)
                && child != entry
            {
                targets.push(child);
                read[child] = true;
            }
        });
    }
    start.push(targets.len());
    let mut order = Vec::with_capacity(count);
    let mut seen = vec![false; count];
    // The walk is iterative: a chain of queries is as deep as the program is.
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let mut walk = |from: usize, order: &mut Vec<usize>, seen: &mut Vec<bool>| {
        if seen[from] {
            return;
        }
        seen[from] = true;
        order.push(from);
        stack.push((from, start[from]));
        while let Some((entry, next)) = stack.last_mut() {
            if *next == start[*entry + 1] {
                stack.pop();
                continue;
            }
            let child = targets[*next];
            *next += 1;
            if !seen[child] {
                seen[child] = true;
                order.push(child);
                stack.push((child, start[child]));
            }
        }
    };
    let mut by_id: Vec<usize> = (0..count).collect();
    by_id.sort_unstable_by_key(|&entry| id(entry));
    for &entry in by_id.iter().filter(|&&entry| !read[entry]) {
        walk(entry, &mut order, &mut seen);
    }
    for &entry in &by_id {
        walk(entry, &mut order, &mut seen);
    }
    order
}

/// Whether a key of a map of memos is of the table of sets they refer to and not of a memo: the list of edges the sets are
/// positions in (`universe`) and the sets (`sets`), then, for each time sets were added to a table that was saved, what was added
/// (`universe+1` and `sets+1`, `universe+2` and `sets+2`, and so on).
pub fn is_table_key(key: &str) -> bool {
    key == "universe" || key == "sets" || key.starts_with("universe+") || key.starts_with("sets+")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_key_of_a_number_is_the_hex_of_the_bytes_it_is_encoded_as() {
        for number in [
            0,
            1,
            0x7f,
            0x80,
            0xff,
            0x100,
            0xffff,
            0x1_0000,
            0xffff_ffff,
            0x1_0000_0000,
            u64::MAX,
            0x0000_0003_0000_0001,
        ] {
            let encoded = rmp_serde::to_vec(&number).unwrap();
            let hex: String = encoded.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(super::number_key(number), hex, "{number}");
        }
    }

    use super::dependency_order;

    /// The order of entries named `names`, where `edges[i]` is what entry `i` reads.
    fn order(names: &[u64], edges: &[&[u64]]) -> Vec<u64> {
        dependency_order(
            names.len(),
            |i| names[i],
            |i, visit| edges[i].iter().for_each(|&name| visit(name)),
        )
        .into_iter()
        .map(|i| names[i])
        .collect()
    }

    #[test]
    fn what_nothing_reads_comes_first_and_is_followed_by_what_it_reads() {
        // 1 and 2 are leaves made first, 3 reads both, and 4 is alone.
        assert_eq!(
            order(&[1, 2, 3, 4], &[&[], &[], &[1, 2], &[]]),
            [3, 1, 2, 4]
        );
    }

    #[test]
    fn trees_made_at_once_are_saved_one_after_the_other() {
        // Two trees whose entries were made in turn: odd names are one, even the other; 7 and 8
        // read the others of their tree.
        let names = [1, 2, 3, 4, 5, 6, 7, 8];
        let edges: [&[u64]; 8] = [&[], &[], &[], &[], &[], &[], &[1, 3, 5], &[2, 4, 6]];
        assert_eq!(order(&names, &edges), [7, 1, 3, 5, 8, 2, 4, 6]);
    }

    #[test]
    fn what_is_read_by_several_is_saved_where_the_first_walk_reaches_it() {
        assert_eq!(
            order(&[1, 2, 3], &[&[], &[1], &[1]]),
            [2, 1, 3],
            "3 is left for last, and its read was saved before it"
        );
    }

    #[test]
    fn deeper_reads_follow_their_reader_before_its_next_read() {
        // 5 reads 3 and 4, and 3 reads 1 and 2.
        assert_eq!(
            order(&[1, 2, 3, 4, 5], &[&[], &[], &[1, 2], &[], &[3, 4]]),
            [5, 3, 1, 2, 4]
        );
    }

    #[test]
    fn a_cycle_and_what_is_not_an_entry_do_not_stop_the_walk() {
        // 1 and 2 read each other, and 1 reads 9, which is not an entry; 3 reads itself, which is not a
        // read: nothing reads 3, so the walk starts there, and the cycle is what is left.
        assert_eq!(order(&[1, 2, 3], &[&[2, 9], &[1], &[3]]), [3, 1, 2]);
    }

    #[test]
    fn the_order_does_not_depend_on_the_order_entries_are_given_in() {
        let names = [4, 1, 3, 2];
        let edges: [&[u64]; 4] = [&[], &[], &[1, 2], &[]];
        assert_eq!(order(&names, &edges), [3, 1, 2, 4]);
    }

    #[test]
    fn a_chain_a_hundred_thousand_deep_is_walked() {
        let count = 100_000;
        let names: Vec<u64> = (0..count).collect();
        // Entry n reads n - 1.
        let entries = dependency_order(
            count as usize,
            |i| names[i],
            |i, visit| {
                if i > 0 {
                    visit(names[i - 1]);
                }
            },
        );
        assert_eq!(entries.len(), count as usize);
        assert_eq!(entries[0], count as usize - 1);
        assert_eq!(entries[count as usize - 1], 0);
    }
}
