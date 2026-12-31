//! A result computed under a flip, kept by what it read and given back when everything it read has the value it had.
//!
//! A flip's results are neither the ordinary state's nor out of date: the next flip of the same values wants them again. Revisions cannot say so, since the values a flip writes
//! are written back after it, so they are told apart by value: with each kept memo is a number for what each of its dependencies held (see
//! [`crate::ingredient::Ingredient::fingerprint`]), and the memo is given back, when its query would otherwise run, if each holds that still. A match is exact or nothing: what has
//! no number, or reads something that has none, is run.

use crate::Database;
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
pub struct KeepPass<Db: crate::Database> {
    fingerprints: std::sync::Mutex<crate::hash::FxHashMap<DatabaseKeyIndex, Option<u64>>>,
    /// What the forwarding queries that results read resolve to, once for the pass.
    #[cfg(feature = "accumulator")]
    nodes: Arc<crate::function::accumulator_graph::SharedNodes>,
    /// What the results of the pass read of queries that are not saved, shared.
    reads: crate::function::scalar_reads::ReadTable,
    /// What the snapshots of the pass share.
    #[cfg(feature = "accumulator")]
    snapshots: crate::function::contribution_snapshot::SnapshotTable<Db>,
    /// Which database the pass is for, when no snapshot names it.
    #[cfg(not(feature = "accumulator"))]
    _db: std::marker::PhantomData<fn() -> Db>,
}

impl<Db: crate::Database> Default for KeepPass<Db> {
    fn default() -> Self {
        Self {
            fingerprints: Default::default(),
            #[cfg(feature = "accumulator")]
            nodes: Default::default(),
            reads: Default::default(),
            #[cfg(feature = "accumulator")]
            snapshots: Default::default(),
            #[cfg(not(feature = "accumulator"))]
            _db: std::marker::PhantomData,
        }
    }
}

#[cfg(feature = "persistence")]
impl<Db: crate::Database> KeepPass<Db> {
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

    pub(crate) fn reads(&self) -> &crate::function::scalar_reads::ReadTable {
        &self.reads
    }

    #[cfg(feature = "accumulator")]
    pub(crate) fn snapshots(&self) -> &crate::function::contribution_snapshot::SnapshotTable<Db> {
        &self.snapshots
    }

    /// How much the pass has done that can grow with how much its results share.
    #[must_use]
    pub fn work(&self) -> KeepWork {
        KeepWork {
            read_nodes: self.reads.built(),
            #[cfg(feature = "accumulator")]
            contributor_nodes: self.nodes.resolved(),
            #[cfg(feature = "accumulator")]
            snapshot_headers: self.snapshots.headers(),
        }
    }

    /// The number for the value of `key` as it is in force, as [`crate::ingredient::Ingredient::fingerprint`] gives it: worked out once in the pass.
    pub(crate) fn fingerprint(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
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
        let held = db
            .zalsa()
            .ingredient_at(key.ingredient_index())
            .fingerprint(db, zalsa_local, key.key_index());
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
    /// The queries that are not saved whose reads were worked out: one for each that results read, however many of them did.
    pub read_nodes: u64,
    /// The forwarding queries that were resolved: one for each that results read, however many of them did.
    #[cfg(feature = "accumulator")]
    pub contributor_nodes: u64,
    /// The memos that were read to build the nodes of snapshots: one for each query that results read.
    #[cfg(feature = "accumulator")]
    pub snapshot_headers: u64,
}

/// What each dependency of a kept memo held, and any contributor links captured
/// through unsaved forwarding queries while those dependencies were in force.
pub struct Read<Db: crate::Database> {
    /// What it read, in the order it read it, with the queries that are not saved that it read given as what they read: shared with
    /// every result that read them, so that what a chain of results reads is a chain of nodes and not a copy of the chain for each.
    #[cfg(feature = "persistence")]
    items: Vec<ReadItem>,
    /// Values with numbers that are not part of that walk: the structs its value holds, or what it was restored from.
    values: Vec<(DatabaseKeyIndex, u64)>,
    /// Its own identity, if it is an immutable interned dependency without a value codec. The slot and generation of such a
    /// dependency are sufficient within this database, but cannot be saved. What it read of others is among its items.
    #[cfg(feature = "persistence")]
    pub(crate) own_native: Vec<DatabaseKeyIndex>,
    /// Identities that its contributors bypass: a result does not read them for the value they stand for.
    #[cfg(feature = "persistence")]
    bypassed: Option<Arc<crate::hash::FxHashSet<DatabaseKeyIndex>>>,
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) contributors: Option<crate::function::accumulator_graph::ContributorLinks>,
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) contribution_snapshot:
        Option<Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>>,
    #[cfg(feature = "persistence")]
    pub(crate) outputs: Option<TrackedOutputs>,
    _db: std::marker::PhantomData<fn() -> Db>,
}

impl<Db: crate::Database> Default for Read<Db> {
    fn default() -> Self {
        Self {
            #[cfg(feature = "persistence")]
            items: Vec::new(),
            values: Vec::new(),
            #[cfg(feature = "persistence")]
            own_native: Vec::new(),
            #[cfg(feature = "persistence")]
            bypassed: None,
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            contributors: None,
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            contribution_snapshot: None,
            #[cfg(feature = "persistence")]
            outputs: None,
            _db: std::marker::PhantomData,
        }
    }
}

/// Whether two lists of what was read are the same, looking below a node that both share only once.
#[cfg(feature = "persistence")]
fn same_items(first: &[ReadItem], second: &[ReadItem]) -> bool {
    let mut seen = crate::hash::FxHashSet::<(*const ReadNode, *const ReadNode)>::default();
    let mut pending = vec![(first, second)];
    while let Some((first, second)) = pending.pop() {
        if first.len() != second.len() {
            return false;
        }
        for (first, second) in first.iter().zip(second) {
            match (first, second) {
                (ReadItem::Leaf(key, number), ReadItem::Leaf(other, same)) => {
                    if key != other || number != same {
                        return false;
                    }
                }
                (ReadItem::Native(key, there), ReadItem::Native(other, same)) => {
                    if key != other || there != same {
                        return false;
                    }
                }
                (ReadItem::Below(key, node), ReadItem::Below(other, same)) => {
                    if key != other {
                        return false;
                    }
                    if !Arc::ptr_eq(node, same)
                        && seen.insert((Arc::as_ptr(node), Arc::as_ptr(same)))
                    {
                        pending.push((&node.items, &same.items));
                    }
                }
                _ => return false,
            }
        }
    }
    true
}

impl<Db: crate::Database> PartialEq for Read<Db> {
    // What was read is what it is whichever way it is held: a result restored from a state holds its values flat, and one that was kept
    // holds them as nodes that it shares. Two that hold them the same way, and share what is below, are the same without being flattened.
    fn eq(&self, other: &Self) -> bool {
        let same_held = self.values == other.values
            && self.own_native == other.own_native
            && self.bypassed == other.bypassed
            && same_items(&self.items, &other.items);
        let same_read = same_held
            || (self.values() == other.values() && self.native_keys() == other.native_keys());
        #[cfg(feature = "accumulator")]
        let same_read = same_read
            && self.contributors == other.contributors
            && self.contribution_snapshot == other.contribution_snapshot;
        same_read && self.outputs == other.outputs
    }
}
impl<Db: crate::Database> Eq for Read<Db> {}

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
    pub(crate) fn capture<Db: Database>(
        claim: &crate::function::ClaimGuard<'_, '_, Db>,
    ) -> Option<Self> {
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
            creator: claim.database_key_index().erase(),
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

    pub(crate) fn matches<Db: Database>(
        &self,
        claim: &crate::function::ClaimGuard<'_, '_, Db>,
    ) -> bool {
        let Some(outputs) = crate::function::outputs::ClaimedOutputs::new(claim) else {
            return false;
        };
        claim.database_key_index().erase() == self.creator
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

/// One thing that a result, or a query that is not saved, read.
#[cfg(feature = "persistence")]
pub(crate) enum ReadItem {
    /// A value, with the number it had. No number means it had none, which keeps what read it from being kept.
    Leaf(DatabaseKeyIndex, Option<u64>),
    /// An immutable interned identity without a codec, and whether it was there.
    Native(DatabaseKeyIndex, bool),
    /// A query that is not saved: what it read.
    Below(DatabaseKeyIndex, Arc<ReadNode>),
}

#[cfg(feature = "persistence")]
impl ReadItem {
    fn key(&self) -> DatabaseKeyIndex {
        match self {
            Self::Leaf(key, _) | Self::Native(key, _) | Self::Below(key, _) => *key,
        }
    }

    fn is_unchecked(&self) -> bool {
        match self {
            Self::Leaf(_, number) => number.is_none(),
            Self::Native(_, there) => !there,
            Self::Below(_, node) => node.unchecked,
        }
    }

    fn has_native(&self) -> bool {
        match self {
            Self::Leaf(..) => false,
            Self::Native(..) => true,
            Self::Below(_, node) => node.has_native,
        }
    }
}

/// What a query that is not saved read, shared by every result that read the query.
#[cfg(feature = "persistence")]
pub(crate) struct ReadNode {
    items: Box<[ReadItem]>,
    /// Whether it or anything below it read a native identity.
    has_native: bool,
    /// Whether it or anything below it read something that has no number or is not there. That only keeps a result from being kept if
    /// the result does not bypass it, which only the result can say.
    unchecked: bool,
}

#[cfg(feature = "persistence")]
impl ReadNode {
    pub(crate) fn new(items: Vec<ReadItem>) -> Self {
        Self {
            has_native: items.iter().any(ReadItem::has_native),
            unchecked: items.iter().any(ReadItem::is_unchecked),
            items: items.into(),
        }
    }
}

#[cfg(feature = "persistence")]
impl Drop for ReadNode {
    // Freeing a chain of shared nodes one level deeper for each node would overflow the stack for a long chain.
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.items).into_vec();
        while let Some(item) = pending.pop() {
            if let ReadItem::Below(_, node) = item
                && let Ok(mut node) = Arc::try_unwrap(node)
            {
                pending.extend(std::mem::take(&mut node.items));
            }
        }
    }
}

/// What the results of a pass read, as the numbers are given, in the order they were read.
#[cfg(feature = "persistence")]
pub(crate) struct Flat {
    pub(crate) values: Vec<(DatabaseKeyIndex, u64)>,
    pub(crate) native: Vec<DatabaseKeyIndex>,
}

impl<Db: crate::Database> Read<Db> {
    #[cfg(feature = "persistence")]
    pub(crate) fn new() -> Self {
        Self::default()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn push(&mut self, value: (DatabaseKeyIndex, u64)) {
        self.values.push(value);
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_items(
        &mut self,
        items: Vec<ReadItem>,
        bypassed: crate::hash::FxHashSet<DatabaseKeyIndex>,
    ) {
        self.items = items;
        self.bypassed = (!bypassed.is_empty()).then(|| Arc::new(bypassed));
    }

    /// Whether what it read can be kept: nothing it does not bypass is without a number or gone.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_keepable(&self) -> bool {
        !self.items.iter().any(ReadItem::is_unchecked) || self.flat().is_some()
    }

    /// What it read, each once, in the order it was read, and none that it bypasses. `None` if it read what has no number or is gone.
    #[cfg(feature = "persistence")]
    pub(crate) fn flat(&self) -> Option<Flat> {
        let mut seen = crate::hash::FxHashSet::default();
        let mut flat = Flat {
            values: Vec::new(),
            native: self.own_native.clone(),
        };
        let mut pending: Vec<&ReadItem> = self.items.iter().rev().collect();
        while let Some(item) = pending.pop() {
            let key = item.key();
            if self
                .bypassed
                .as_ref()
                .is_some_and(|keys| keys.contains(&key))
                || !seen.insert(key)
            {
                continue;
            }
            match item {
                ReadItem::Leaf(key, Some(number)) => flat.values.push((*key, *number)),
                ReadItem::Native(key, true) => flat.native.push(*key),
                ReadItem::Leaf(_, None) | ReadItem::Native(_, false) => return None,
                ReadItem::Below(_, node) => pending.extend(node.items.iter().rev()),
            }
        }
        flat.values.extend(self.values.iter().copied());
        Some(flat)
    }

    /// The native identities it read, its own first. Empty if it could not have been kept.
    #[cfg(feature = "persistence")]
    pub(crate) fn native_keys(&self) -> std::borrow::Cow<'_, [DatabaseKeyIndex]> {
        if self.items.is_empty() {
            return std::borrow::Cow::Borrowed(&self.own_native);
        }
        if !self.items.iter().any(ReadItem::has_native) {
            return std::borrow::Cow::Borrowed(&self.own_native);
        }
        std::borrow::Cow::Owned(self.flat().map(|flat| flat.native).unwrap_or_default())
    }

    /// The values it read with the number each had. Empty if it could not have been kept.
    #[cfg(feature = "persistence")]
    pub(crate) fn values(&self) -> std::borrow::Cow<'_, [(DatabaseKeyIndex, u64)]> {
        if self.items.is_empty() {
            return std::borrow::Cow::Borrowed(&self.values);
        }
        std::borrow::Cow::Owned(self.flat().map(|flat| flat.values).unwrap_or_default())
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keys(&self) -> std::vec::IntoIter<DatabaseKeyIndex> {
        let Flat { values, native } = self.flat().unwrap_or(Flat {
            values: Vec::new(),
            native: Vec::new(),
        });
        native
            .into_iter()
            .chain(values.into_iter().map(|(key, _)| key))
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// Value comparisons validate the scalar dependencies; only the captured
    /// function order can define the contributor walk. Put its validation keys
    /// before its queries, then retain the remaining value edges for future
    /// revisions. Tracked structs held by the result remain fingerprint checks.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn contributor_edges(
        &self,
        zalsa: &crate::zalsa::Zalsa<Db>,
    ) -> Option<Box<[crate::zalsa_local::QueryEdge]>> {
        use crate::zalsa_local::QueryEdge;
        let mut edges = crate::hash::FxIndexSet::default();
        edges.extend(self.native_keys().iter().copied().map(QueryEdge::input));
        edges.extend(self.contributors.as_ref()?.edges().iter().copied());
        edges.extend(self.values().iter().filter_map(|&(key, _)| {
            let ingredient = zalsa.ingredient_at(key.ingredient_index());
            (!ingredient.is_tracked_struct()).then_some(QueryEdge::input(key))
        }));
        Some(edges.into_iter().collect())
    }

    /// Native identities, payloads and fields without codecs remain local.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_persistable(&self) -> bool {
        let local = !self.native_keys().is_empty()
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
impl<Db: crate::Database> FromIterator<(DatabaseKeyIndex, u64)> for Read<Db> {
    fn from_iter<T: IntoIterator<Item = (DatabaseKeyIndex, u64)>>(iter: T) -> Self {
        Self {
            items: Vec::new(),
            values: iter.into_iter().collect(),
            own_native: Vec::new(),
            bypassed: None,
            #[cfg(feature = "accumulator")]
            contributors: None,
            #[cfg(feature = "accumulator")]
            contribution_snapshot: None,
            outputs: None,
            _db: std::marker::PhantomData,
        }
    }
}

/// One kept result of a key: as it is saved, as it is read, or both. A restore has the bytes and decodes nothing until the key is looked at, and a save writes the bytes
/// it has, so that what did not change is the state's still and costs neither.
pub(crate) struct Kept<Db: crate::Database, M> {
    /// What it read and its memo, once looked at or computed.
    pub(crate) held: Option<(Read<Db>, M)>,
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
) -> Option<Vec<crate::Id<crate::table::column::Many>>> {
    let before = WRITTEN.with(|written| written.borrow_mut().replace(Vec::new()));
    let mut bytes = Vec::new();
    let said = serialize(&mut rmp_serde::Serializer::new(&mut bytes)).ok();
    let found = WRITTEN.with(|written| std::mem::replace(&mut *written.borrow_mut(), before));
    said.and(found).map(|mut found| {
        found.sort_unstable_by_key(|id| id.as_bits());
        found.dedup();
        // What a value writes of a handle is its id: made by the one storage of the process, which no page is missing from.
        found.into_iter().map(crate::Id::of_kind).collect()
    })
}
