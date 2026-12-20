//! A result computed under a flip, kept by what it read and given back when everything it read has the value it had.
//!
//! A flip's results are neither the ordinary state's nor out of date: the next flip of the same values wants them again. Revisions cannot say so, since the values a flip writes
//! are written back after it, so they are told apart by value: with each kept memo is a number for what each of its dependencies held (see
//! [`crate::ingredient::Ingredient::fingerprint`]), and the memo is given back, when its query would otherwise run, if each holds that still. A match is exact or nothing: what has
//! no number, or reads something that has none, is run.

use crate::key::DatabaseKeyIndex;
use crate::sync::Arc;

/// One pass of keeping the results of a flip over every query of a database, and what it has learned that the results share.
///
/// Many results read the same inputs, and a result is kept with a number for each: that number is of a value as it is in force, which keeping
/// does not change, so it is the same for every result that reads it. A pass is made once, for a pass, and is given to what fingerprints in it,
/// so that a value is encoded once however many results read it, and a fingerprint cannot be used outside the pass it is true in: it is
/// dropped with it.
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[derive(Default)]
pub struct KeepPass {
    fingerprints: std::sync::Mutex<crate::hash::FxHashMap<DatabaseKeyIndex, Option<u64>>>,
    /// What the forwarding queries that results read resolve to, once for the pass.
    #[cfg(feature = "accumulator")]
    nodes: Arc<crate::function::accumulator_graph::SharedNodes>,
    /// What the snapshots of the pass share.
    #[cfg(feature = "accumulator")]
    snapshots: crate::function::contribution_snapshot::SnapshotTable,
}

#[cfg(feature = "persistence")]
impl KeepPass {
    /// A pass that has learned nothing.
    #[must_use]
    pub fn begin() -> Self {
        Self::default()
    }

    /// The nodes that the results of the pass share.
    #[cfg(feature = "accumulator")]
    pub(crate) fn nodes(&self) -> Arc<crate::function::accumulator_graph::SharedNodes> {
        Arc::clone(&self.nodes)
    }

    #[cfg(feature = "accumulator")]
    pub(crate) fn snapshots(&self) -> &crate::function::contribution_snapshot::SnapshotTable {
        &self.snapshots
    }

    /// How much the pass has done that can grow with how much its results share.
    #[must_use]
    pub fn work(&self) -> KeepWork {
        KeepWork {
            #[cfg(feature = "accumulator")]
            contributor_nodes: self.nodes.resolved(),
            #[cfg(feature = "accumulator")]
            snapshot_headers: self.snapshots.headers(),
        }
    }

    /// The number for the value of `key` as it is in force, as [`crate::ingredient::Ingredient::fingerprint`] gives it: worked out once in the pass.
    pub(crate) fn fingerprint(
        &self,
        db: &dyn crate::Database,
        key: DatabaseKeyIndex,
    ) -> Option<u64> {
        let known = self
            .fingerprints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .copied();
        if let Some(known) = known {
            return known;
        }
        // Not under the lock: a fingerprint may read other values.
        let held =
            crate::ingredient::Linked::new(db, key.ingredient_index()).fingerprint(key.key_index());
        self.fingerprints
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key, held);
        held
    }
}

/// What a pass has done, counted so that the claim that it does not grow with how much results share can be tested without a clock.
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepWork {
    /// The forwarding queries that were resolved: one for each that results read, however many of them did.
    #[cfg(feature = "accumulator")]
    pub contributor_nodes: u64,
    /// The memos that were read to build the nodes of snapshots: one for each query that results read.
    #[cfg(feature = "accumulator")]
    pub snapshot_headers: u64,
}

/// What each dependency of a kept memo held, and any contributor links captured
/// through unsaved forwarding queries while those dependencies were in force.
#[derive(Default, PartialEq, Eq)]
pub struct Read {
    values: Vec<(DatabaseKeyIndex, u64)>,
    /// Immutable interned dependencies without a value codec. Their slot and
    /// generation are sufficient within this database, but cannot be saved.
    #[cfg(feature = "persistence")]
    pub(crate) native_keys: Vec<DatabaseKeyIndex>,
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) contributors: Option<crate::function::accumulator_graph::ContributorLinks>,
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) contribution_snapshot:
        Option<Arc<crate::function::contribution_snapshot::ContributionSnapshot>>,
    #[cfg(feature = "persistence")]
    pub(crate) outputs: Option<TrackedOutputs>,
}

/// A retained creator can reuse its structs only while the current memo owns
/// precisely the same live outputs with the same field versions or values.
/// Saved guards compare field values only: revision stamps belong to the live
/// database. Neither form restores or writes fields.
#[cfg(feature = "persistence")]
#[derive(PartialEq, Eq)]
pub(crate) struct TrackedOutputs {
    creator: DatabaseKeyIndex,
    identities: Box<[(crate::tracked_struct::Identity, crate::Id)]>,
    stamps: Option<Box<[Box<[crate::Revision]>]>>,
    fingerprints: Box<[Option<u64>]>,
}

#[cfg(feature = "persistence")]
impl TrackedOutputs {
    pub(crate) fn capture(claim: &crate::function::ClaimGuard<'_>) -> Option<Self> {
        let outputs = crate::function::outputs::ClaimedOutputs::new(claim)?;
        if !outputs.is_current() {
            return None;
        }
        let mut stamps = Vec::with_capacity(outputs.identities().len());
        let mut fingerprints = Vec::with_capacity(outputs.identities().len());
        for index in 0..outputs.identities().len() {
            let output = outputs.get(index)?;
            fingerprints.push(output.fingerprint());
            stamps.push(output.into_stamps());
        }
        Some(Self {
            creator: claim.database_key_index(),
            identities: outputs.identities().into(),
            stamps: Some(stamps.into()),
            fingerprints: fingerprints.into(),
        })
    }

    pub(crate) fn saved_fingerprints(&self) -> Option<Box<[u64]>> {
        self.fingerprints.iter().copied().collect()
    }

    /// Validate the shape before constructing a guard; a shortened list must
    /// never silently skip fields during matching.
    pub(crate) fn from_saved(
        creator: DatabaseKeyIndex,
        identities: &[(crate::tracked_struct::Identity, crate::Id)],
        fingerprints: Box<[u64]>,
    ) -> Option<Self> {
        (identities.len() == fingerprints.len()).then(|| Self {
            creator,
            identities: identities.into(),
            stamps: None,
            fingerprints: fingerprints.into_iter().map(Some).collect(),
        })
    }

    pub(crate) fn matches(&self, claim: &crate::function::ClaimGuard<'_>) -> bool {
        let Some(outputs) = crate::function::outputs::ClaimedOutputs::new(claim) else {
            return false;
        };
        claim.database_key_index() == self.creator
            && !outputs.has_specified_outputs()
            && outputs.identities() == self.identities.as_ref()
            && self
                .identities
                .iter()
                .enumerate()
                .zip(self.fingerprints.iter())
                .all(|((index, _), fingerprint)| {
                    let Some(output) = outputs.get(index) else {
                        return false;
                    };
                    self.stamps
                        .as_ref()
                        .is_some_and(|stamps| output.stamps() == stamps[index].as_ref())
                        || fingerprint.is_some_and(|held| output.fingerprint() == Some(held))
                })
    }
}

impl Read {
    #[cfg(feature = "persistence")]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn push(&mut self, value: (DatabaseKeyIndex, u64)) {
        self.values.push(value);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keys(&self) -> impl Iterator<Item = DatabaseKeyIndex> + '_ {
        self.native_keys
            .iter()
            .copied()
            .chain(self.values.iter().map(|&(key, _)| key))
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn iter(&self) -> std::slice::Iter<'_, (DatabaseKeyIndex, u64)> {
        self.values.iter()
    }

    /// Value comparisons validate the scalar dependencies; only the captured
    /// function order can define the contributor walk. Put its validation keys
    /// before its queries, then retain the remaining value edges for future
    /// revisions. Tracked structs held by the result remain fingerprint checks.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn contributor_edges(
        &self,
        zalsa: &crate::zalsa::Zalsa,
    ) -> Option<Box<[crate::zalsa_local::QueryEdge]>> {
        use crate::zalsa_local::QueryEdge;
        let mut edges = crate::hash::FxIndexSet::default();
        edges.extend(self.native_keys.iter().copied().map(QueryEdge::input));
        edges.extend(self.contributors.as_ref()?.edges().iter().copied());
        edges.extend(self.values.iter().filter_map(|&(key, _)| {
            let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
            (!ingredient.is_tracked_struct()).then_some(QueryEdge::input(key))
        }));
        Some(edges.into_iter().collect())
    }

    /// Native identities, payloads and fields without codecs remain local.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_persistable(&self) -> bool {
        let local = !self.native_keys.is_empty()
            || self
                .outputs
                .as_ref()
                .is_some_and(|outputs| outputs.fingerprints.iter().any(Option::is_none));
        #[cfg(feature = "accumulator")]
        if !local {
            if let Some(snapshot) = &self.contribution_snapshot {
                return snapshot.is_persistable();
            }
            if let Some(links) = &self.contributors {
                return links.is_persistable();
            }
        }
        !local
    }
}

#[cfg(feature = "persistence")]
impl FromIterator<(DatabaseKeyIndex, u64)> for Read {
    fn from_iter<T: IntoIterator<Item = (DatabaseKeyIndex, u64)>>(iter: T) -> Self {
        Self {
            values: iter.into_iter().collect(),
            native_keys: Vec::new(),
            #[cfg(feature = "accumulator")]
            contributors: None,
            #[cfg(feature = "accumulator")]
            contribution_snapshot: None,
            outputs: None,
        }
    }
}

/// One kept result of a key: as it is saved, as it is read, or both. A restore has the bytes and decodes nothing until the key is looked at, and a save writes the bytes
/// it has, so that what did not change is the state's still and costs neither.
pub(crate) struct Kept<M> {
    /// What it read and its memo, once looked at or computed.
    pub(crate) held: Option<(Read, M)>,
    /// What a state holds of it, while it is what that was made from.
    #[cfg_attr(
        not(feature = "persistence"),
        expect(dead_code, reason = "read only when saving")
    )]
    pub(crate) saved: Option<Arc<[u8]>>,
    /// The revision since which no pass has had a use for it, said once (see `Database::age_kept_results`): beside the bytes, so that saying it encodes nothing, and
    /// changed only when it stops or starts being of use, so that a pass that changes nothing writes nothing.
    pub(crate) idle_since: Option<u64>,
    /// Computed or given back and kept again since the last time results were aged.
    #[cfg_attr(
        not(feature = "persistence"),
        expect(dead_code, reason = "read only when aging kept results")
    )]
    pub(crate) used: bool,
}

/// How many kept results this process has decoded from a state, and how many it has encoded for one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeptResults {
    /// Decoded because their key was looked at.
    pub decoded: u64,
    /// Encoded because no state held them as they are.
    pub encoded: u64,
    /// Marked idle (see `Database::age_kept_results`).
    pub marked: u64,
}

#[cfg(feature = "persistence")]
pub(crate) static DECODED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(feature = "persistence")]
pub(crate) static ENCODED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static MARKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// See [`KeptResults`].
pub fn kept_results() -> KeptResults {
    #[cfg(feature = "persistence")]
    {
        use std::sync::atomic::Ordering::Relaxed;
        KeptResults {
            decoded: DECODED.load(Relaxed),
            encoded: ENCODED.load(Relaxed),
            marked: MARKED.load(Relaxed),
        }
    }
    #[cfg(not(feature = "persistence"))]
    KeptResults {
        decoded: 0,
        encoded: 0,
        marked: MARKED.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// A number for a value, by what it is saved as.
#[cfg(feature = "persistence")]
pub(crate) fn of_serialized(
    serialize: impl FnOnce(
        &mut rmp_serde::Serializer<&mut Vec<u8>>,
    ) -> Result<(), rmp_serde::encode::Error>,
) -> Option<u64> {
    let mut bytes = Vec::new();
    serialize(&mut rmp_serde::Serializer::new(&mut bytes)).ok()?;
    Some(of_bytes(&bytes))
}

/// The number for a value that is held as the bytes it is saved as, which is not decoded to have it.
///
/// Equal values have equal numbers: a map is written in the order it gives its entries in, which is not part of what it is (two maps that are `==` can differ in it, and a
/// map made again can), so the entries of every map are numbered in the order of their own numbers.
#[cfg(feature = "persistence")]
pub(crate) fn of_bytes(bytes: &[u8]) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut rest = bytes;
    if let Some(number) = of_encoded(&mut rest).filter(|_| rest.is_empty()) {
        return number;
    }
    // Not one whole encoded value: the bytes themselves.
    let mut hasher = rustc_hash::FxHasher::default();
    bytes.hash(&mut hasher);
    hasher.finish()
}

/// The number of the first MessagePack value of `rest`, which is moved past it. `None` if what is there is not one.
#[cfg(feature = "persistence")]
fn of_encoded(rest: &mut &[u8]) -> Option<u64> {
    use std::hash::{Hash as _, Hasher as _};
    fn take<'a>(rest: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
        let (taken, left) = rest.split_at_checked(count)?;
        *rest = left;
        Some(taken)
    }
    /// A length of `width` bytes.
    fn length(rest: &mut &[u8], width: usize) -> Option<usize> {
        take(rest, width)?.iter().try_fold(0usize, |length, &byte| {
            length.checked_mul(256)?.checked_add(usize::from(byte))
        })
    }
    enum Shape {
        Leaf(usize),
        Array(usize),
        Map(usize),
    }
    let marker = take(rest, 1)?[0];
    let shape = match marker {
        0x00..=0x7f | 0xc0 | 0xc2 | 0xc3 | 0xe0..=0xff => Shape::Leaf(0),
        0x80..=0x8f => Shape::Map(usize::from(marker & 0x0f)),
        0x90..=0x9f => Shape::Array(usize::from(marker & 0x0f)),
        0xa0..=0xbf => Shape::Leaf(usize::from(marker & 0x1f)),
        0xc4 | 0xd9 => Shape::Leaf(length(rest, 1)?),
        0xc5 | 0xda => Shape::Leaf(length(rest, 2)?),
        0xc6 | 0xdb => Shape::Leaf(length(rest, 4)?),
        0xc7 => Shape::Leaf(length(rest, 1)?.checked_add(1)?),
        0xc8 => Shape::Leaf(length(rest, 2)?.checked_add(1)?),
        0xc9 => Shape::Leaf(length(rest, 4)?.checked_add(1)?),
        0xcc | 0xd0 => Shape::Leaf(1),
        0xcd | 0xd1 | 0xd4 => Shape::Leaf(2),
        0xd5 => Shape::Leaf(3),
        0xca | 0xce | 0xd2 => Shape::Leaf(4),
        0xd6 => Shape::Leaf(5),
        0xcb | 0xcf | 0xd3 => Shape::Leaf(8),
        0xd7 => Shape::Leaf(9),
        0xd8 => Shape::Leaf(17),
        0xdc => Shape::Array(length(rest, 2)?),
        0xdd => Shape::Array(length(rest, 4)?),
        0xde => Shape::Map(length(rest, 2)?),
        0xdf => Shape::Map(length(rest, 4)?),
        0xc1 => return None,
    };
    let mut hasher = rustc_hash::FxHasher::default();
    match shape {
        Shape::Leaf(count) => {
            marker.hash(&mut hasher);
            take(rest, count)?.hash(&mut hasher);
        }
        Shape::Array(count) => {
            (0u8, count).hash(&mut hasher);
            for _ in 0..count {
                of_encoded(rest)?.hash(&mut hasher);
            }
        }
        Shape::Map(count) => {
            (1u8, count).hash(&mut hasher);
            let mut entries = Vec::new();
            for _ in 0..count {
                entries.push((of_encoded(rest)?, of_encoded(rest)?));
            }
            entries.sort_unstable();
            entries.hash(&mut hasher);
        }
    }
    Some(hasher.finish())
}

#[cfg(feature = "persistence")]
thread_local! {
    /// While a value is being looked into: every id written in it.
    static WRITTEN: std::cell::RefCell<Option<Vec<crate::Id>>> = const { std::cell::RefCell::new(None) };
}

/// An id is being written: said to whoever is looking into the value it is part of.
#[cfg(feature = "persistence")]
pub(crate) fn said_id(id: crate::Id) {
    WRITTEN.with(|written| {
        if let Some(written) = written.borrow_mut().as_mut() {
            written.push(id);
        }
    });
}

/// Every id `serialize` writes, wherever in the value it is: a handle is written as its id however deep it is held. `None` when it cannot be written.
#[cfg(feature = "persistence")]
pub(crate) fn ids_written(
    serialize: impl FnOnce(
        &mut rmp_serde::Serializer<&mut Vec<u8>>,
    ) -> Result<(), rmp_serde::encode::Error>,
) -> Option<Vec<crate::Id>> {
    let before = WRITTEN.with(|written| written.borrow_mut().replace(Vec::new()));
    let mut bytes = Vec::new();
    let said = serialize(&mut rmp_serde::Serializer::new(&mut bytes)).ok();
    let found = WRITTEN.with(|written| std::mem::replace(&mut *written.borrow_mut(), before));
    said.and(found).map(|mut found| {
        found.sort_unstable_by_key(|id| id.as_bits());
        found.dedup();
        found
    })
}
