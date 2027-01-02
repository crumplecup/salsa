#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
mod exclusive;

#[doc(hidden)]
#[cfg(feature = "persistence")]
pub use exclusive::ExclusiveMemo;
#[cfg(feature = "persistence")]
pub(crate) use exclusive::Inspected;
#[cfg(feature = "persistence")]
pub use exclusive::MemoMutation;
#[cfg(feature = "persistence")]
pub use exclusive::MemoReader;
#[cfg(feature = "persistence")]
pub use exclusive::OwnMemo;
#[cfg(feature = "persistence")]
pub use exclusive::SlotsStable;
#[cfg(feature = "persistence")]
pub use exclusive::TrackedFieldMutation;
#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
pub use exclusive::{ExclusiveMemos, IngredientInspection, MemoInspection};
#[cfg(feature = "persistence")]
pub(crate) use exclusive::{MemoReclamation, OwnReclamation};
#[cfg(feature = "persistence")]
pub(crate) use exclusive::{MemoSlotSet, OwnedFields, OwnedSlots};

use std::any::{Any, TypeId};
use std::panic::RefUnwindSafe;

#[cfg(feature = "persistence")]
use rustc_hash::FxHashMap;

use crate::Cancelled;
#[cfg(feature = "persistence")]
use crate::DatabaseKeyIndex;
#[cfg(feature = "persistence")]
use crate::hash::FxHashSet;
use crate::ingredient::{Ingredient, Jar};
use crate::plumbing::SalsaStructInDb;
use crate::runtime::Runtime;
use crate::storage_layout::Jars;
use crate::table::Table;
use crate::table::column::SlotGuard;
use crate::zalsa_local::ZalsaLocal;
use crate::{Database, Durability, Id, Revision};

/// Internal plumbing trait.
///
/// [`ZalsaDatabase`] is created automatically when [`#[salsa::db]`](`crate::db`)
/// is attached to a database struct. it Contains methods that give access
/// to the internal data from the `storage` field.
///
/// It is implemented for every [`HasStorage`](crate::storage::HasStorage), which the [`#[salsa::db]`](`crate::db`) macro implements
/// for your database: do not implement this yourself.
pub trait ZalsaDatabase: Any + Sized + crate::storage_layout::HasJars {
    /// Plumbing method: Access the internal salsa methods.
    #[doc(hidden)]
    fn zalsa(&self) -> &Zalsa<Self>;

    /// Plumbing method: the cancellation token of this database handle, which is what says of the handle that it is this one.
    #[doc(hidden)]
    fn cancellation(&self) -> &crate::zalsa_local::CancellationToken
    where
        Self: Database;

    /// Plumbing method: Access the internal salsa methods for mutating the database.
    ///
    /// **WARNING:** Triggers cancellation to other database handles.
    /// This can lead to deadlock, which the token rules out: it is held only outside every query.
    #[doc(hidden)]
    fn zalsa_mut(&mut self, outside: &mut crate::Outside<Self>) -> &mut Zalsa<Self>;

    /// Exclusive access for metadata inspection, without changing query state.
    /// Implementations may avoid cancellation when this is the only handle.
    /// Callers must not execute queries or mutate memo values through this access.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn zalsa_mut_for_inspection(&mut self, outside: &mut crate::Outside<Self>) -> &mut Zalsa<Self> {
        self.zalsa_mut(outside)
    }

    /// Publish a successfully restored replacement and discard local allocation caches.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn zalsa_commit_restore(
        &mut self,
        outside: &mut crate::Outside<Self>,
        staged: Sealed<Zalsa<Self>>,
    );

    /// What this handle of the database keeps of its thread's state between sessions.
    #[doc(hidden)]
    fn parked(&self) -> &crate::zalsa_local::Parked<Self>;
}

/// What each ingredient has pending of what its memos read, for a layer that is being taken.
#[cfg(feature = "persistence")]
type PendingReads<Db> = Vec<(
    IngredientIndex<crate::zalsa::Function>,
    Vec<(Id, crate::variants::Read<Db>)>,
)>;

/// Nonce type representing the underlying database storage.
#[cfg(feature = "persistence")]
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StorageNonce;

// Generator for storage nonces.
#[cfg(feature = "persistence")]
static NONCE: crate::nonce::NonceGenerator<StorageNonce> = crate::nonce::NonceGenerator::new();

/// What an [`IngredientIndex`] says of the ingredient it names.
///
/// Sealed: [`AnyKind`] says nothing, and the others are what the registrant of that kind of ingredient (and a cold check of a number from
/// outside) can say.
#[doc(hidden)]
pub trait Kind: kind::Sealed {}

mod kind {
    pub trait Sealed {}
}

/// An index that says nothing of the kind of its ingredient: every index can be forgotten to this.
#[doc(hidden)]
pub struct AnyKind;

/// An index of a function (a tracked function's ingredient): what a cycle head or a lock owner is of.
#[doc(hidden)]
pub struct Function;

impl kind::Sealed for AnyKind {}
impl kind::Sealed for Function {}
impl Kind for AnyKind {}
impl Kind for Function {}

/// An ingredient index identifies a particular [`Ingredient`] in the database.
///
/// The database contains a number of jars, and each jar contains a number of ingredients.
/// Each ingredient is given a unique index as the database is being created.
///
/// `K` says what is known of the kind of the ingredient. It is [`AnyKind`] unless the index was made by the registrant of that kind, or
/// checked once, so code that holds an `IngredientIndex<Function>` does not check that it names a function. The type is the four bytes
/// that it was: `K` is not stored.
pub struct IngredientIndex<K = AnyKind>(u32, std::marker::PhantomData<fn() -> K>);

impl<K> Clone for IngredientIndex<K> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for IngredientIndex<K> {}

impl<K> PartialEq for IngredientIndex<K> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<K> Eq for IngredientIndex<K> {}

impl<K> PartialOrd for IngredientIndex<K> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<K> Ord for IngredientIndex<K> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl<K> std::hash::Hash for IngredientIndex<K> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<K> std::fmt::Debug for IngredientIndex<K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("IngredientIndex").field(&self.0).finish()
    }
}

/// A typed index is saved as the number it is. It is not read back as a typed one: what is read is an [`AnyKind`], and a kind is said of it
/// by a check, once.
#[cfg(feature = "persistence")]
impl<K> serde::Serialize for IngredientIndex<K> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

#[cfg(feature = "persistence")]
impl<'de> serde::Deserialize<'de> for IngredientIndex<AnyKind> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self(
            u32::deserialize(deserializer)?,
            std::marker::PhantomData,
        ))
    }
}

/// The maximum supported ingredient index. This reserves one bit for an optional tag.
const MAX_INGREDIENT_INDEX: u32 = 0x7FFF_FFFF;

impl<K: Kind> IngredientIndex<K> {
    /// Convert the ingredient index back into a `u32`.
    pub(crate) const fn as_u32(self) -> u32 {
        self.0
    }

    /// Forgets the kind: free, and the way back is a check.
    #[inline(always)]
    pub(crate) const fn erase(self) -> IngredientIndex {
        IngredientIndex(self.0, std::marker::PhantomData)
    }

    /// Returns the value of the tag bit.
    pub(crate) const fn tag(self) -> bool {
        self.0 & !MAX_INGREDIENT_INDEX != 0
    }
}

impl IngredientIndex<Function> {
    /// The index of the function ingredient that is being made with `index`.
    ///
    /// This says what the caller knows and no check can: the one caller is the constructor of the function ingredient
    /// (`function::IngredientImpl::new`), the only place an ingredient is made that is a function. The registry then checks that the
    /// ingredient has the index it was given (`insert_jar`), so the two together are the proof.
    pub(crate) const fn of_function_made_with(index: IngredientIndex) -> Self {
        Self(index.0, std::marker::PhantomData)
    }

    #[cfg(feature = "persistence")]
    /// The index of the function ingredient that the directory of a storage says is one: the ingredient said so itself when the storage was
    /// made (`Ingredient::class`), and the directory is by index.
    pub(crate) const fn of_function_said_by_directory(index: IngredientIndex) -> Self {
        Self(index.0, std::marker::PhantomData)
    }

    /// The index of the function ingredient that is at a slot that a function query said of itself (`Inputs::slot`): the one caller is a
    /// cycle head, which is made only from such a slot.
    pub(crate) const fn of_function_slot(index: IngredientIndex) -> Self {
        Self(index.0, std::marker::PhantomData)
    }
}

impl IngredientIndex {
    /// The maximum supported ingredient index.
    ///
    /// This reserves one bit for an optional tag.
    pub(crate) const MAX_INDEX: u32 = MAX_INGREDIENT_INDEX;

    /// Create an ingredient index from a `u32` that a test knows to be one.
    #[cfg(test)]
    pub(crate) const fn new(v: u32) -> Self {
        assert!(v <= Self::MAX_INDEX);
        Self(v, std::marker::PhantomData)
    }

    /// The index that a number from outside (a saved state, a key read back) is, if it is within what an index can be: the one check of the
    /// number, which is made here and not by whoever holds it afterwards. Whether the storage has an ingredient at it is
    /// [`Zalsa::admit_ingredient`]'s.
    #[cfg(feature = "persistence")]
    pub(crate) const fn admit(v: u32) -> Option<Self> {
        if v <= Self::MAX_INDEX {
            Some(Self(v, std::marker::PhantomData))
        } else {
            None
        }
    }

    /// The index that was stored as a `u32` (in a cache, or packed in an origin or an edge): every bit pattern is taken to the capacity of the
    /// type, which a stored index was made within, so nothing is asserted and nothing is trusted.
    #[inline(always)]
    pub(crate) const fn from_stored(v: u32) -> Self {
        Self(v & Self::MAX_INDEX, std::marker::PhantomData)
    }

    /// The index that was stored as the `u32` of [`Self::as_u32`], with the tag bit it had: the way back for an index that is kept whole
    /// (an edge, whose kind is its tag). Every bit pattern is an index and a tag, so nothing is asserted.
    #[inline(always)]
    pub(crate) const fn from_stored_tagged(v: u32) -> Self {
        Self(v, std::marker::PhantomData)
    }

    /// The index at a place of the layout of a database: its macro computes the place from the jars it names, as a constant.
    #[doc(hidden)]
    #[inline(always)]
    pub const fn at(place: u32) -> Self {
        Self::from_stored(place)
    }

    pub fn successor(self, index: usize) -> Self {
        IngredientIndex(self.0 + 1 + index as u32, std::marker::PhantomData)
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(crate) fn at_offset(self, offset: usize) -> Self {
        IngredientIndex(self.0 + offset as u32, std::marker::PhantomData)
    }

    /// Returns a new `IngredientIndex` with the tag bit set to the provided value.
    pub(crate) const fn with_tag(mut self, tag: bool) -> IngredientIndex {
        self.0 &= Self::MAX_INDEX;
        self.0 |= (tag as u32) << 31;
        self
    }
}

/// The ingredients of a storage and the runtime whose table they keep pointers into.
///
/// Interned values, tracked structs and the pages' memo types are all reached through pointers that an
/// ingredient holds into the table, which stay valid for as long as the two are together. They are one
/// value so that nothing can move one without the other, as a restore does when it replaces what a
/// database holds: a field added to [`Zalsa`] cannot be forgotten in the swap, because this is what is
/// swapped.
///
/// The ingredients are declared first, so that they are dropped first, before the table that they point into.
///
/// What a restore replaces is here too, which the table's contents are the data of: whose they are, what is
/// known of them, and which values were spilled from them.
pub(crate) struct Store<Db: crate::storage_layout::HasJars> {
    ingredients_vec: <Db as crate::storage_layout::HasJars>::Jars,

    /// The runtime for this particular salsa database handle.
    /// Each handle gets its own runtime, but the runtimes have shared state between them.
    runtime: Runtime,

    /// What the memos hold their lists in (see `wishing_tree`), for as long as the storage is: the borrow of this is what a
    /// [`Reading`](crate::reading::Reading) is, so that it can be taken beside a mutable borrow of the table, which is another field.
    pub(crate) pools: crate::reading::Pools<Db>,

    /// Storages are told apart by it: by the memos and free slots that restoration can move between them with `persistence`. (A
    /// [`Detached`](crate::Detached) handle does not use it: it names its storage by the type of its database.)
    #[cfg(feature = "persistence")]
    nonce: crate::nonce::Nonce<StorageNonce>,

    /// Strong ownership of all tables referenced by this runtime. The global
    /// registry holds only weak entries, so discarded restores release their data.
    #[cfg(feature = "persistence")]
    pub(crate) restored_dependency_sets: Vec<std::sync::Arc<crate::flatten::RestoredSet>>,

    #[cfg(feature = "persistence")]
    pub(crate) owner_index: std::sync::Arc<crate::ownership::OwnerIndex>,

    /// The memos that decoding installed, whose inputs are not checked yet.
    #[cfg(feature = "persistence")]
    decoded_memos: Vec<DecodedMemo>,
}

/// The "plumbing interface" to the Salsa database. Stores all the ingredients and other data.
///
/// **NOT SEMVER STABLE.**
/// The current revision of the storage that made it, which only [`Zalsa::current_revision_of_storage`] can.
#[derive(Clone, Copy)]
pub struct CurrentRevision(Revision);

impl CurrentRevision {
    #[inline]
    pub fn revision(self) -> Revision {
        self.0
    }
}

/// What decoding one ingredient may use of its storage: the guarantees of the decode, each a piece of the storage that the decode
/// holds and nothing else of it.
///
/// The ingredient being decoded is not here: it is held exclusively beside this by [`Zalsa::decode_ingredient`]. The other ingredients
/// are not here either: what a memo says of the input it reads is checked against that input once the decode is over and the hold is
/// let go (see [`Zalsa::check_decoded_memos`]). The rest of the storage is not here at all, so decoding cannot reach it.
#[doc(hidden)]
#[cfg(feature = "persistence")]
pub struct Decoding<'z, Db: crate::Database> {
    table: &'z mut Table,
    /// What a decode counts: the edges that the memos it installs were given.
    counts: &'z mut crate::statistics::Exclusive,
    restored_dependency_sets: &'z mut Vec<std::sync::Arc<crate::flatten::RestoredSet>>,
    owner_index: &'z std::sync::Arc<crate::ownership::OwnerIndex>,
    decoded_memos: &'z mut Vec<DecodedMemo>,
    /// What lets what the memos it installs hold in the pools be read.
    reading: crate::reading::Reading<'z, Db>,
    /// What the restore of the state that this is a decode of runs under.
    frame: crate::restore::Frame,
}

/// A storage that a restore writes into: the staged one, which it owns, or the live one, which it borrows.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub trait Restorable {
    /// The database the storage is of.
    #[doc(hidden)]
    type Db: Database;

    #[doc(hidden)]
    fn zalsa_mut(&mut self) -> &mut Zalsa<Self::Db>;
}

#[cfg(feature = "persistence")]
impl<Db: Database> Restorable for Zalsa<Db> {
    type Db = Db;

    fn zalsa_mut(&mut self) -> &mut Zalsa<Db> {
        self
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> Restorable for &mut Zalsa<Db> {
    type Db = Db;

    fn zalsa_mut(&mut self) -> &mut Zalsa<Db> {
        self
    }
}

/// A storage that every segment of a state has been decoded into, and that nothing else has been done to: the runtime's state is not in it, and
/// the pins that its values hold are not taken. Each door of a restore makes one where it knows that its state is over, and gives it to
/// [`Self::seal`], which is the one place that finishes a restore (see `Sealed`).
///
/// **NOT SEMVER STABLE.**
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[must_use = "a decoded storage is sealed, or the restore is not finished"]
pub struct Decoded<Z>(Z);

#[cfg(feature = "persistence")]
impl<Z> Decoded<Z> {
    /// The storage whose state the caller has decoded to its end.
    pub(crate) fn of(restored: Z) -> Self {
        Self(restored)
    }
}

#[cfg(feature = "persistence")]
impl<Z: Restorable> Decoded<Z> {
    /// Finishes the restore, in the one order it is finished in: the runtime's state the file had (what the revisions are), then the pins that
    /// the restored values hold (each names a slot that is restored now), then what each ingredient says of itself (it holds what the state
    /// holds, so the next save finds it unchanged). Gives the runtime's state in exchange for the right to be committed, and for what the
    /// restore found out, which is the caller's to keep: the floors above this one are not known, so what this floor learned is passed up.
    pub(crate) fn seal(mut self, mut runtime: crate::runtime::Runtime) -> (Sealed<Z>, Restoration) {
        let zalsa = self.0.zalsa_mut();
        let saved_at = runtime.current_revision();
        zalsa.runtime_mut().deserialize_from(&mut runtime);
        let pins = zalsa.restore_pins();
        for ingredient in zalsa.ingredients() {
            ingredient.mark_restored();
        }
        let sets = zalsa.store.restored_dependency_sets.len();
        (
            Sealed(self.0),
            Restoration {
                saved_at,
                pins,
                sets,
            },
        )
    }
}

/// What a restore finished with, and the proof that there was one: the storage was restored from a state saved at [`Self::saved_at`], every segment
/// of it is decoded, the runtime's state is installed, and the pins are taken. Made only by [`Decoded::seal`], so whoever holds one is holding
/// a restore that was finished, and need not look at the storage to find out. Given by every way to restore, for the code above that builds on it.
///
/// **NOT SEMVER STABLE** in what it says; that it is given is not.
#[cfg(feature = "persistence")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Restoration {
    saved_at: Revision,
    pins: usize,
    sets: usize,
}

#[cfg(feature = "persistence")]
impl Restoration {
    /// The revision that the state was saved at, which is the revision the storage is at now.
    pub const fn saved_at(&self) -> Revision {
        self.saved_at
    }

    /// How many pins the restored values hold on the slots that they name, which are taken.
    pub const fn pins_taken(&self) -> usize {
        self.pins
    }

    /// How many sets of dependencies the restored memos share: the storage's own, all of which came from this state.
    pub const fn sets_restored(&self) -> usize {
        self.sets
    }
}

/// A storage whose restore is finished: only a [`Decoded`] storage is sealed, and only by [`Decoded::seal`]. It is what
/// [`Zalsa::commit_restore`] takes, so a storage that was decoded and not finished (no pins, no revisions) cannot replace one.
///
/// **NOT SEMVER STABLE.**
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[must_use = "a sealed storage is committed, or the restore is not published"]
pub struct Sealed<Z>(Z);

/// A memo that was installed, whose input is still to be checked against the ingredient it names.
#[cfg(feature = "persistence")]
pub(crate) struct DecodedMemo {
    query: IngredientIndex,
    input: IngredientIndex,
    id: Id,
}

#[cfg(feature = "persistence")]
impl<'z, Db: Database> Decoding<'z, Db> {
    /// What the restore of the state that this is a decode of runs under.
    pub(crate) const fn frame(&self) -> crate::restore::Frame {
        self.frame
    }

    /// What lets what the memos it installs hold in the pools be read.
    pub(crate) const fn reading(&self) -> crate::reading::Reading<'z, Db> {
        self.reading
    }

    pub(crate) fn table_mut(&mut self) -> &mut Table {
        self.table
    }

    pub(crate) fn restored_dependency_sets(
        &mut self,
    ) -> &mut Vec<std::sync::Arc<crate::flatten::RestoredSet>> {
        self.restored_dependency_sets
    }

    /// Install a decoded memo of `ingredient`, the one that is held. Validate both the serialized input mapping and the slot generation
    /// before publication; what the input ingredient says of the slot is checked when the decode ends.
    pub(crate) fn restore_memo<C: crate::function::Inputs<DbView = Db>>(
        &mut self,
        ingredient: &mut crate::function::IngredientImpl<C>,
        input: u32,
        id: Id,
        memo: crate::table::memo::Slotted<'z, crate::function::Memo<C>>,
    ) -> Result<(), crate::RestoreStateError> {
        use crate::ingredient::Ingredient;

        let query = ingredient.ingredient_index();
        let invalid_key = || crate::RestoreStateError::InvalidMemoKey {
            query: query.as_u32(),
            input,
            key: id,
        };
        let input = IngredientIndex::admit(input).ok_or_else(invalid_key)?;
        // The key of a memo is of an input that is not the query itself.
        let Some((slot, owner, columns)) = self.table.initialized_owner(id) else {
            return Err(invalid_key());
        };
        if input == query || owner != input || columns.query_at(query).is_none() {
            return Err(invalid_key());
        }
        #[cfg(feature = "statistics")]
        let edges_given = memo.edges_of_its_own(self.reading);
        memo.attach_restored_ownership(
            self.owner_index,
            DatabaseKeyIndex::new(query, id),
            self.reading,
        );
        let (_, mut guard) = self.table.ingredient_and_guard_mut(slot);
        use crate::table::memo::HasColumn;
        let pools = self.reading.pools();
        let column = ingredient.column_mut();
        // What was in the slot is given back whole, and what the pool has no room for is given back and said.
        let displaced = column
            .replace(&mut guard, memo.into_box())
            .map_err(|memo| {
                drop(crate::table::memo::Slotted::taken(memo, pools));
                crate::RestoreStateError::PoolFull
            })?;
        if let Some(old) = displaced.and_then(|dead| column.reclaim(dead)) {
            drop(crate::table::memo::Slotted::taken(old, pools));
        }
        #[cfg(feature = "statistics")]
        self.counts.note_edges_expanded(edges_given);
        self.decoded_memos.push(DecodedMemo { query, input, id });
        Ok(())
    }
}

pub struct Zalsa<Db: crate::storage_layout::HasJars> {
    /// What each ingredient is, said once when the storage was made: the same for as long as the storage is, so it is not in the
    /// [`Store`] that a restore swaps.
    directory: crate::leaf::Directory,

    /// Registered accumulator types can emit values on a later execution even
    /// when every currently cached query has an empty accumulator map.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    has_accumulators: bool,

    /// The revision a memo layer began recording in.
    #[cfg(feature = "persistence")]
    layer_started: Revision,
    /// Whether a layer is being recorded (see [`Self::record_memo_layer`]).
    #[cfg(feature = "persistence")]
    layer_recording: bool,
    /// The layers that are held outside this storage: what each holds is a root of a collection, and it is said while it is held. A layer
    /// that is dropped is not here for long: its entry is dead, and is removed the next time a layer is registered.
    #[cfg(feature = "persistence")]
    held_layers: Vec<std::sync::Weak<std::sync::Mutex<LayerBody<Db>>>>,

    /// The ingredients and the table that they keep pointers into, which only move together.
    pub(crate) store: Store<Db>,

    /// Counts the times that the database was reached by mutable access: a new revision, or the proof that
    /// nothing else is using it. What a handle keeps for a stretch in which nothing can have been freed
    /// (see [`crate::zalsa_local::Scratch`]) is of one count.
    scratch_epoch: u64,

    /// Where the events of this storage go: absent in the storage that a restore stages, which is never a database's.
    events: Option<<Db as crate::storage_layout::HasJars>::Events>,

    /// Where this database spills the values of its memos: a read of one is given it.
    #[cfg(feature = "persistence")]
    spill: <Db as crate::storage_layout::HasJars>::Spill,

    #[cfg(feature = "persistence")]
    pub(crate) ownership_resolvers: crate::ownership::Resolvers<Db>,

    /// What says a number for what a key of each kind holds now (see `PersistenceExt::describe_keys`).
    #[cfg(feature = "persistence")]
    pub(crate) describers: crate::keyed::Describers<Db>,

    /// How the saves of this storage write: the host's choice, which a restore that replaces the state does not replace, and which only
    /// the exclusive access to the storage changes.
    #[cfg(feature = "persistence")]
    save_shape: crate::save_shape::SaveShape,

    /// What the host said about what the LRUs keep: the host's choice, which a restore does not replace, changed only with the exclusive
    /// access to the storage.
    limits: crate::function::Limits,

    /// The queries whose value has a saved fingerprint, with the query that is the fingerprint: a
    /// memo that read the first is saved as depending on the second instead of on everything the
    /// first read (see `flatten::cutoff_edge`).
    #[cfg(feature = "persistence")]
    cutoffs: Vec<(IngredientIndex, IngredientIndex)>,

    /// What a save has worked out of the dependencies of the memos so far, kept from one ingredient
    /// to the next while the save lasts (see `flatten`), and dropped when the next save begins.
    #[cfg(feature = "persistence")]
    save_flattener: std::sync::Mutex<Option<crate::flatten::EdgeFlattener>>,

    /// How the state this database was restored from cut each ingredient into chunks, by ingredient
    /// index, for the save that follows (see `chunks`).
    #[cfg(feature = "persistence")]
    chunk_plan: crate::hash::FxHashMap<u32, std::sync::Arc<Vec<crate::chunks::PlannedChunk>>>,
}

/// All fields on Zalsa are locked behind [`Mutex`]es and [`RwLock`]s and cannot enter
/// inconsistent states. The contents of said fields are largely ID mappings, with the exception
/// of [`Runtime::dependency_graph`]. However, [`Runtime::dependency_graph`] does not
/// invoke any queries and as such there will be no panic from code downstream of Salsa. It can only
/// panic if an assertion inside of Salsa fails.
impl<Db: Database> RefUnwindSafe for Zalsa<Db> {}

impl<Db: Database> Zalsa<Db> {
    /// The ingredient at `index`, as a handle that dispatches on what it is: an index that is not of this database is one with no ingredient.
    #[inline]
    pub(crate) fn ingredient_at<K: Kind>(
        &self,
        index: IngredientIndex<K>,
    ) -> crate::ingredient_at::IngredientAt<'_, Db> {
        crate::ingredient_at::IngredientAt::new(self, index.erase())
    }

    #[cfg(feature = "persistence")]
    /// The index of the ingredient that owns the page of the key of an edge: the ingredient the edge names says, for the kind of key it has (see
    /// [`Ingredient::owner_of_key`](crate::ingredient::Ingredient::owner_of_key)).
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn owner_index_of_key(&self, key: crate::DatabaseKeyIndex) -> IngredientIndex {
        self.ingredient_at(key.ingredient_index())
            .owner_of_key(key.key_index())
    }

    /// The ingredient that owns the page of the key of an edge.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn owner_of_key(
        &self,
        key: crate::DatabaseKeyIndex,
    ) -> crate::ingredient_at::IngredientAt<'_, Db> {
        self.ingredient_at(self.owner_index_of_key(key))
    }

    /// The function ingredient at `index`: the indices of cycle heads and of lock owners are of function ingredients, as they are made from the
    /// key of a memo, which only a function has.
    #[inline]
    pub(crate) fn ingredient_at_function(
        &self,
        index: IngredientIndex<Function>,
    ) -> crate::ingredient_at::IngredientAt<'_, Db> {
        self.ingredient_at(index.erase())
    }

    pub(crate) fn new(
        events: <Db as crate::storage_layout::HasJars>::Events,
        spill: <Db as crate::storage_layout::HasJars>::Spill,
    ) -> Self {
        Self::with_events(Some(events), spill, true)
    }

    fn with_events(
        events: Option<<Db as crate::storage_layout::HasJars>::Events>,
        spill: <Db as crate::storage_layout::HasJars>::Spill,
        claim: bool,
    ) -> Self {
        Self::with_jars(events, spill, claim, <Db::Jars as Jars<Db>>::build())
    }

    fn with_jars(
        events: Option<<Db as crate::storage_layout::HasJars>::Events>,
        spill: <Db as crate::storage_layout::HasJars>::Spill,
        claim: bool,
        jars: Db::Jars,
    ) -> Self {
        if claim {
            crate::database::claim_the_process::<Db>();
        }
        #[cfg(not(feature = "persistence"))]
        let _ = spill;
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        let has_accumulators = {
            let mut any = false;
            jars.visit_each(&mut IsAccumulator, &mut |is| any |= is);
            any
        };

        let directory = crate::leaf::Directory::of::<Db>(&jars);

        Self {
            directory,
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            has_accumulators,
            store: Store {
                ingredients_vec: jars,
                runtime: Runtime::default(),
                pools: crate::reading::Pools::default(),
                #[cfg(feature = "persistence")]
                nonce: NONCE.nonce(),
                #[cfg(feature = "persistence")]
                restored_dependency_sets: Vec::new(),
                #[cfg(feature = "persistence")]
                owner_index: Default::default(),
                #[cfg(feature = "persistence")]
                decoded_memos: Vec::new(),
            },
            scratch_epoch: 0,
            #[cfg(feature = "persistence")]
            layer_started: Revision::start(),
            #[cfg(feature = "persistence")]
            layer_recording: false,
            #[cfg(feature = "persistence")]
            held_layers: Vec::new(),
            events,
            #[cfg(feature = "persistence")]
            spill,
            #[cfg(feature = "persistence")]
            ownership_resolvers: Default::default(),
            #[cfg(feature = "persistence")]
            describers: Default::default(),
            #[cfg(feature = "persistence")]
            cutoffs: Vec::new(),
            limits: Default::default(),
            #[cfg(feature = "persistence")]
            save_shape: Default::default(),
            #[cfg(feature = "persistence")]
            save_flattener: std::sync::Mutex::new(None),
            #[cfg(feature = "persistence")]
            chunk_plan: Default::default(),
        }
    }

    /// Build empty storage with the same ingredient layout and host policies.
    #[cfg(feature = "persistence")]
    pub(crate) fn stage_restore(&self) -> Self {
        let mut staged = Self::with_events(None, self.spill.clone(), false);
        self.store.ingredients_vec.zip_each_mut(
            &mut staged.store.ingredients_vec,
            &mut CopyRestoreConfiguration,
        );
        staged
    }

    /// Replace runtime data only. Host callbacks, resolvers, views,
    /// and cutoffs remain attached to this database.
    #[cfg(feature = "persistence")]
    pub(crate) fn commit_restore(&mut self, Sealed(mut staged): Sealed<Self>) -> Self {
        std::mem::swap(&mut self.store, &mut staged.store);
        // What a handle found in the epoch before is of the state that was replaced: verdicts on its sets, and the scratch of every kind.
        self.scratch_epoch += 1;
        self.layer_started = self.current_revision();
        self.layer_recording = false;
        *self
            .save_flattener
            .get_mut()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.chunk_plan.clear();
        staged
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn nonce(&self) -> crate::nonce::Nonce<StorageNonce> {
        self.store.nonce
    }

    /// In-place restoration can replace slots even when decoding later fails.
    /// Retained layers must never reinstall allocations from before that replacement.
    #[cfg(feature = "persistence")]
    pub(crate) fn invalidate_memo_layers(&mut self) {
        self.store.nonce = NONCE.nonce();
    }

    /// The store that this database spills to: the token for reading a value that was spilled to it.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(crate) fn spill(&self) -> &<Db as crate::storage_layout::HasJars>::Spill {
        &self.spill
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn has_accumulators(&self) -> bool {
        #[cfg(feature = "accumulator")]
        {
            self.has_accumulators
        }
        #[cfg(not(feature = "accumulator"))]
        {
            false
        }
    }

    pub(crate) fn runtime(&self) -> &Runtime {
        &self.store.runtime
    }

    pub(crate) fn runtime_mut(&mut self) -> &mut Runtime {
        &mut self.store.runtime
    }

    /// What says a number for what a key of each kind holds now, to be chosen.
    #[cfg(feature = "persistence")]
    pub(crate) fn describers_mut(&mut self) -> &mut crate::keyed::Describers<Db> {
        &mut self.describers
    }

    /// What the host said about what the LRUs keep, to be chosen.
    pub(crate) fn limits_mut(&mut self) -> &mut crate::function::Limits {
        &mut self.limits
    }

    /// How the saves of this storage write.
    #[cfg(feature = "persistence")]
    pub(crate) const fn save_shape(&self) -> crate::save_shape::SaveShape {
        self.save_shape
    }

    /// How the saves of this storage write, to be chosen.
    #[cfg(feature = "persistence")]
    pub(crate) fn save_shape_mut(&mut self) -> &mut crate::save_shape::SaveShape {
        &mut self.save_shape
    }

    /// The ingredients of the jar `J` to change, and the runtime, as a new revision begins: what a write to an input is made with, and
    /// the revision that it begins, which is the present and which the write is made at.
    #[doc(hidden)]
    pub fn jar_and_runtime_mut<J: Jar<Db>>(
        &mut self,
    ) -> (&mut J::Ingredients, &mut Runtime, CurrentRevision)
    where
        Db: Database + StoresJar<J>,
    {
        let begun = CurrentRevision(self.new_revision());
        let store = &mut self.store;
        (
            <Db as StoresJar<J>>::jar_in_mut(&mut store.ingredients_vec),
            &mut store.runtime,
            begun,
        )
    }

    /// The ingredients of the jar `J` to change.
    #[doc(hidden)]
    pub fn jar_mut<J: Jar<Db>>(&mut self) -> &mut J::Ingredients
    where
        Db: Database + StoresJar<J>,
    {
        <Db as StoresJar<J>>::jar_in_mut(&mut self.store.ingredients_vec)
    }

    /// The first ingredient of the jar `J` to change, and the parts of the storage that decoding what it holds is given, as the decode of
    /// an ingredient has them: for the tests of how a slot is restored.
    #[cfg(all(test, feature = "persistence", feature = "macros", not(shuttle)))]
    pub(crate) fn decoding_of_jar<J: Jar<Db>>(
        &mut self,
        frame: crate::restore::Frame,
    ) -> (
        &mut <J::Ingredients as crate::storage_layout::Headed<Db>>::Head,
        Decoding<'_, Db>,
    )
    where
        Db: Database + StoresJar<J>,
        J::Ingredients: crate::storage_layout::Headed<Db>,
    {
        let store = &mut self.store;
        let (table, counts) = store.runtime.table_and_counts_mut();
        let decoding = Decoding {
            table,
            counts,
            restored_dependency_sets: &mut store.restored_dependency_sets,
            owner_index: &store.owner_index,
            decoded_memos: &mut store.decoded_memos,
            reading: store.pools.reading(),
            frame,
        };
        (
            crate::storage_layout::Headed::head_mut(<Db as StoresJar<J>>::jar_in_mut(
                &mut store.ingredients_vec,
            )),
            decoding,
        )
    }

    /// Returns the [`Table`] used to store the value of salsa structs
    #[inline]
    pub fn table(&self) -> &Table {
        self.store.runtime.table()
    }

    /// Returns a mutable reference to the [`Table`] used to store the value of salsa structs
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn table_mut(&mut self) -> &mut Table {
        self.store.runtime.table_mut()
    }

    /// The guard of the slot of a struct that the caller knows is live: it holds a handle of it for `'db` (a tracked struct is
    /// deleted only when the database is borrowed mutably), or it is the query that is running for it. This is the one way to take
    /// the slot of a struct that can be gone without asking whether it is.
    #[cfg_attr(feature = "persistence", inline(never))]
    pub(crate) fn guard_of_live<T: crate::salsa_struct::InDb<Db>>(
        &self,
        tag: Id<T::Shape>,
    ) -> SlotGuard<'_, T::Shape> {
        T::guard(self, tag)
    }

    /// [`Self::guard_if_of`], for a struct whose slots are in the pages that its ingredient owns.
    #[inline]
    pub fn owned_guard_if_of<T: crate::table::Slot>(
        &self,
        id: Id,
    ) -> Option<SlotGuard<'_, crate::table::column::One<T>>> {
        self.table().owned_guard_if_of::<T>(id)
    }

    /// Whether `id` is an initialized slot of the kind `T` in this storage, which is what a handle that was made elsewhere may not be.
    #[inline]
    pub fn names_a<T: SalsaStructInDb>(&self, id: Id) -> bool {
        self.table()
            .initialized_slot_type(id)
            .is_some_and(|slot| T::is_slot_type_at(id.arm(), slot))
    }

    /// `id` as the tag of a slot of the struct `T`, if it is an initialized slot of that kind in this storage: the page that holds it
    /// is of the struct's slot type, which is what its shape says.
    #[inline]
    pub fn tag_if_a<T: SalsaStructInDb>(&self, id: Id) -> Option<Id<T::Shape>> {
        self.names_a::<T>(id).then(|| id.of_kind())
    }

    #[cfg(feature = "persistence")]
    /// The function at `index`, if the ingredient there said it was one.
    pub(crate) fn function_at(&self, index: IngredientIndex) -> Option<IngredientIndex<Function>> {
        self.directory.function_at(index)
    }

    #[cfg(feature = "persistence")]
    /// The functions of this storage, as the typed indices that they said they were.
    pub(crate) fn functions(&self) -> impl Iterator<Item = IngredientIndex<Function>> + '_ {
        self.directory.functions()
    }

    /// What the dependencies on the ingredient at `index` are: said by the ingredient when the storage was made, and
    /// [`Class::Absent`](crate::leaf::Class::Absent) if this storage has none there.
    #[doc(hidden)]
    #[inline]
    pub fn class_of(&self, index: IngredientIndex) -> crate::leaf::Class {
        self.directory.class_of(index)
    }

    /// Whether this storage has an ingredient with this index: an index that came from a saved state is only as good as the state.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn has_ingredient(&self, index: IngredientIndex) -> bool {
        <Db::Jars as Jars<Db>>::admit(index).is_some()
    }

    /// Whether `key` is of a tracked struct: a field of one, or a query whose argument is one, as the owner of the page of its key says. That
    /// is a question about the key and not about what it is read as: whether it is a field is [`Self::class_of`]'s. A key that is no slot (a
    /// keyed dependency) is of no struct: its ingredient is its own owner, and no struct.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn key_is_of_tracked_struct(&self, key: crate::DatabaseKeyIndex) -> bool {
        self.owner_of_key(key).is_tracked_struct()
    }

    /// The ingredients that own pages of the table (inputs, interned and tracked structs) with the columns of the queries that have memos
    /// in their slots: what a scan of a query's keys goes over.
    #[cfg(feature = "persistence")]
    pub(crate) fn struct_owners(
        &self,
    ) -> Vec<(IngredientIndex, &crate::table::column::StructColumns)> {
        let mut owners = Vec::new();
        self.store
            .ingredients_vec
            .visit_each(&mut StructOwner, &mut |owner| owners.extend(owner));
        owners
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn memo_key_input(&self, key: DatabaseKeyIndex) -> Option<IngredientIndex> {
        let (_, input, columns) = self.table().initialized_owner(key.key_index())?;
        columns.query_at(key.ingredient_index()).map(|_| input)
    }

    /// The query whose value is the saved fingerprint of the value of `query`, if there is one.
    /// Cutoffs are registered only with `persistence`.
    #[cfg(feature = "persistence")]
    pub(crate) fn cutoff_of(&self, query: IngredientIndex) -> Option<IngredientIndex> {
        #[cfg(not(feature = "persistence"))]
        {
            let _ = query;
            None
        }
        #[cfg(feature = "persistence")]
        self.cutoffs
            .iter()
            .find_map(|(known, fingerprint)| (*known == query).then_some(*fingerprint))
    }

    /// Whether some query's value is saved as the value of `ingredient`: its own walk goes through the
    /// query it fingerprints, so what it reaches is not what every other ingredient's does.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_fingerprint(&self, ingredient: IngredientIndex) -> bool {
        self.cutoffs
            .iter()
            .any(|(_, fingerprint)| *fingerprint == ingredient)
    }

    /// Say how the state this database was restored from cut the ingredients into chunks.
    #[cfg(feature = "persistence")]
    pub(crate) fn set_chunk_plan(&mut self, plan: Vec<(u32, Vec<crate::chunks::PlannedChunk>)>) {
        self.chunk_plan = plan
            .into_iter()
            .map(|(index, chunks)| (index, std::sync::Arc::new(chunks)))
            .collect();
    }

    /// How the last state cut the ingredient `index`, if it is said.
    #[cfg(feature = "persistence")]
    pub(crate) fn chunk_plan_of(
        &self,
        index: IngredientIndex,
    ) -> Option<std::sync::Arc<Vec<crate::chunks::PlannedChunk>>> {
        self.chunk_plan.get(&index.as_u32()).cloned()
    }

    /// Begin a save: what an earlier one worked out is dropped.
    #[cfg(feature = "persistence")]
    pub(crate) fn begin_save(&self) {
        crate::rows::RowsIngredient::table_of(self).forget_decided();
        *self
            .save_flattener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// What a save decided of the things it met (see `rows::known`) is of the save: it is dropped when the guard is. It
    /// is the addresses of things that are remembered, which are the things' for as long as the database is held for the save.
    #[cfg(feature = "persistence")]
    pub(crate) fn save_ends(&self) -> SaveEnds<'_, Db> {
        SaveEnds(self)
    }

    /// The flattener the save in progress shares among the ingredients whose walk does not depend on
    /// which of them it is for, taken (so it is not shared with itself) and to be given back with
    /// [`Self::return_save_flattener`].
    #[cfg(feature = "persistence")]
    pub(crate) fn take_save_flattener(&self) -> crate::flatten::EdgeFlattener {
        self.save_flattener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
            .unwrap_or_default()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn return_save_flattener(&self, flattener: crate::flatten::EdgeFlattener) {
        *self
            .save_flattener
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(flattener);
    }

    /// Say that the value of `fingerprint` stands for the value of `query`.
    #[cfg(feature = "persistence")]
    pub(crate) fn register_cutoff(&mut self, query: IngredientIndex, fingerprint: IngredientIndex) {
        if !self.cutoffs.iter().any(|(known, _)| *known == query) {
            self.cutoffs.push((query, fingerprint));
        }
    }

    /// The ingredients of this storage, as the type the database says.
    #[inline]
    pub fn jars(&self) -> &Db::Jars {
        &self.store.ingredients_vec
    }

    /// The ingredients every database has.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn universal(&self) -> &crate::storage_layout::Universal {
        self.store.ingredients_vec.universal()
    }

    /// Every ingredient of this storage, in the order of their indices.
    /// Takes the pins that the values restored into the ingredients hold: each pinned link that was decoded names a slot, which was restored
    /// by now, and gets one more pin. Run once everything is restored, as that is when every value that holds a pin is known; a state with
    /// none does nothing but look at each ingredient.
    #[cfg(feature = "persistence")]
    pub(crate) fn restore_pins(&self) -> usize {
        let mut taken = 0;
        for ingredient in self.ingredients() {
            for id in ingredient.take_restored_pins() {
                if let Some(index) = self.table().initialized_ingredient_index(id) {
                    self.ingredient_at(index).pin_restored(id);
                    taken += 1;
                }
            }
        }
        taken
    }

    #[cfg(any(test, feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn ingredients(
        &self,
    ) -> impl Iterator<Item = crate::ingredient_at::IngredientAt<'_, Db>> {
        (0..<Db::Jars as Jars<Db>>::COUNT)
            .map(|index| self.ingredient_at(IngredientIndex::from_stored(index)))
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn drain_deferred_memos(&mut self) -> usize {
        let mut drained = 0;
        self.store.ingredients_vec.visit_each_mut(
            &mut DrainDeferredMemos(&mut self.store.pools),
            &mut |count| drained += count,
        );
        drained
    }

    /// Why a query may not go on, if it may not: this handle was asked to stop, or a write is waiting.
    #[inline]
    pub(crate) fn cancellation(&self, zalsa_local: &ZalsaLocal) -> Option<Cancelled> {
        if zalsa_local.should_trigger_local_cancellation() {
            Some(Cancelled::Local)
        } else if self.runtime().load_cancellation_flag() {
            Some(Cancelled::PendingWrite)
        } else {
            None
        }
    }

    /// [`Self::cancellation`] where a query asks for something, which the database is told of.
    #[inline]
    pub(crate) fn check_cancellation(&self, zalsa_local: &ZalsaLocal) -> Option<Cancelled> {
        self.event(|| crate::Event::new(crate::EventKind::WillCheckCancellation));
        self.cancellation(zalsa_local)
    }
}

/// Semver unstable APIs used by the macro expansions
impl<Db: Database> Zalsa<Db> {
    /// The sets that a table installed into this storage, in the order the table has them.
    #[cfg(feature = "persistence")]
    pub(crate) fn sets_of(
        &self,
        saved: crate::flatten::SavedSets,
    ) -> &[std::sync::Arc<crate::flatten::RestoredSet>] {
        self.store
            .restored_dependency_sets
            .get(saved.range())
            .unwrap_or_default()
    }

    /// The restored set that `id` names, if this storage has it: a memo that was restored into this storage refers to sets that it does, and what is
    /// not here is not known, so the answer is that it is not.
    #[cfg(feature = "persistence")]
    pub(crate) fn restored_set(
        &self,
        id: crate::flatten::RestoredSetId,
    ) -> Option<&std::sync::Arc<crate::flatten::RestoredSet>> {
        self.store
            .restored_dependency_sets
            .get(id.number() as usize)
    }

    /// **NOT SEMVER STABLE**
    #[inline]
    pub fn lookup_page_type_id<K: crate::table::column::Shape>(&self, id: Id<K>) -> TypeId {
        self.table().id_struct_type_id(id)
    }

    /// The index that a number from outside is, if this storage has an ingredient at it.
    #[cfg(feature = "persistence")]
    pub(crate) fn admit_ingredient(&self, number: u32) -> Option<IngredientIndex> {
        let index = IngredientIndex::admit(number)?;
        (number < <Db::Jars as Jars<Db>>::COUNT).then_some(index)
    }

    /// Makes the pages that a saved state says it had, in their order, before any slot is written: the owner of each is an ingredient
    /// that owns pages, and makes an empty page of its own slots. A page that this storage already has is the page, if it has the owner
    /// that is said. So the page of every saved slot is there with its owner when the slot is restored, and nothing is made to stand
    /// in for a page that is not there yet.
    #[cfg(feature = "persistence")]
    pub(crate) fn restore_pages(&self, owners: &[u32]) -> Result<(), crate::RestoreStateError> {
        use crate::RestoreStateError;
        if owners.len() > Table::max_pages() {
            return Err(RestoreStateError::TooManyPages {
                count: owners.len(),
            });
        }
        let count = <Db::Jars as Jars<Db>>::COUNT as usize;
        let table = self.table();
        for (page, &owner) in owners.iter().enumerate() {
            let Some(index) = self.admit_ingredient(owner) else {
                return Err(RestoreStateError::InvalidIngredient {
                    index: owner,
                    count,
                });
            };
            if let Some(existing) = table.page_owner(page) {
                if existing != index {
                    return Err(RestoreStateError::PageOwnerMismatch { page, index: owner });
                }
                continue;
            }
            if !self.ingredient_at(index).push_empty_page(table) {
                return Err(RestoreStateError::NotPageOwner { page, index: owner });
            }
        }
        Ok(())
    }

    /// The owner of each page of the table, in the order of the pages, as a save says them.
    #[cfg(feature = "persistence")]
    pub(crate) fn page_owners(&self) -> Vec<u32> {
        self.table()
            .page_owners()
            .map(IngredientIndex::as_u32)
            .collect()
    }

    /// Decodes the ingredient at `index` from `deserializer`: the ingredient is held exclusively, beside what its decode may use of the
    /// rest of the storage. Then the inputs of the memos it installed are checked against the ingredients they name.
    ///
    /// A memo whose input is not what it says is refused, as the decode is when it refuses what it reads.
    #[cfg(feature = "persistence")]
    pub(crate) fn decode_ingredient<'de, D: serde::Deserializer<'de>>(
        &mut self,
        index: IngredientIndex,
        frame: crate::restore::Frame,
        deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        let (table, counts) = self.store.runtime.table_and_counts_mut();
        let decoding = Decoding {
            table,
            counts,
            restored_dependency_sets: &mut self.store.restored_dependency_sets,
            owner_index: &self.store.owner_index,
            decoded_memos: &mut self.store.decoded_memos,
            reading: self.store.pools.reading(),
            frame,
        };
        let decode = Decode {
            decoding,
            deserializer: Some(deserializer),
            de: std::marker::PhantomData,
        };
        let result = match <Db::Jars as Jars<Db>>::admit(index) {
            Some(slot) => self.store.ingredients_vec.dispatch_mut(slot, decode),
            None => crate::storage_layout::DispatchMut::<Db>::absent(decode),
        };
        let restored = result?;
        Ok(restored.and_then(|()| self.check_decoded_memos().map_err(Into::into)))
    }

    /// What the inputs of the memos installed by the decodes since the last check say of their slots: they must be of the
    /// ingredients that the memos name.
    #[cfg(feature = "persistence")]
    pub(crate) fn check_decoded_memos(&mut self) -> Result<(), crate::RestoreStateError> {
        let decoded = std::mem::take(&mut self.store.decoded_memos);
        let exclusive = self.exclusive_memos();
        let inspection = exclusive.inspection();
        for DecodedMemo { query, input, id } in decoded {
            let matches = inspection.storage().has_ingredient(input)
                && inspection.ingredient(input).inspect_slot_matches(id);
            if !matches {
                return Err(crate::RestoreStateError::InvalidMemoKey {
                    query: query.as_u32(),
                    input: input.as_u32(),
                    key: id,
                });
            }
        }
        Ok(())
    }

    /// This storage's current revision, as the proof that a table asks for.
    ///
    /// This is the only way to make one, so a table is given a revision by a storage, which says
    /// that it is its own. A table is reached through the storage that owns it in every caller.
    #[inline]
    #[doc(hidden)]
    pub fn current_revision_of_storage(&self) -> CurrentRevision {
        CurrentRevision(self.current_revision())
    }

    /// **NOT SEMVER STABLE**
    #[doc(hidden)]
    #[inline]
    pub fn current_revision(&self) -> Revision {
        self.store.runtime.current_revision()
    }

    /// **NOT SEMVER STABLE**
    #[doc(hidden)]
    #[inline]
    pub fn last_changed_revision(&self, durability: Durability) -> Revision {
        self.store.runtime.last_changed_revision(durability)
    }

    /// **NOT SEMVER STABLE**
    /// Borrow memo storage exclusively, without executing queries or locking keys for a revision.
    ///
    /// Obtaining `&mut Zalsa<Db>` through a database first cancels and drains other handles.
    /// Memo references borrow the returned guard, so they cannot survive its release.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    #[doc(hidden)]
    pub fn exclusive_memos(&mut self) -> ExclusiveMemos<'_, Db> {
        ExclusiveMemos::new(self)
    }

    /// What a handle's scratch was made in: it is the same only while no mutable access has been had.
    #[inline]
    pub(crate) fn scratch_epoch(&self) -> u64 {
        self.scratch_epoch
    }

    /// Ends the stretch that scratch was made in, for the mutable access that is not a new revision.
    pub(crate) fn end_scratch_epoch(&mut self) {
        self.scratch_epoch += 1;
    }

    /// Triggers a new revision.
    #[doc(hidden)]
    pub fn new_revision(&mut self) -> Revision {
        self.scratch_epoch += 1;
        let new_revision = self.store.runtime.new_revision();
        #[cfg(feature = "detailed-trace")]
        let _span = crate::tracing::debug_span!("new_revision", ?new_revision).entered();

        self.store.ingredients_vec.visit_each_mut(
            &mut ResetForNewRevision(
                self.store.runtime.table_mut(),
                &mut self.store.pools,
                &self.limits,
            ),
            &mut |()| {},
        );
        self.store.pools.sweep();

        new_revision
    }

    /// **NOT SEMVER STABLE**
    ///
    /// For each query, how many memos hold a value in memory, and, if `drop`, drop those values
    /// of the queries `only` names (all if it is empty), one query at a time, calling `after` with
    /// the query's name and the count when each is done, so that what that freed can be measured.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn values_in_memory(
        &mut self,
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        after: impl FnMut(&'static str, u64),
    ) {
        self.values_in_memory_matching(drop, include_persisted, only, None, after);
    }

    /// Collect exact keys and the tracked outputs of queries keyed by them, transitively.
    /// Only existing memo producer records are read; no queries execute or values decode.
    /// Does not follow read dependencies, interned fields, or composite arguments. Missing
    /// producer memos add no keys. All keys must belong to this database.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn tracked_output_keys(&mut self, inputs: &[Id]) -> Vec<Id> {
        let memos = self.exclusive_memos();
        let mut seen = FxHashSet::default();
        let mut keys: Vec<_> = inputs
            .iter()
            .copied()
            .filter(|id| seen.insert(*id))
            .collect();
        let mut cursor = 0;
        while let Some(&key) = keys.get(cursor) {
            for ingredient in memos.functions_for_input(key) {
                let Some(memo) = memos.get(DatabaseKeyIndex::new(ingredient, key)) else {
                    continue;
                };
                for output in memo.tracked_output_ids() {
                    if seen.insert(output) {
                        keys.push(output);
                    }
                }
            }
            cursor += 1;
        }
        keys
    }

    /// Every key the named queries hold a memo for, whatever the memo's state. The queries are named by
    /// their debug names, as in [`Self::cached_query_keys`]. Keys are the ids of the queries' own inputs: a query
    /// of several arguments, or of one that is not a salsa struct, is keyed by an interned tuple.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn memo_keys(&mut self, only: &[&str]) -> Vec<Id> {
        let memos = self.exclusive_memos();
        memos
            .functions()
            .into_iter()
            .filter(|(_, name)| only.contains(name))
            .flat_map(|(index, _)| memos.keys(index))
            .collect()
    }

    /// The ids of the structs that exist of the tracked struct ingredient named by its debug name. Nothing of them is read.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn live_struct_ids(&self, name: &str) -> Vec<Id> {
        self.ingredients()
            .filter(|ingredient| ingredient.debug_name() == name)
            .flat_map(|ingredient| ingredient.live_struct_ids())
            .collect()
    }

    /// How many slots each struct ingredient named holds (see `Database::struct_slots`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn struct_slots(&self, only: &[&str]) -> Vec<(&'static str, u64)> {
        self.ingredients()
            .filter(|ingredient| only.contains(&ingredient.debug_name()))
            .filter_map(|ingredient| Some((ingredient.debug_name(), ingredient.slot_count()?)))
            .collect()
    }

    /// Start keeping the memos that queries replace when they run again, so that the state before can be put back (see `Database::record_memo_layer`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn record_memo_layer(&mut self) {
        // One that is being recorded goes on from where it began.
        if std::mem::replace(&mut self.layer_recording, true) {
            return;
        }
        self.layer_started = self.current_revision();
        for layered in self.ingredients() {
            layered.record_kept_fields();
        }
        let mut memos = self.exclusive_memos();
        for (index, _) in memos.functions() {
            memos.record_replaced(index, true);
        }
    }

    /// Put back the memos the recording kept (the state before the flip), and take out of their slots those the flip made for the first time that read what it changed; give back
    /// what was in the slots (the flipped state's) as a layer to swap in again.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn end_memo_layer(&mut self) -> MemoLayer<Db> {
        let started = self.layer_started;
        self.layer_recording = false;
        let mut tainted = FxHashMap::default();
        let mut layer = LayerBody::default();
        let mut memos = self.exclusive_memos();
        for (index, _) in memos.functions() {
            let created: FxHashSet<Id> = memos.take_created(index).into_iter().collect();
            // A key that got a memo during the flip: one that read what the flip changed is the flipped state's and leaves its slot; one that did not holds what both states give, and stays.
            let emptied: Vec<Id> = created
                .iter()
                .copied()
                .filter(|&id| {
                    memos.depends_on_a_change_after(
                        DatabaseKeyIndex::new(index, id),
                        started,
                        &mut tainted,
                    )
                })
                .collect();
            // What the memos were before the flip, for a key that had one then: a key that got its memo during the flip had none, and what was replaced after is the flip's own.
            let replaced = memos.layer_slots(index, &created, emptied);
            let makers: Vec<Id> = replaced
                .into_iter()
                // A maker whose structs the flip left as they were is what it was: only one whose struct has a field the flip changed is run again.
                .filter(|&id| memos.made_structs_changed_after(index, id, started))
                .collect();
            if !makers.is_empty() {
                layer.stale.push((index, makers));
            }
        }
        // What the flip's memos read was said while it was in force: each is kept by that and not with the layer, whether the swap takes it out of its slot or leaves it
        // there (one that read nothing that changed, or had no memo before), in which case it is taken out here: whoever asks with the values it read is given it.
        let pending: PendingReads<Db> = self
            .ingredients()
            .map(|layered| (layered.ingredient_index(), layered.take_pending_variants()))
            .filter(|(_, pending)| !pending.is_empty())
            // What is pending is a function's: the ingredient said so when the storage was made.
            .filter_map(|(index, pending)| Some((self.function_at(index)?, pending)))
            .collect();
        layer.entries = <<Db as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<Db>>::take_slots(&self.store.ingredients_vec);
        MemoSlotSet::<Db>::swap(&mut layer.entries, &mut self.exclusive_memos());
        for (index, pending) in pending {
            let mut reads: FxHashMap<Id, crate::variants::Read<Db>> = pending.into_iter().collect();
            MemoSlotSet::<Db>::divert_kept(&mut layer.entries, index, &mut reads);
            // The keys that are left are in their slots: the slots are emptied, and what was in them is kept.
            if !reads.is_empty() {
                let ids: Vec<Id> = reads.keys().copied().collect();
                self.exclusive_memos().empty_slots(index, ids);
                let mut slots =
                    <<Db as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<
                        Db,
                    >>::take_slots(&self.store.ingredients_vec);
                MemoSlotSet::<Db>::swap(&mut slots, &mut self.exclusive_memos());
                MemoSlotSet::<Db>::divert_kept(&mut slots, index, &mut reads);
            }
            self.ingredient_at(index)
                .drain_kept(self.store.pools.reading());
        }
        // And what the flip wrote in the structs whose fields are put back, after what was found out of date by them is.
        layer.fields = <<Db as crate::storage_layout::HasJars>::Jars as crate::storage_layout::Jars<Db>>::take_kept(&self.store.ingredients_vec);
        self.exchange_fields(&mut layer.fields);
        self.make_layer_stale(&layer.stale);
        self.hold_layer(layer)
    }

    /// A layer that holds `body`, held by the caller and said by this storage's root walk for as long as it is.
    #[cfg(feature = "persistence")]
    fn hold_layer(&mut self, body: LayerBody<Db>) -> MemoLayer<Db> {
        self.held_layers.retain(|held| held.strong_count() > 0);
        let body = std::sync::Arc::new(std::sync::Mutex::new(body));
        self.held_layers.push(std::sync::Arc::downgrade(&body));
        MemoLayer {
            storage: Some(self.nonce()),
            body,
        }
    }

    /// Exchange what the structs hold with what a layer holds of them.
    #[cfg(feature = "persistence")]
    fn exchange_fields(&mut self, fields: &mut OwnedFields<Db>) {
        self.exclusive_memos().exchange_fields(fields);
    }

    /// Invalidate makers after restoring the layer's fields. Their old output identities remain
    /// available to replay; this neither removes the memo nor evicts its value.
    #[cfg(feature = "persistence")]
    fn make_layer_stale(&mut self, stale: &[(IngredientIndex<crate::zalsa::Function>, Vec<Id>)]) {
        let mut memos = self.exclusive_memos();
        for (index, ids) in stale {
            memos.invalidate(*index, ids);
        }
    }

    /// Put a layer's memos in their slots and give back what was there: the same swap whichever way it goes.
    /// Panics with [`MemoLayerSwapError`] if the layer belongs to another storage.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[track_caller]
    pub fn swap_memo_layer(&mut self, layer: MemoLayer<Db>) -> MemoLayer<Db> {
        self.try_swap_memo_layer(layer)
            .unwrap_or_else(|error| std::panic::panic_any(error))
    }

    /// Swap a layer after checking that its allocations belong to this storage.
    /// Rejection returns the layer without changing any fields or memos.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[track_caller]
    pub fn try_swap_memo_layer(
        &mut self,
        layer: MemoLayer<Db>,
    ) -> Result<MemoLayer<Db>, MemoLayerSwapError<Db>> {
        if layer.storage.is_some_and(|storage| storage != self.nonce()) {
            return Err(MemoLayerSwapError {
                layer,
                location: std::panic::Location::caller(),
            });
        }
        let body = layer.into_body();
        let mut swapped = LayerBody {
            stale: body.stale.clone(),
            fields: body.fields,
            entries: body.entries,
        };
        self.exchange_fields(&mut swapped.fields);
        MemoSlotSet::swap(&mut swapped.entries, &mut self.exclusive_memos());
        self.make_layer_stale(&swapped.stale);
        Ok(self.hold_layer(swapped))
    }

    /// Remove every memo keyed directly by these ids (see `Database::forget_memos_for_inputs`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn forget_memos_for_inputs(&mut self, inputs: &[Id]) -> u64 {
        let mut planned = Vec::new();
        for &key in inputs {
            // A number that names no struct of this storage has no memos.
            let Some((_, _, columns)) = self.table().initialized_owner(key) else {
                continue;
            };
            // What the columns of a struct hold are functions: they were given by the functions.
            for &ingredient in columns.queries() {
                planned.push(DatabaseKeyIndex::new(ingredient.erase(), key));
            }
        }
        self.forget_planned(planned)
    }

    /// Remove every memo of a query whose value changed after `revision` (see
    /// `Database::forget_memos_changed_after`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn forget_memos_changed_after(&mut self, revision: Revision) -> u64 {
        let mut planned = Vec::new();
        let mut tainted = FxHashMap::default();
        let memos = self.exclusive_memos();
        for (index, _) in memos.functions() {
            for key in memos.keys(index) {
                let Some(memo) = memos.get(DatabaseKeyIndex::new(index, key)) else {
                    continue;
                };
                // A query's own result, which running it again makes again: not an input's field, and not
                // one whose value was handed to it.
                // A query that made tracked structs keeps its memo: they are what ids held elsewhere name, and
                // they are the same ones when the query runs again only because the memo is there.
                let closure = memo.header().closure(memos.reading());
                let makes_structs = memo
                    .header()
                    .tracked_output_ids(memos.reading())
                    .next()
                    .is_some();
                // A memo that was made for the first time after `revision` has a value that no earlier state saw;
                // it is the flipped state's only if what it read changed. One that read nothing that changed holds
                // the value the earlier state would give, and is kept.
                if closure.trusted
                    && closure.changed > revision
                    && !makes_structs
                    && memos.depends_on_a_change_after(
                        DatabaseKeyIndex::new(index, key),
                        revision,
                        &mut tainted,
                    )
                {
                    planned.push(DatabaseKeyIndex::new(index, key));
                }
            }
        }
        self.forget_planned(planned)
    }

    #[cfg(feature = "persistence")]
    fn forget_planned(&mut self, planned: Vec<DatabaseKeyIndex>) -> u64 {
        if planned.is_empty() {
            return 0;
        }
        // Forgetting is a change of what the database holds, like a write: the tracked structs a memo made are
        // deleted with it, and one that was read in this revision cannot be deleted in it.
        self.new_revision();
        let names: Vec<&'static str> = planned
            .iter()
            .map(|executor| self.ingredient_at(executor.ingredient_index()).debug_name())
            .collect();
        self.runtime_mut().counts_mut().note_forgotten(&names);
        let mut taken = Vec::new();
        let mut memos = self.exclusive_memos();
        for executor in planned {
            if let Some(memo) = memos.take(executor) {
                taken.push((executor, memo));
            }
        }
        // What a memo made goes with it, as when the query runs again without making it.
        for (executor, outputs) in &taken {
            outputs.remove(self, *executor);
        }
        taken.len() as u64
    }

    /// Exact keys with an already verified, final value in one of the named queries.
    /// Inspect metadata only, including for encoded values; never run or decode queries.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn cached_query_keys(&mut self, inputs: &[Id], only: &[&str]) -> Vec<Id> {
        let memos = self.exclusive_memos();
        let current = memos.current_revision();
        let mut seen = FxHashSet::default();
        inputs
            .iter()
            .copied()
            .filter(|&key| {
                if !seen.insert(key) {
                    return false;
                }
                memos.functions_for_input(key).into_iter().any(|index| {
                    if !only.is_empty() && !only.contains(&memos.debug_name(index)) {
                        return false;
                    }
                    memos
                        .get(DatabaseKeyIndex::new(index, key))
                        .is_some_and(|memo| memo.has_current_value(current))
                })
            })
            .collect()
    }

    /// Like [`Self::values_in_memory`], restricted to memos keyed directly by these inputs.
    /// An empty list selects nothing. This does not follow dependency edges or composite keys.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn values_in_memory_for_inputs(
        &mut self,
        inputs: &[Id],
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        after: impl FnMut(&'static str, u64),
    ) {
        if inputs.is_empty() {
            return;
        }
        let inputs = inputs.iter().copied().collect();
        self.values_in_memory_matching(drop, include_persisted, only, Some(&inputs), after);
    }

    #[cfg(feature = "persistence")]
    fn values_in_memory_matching(
        &mut self,
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        inputs: Option<&FxHashSet<Id>>,
        mut after: impl FnMut(&'static str, u64),
    ) {
        let mut memos = self.exclusive_memos();
        for (query, name) in memos.functions() {
            if !only.is_empty() && !only.contains(&name) {
                continue;
            }
            let held = if drop {
                memos.drop_values_in_memory(query, include_persisted, inputs)
            } else {
                memos.count_values_in_memory(query, inputs)
            };
            if held > 0 {
                after(name, held);
            }
        }
    }

    /// **NOT SEMVER STABLE**
    /// Spill persisted payloads, skipping encoding failures for compatibility.
    /// Storage errors panic with a [`crate::SpillWriteError`] payload.
    #[doc(hidden)]
    #[track_caller]
    #[cfg(feature = "persistence")]
    pub fn spill_persisted(&mut self) -> crate::spill::SpillReport {
        self.spill_persisted_matching(None, true)
            .unwrap_or_else(|error| std::panic::panic_any(error))
    }

    /// Like [`Self::spill_persisted`], restricted to directly keyed memos.
    #[doc(hidden)]
    #[track_caller]
    #[cfg(feature = "persistence")]
    pub fn spill_persisted_for_inputs(&mut self, inputs: &[Id]) -> crate::spill::SpillReport {
        if inputs.is_empty() {
            return crate::spill::SpillReport::default();
        }
        let inputs = inputs.iter().copied().collect();
        self.spill_persisted_matching(Some(&inputs), true)
            .unwrap_or_else(|error| std::panic::panic_any(error))
    }

    /// Fallible spill boundary; failed batches retain all selected payloads.
    /// A borrowed memo prevents spilling through this storage:
    ///
    /// ```compile_fail,E0499
    /// use salsa::plumbing::{DatabaseKeyIndex, Zalsa};
    /// fn overlap(storage: &mut Zalsa<Db>, key: DatabaseKeyIndex) {
    ///     let guard = storage.exclusive_memos();
    ///     let memo = guard.get(key).unwrap();
    ///     storage.try_spill_persisted().unwrap();
    ///     let _ = memo.tracked_output_ids().count();
    /// }
    /// ```
    #[doc(hidden)]
    #[track_caller]
    #[cfg(feature = "persistence")]
    pub fn try_spill_persisted(&mut self) -> Result<crate::SpillReport, crate::SpillWriteError> {
        self.spill_persisted_matching(None, false)
    }

    /// Fallible spill restricted to directly keyed memos.
    #[doc(hidden)]
    #[track_caller]
    #[cfg(feature = "persistence")]
    pub fn try_spill_persisted_for_inputs(
        &mut self,
        inputs: &[Id],
    ) -> Result<crate::SpillReport, crate::SpillWriteError> {
        if inputs.is_empty() {
            return Ok(crate::SpillReport::default());
        }
        let inputs = inputs.iter().copied().collect();
        self.spill_persisted_matching(Some(&inputs), false)
    }

    #[track_caller]
    #[cfg(feature = "persistence")]
    fn spill_persisted_matching(
        &mut self,
        inputs: Option<&FxHashSet<Id>>,
        ignore_encode_errors: bool,
    ) -> Result<crate::spill::SpillReport, crate::SpillWriteError> {
        // Capture before the closure: caller tracking does not cross closure calls.
        let location = std::panic::Location::caller();
        (|| {
            let store = self.spill.clone();
            if !crate::SpillStore::available(&store) {
                return Ok(crate::spill::SpillReport::default());
            }
            let mut memos = self.exclusive_memos();
            let mut spills = memos.spills(Some(&store), ignore_encode_errors);
            spills.prepare_all(inputs);
            Ok(spills.finish()?.report)
        })()
        .map_err(|error: crate::SpillWriteError| error.at(location))
    }

    /// **NOT SEMVER STABLE**
    #[doc(hidden)]
    pub fn evict_lru(&mut self) {
        #[cfg(feature = "detailed-trace")]
        let _span = crate::tracing::debug_span!("evict_lru").entered();
        self.store.ingredients_vec.visit_each_mut(
            &mut ResetForNewRevision(
                self.store.runtime.table_mut(),
                &mut self.store.pools,
                &self.limits,
            ),
            &mut |()| {},
        );
        self.store.pools.sweep();
    }

    #[inline]
    pub fn ingredient_index<K: crate::table::column::Shape>(&self, id: Id<K>) -> IngredientIndex {
        self.table().ingredient_index(id)
    }

    #[inline(always)]
    pub fn event(&self, event: impl FnOnce() -> crate::Event) {
        if <<Db as crate::storage_layout::HasJars>::Events as crate::event::EventSink<Db>>::ENABLED
        {
            self.event_cold(event);
        }
    }

    // Avoid inlining, as events are typically only enabled for debugging purposes.
    #[cold]
    #[inline(never)]
    fn event_cold(&self, event: impl FnOnce() -> crate::Event) {
        if let Some(events) = &self.events {
            crate::event::EventSink::event(events, self, event());
        }
    }
}

/// The kind of an `Jar`.
///
/// The ordering of the variants is the order that jars are given indices in, so that the indices
/// are the same across builds. Nothing depends on it for correctness: a tracked function adds the
/// jars of its input structs before its own, if they are not in.
#[derive(PartialEq, Eq, PartialOrd, Ord, Clone, Copy, Debug)]
pub enum JarKind {
    /// An input/tracked/interned struct.
    Struct,

    /// A tracked function.
    TrackedFn,

    /// The table of rows that the values of memos share: it is saved after the values that name them.
    #[cfg(feature = "persistence")]
    Rows,
}

/// A database whose storage has the jar `J`: what constructors and queries say they need in a bound on the database. A database that names
/// its jars implements this for those jars and no others, so a jar that is not registered is a bound that is not met, not a failure at run
/// time. The index and the ingredients are what the database's layout says, and are not looked up. The proof that goes with them, which
/// says whose storage it is, is [`Session::registered`](crate::Session), because a lifetime does not tell storages apart and the session's
/// brand does.
#[doc(hidden)]
pub trait StoresJar<J: Jar<Self>>: Database {
    /// The index of the first ingredient of the jar in this database's storage.
    const FIRST: IngredientIndex;

    /// The ingredients of the jar in `jars`.
    fn jar_in(jars: &Self::Jars) -> &J::Ingredients;

    /// The ingredients of the jar in `jars`, to change.
    fn jar_in_mut(jars: &mut Self::Jars) -> &mut J::Ingredients;

    /// What a round keeps of the ingredients of the jar.
    fn unfinished_in(
        cells: &<Self::Jars as crate::storage_layout::Jars<Self>>::Unfinished,
    ) -> &<J::Ingredients as crate::storage_layout::IngredientSet<Self>>::Unfinished
    where
        J::Ingredients: crate::storage_layout::IngredientSet<Self>;

    /// What a round keeps of the ingredients of the jar, to take from.
    fn unfinished_in_mut(
        cells: &mut <Self::Jars as crate::storage_layout::Jars<Self>>::Unfinished,
    ) -> &mut <J::Ingredients as crate::storage_layout::IngredientSet<Self>>::Unfinished
    where
        J::Ingredients: crate::storage_layout::IngredientSet<Self>;

    /// What a thread was dealt of the pools of the ingredients of the jar, to deal from.
    fn lane_in_mut(
        lanes: &mut <Self::Jars as crate::storage_layout::Jars<Self>>::Lane,
    ) -> &mut <J::Ingredients as crate::storage_layout::IngredientSet<Self>>::Lane
    where
        J::Ingredients: crate::storage_layout::IngredientSet<Self>;

    /// The slot of the database that is the slot `local` of the ingredients of the jar: where the jar is in the database is a constant of
    /// the type of the database, so what is of the jar has its place in the database without a number to look up.
    fn slot_in(
        local: <J::Ingredients as crate::storage_layout::IngredientSet<Self>>::Slot,
    ) -> <Self::Jars as crate::storage_layout::Jars<Self>>::Slot
    where
        J::Ingredients: crate::storage_layout::IngredientSet<Self>;

    /// The cell that the ingredients of the jar have in the accumulated values of a memo.
    fn accumulated_in(
        cells: &<Self::Jars as crate::storage_layout::Jars<Self>>::Accumulated,
    ) -> &<J::Ingredients as crate::storage_layout::IngredientSet<Self>>::Accumulated
    where
        J::Ingredients: crate::storage_layout::IngredientSet<Self>;

    /// The cell that the ingredients of the jar have in the accumulated values of a memo, to change.
    fn accumulated_in_mut(
        cells: &mut <Self::Jars as crate::storage_layout::Jars<Self>>::Accumulated,
    ) -> &mut <J::Ingredients as crate::storage_layout::IngredientSet<Self>>::Accumulated
    where
        J::Ingredients: crate::storage_layout::IngredientSet<Self>;

    /// The ingredients of the jar in `zalsa`.
    #[inline(always)]
    fn jar(zalsa: &Zalsa<Self>) -> &J::Ingredients {
        Self::jar_in(zalsa.jars())
    }
}

/// A salsa ingredient that a database can name in its `jars(..)`: the jar it is made by, for that database.
///
/// This trait is implemented for tracked functions and salsa structs.
pub trait HasJar<Db: Database> {
    /// The [`Jar`] associated with this ingredient.
    type Jar: Jar<Db>;
}

/// A database that has the salsa struct or tracked function `S`: what a query that uses `S` needs of its database, said as one bound.
pub trait Has<S: HasJar<Self>>: Database + StoresJar<<S as HasJar<Self>>::Jar> {}

impl<Db, S> Has<S> for Db
where
    Db: Database,
    S: HasJar<Db>,
    Db: StoresJar<<S as HasJar<Db>>::Jar>,
{
}

/// The memos of one state of a flip, by query and key: what a flip changed, kept as it was computed, to be put back in the slots when the state comes back.
///
/// What it holds is said by the root walk of the storage that made it for as long as it is held (see [`Zalsa::trace_handles`]): it is put back
/// into that storage, so what it holds handles to must not be freed meanwhile. The storage keeps a weak reference to the body, so a layer that is
/// dropped is not held, and nothing of it is kept alive.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct MemoLayer<Db: crate::storage_layout::HasJars> {
    /// Absent only for an empty, default-constructed layer.
    storage: Option<crate::nonce::Nonce<StorageNonce>>,
    body: std::sync::Arc<std::sync::Mutex<LayerBody<Db>>>,
}

/// What a layer holds.
#[cfg(feature = "persistence")]
impl<Db: Database> Default for MemoLayer<Db> {
    fn default() -> Self {
        Self {
            storage: None,
            body: Default::default(),
        }
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> Default for LayerBody<Db> {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            stale: Vec::new(),
            fields: Default::default(),
        }
    }
}

#[cfg(feature = "persistence")]
pub(crate) struct LayerBody<Db: crate::storage_layout::HasJars> {
    entries: OwnedSlots<Db>,
    /// The memos that made tracked structs and that the flip ran again: made out of date at each swap, and not swapped.
    stale: Vec<(IngredientIndex<crate::zalsa::Function>, Vec<Id>)>,
    /// What the other state's structs hold, for the structs whose fields are swapped.
    fields: OwnedFields<Db>,
}

/// A memo layer cannot be restored into a different database storage.
/// The rejected layer remains available for restoration into its original storage.
#[cfg(feature = "persistence")]
pub struct MemoLayerSwapError<Db: crate::storage_layout::HasJars> {
    layer: MemoLayer<Db>,
    location: &'static std::panic::Location<'static>,
}

#[cfg(feature = "persistence")]
impl<Db: Database> std::fmt::Debug for MemoLayerSwapError<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoLayerSwapError")
            .field("layer", &self.layer)
            .field("location", &self.location)
            .finish()
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> MemoLayerSwapError<Db> {
    /// The caller that attempted the swap, including through `#[track_caller]` helpers.
    pub fn location(&self) -> &'static std::panic::Location<'static> {
        self.location
    }

    /// Recover the layer without losing its retained allocations.
    pub fn into_layer(self) -> MemoLayer<Db> {
        self.layer
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> std::fmt::Display for MemoLayerSwapError<Db> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "memo layer belongs to a different database storage at {}",
            self.location
        )
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> std::error::Error for MemoLayerSwapError<Db> {}

#[cfg(feature = "persistence")]
impl<Db: Database> std::fmt::Debug for MemoLayer<Db> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MemoLayer")
            .field("memos", &self.len())
            .field(
                "made_out_of_date",
                &self
                    .body()
                    .stale
                    .iter()
                    .map(|(_, ids)| ids.len())
                    .sum::<usize>(),
            )
            .finish()
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> MemoLayer<Db> {
    /// How many memos the layer holds.
    #[doc(hidden)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.body().entries.len()
    }

    /// Whether it holds none.
    #[doc(hidden)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn body(&self) -> std::sync::MutexGuard<'_, LayerBody<Db>> {
        self.body
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the layer holds, which it no longer does: it is put back in a storage, which holds what it gave back in a layer of its own.
    fn into_body(self) -> LayerBody<Db> {
        std::mem::take(&mut *self.body())
    }
}

/// What ends a save: the things it decided of what it met are forgotten (see `Zalsa::save_ends`).
#[cfg(feature = "persistence")]
pub(crate) struct SaveEnds<'a, Db: Database>(&'a Zalsa<Db>);

#[cfg(feature = "persistence")]
impl<Db: Database> Drop for SaveEnds<'_, Db> {
    fn drop(&mut self) {
        crate::rows::RowsIngredient::table_of(self.0).forget_decided();
    }
}

/// Whether an ingredient is an accumulator.
#[cfg(all(feature = "accumulator", feature = "persistence"))]
struct IsAccumulator;

#[cfg(all(feature = "accumulator", feature = "persistence"))]
impl<Db: Database> crate::storage_layout::Visitor<Db> for IsAccumulator {
    type Out<'a> = bool;

    fn ingredient<'a, I: Ingredient<Db>>(&mut self, ingredient: &'a I) -> bool
    where
        Self: 'a,
    {
        ingredient.is_accumulator()
    }

    fn absent<'a>(&mut self) -> bool
    where
        Self: 'a,
    {
        false
    }
}

/// What a new revision does to each ingredient that has something to reset.
struct ResetForNewRevision<'t, Db: crate::Database>(
    &'t mut crate::table::Table,
    &'t mut crate::reading::Pools<Db>,
    &'t crate::function::Limits,
);

impl<Db: Database> crate::storage_layout::VisitorMut<Db> for ResetForNewRevision<'_, Db> {
    type Out = ();

    fn ingredient<I: Ingredient<Db>>(&mut self, ingredient: &mut I) {
        ingredient.reset_for_new_revision(self.0, self.1, self.2);
    }

    fn absent(&mut self) {}
}

/// What a restore takes of the ingredients it replaces: how they are configured, and nothing of what they hold.
#[cfg(feature = "persistence")]
struct CopyRestoreConfiguration;

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::ZipVisitor<Db> for CopyRestoreConfiguration {
    fn pair<I: Ingredient<Db>>(&mut self, source: &I, target: &mut I) {
        source.copy_restore_configuration(target);
    }
}

/// The ingredient that owns pages of the table, and the columns of the queries that have memos in its slots, if the ingredient is one.
#[cfg(feature = "persistence")]
struct StructOwner;

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::Visitor<Db> for StructOwner {
    type Out<'a> = Option<(IngredientIndex, &'a crate::table::column::StructColumns)>;

    fn ingredient<'a, I: Ingredient<Db>>(&mut self, ingredient: &'a I) -> Self::Out<'a>
    where
        Self: 'a,
    {
        Some((ingredient.ingredient_index(), ingredient.owned_columns()?))
    }

    fn absent<'a>(&mut self) -> Self::Out<'a>
    where
        Self: 'a,
    {
        None
    }
}

/// What an ingredient holds that was given up while its memos were borrowed, and is let go of now.
#[cfg(feature = "persistence")]
struct DrainDeferredMemos<'p, Db: Database>(&'p mut crate::reading::Pools<Db>);

#[cfg(feature = "persistence")]
impl<Db: Database> crate::storage_layout::VisitorMut<Db> for DrainDeferredMemos<'_, Db> {
    type Out = usize;

    fn ingredient<I: Ingredient<Db>>(&mut self, ingredient: &mut I) -> usize {
        ingredient.drain_deferred_memos(self.0)
    }

    fn absent(&mut self) -> usize {
        0
    }
}

/// Decodes the ingredient it is given, from the deserializer it holds.
#[cfg(feature = "persistence")]
struct Decode<'z, 'de, D, Db: crate::Database> {
    decoding: Decoding<'z, Db>,
    deserializer: Option<D>,
    de: std::marker::PhantomData<fn(&'de ())>,
}

#[cfg(feature = "persistence")]
impl<'de, Db: Database, D: serde::Deserializer<'de>> crate::storage_layout::DispatchMut<Db>
    for Decode<'_, 'de, D, Db>
{
    type Out = Result<crate::restore::Restored, D::Error>;

    fn ingredient<I: Ingredient<Db>>(mut self, ingredient: &mut I) -> Self::Out {
        let Some(deserializer) = self.deserializer.take() else {
            return Err(serde::de::Error::custom("an ingredient is decoded once"));
        };
        let decoding = Decoding {
            table: &mut *self.decoding.table,
            counts: &mut *self.decoding.counts,
            restored_dependency_sets: &mut *self.decoding.restored_dependency_sets,
            owner_index: self.decoding.owner_index,
            decoded_memos: &mut *self.decoding.decoded_memos,
            reading: self.decoding.reading,
            frame: self.decoding.frame,
        };
        crate::restore::deserialize_ingredient(ingredient, decoding, deserializer)
    }

    fn absent(self) -> Self::Out {
        Err(serde::de::Error::custom(
            "the storage has no ingredient at this index",
        ))
    }
}
