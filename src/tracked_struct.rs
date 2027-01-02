#![allow(clippy::undocumented_unsafe_blocks)] // TODO(#697) document safety

use crate::Database;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
#[cfg(feature = "salsa_unstable")]
use std::mem;
use std::ops::Index;

use crossbeam_queue::SegQueue;
use thin_vec::ThinVec;
use tracked_field::FieldIngredientImpl;

use crate::durability::AtomicDurability;
use crate::function::VerifyResult;
use crate::hash::FxHashMap;
use crate::id::AsId;
use crate::ingredient::{Ingredient, Jar};
use crate::key::DatabaseKeyIndex;
use crate::plumbing;
use crate::revision::AtomicRevision;
use crate::runtime::Stamp;
use crate::salsa_struct::SalsaStructInDb;
use crate::table::Slot;
use crate::table::column::StructColumns;
use crate::table::owned::OwnedPages;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::{Durability, Event, Id, Revision};

mod protected;
mod slot;
pub mod tracked_field;
use protected::Protected;
use slot::{FreeSlot, ReadSlot, RetiredSlot, SlotMetadata, WriteSlot, WriteSlotError};

// ANCHOR: Configuration
/// Trait that defines the key properties of a tracked struct.
///
/// Implemented by the `#[salsa::tracked]` macro when applied
/// to a struct.
pub trait Configuration: Sized + 'static {
    const LOCATION: crate::ingredient::Location;

    /// The debug name of the tracked struct.
    const DEBUG_NAME: &'static str;

    /// The debug names of any tracked fields.
    const TRACKED_FIELD_NAMES: &'static [&'static str];

    /// The relative indices of any tracked fields.
    const TRACKED_FIELD_INDICES: &'static [usize];

    /// Whether this struct should be persisted with the database.
    const PERSIST: bool;

    /// A (possibly empty) tuple of the fields for this struct.
    type Fields: Send + Sync + 'static;

    /// A array of [`AtomicRevision`][] values, one per each of the tracked value fields.
    /// When a struct is re-recreated in a new revision, the corresponding
    /// entries for each field are updated to the new revision if their
    /// values have changed (or if the field is marked as `#[no_eq]`).
    #[cfg(feature = "persistence")]
    type Revisions: Send
        + Sync
        + Index<usize, Output = AtomicRevision>
        + plumbing::serde::Serialize
        + for<'de> plumbing::serde::Deserialize<'de>;

    #[cfg(not(feature = "persistence"))]
    type Revisions: Send + Sync + Index<usize, Output = AtomicRevision>;

    type Struct<'db>: Copy
        + crate::id::FromMinted<Kind = crate::table::column::One<Value<Self>>>
        + AsId;

    fn untracked_fields(fields: &Self::Fields) -> impl Hash;

    /// Create a new value revision array where each element is set to `current_revision`.
    fn new_revisions(current_revision: Revision) -> Self::Revisions;

    /// Update the field data and, if the value has changed,
    /// the appropriate entry in the `revisions` array (tracked fields only).
    ///
    /// Says what it did: whether any identity field changed, so that the struct should be considered re-created, and how many stamps
    /// of the tracked fields it moved.
    fn update_fields(
        current_revision: Revision,
        revisions: &Self::Revisions,
        old_fields: &mut Self::Fields,
        new_fields: Self::Fields,
    ) -> Updated;

    fn heap_size(_value: &Self::Fields) -> Option<usize> {
        None
    }

    /// Serialize the fields: each is written by [`Persist`](crate::Persist) where its type is, and as serde writes it where it is not.
    ///
    /// Fails if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn serialize<S>(
        value: &Self::Fields,
        rows: &plumbing::RowWriter<'_>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: plumbing::serde::Serializer;

    /// Deserialize the fields, each as it was written.
    ///
    /// Fails if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn deserialize<'de, D>(
        rows: &plumbing::RowReader<'_>,
        deserializer: D,
    ) -> Result<Self::Fields, D::Error>
    where
        D: plumbing::serde::Deserializer<'de>;

    /// Says each slot of the database that the fields hold.
    fn held<H: plumbing::Holds>(value: &Self::Fields, holds: &mut H);
}
// ANCHOR_END: Configuration

/// What updating the fields of a tracked struct did: whether an identity field changed, and how many stamps of the tracked fields moved
/// (a stamp that is put where it is has not moved). What is learned where the stamps are stored is said here, so that what is saved of a
/// slot changed is not counted again from the stamps by whoever asked for the update.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Updated {
    identity_changed: bool,
    stamps_moved: usize,
}

impl Updated {
    /// Nothing is updated yet.
    pub fn none() -> Self {
        Self::default()
    }

    /// An identity field changed if `changed`.
    pub fn identity(&mut self, changed: bool) {
        self.identity_changed |= changed;
    }

    /// Stamps a tracked field with `to`, and counts it if that is not what it was.
    pub fn stamp(&mut self, stamp: &AtomicRevision, to: Revision) {
        if stamp.load() != to {
            self.stamps_moved += 1;
        }
        stamp.store(to);
    }

    /// Whether an identity field changed, so that the struct is considered re-created.
    pub fn identity_changed(self) -> bool {
        self.identity_changed
    }

    /// How many stamps of tracked fields moved.
    pub fn stamps_moved(self) -> usize {
        self.stamps_moved
    }
}

/// Replaces a recreated field when `old_value` and `new_value` are not equal.
#[doc(hidden)]
pub fn update_field<T>(
    old_value: &mut T,
    new_value: T,
    values_equal: impl FnOnce(&T, &T) -> bool,
) -> bool {
    if values_equal(old_value, &new_value) {
        return false;
    }

    *old_value = new_value;
    true
}

/// How many times in this process the fields of a tracked struct that is gone were read.
static DEAD_READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many times in this process the fields of a tracked struct that is gone were read: what the diagnostic says, as a number a test can hold to zero.
pub fn dead_reads() -> u64 {
    DEAD_READS.load(std::sync::atomic::Ordering::Relaxed)
}

pub struct JarImpl<C>
where
    C: Configuration,
{
    phantom: PhantomData<C>,
}

impl<C: Configuration> Default for JarImpl<C> {
    fn default() -> Self {
        Self {
            phantom: Default::default(),
        }
    }
}

impl<Db: crate::Database, C: Configuration> Jar<Db> for JarImpl<C> {
    type Deps = Box<JarImpl<C>>;
    type Ingredients = crate::storage_layout::Pair<
        IngredientImpl<C>,
        crate::storage_layout::Fields<FieldIngredientImpl<C>>,
    >;

    fn create_ingredients<W: crate::storage_layout::Wires<Self::Deps>>(
        struct_index: crate::zalsa::IngredientIndex,
        wiring: &W,
    ) -> Self::Ingredients {
        let mut columns = None;
        wiring.each(&mut |wired| columns = Some(wired.columns()));
        let struct_ingredient = <IngredientImpl<C>>::new(struct_index, columns.unwrap_or_default());

        let tracked_field_ingredients = crate::storage_layout::Fields::new(|position| {
            let tracked_index = C::TRACKED_FIELD_INDICES
                .get(position as usize)
                .copied()
                .unwrap_or_default();
            <FieldIngredientImpl<C>>::new(tracked_index, struct_index.successor(tracked_index))
        });

        crate::storage_layout::Pair(struct_ingredient, tracked_field_ingredients)
    }
}

pub trait TrackedStructInDb<Db: Database>: SalsaStructInDb {
    /// The configuration of the struct: what its ingredient is made from, and the type of its fields.
    type Configuration: Configuration;

    /// Converts the identifier for this tracked struct into a `DatabaseKeyIndex`.
    fn database_key_index(zalsa: &Zalsa<Db>, id: Id) -> DatabaseKeyIndex;
}

/// How the values of a struct's fields are copied, for a struct whose fields a layer puts back.
#[cfg(feature = "persistence")]
type FieldCloner<C> = fn(&<C as Configuration>::Fields) -> <C as Configuration>::Fields;

/// Created for each tracked struct.
///
/// This ingredient only stores the "id" fields. It is a kind of "dressed up" interner;
/// the active query + values of id fields are hashed to create the tracked
/// struct id. The value fields are stored in [`crate::function::IngredientImpl`]
/// instances keyed by the tracked struct id.
///
/// Unlike normal interned values, tracked struct indices can be deleted and reused aggressively
/// without dependency edges on the creating query. When a tracked function is collected,
/// any tracked structs it created can be deleted. Additionally, when a tracked function
/// re-executes but does not create a tracked struct that was previously created, it can
/// be deleted. No dependency edge is required as the lifetime of a tracked struct is tied
/// directly to the query that created it.
pub struct IngredientImpl<C>
where
    C: Configuration,
{
    /// Our index in the database.
    ingredient_index: IngredientIndex,

    /// The slots of the tracked structs, in typed pages that this ingredient owns; the table has their headers.
    pages: OwnedPages<Value<C>>,

    /// Store freed ids
    free_list: SegQueue<RetiredSlot<C>>,

    /// Entities whose deletion was asked for in a revision that read them, and the revision it was asked in: they are
    /// deleted in a later one (see [`Self::delete_entity`]).
    deferred_deletions: std::sync::Mutex<Vec<(Id, Revision)>>,

    /// Whether `deferred_deletions` may hold anything, so that a deletion need not lock it to
    /// find it empty. Set after a push and cleared under the lock when the list empties. A
    /// deferral is ready only in a later revision, and beginning one takes the database
    /// exclusively, so a push and its flag are seen by every deletion after it.
    has_deferred: std::sync::atomic::AtomicBool,

    touched: std::sync::Arc<crate::generation::Touched>,

    /// The ids that tracked structs had in the process that saved the database, by the identity
    /// they were created under, until a query that creates one again takes it.
    ///
    /// A tracked struct is found again, when its creating query runs again, in the identity map of
    /// that query's earlier memo. A query that was not saved has no earlier memo in a process that
    /// restored the database, and would number what it creates afresh, so that an id that a saved
    /// memo holds would name something else. Taking the saved id by identity makes the same
    /// struct the same id.
    #[cfg(feature = "persistence")]
    restored: crate::sync::Mutex<crate::hash::FxHashMap<Identity, Id>>,

    /// Whether `restored` has anything in it, so that a database that restored nothing pays
    /// nothing for each tracked struct it creates.
    #[cfg(feature = "persistence")]
    has_restored: std::sync::atomic::AtomicBool,

    columns: StructColumns,

    /// How the values of the fields are copied, for a struct whose fields a layer puts back (see `Database::keep_fields_over_layers`).
    #[cfg(feature = "persistence")]
    cloner: std::sync::OnceLock<FieldCloner<C>>,

    /// While a layer is recorded: what each struct that was written held before the first write of it.
    #[cfg(feature = "persistence")]
    kept: std::sync::Mutex<crate::hash::FxHashMap<Id, KeptFields<C>>>,

    /// Whether a layer is being recorded: looked at before the log is, so that a write when nothing is recorded takes no lock.
    #[cfg(feature = "persistence")]
    keeping: std::sync::atomic::AtomicBool,
}

/// The fields of a tracked struct as a layer holds them: their values, and when each was last written with a value that was not the one it had.
#[cfg(feature = "persistence")]
struct KeptFields<C: Configuration> {
    generation: u32,
    fields: C::Fields,
    revisions: Vec<Revision>,
    durability: Durability,
}

/// What a layer holds of the structs of one tracked struct ingredient: the fields of each, as they were.
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub struct KeptSet<C: Configuration, Db> {
    /// The mark of the ingredient that made it (the structs it holds the fields of are the structs of that ingredient, of type `C`), so
    /// that putting fields back is a change to it.
    touched: std::sync::Arc<crate::generation::Touched>,
    entries: Vec<(Id, KeptFields<C>)>,
    /// The database that the set was made in, which has the ingredient that the structs are in.
    database: PhantomData<fn() -> Db>,
}

#[cfg(feature = "persistence")]
impl<C, Db> crate::ingredient::KeptFieldSet<Db> for KeptSet<C, Db>
where
    C: Configuration,
    Db: Database + crate::zalsa::StoresJar<JarImpl<C>>,
{
    fn exchange(&mut self, access: &mut crate::zalsa::TrackedFieldMutation<'_, Db>)
    where
        Db: Database,
    {
        // The storage is the one that made this set (a layer is put back only into it), and it is held exclusively.
        let (zalsa, mut exclusive) = access.parts();
        let pages = &crate::storage_layout::Headed::<Db>::head(<Db as crate::zalsa::StoresJar<
            JarImpl<C>,
        >>::jar(zalsa))
        .pages;
        for (id, kept) in &mut self.entries {
            // The pages of the ingredient say whether the id is a slot of it.
            let Some(data) = pages.get(*id) else {
                continue;
            };
            if data.generation.load(std::sync::atomic::Ordering::Acquire) != kept.generation {
                // The slot is another struct's since: what was held is not its.
                continue;
            }
            let state = data.state.exclusive(&mut exclusive);
            std::mem::swap(&mut state.fields, &mut kept.fields);
            for (index, held) in kept.revisions.iter_mut().enumerate() {
                let now = data.revisions[index].load();
                data.revisions[index].store(*held);
                *held = now;
            }
            let now = data.durability.load();
            data.durability.store(kept.durability);
            kept.durability = now;
            data.changed
                .store(true, std::sync::atomic::Ordering::Release);
        }
        if !self.entries.is_empty() {
            self.touched.touch();
        }
    }
}

/// Defines the identity of a tracked struct.
/// The active query maps each identity to an ID. The memo retains the
/// identity and ID pairs to seed the map on the next execution.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Copy, Clone)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub struct Identity {
    // Conceptually, this contains an `IdentityHash`, but using `IdentityHash` directly will grow the size
    // of this struct struct by a `std::mem::size_of::<usize>()` due to unusable padding. To avoid this increase
    // in size, we inline the fields of `IdentityHash`.
    /// Index of the tracked struct ingredient.
    ingredient_index: IngredientIndex,

    /// Hash of the id fields.
    hash: u64,

    /// The unique disambiguator assigned within the active query
    /// to distinguish distinct tracked structs with the same identity_hash.
    disambiguator: Disambiguator,
}

impl Identity {
    pub(crate) fn new(key: IdentityHash, disambiguator: Disambiguator) -> Self {
        Self {
            ingredient_index: key.ingredient_index,
            hash: key.hash,
            disambiguator,
        }
    }

    pub(crate) fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }
}

impl Hash for Identity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        // Hash the disambiguator so inserting many structs with the same identity
        // fields doesn't take quadratic time. The ingredient index is constant
        // for structs of the same type, so only compare it for equality.
        self.hash.hash(state);
        self.disambiguator.0.hash(state);
    }
}

/// Stores the data that (almost) uniquely identifies a tracked struct.
///
/// This includes the ingredient index of that struct type plus the hash of its untracked
/// fields. This is mapped to a disambiguator -- a value that starts as 0 but increments
/// each round, allowing for multiple tracked structs with the same hash and `IngredientIndex`
/// created within the query to each have a unique ID.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Copy, Clone)]
pub struct IdentityHash {
    /// Index of the tracked struct ingredient.
    ingredient_index: IngredientIndex,

    /// Hash of the id fields.
    hash: u64,
}

/// Assigns disambiguators and maps tracked struct identities to their IDs.
///
/// When a query creates a tracked struct, Salsa hashes its identity fields.
/// The first struct with a given [`IdentityHash`] gets disambiguator 0, the
/// next gets 1, and so on. The entry for disambiguator 0 holds the counter.
///
/// When the query runs again in a new revision, Salsa seeds the map with the
/// previous identities and IDs. The counters start at 0, so if the query
/// recreates the structs with a given identity hash in the same relative
/// order, each gets the same disambiguator as before.
#[derive(Default, Debug)]
pub(crate) struct IdentityMap {
    table: FxHashMap<Identity, TrackedEntry>,
}

impl IdentityMap {
    /// Seeds the identity map with the IDs from a previous revision.
    pub(crate) fn seed(&mut self, source: &[(Identity, Id)]) {
        for &(key, id) in source {
            self.table.insert(
                key,
                TrackedEntry {
                    id: Some(id),
                    ..Default::default()
                },
            );
        }
    }

    /// Keep the previous iteration's active IDs and reserve their disambiguators.
    pub(crate) fn mark_all_active(&mut self, items: &[(Identity, Id)]) {
        for &(key, id) in items {
            let entry = self.table.entry(key).or_default();
            entry.id = Some(id);
            entry.active = true;
            let first = Identity {
                disambiguator: Disambiguator(0),
                ..key
            };
            self.table.entry(first).or_default().next_disambiguator += 1;
        }
    }

    /// Reserve the next identity and look up its ID from the previous execution.
    #[inline]
    fn identify(&mut self, key: IdentityHash) -> (Identity, Option<Id>) {
        let mut identity = Identity::new(key, Disambiguator(0));
        let mut entry = self.table.entry_ref(&identity).or_default();
        let next = entry.next_disambiguator;
        entry.next_disambiguator += 1;
        if next != 0 {
            identity.disambiguator = Disambiguator(next);
            entry = self.table.entry_ref(&identity).or_default();
        }
        debug_assert!(!entry.active, "identity {identity:?} already reserved");
        entry.active = true;
        (identity, entry.id)
    }

    /// Drains the [`IdentityMap`] into a tuple of active and stale tracked structs.
    ///
    /// The first entry contains the identity and IDs of any tracked structs that were
    /// created by the current execution of the query, while the second entry contains any
    /// tracked structs that were created in a previous execution but not the current one.
    #[expect(clippy::type_complexity)]
    pub(crate) fn drain(&mut self) -> (ThinVec<(Identity, Id)>, Vec<(Identity, Id)>) {
        if self.table.is_empty() {
            return (ThinVec::new(), Vec::new());
        }

        let mut stale = Vec::new();
        let mut active = ThinVec::with_capacity(self.table.len());

        for (identity, entry) in self.table.drain() {
            let Some(id) = entry.id else { continue };
            if entry.active {
                active.push((identity, id));
            } else {
                stale.push((identity, id));
            }
        }

        // Removing a stale tracked struct ID shows up in the event logs, so make sure
        // the order is stable here.
        stale.sort_unstable_by(|a, b| {
            (a.0.ingredient_index(), a.1).cmp(&(b.0.ingredient_index(), b.1))
        });

        (active, stale)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.table.is_empty()
    }
}

/// A tracked struct identity reserved in the active query. Updating or allocating
/// the struct can run user code, so the entry holds no borrow of the query stack.
/// Dropping it keeps the previous ID, if any, and leaves the disambiguator reserved.
#[must_use]
struct TrackedStructEntry {
    identity: Identity,
    existing_id: Option<Id>,
    #[cfg(debug_assertions)]
    query_key: DatabaseKeyIndex,
}

impl TrackedStructEntry {
    #[inline]
    #[track_caller]
    fn reserve<Db: Database>(
        zalsa_local: &mut crate::zalsa_local::Framed<'_, '_, Db>,
        key: IdentityHash,
    ) -> (Stamp, Self) {
        zalsa_local.with_tracked_struct_ids(|ids, _query_key| {
            let (identity, existing_id) = ids.identify(key);
            Self {
                identity,
                existing_id,
                #[cfg(debug_assertions)]
                query_key: _query_key,
            }
        })
    }

    /// Record a new or replacement ID in the query that reserved the identity.
    #[inline]
    #[track_caller]
    fn insert<Db: Database>(
        self,
        zalsa_local: &mut crate::zalsa_local::Framed<'_, '_, Db>,
        id: Id,
    ) {
        zalsa_local.with_tracked_struct_ids(|ids, _query_key| {
            #[cfg(debug_assertions)]
            debug_assert_eq!(_query_key, self.query_key);
            // Nested creations may have grown the table since reservation.
            ids.table
                .get_mut(&self.identity)
                .expect("identity was reserved when creating this tracked struct")
                .id = Some(id);
        });
    }
}

/// A tracked struct entry stored in an [`IdentityMap`].
#[derive(Debug, Default)]
struct TrackedEntry {
    /// The ID to reuse or the newly allocated ID. A reserved identity can
    /// lack an ID, for example while allocating the struct or after a panic.
    id: Option<Id>,

    /// Next disambiguator for this identity hash, stored only in entry zero.
    next_disambiguator: u32,

    /// Whether the query reserved this identity or kept it from an earlier
    /// iteration. Only active entries with an ID become outputs.
    active: bool,
}

/// A tracked struct that was read-locked for the revision, which the database borrow does not let end: it is not
/// deleted or replaced for as long as it is held, and its fields can be read.
pub struct Resolved<'db, C: Configuration>(ReadSlot<'db, C>);

impl<C: Configuration> Clone for Resolved<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Resolved<'_, C> {}

// ANCHOR: ValueStruct
pub struct Value<C>
where
    C: Configuration,
{
    /// The generation of the id this slot holds: an id of an earlier generation names a struct that is gone,
    /// whether or not the slot has been reused.
    generation: std::sync::atomic::AtomicU32,

    /// The revision information for each field: when did this field last change.
    /// When tracked structs are re-created, this revision may be updated to the
    /// current revision if the value is different.
    revisions: C::Revisions,

    /// The durability minimum durability of all inputs consumed
    /// by the creator query prior to creating this tracked struct.
    /// If any of those inputs changes, then the creator query may
    /// create this struct with different values.
    ///
    /// It is read and written under the lock of the slot, as the fields are, and is an atomic because it is a byte that
    /// there is room for beside the generation, where a cell of its own would pad.
    durability: AtomicDurability,

    /// What the revision stamp of the slot protects, and the stamp: the revision when this tracked struct was last updated.
    /// Once it is equal to `Some(current_revision)`, the fields are locked and cannot change further. This makes it safe
    /// to give out `&`-references so long as they do not live longer than the current revision (which is assured by tying
    /// their lifetime to the lifetime of an `&`-ref to the database).
    ///
    /// The struct is updated from an older revision `R0` to the current revision `R1`
    /// when the struct is first accessed in `R1`, whether that be because the original
    /// query re-created the struct (i.e., by user calling `Struct::new`) or because
    /// the struct was read from. (Structs may not be recreated in the new revision if
    /// the inputs to the query have not changed.)
    ///
    /// When re-creating the struct, the stamp is temporarily none: there is an active `&mut` modifying the contents, and
    /// reading them in that situation would be undefined behavior, so the stamp is the only way to them.
    state: Protected<State<C>>,

    /// Whether what is saved of this slot is not what the state the database was restored from holds: it was
    /// allocated, deleted, or had a field or its generation changed since. A restored slot is not changed, and a
    /// slot that is only verified again is not: its stamps are saved as canonical ones, which do not move.
    #[cfg(feature = "persistence")]
    changed: std::sync::atomic::AtomicBool,

    /// Whether the struct is held (see the function ingredient's `held`) and the current run of its maker did not make it: its slot and id are no one else's, and to
    /// whatever asks whether it is there or what it holds it answers as one that is gone. Made again, it is itself.
    #[cfg(feature = "persistence")]
    dormant: std::sync::atomic::AtomicBool,
}

/// What the stamp of a slot protects.
struct State<C: Configuration> {
    /// The identity this struct was created under, which a saved database keeps so that the struct
    /// has the same id when the query that created it runs again in a process that restored it.
    #[cfg(feature = "persistence")]
    identity: Identity,

    /// Fields of this tracked struct. They can change across revisions,
    /// but they do not change within a particular revision.
    fields: C::Fields,
}

/// What a slot is made of, to make one.
struct Parts<C: Configuration> {
    #[cfg(feature = "persistence")]
    identity: Identity,
    updated_at: Option<Revision>,
    generation: u32,
    durability: Durability,
    revisions: C::Revisions,
    fields: C::Fields,
    #[cfg(feature = "persistence")]
    changed: bool,
    #[cfg(feature = "persistence")]
    dormant: bool,
}

impl<C: Configuration> Value<C> {
    fn from_parts(parts: Parts<C>) -> Self {
        Self {
            generation: std::sync::atomic::AtomicU32::new(parts.generation),
            revisions: parts.revisions,
            durability: AtomicDurability::new(parts.durability),
            state: Protected::new(
                parts.updated_at,
                State {
                    #[cfg(feature = "persistence")]
                    identity: parts.identity,
                    fields: parts.fields,
                },
            ),
            #[cfg(feature = "persistence")]
            changed: std::sync::atomic::AtomicBool::new(parts.changed),
            #[cfg(feature = "persistence")]
            dormant: std::sync::atomic::AtomicBool::new(parts.dormant),
        }
    }

    /// The revision that the slot was last held in: none while it is deleted or held by a writer.
    fn updated_at(&self) -> Option<Revision> {
        self.state.stamp()
    }

    /// Whether the slot holds the struct that `id` names, or one of the generation of it.
    fn matches<K>(&self, id: Id<K>) -> bool {
        self.generation.load(std::sync::atomic::Ordering::Acquire) == id.generation()
    }
}

// ANCHOR_END: ValueStruct

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Copy, Clone, Hash)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "persistence", serde(transparent))]
pub struct Disambiguator(u32);

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    /// Create a tracked struct ingredient. Generated by the `#[tracked]` macro,
    /// not meant to be called directly by end-users.
    fn new(index: IngredientIndex, columns: StructColumns) -> Self {
        Self {
            ingredient_index: index,
            pages: OwnedPages::new(),
            free_list: Default::default(),
            deferred_deletions: Default::default(),
            has_deferred: Default::default(),
            touched: Default::default(),
            #[cfg(feature = "persistence")]
            restored: Default::default(),
            #[cfg(feature = "persistence")]
            has_restored: std::sync::atomic::AtomicBool::new(false),
            columns,
            #[cfg(feature = "persistence")]
            cloner: Default::default(),
            #[cfg(feature = "persistence")]
            kept: Default::default(),
            #[cfg(feature = "persistence")]
            keeping: Default::default(),
        }
    }

    /// The id this identity had in the process that saved the database, if nothing has taken it.
    #[cfg(feature = "persistence")]
    fn take_restored(&self, identity: &Identity) -> Option<Id> {
        if !self.has_restored.load(std::sync::atomic::Ordering::Acquire) {
            return None;
        }
        self.restored.lock().remove(identity)
    }

    #[cfg(not(feature = "persistence"))]
    fn take_restored(&self, _identity: &Identity) -> Option<Id> {
        None
    }

    /// The guard of the slot of the struct `id` names, which the caller holds a handle of: read-locked for the revision, so that it is
    /// not deleted or reused while its memos are borrowed.
    #[inline(always)]
    pub fn guard<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>> {
        let (value, guard) = self.pages.at_guarded(tag);
        if value
            .state
            .read(zalsa.current_revision_of_storage())
            .is_err()
        {
            write_lock_taken();
        }
        guard
    }

    /// As [`Self::guard`], for a struct that may be gone: the guard of the slot `id` names, or why it does not name what is in the
    /// slot now.
    #[inline(always)]
    pub fn try_guard<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> Result<crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>>, crate::Gone>
    {
        let (value, guard) = self.pages.at_guarded(tag);
        let id = tag.erase();
        value.state.read(zalsa.current_revision_of_storage())?;
        // With the read lock held the slot cannot be deleted or reused in this revision, so what it holds is settled: the generation is
        // compared after, because a slot that was reused between a comparison and the lock would be another struct's.
        if !value.matches(id) {
            return Err(crate::Gone::Replaced);
        }
        Ok(guard)
    }

    /// As [`Self::guard`], for an id that this storage may not have made: nothing if it is not a slot of this ingredient.
    #[inline(always)]
    pub fn guard_if_of<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        id: Id,
    ) -> Option<crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>>> {
        let (value, guard) = self.pages.get_guarded(id)?;
        if value
            .state
            .read(zalsa.current_revision_of_storage())
            .is_err()
        {
            write_lock_taken();
        }
        Some(guard)
    }

    /// The slot the key `id` of a table names, if the pages of this ingredient have it: a key that came from a saved state is only as good
    /// as the state.
    #[inline]
    fn value(&self, id: Id) -> Option<&Value<C>> {
        self.pages.get(id)
    }

    /// What of the slot of `id` is read without its lock.
    #[inline]
    pub(in crate::tracked_struct) fn metadata<'a>(
        &'a self,
        _table: &crate::table::Table,
        id: Id,
    ) -> Option<SlotMetadata<'a, C>> {
        self.value(id).map(SlotMetadata::of)
    }

    /// What a running query depends on when it opens the slot of a link that it holds: that the struct is still there. A field it reads
    /// is a dependency of its own, but a struct read through its untracked fields, or only opened, has none: a link that is kept
    /// outside what its creator governs (in an interned struct, say) would leave the query with nothing to say that the struct was
    /// deleted. The edge is on the struct, which is answered by [`Self::existence`] alone: it never changed in itself, so it does not make
    /// what reads it newer than it is.
    #[inline]
    pub fn report_open<
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &self,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        id: Id<crate::table::column::One<Value<C>>>,
    ) {
        let id = id.erase();
        if let Some(value) = self.value(id) {
            zalsa_local.report_tracked_read_simple(
                self.database_key_index(id),
                value.durability.load(),
                Revision::start(),
            );
        }
    }

    /// Returns the database key index for a tracked struct with the given id.
    pub fn database_key_index<K>(&self, id: Id<K>) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id.erase())
    }

    /// Makes the struct. `zalsa` is the storage of `self`, which `Bound` says, so nothing is checked: [`WriteSlot`] and
    /// retirement rely on it.
    fn make_struct<'db, Db: Database>(
        bound: crate::ingredient_cache::Bound<'db, Self, Db>,
        zalsa_local: &mut crate::zalsa_local::Framed<'_, '_, Db>,
        mut fields: C::Fields,
    ) -> C::Struct<'db> {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        this.touched.touch();
        let identity_hash = IdentityHash {
            ingredient_index: this.ingredient_index,
            hash: crate::hash::hash(&C::untracked_fields(&fields)),
        };

        let (current_deps, entry) = TrackedStructEntry::reserve(zalsa_local, identity_hash);

        // Prefer the creating query's earlier memo, then a saved identity not claimed yet.
        let restored = entry.existing_id.is_none();
        let earlier = entry
            .existing_id
            .or_else(|| this.take_restored(&entry.identity));
        if let Some(id) = earlier {
            // The struct already exists in the identity map, or in the database that was saved.
            crate::tracing::trace!(
                "Reuse tracked struct {id:?}",
                id = this.database_key_index(id)
            );

            let update_result = Self::update(bound, id, &current_deps, fields);
            crate::tracing::diag!(TRACE, target: "salsa::create",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                revision = ?zalsa.current_revision(),
                updated = update_result.is_ok(),
                "a tracked struct that a query made before is made again"
            );

            fields = match update_result {
                Ok(updated_id) if updated_id.erase() != id => {
                    entry.insert(zalsa_local, updated_id.erase());
                    return crate::id::FromMinted::from_minted(updated_id);
                }

                // The id has not changed. One taken from the saved database is not in the
                // active query's identity map yet.
                Ok(id) => {
                    if restored {
                        entry.insert(zalsa_local, id.erase());
                    }
                    return crate::id::FromMinted::from_minted(id);
                }

                // Failed to perform the update, we are forced to allocate a new slot.
                Err(fields) => fields,
            };
        }

        // We failed to perform the update, or this is a new tracked struct, so allocate a new entry
        // in the struct map.
        let id = Self::allocate(bound, zalsa_local, &current_deps, entry.identity, fields);
        crate::tracing::diag!(TRACE, target: "salsa::create",
            struct_kind = C::DEBUG_NAME,
            id = id.as_bits(),
            revision = ?zalsa.current_revision(),
            "a tracked struct is made"
        );
        crate::tracing::trace!(
            "Allocated new tracked struct {key:?}",
            key = this.database_key_index(id.erase())
        );
        entry.insert(zalsa_local, id.erase());
        crate::id::FromMinted::from_minted(id)
    }

    fn allocate<'db, Db: Database>(
        bound: crate::ingredient_cache::Bound<'db, Self, Db>,
        zalsa_local: &mut crate::zalsa_local::Framed<'_, '_, Db>,
        current_deps: &Stamp,
        identity: Identity,
        fields: C::Fields,
    ) -> Id<crate::table::column::One<Value<C>>> {
        #[cfg(not(feature = "persistence"))]
        let _ = identity;
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        let current_revision = zalsa.current_revision();
        let value = |id: Id<crate::table::column::One<Value<C>>>| {
            Value::<C>::from_parts(Parts {
                #[cfg(feature = "persistence")]
                identity,
                updated_at: Some(current_revision),
                generation: id.generation(),
                durability: current_deps.durability,
                revisions: C::new_revisions(current_deps.changed_at),
                fields,
                #[cfg(feature = "persistence")]
                changed: true,
                #[cfg(feature = "persistence")]
                dormant: false,
            })
        };

        while let Some(free) = Self::pop_free(bound) {
            let Some(id) = free.next_id() else {
                crate::tracing::info!(
                    "leaking tracked struct {:?} due to generation overflow",
                    this.database_key_index(free.retired_id().erase())
                );
                continue;
            };
            return free
                .reuse(value(id))
                .expect("a deleted slot of the free list is free to be reused");
        }

        let (id, _) = zalsa_local.allocate::<Value<C>, _>(
            zalsa,
            this.ingredient_index,
            &this.columns,
            &this.pages,
            value,
        );

        id
    }

    /// The right to reuse the next deleted slot of this ingredient, in the ingredient and the storage that `bound` says are one another's.
    fn pop_free<'db, Db: Database>(
        bound: crate::ingredient_cache::Bound<'db, Self, Db>,
    ) -> Option<FreeSlot<'db, C, Db>> {
        bound
            .ingredient()
            .free_list
            .pop()
            .map(|retired| retired.into_free(bound))
    }

    /// Update an earlier incarnation through a generation-checked write guard.
    /// A slot already read in this revision keeps its old fields: validation of
    /// a later dependency may have caused the creator to execute again after
    /// another query borrowed those fields (see the preverify/leaked-data tests).
    fn update<'db, Db: Database>(
        bound: crate::ingredient_cache::Bound<'db, Self, Db>,
        id: Id,
        current_deps: &Stamp,
        fields: C::Fields,
    ) -> Result<Id<crate::table::column::One<Value<C>>>, C::Fields> {
        let this = bound.ingredient();
        #[cfg(feature = "persistence")]
        let zalsa = bound.zalsa();
        this.touched.touch();
        let mut slot = match WriteSlot::new(bound, id) {
            Ok(slot) => slot,
            Err(WriteSlotError::ReadLocked) => {
                // The current-revision read lock also prevents generation changes.
                #[cfg(feature = "persistence")]
                if let Some(metadata) = this.metadata(zalsa.table(), id)
                    && metadata
                        .dormant
                        .swap(false, std::sync::atomic::Ordering::AcqRel)
                {
                    metadata
                        .changed
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                // The slot is there, and read: the lookup that found it says which it is.
                return this.pages.get_tagged(id).map(|(tag, _)| tag).ok_or(fields);
            }
            Err(reason) => {
                crate::tracing::diag!(DEBUG, target: "salsa::create",
                    struct_kind = C::DEBUG_NAME,
                    id = id.as_bits(),
                    ?reason,
                    "a tracked struct cannot be updated in its previous slot"
                );
                return Err(fields);
            }
        };
        if id.generation() == u32::MAX {
            crate::tracing::info!(
                "leaking tracked struct {:?} due to generation overflow",
                this.database_key_index(id)
            );
            slot.publish();
            return Err(fields);
        }
        slot.revive();

        // Capture a layer's original fields while the guard excludes readers.
        #[cfg(feature = "persistence")]
        if this.keeping.load(std::sync::atomic::Ordering::Acquire)
            && let Some(cloner) = this.cloner.get()
        {
            this.kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(id)
                .or_insert_with(|| {
                    let fields = slot.clone_fields(*cloner);
                    let data = slot.data();
                    KeptFields {
                        generation: id.generation(),
                        fields,
                        revisions: (0..C::TRACKED_FIELD_INDICES.len())
                            .map(|index| data.revisions[index].load())
                            .collect(),
                        durability: data.durability.load(),
                    }
                });
        }

        let (identity_fields_changed, saved_state_changed) = {
            let data = slot.data();
            // What a save writes of the slot changes with its stamps and durability: the update says how many stamps it moved.
            let mut updated =
                C::update_fields(current_deps.changed_at, data.revisions, data.fields, fields);
            if current_deps.durability < data.durability.load() {
                let new_revisions = C::new_revisions(current_deps.changed_at);
                for i in 0..C::TRACKED_FIELD_INDICES.len() {
                    updated.stamp(&data.revisions[i], new_revisions[i].load());
                }
            }
            #[cfg(feature = "persistence")]
            let durability_changed = data.durability.load() != current_deps.durability;
            data.durability.store(current_deps.durability);
            #[cfg(feature = "persistence")]
            let saved_state_changed = durability_changed || updated.stamps_moved() > 0;
            #[cfg(not(feature = "persistence"))]
            let saved_state_changed = false;
            (updated.identity_changed(), saved_state_changed)
        };
        if identity_fields_changed {
            // A hash collision changed identity: clear the old incarnation's
            // memos before publishing the new generation of this slot.
            slot.clear_memos();
            slot.advance_generation()
                .expect("generation maximum was checked before updating");
        }
        if identity_fields_changed || saved_state_changed {
            slot.mark_changed();
        }
        Ok(slot.publish())
    }

    /// A number for what the fields hold, for [`crate::variants`].
    #[cfg(feature = "persistence")]
    fn fingerprint_of<Db: Database>(&self, zalsa: &Zalsa<Db>, id: Id) -> Option<u64> {
        if !C::PERSIST {
            return None;
        }
        let metadata = self.metadata(zalsa.table(), id)?;
        if !metadata.is_present(id) {
            return None;
        }
        let slot = ReadSlot::<C>::new(self, zalsa, id)?;
        let rows = crate::rows::RowWriter::into_nothing();
        crate::variants::of_serialized(|serializer| C::serialize(slot.fields, &rows, serializer))
    }

    /// Delete what was left for a later revision, now that one has begun.
    /// Leave the deletion of `id`, which was read in this revision, for a later one: its readers
    /// keep its fields alive, and their read lock is never removed.
    #[cold]
    #[inline(never)]
    fn defer_deletion<Db: Database>(&self, zalsa: &Zalsa<Db>, id: Id) {
        let revision = zalsa.current_revision();
        if let Ok(mut deferred) = self.deferred_deletions.lock() {
            deferred.push((id, revision));
            self.has_deferred
                .store(true, std::sync::atomic::Ordering::Release);
        }
        crate::tracing::diag!(INFO, target: "salsa::deferred",
            ?id,
            ?revision,
            "the deletion of a tracked struct that was read in this revision is left for a later one"
        );
    }

    #[inline]
    fn delete_what_was_deferred<Db: Database>(bound: crate::ingredient_cache::Bound<'_, Self, Db>) {
        if bound
            .has_deferred
            .load(std::sync::atomic::Ordering::Acquire)
        {
            Self::delete_what_was_deferred_cold(bound);
        }
    }

    #[cold]
    #[inline(never)]
    fn delete_what_was_deferred_cold<Db: Database>(
        bound: crate::ingredient_cache::Bound<'_, Self, Db>,
    ) {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        let current = zalsa.current_revision();
        let ready: Vec<Id> = match this.deferred_deletions.lock() {
            Ok(mut deferred) if deferred.iter().any(|(_, asked)| *asked < current) => {
                let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut *deferred)
                    .into_iter()
                    .partition(|(_, asked)| *asked < current);
                *deferred = waiting;
                if deferred.is_empty() {
                    this.has_deferred
                        .store(false, std::sync::atomic::Ordering::Release);
                }
                ready.into_iter().map(|(id, _)| id).collect()
            }
            _ => return,
        };
        for id in ready {
            Self::delete_entity(bound, id);
        }
    }

    /// Deletes the given entities. This is used after a query `Q` executes and we can compare
    /// the entities `E_now` that it produced in this revision vs the entities
    /// `E_prev` it produced in the last revision. Any missing entities `E_prev - E_new` can be
    /// deleted.
    ///
    /// # Warning
    ///
    /// Using this method on an entity id that MAY be used in the current revision will lead to
    /// unspecified results (but not UB). See [`InternedIngredient::delete_index`] for more
    /// discussion and important considerations.
    pub(crate) fn delete_entity<Db: Database>(
        bound: crate::ingredient_cache::Bound<'_, Self, Db>,
        id: Id,
    ) {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        Self::delete_what_was_deferred(bound);
        zalsa.event(|| {
            Event::new(crate::EventKind::DidDiscard {
                key: this.database_key_index(id),
            })
        });

        this.touched.touch();
        match WriteSlot::new(bound, id) {
            Ok(slot) => slot.retire(),
            Err(WriteSlotError::ReadLocked) => this.defer_deletion(zalsa, id),
            Err(reason) => {
                crate::tracing::diag!(DEBUG, target: "salsa::discard",
                    struct_kind = C::DEBUG_NAME,
                    id = id.as_bits(),
                    ?reason,
                    "a tracked struct that is already gone or locked is not deleted"
                );
            }
        }
    }

    /// Says, as an event, that the fields of a struct that is gone are about to be read, which is a panic: with the
    /// struct's kind and id and whether it was deleted or its slot was reused, which the panic does not say.
    /// Called when a read finds the struct gone (and panics after it) or dormant: the lookups this
    /// does to say which are kept off the path of every read.
    #[cold]
    #[inline(never)]
    fn say_if_gone<Db: Database>(&self, zalsa: &Zalsa<Db>, id: Id) {
        let metadata = self.metadata(zalsa.table(), id);
        let state = metadata
            .as_ref()
            .map_or(crate::Existence::Deleted, |metadata| metadata.existence(id));
        let dormant = metadata.is_some_and(|metadata| metadata.is_dormant(id));
        if state != crate::Existence::Exists || dormant {
            DEAD_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(ERROR, target: "salsa::dead_read",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                state = ?state,
                dormant,
                revision = ?zalsa.current_revision(),
                "the fields of a tracked struct that is gone are read"
            );
        }
    }

    /// Return reference to the field data ignoring dependency tracking.
    /// Used for debugging.
    pub fn leak_fields<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        s: C::Struct<'db>,
    ) -> &'db C::Fields {
        self.untracked_field(zalsa, s)
    }

    /// Reads a tracked field for a session that read-locked the slot of `id`.
    #[inline(always)]
    pub fn tracked_field_in<
        'db,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        id: Id,
        resolved: Resolved<'db, C>,
        relative_tracked_index: usize,
    ) -> &'db C::Fields {
        Self::read_tracked_field(zalsa_local, id, resolved.0, relative_tracked_index)
    }

    #[inline(always)]
    fn read_tracked_field<
        'db,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        id: Id,
        slot: ReadSlot<'db, C>,
        relative_tracked_index: usize,
    ) -> &'db C::Fields {
        let field_ingredient_index = slot.ingredient_index.successor(relative_tracked_index);
        let field_changed_at = slot.revisions[relative_tracked_index].load();
        zalsa_local.report_tracked_read_simple(
            DatabaseKeyIndex::new(field_ingredient_index, id),
            slot.durability,
            field_changed_at,
        );

        slot.fields
    }

    /// Read-locks the slot of `id` for the revision, for a session to keep.
    #[inline]
    pub fn resolve<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> Resolved<'z, C> {
        Resolved(self.read_slot(zalsa, tag.erase()))
    }

    /// [`Self::resolve`] for an id that nothing has proved: nothing if it is no slot of this ingredient, or the struct is gone.
    #[inline]
    pub fn resolve_if_of<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        id: Id,
    ) -> Option<Resolved<'z, C>> {
        self.pages.get(id)?;
        let slot = ReadSlot::<C>::new(self, zalsa, id)?;
        (!slot.is_dormant()).then_some(Resolved(slot))
    }

    /// [`Self::untracked_field`] for a session that read-locked the slot.
    #[inline(always)]
    pub fn untracked_field_in<'db>(resolved: Resolved<'db, C>) -> &'db C::Fields {
        resolved.0.fields
    }

    /// Access to this untracked field.
    ///
    /// Note that this function returns the entire tuple of value fields.
    /// The caller is responsible for selecting the appropriate element.
    pub fn untracked_field<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        s: C::Struct<'db>,
    ) -> &'db C::Fields {
        let id = AsId::as_id(&s);

        // A read of a tracked struct's fields locks it for the revision, and a struct that was read cannot be deleted
        // in it. Said, so that the read that made a deletion impossible can be found.
        crate::tracing::diag!(TRACE, target: "salsa::read",
            struct_kind = C::DEBUG_NAME,
            id = id.as_bits(),
            revision = ?zalsa.current_revision(),
            "the fields of a tracked struct are read"
        );
        // Note that we do not need to add a dependency on the tracked struct
        // as IDs that are reused increment their generation, invalidating any
        // dependent queries directly.
        self.read_slot(zalsa, id).fields
    }

    /// Read-lock the fields of `id`, saying so if the struct is gone or dormant.
    #[inline]
    fn read_slot<'z, Db: Database>(&'z self, zalsa: &'z Zalsa<Db>, id: Id) -> ReadSlot<'z, C> {
        match ReadSlot::<C>::new(self, zalsa, id) {
            Some(slot) => {
                if slot.is_dormant() {
                    self.say_if_gone(zalsa, id);
                }
                slot
            }
            None => {
                self.say_if_gone(zalsa, id);
                panic!("tracked struct is deleted, replaced, or write-locked")
            }
        }
    }

    /// Enumerate live entry handles without locking their fields. Accessing an
    /// entry's value takes a revision read lock and checks that its ID is current.
    pub fn entries<'db, Db: Database>(
        bound: crate::ingredient_cache::Bound<'db, Self, Db>,
    ) -> impl Iterator<Item = StructEntry<'db, C, Db>> {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        this.pages.iter().filter_map(move |(id, slot)| {
            let metadata = SlotMetadata::<C>::of(slot);
            // Deleted values remain allocated for reuse with `updated_at == None`; a dormant one is allocated and not there.
            if metadata.updated_at().is_none() || metadata.holds_dormant() {
                return None;
            }
            // The id the table gives is of the slot; the generation is the value's.
            let tag = id.in_generation_of(
                id.erase().with_generation(
                    metadata
                        .generation
                        .load(std::sync::atomic::Ordering::Acquire),
                ),
            );
            Some(StructEntry {
                zalsa,
                ingredient: this,
                key: this.database_key_index(tag.erase()),
                tag,
            })
        })
    }
}

/// A tracked struct entry.
pub struct StructEntry<'db, C, Db: Database>
where
    C: Configuration,
{
    #[cfg_attr(not(feature = "salsa_unstable"), allow(dead_code))]
    zalsa: &'db Zalsa<Db>,
    #[cfg_attr(not(feature = "salsa_unstable"), allow(dead_code))]
    ingredient: &'db IngredientImpl<C>,
    key: DatabaseKeyIndex,
    tag: Id<crate::table::column::One<Value<C>>>,
}

impl<'db, C, Db: Database> StructEntry<'db, C, Db>
where
    C: Configuration,
{
    /// Returns the `DatabaseKeyIndex` for this entry.
    pub fn key(&self) -> DatabaseKeyIndex {
        self.key
    }

    /// Returns the tracked struct.
    pub fn as_struct(&self) -> C::Struct<'_> {
        crate::id::FromMinted::from_minted(self.tag)
    }

    #[cfg(feature = "salsa_unstable")]
    /// The fields of this entry's struct, kept alive for the database borrow.
    /// Panics if its slot was deleted or reused since enumeration.
    pub fn fields(&self) -> &'db C::Fields {
        // Reading a value deliberately freezes its fields for this revision;
        // merely enumerating entry keys must leave its creator free to run.
        ReadSlot::<C>::new(self.ingredient, self.zalsa, self.key.key_index())
            .expect("tracked entry is deleted, replaced, or write-locked")
            .fields
    }
}

impl<'db, C, Db: Database> crate::ingredient_cache::Bound<'db, IngredientImpl<C>, Db>
where
    C: Configuration,
{
    /// Makes a tracked struct with these fields in the running query. The ingredient is shown to be of the storage by
    /// being `Bound` to it.
    pub fn new_struct(
        self,
        zalsa_local: &mut crate::zalsa_local::Framed<'_, '_, Db>,
        fields: C::Fields,
    ) -> C::Struct<'db> {
        IngredientImpl::make_struct(self, zalsa_local, fields)
    }
}

#[cfg(feature = "persistence")]
impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    fn push_page_of(&self, table: &crate::table::Table) {
        table.push_restored_owned_page(
            self.ingredient_index,
            &self.columns,
            crate::table::owned::OwnedMeta::of::<Value<C>>(),
        );
    }

    fn columns_of(&self) -> &crate::table::column::StructColumns {
        &self.columns
    }
}

impl<C, Db: Database + crate::zalsa::StoresJar<JarImpl<C>>> Ingredient<Db> for IngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    type Kept = Option<KeptSet<C, Db>>;

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    type Key = crate::table::column::One<Value<C>>;

    #[cfg(feature = "persistence")]
    type Slots = ();

    fn entry_keys(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>) -> Vec<DatabaseKeyIndex> {
        Self::entries(crate::ingredient_cache::Bound::of_own(zalsa, self))
            .map(|entry| entry.key())
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn inspect_ids(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id<Self::Key>> {
        let result: Vec<Id> = {
            Self::entries(crate::ingredient_cache::Bound::of_own(inspection, self))
                .map(|entry| entry.key.key_index())
                .collect()
        };
        result.into_iter().map(Id::of_kind).collect()
    }

    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(
        &self,
        _slots: crate::zalsa::SlotsStable<'_>,
        id: Id<Self::Key>,
    ) -> bool {
        let id = id.erase();
        self.value(id).is_some_and(|value| {
            value.generation.load(std::sync::atomic::Ordering::Acquire) == id.generation()
        })
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn is_tracked_struct(&self) -> bool {
        true
    }

    /// Whether the slot of `input` holds the struct the id is of: its generation, if it does and the struct is there.
    #[cfg(feature = "persistence")]
    fn fingerprint<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
    ) -> Option<u64> {
        let input = input.erase();
        let zalsa = db.zalsa();
        self.metadata(zalsa.table(), input)
            .is_some_and(|metadata| metadata.is_present(input))
            .then_some(u64::from(input.generation()))
    }

    #[cfg(feature = "persistence")]
    fn set_dormant(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>, id: Id<Self::Key>) {
        let id = id.erase();
        let zalsa = zalsa.zalsa();
        let Some(metadata) = self.metadata(zalsa.table(), id) else {
            return;
        };
        if metadata.matches(id)
            && !metadata
                .dormant
                .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            metadata
                .changed
                .store(true, std::sync::atomic::Ordering::Release);
            self.touched.touch();
        }
    }

    fn is_dormant(&self, zalsa: &Zalsa<Db>, id: Id<Self::Key>) -> bool {
        let id = id.erase();
        self.metadata(zalsa.table(), id)
            .is_some_and(|metadata| metadata.is_dormant(id))
    }

    #[cfg(feature = "persistence")]
    fn struct_fields_changed_after(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        id: Id<Self::Key>,
        revision: Revision,
    ) -> bool {
        let id = id.erase();
        // Inspection excludes query execution and wholesale slot reuse. A checked,
        // shared slot borrow is sufficient; no raw field projection is needed.
        let Some(data) = self.value(id) else {
            return true;
        };
        if data.generation.load(std::sync::atomic::Ordering::Acquire) != id.generation()
            || data.updated_at().is_none()
            || data.dormant.load(std::sync::atomic::Ordering::Acquire)
        {
            return true;
        }
        (0..C::TRACKED_FIELD_INDICES.len()).any(|index| data.revisions[index].load() > revision)
    }

    fn maybe_changed_after<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
        _revision: Revision,
    ) -> VerifyResult {
        // Any change to a tracked struct results in a new ID generation, so what a query depends on is its tracked fields, and the
        // struct itself only where a link to it was opened outside of what its creator governs (`Self::report_open`): then the
        // dependency is that the struct is still there, which a deleted one, or one whose slot was reused, is not (a dormant one is).
        let zalsa = db.zalsa();
        let input = input.erase();
        // Dormant is not gone: a struct restored from a state waits for its creator to confirm it, and a creator that was found
        // unchanged (by its fingerprint) never does, though the struct is as it was. What this says is that the struct was not deleted
        // or replaced, which is `existence`.
        VerifyResult::changed_if(
            self.metadata(zalsa.table(), input)
                .is_none_or(|metadata| metadata.existence(input) != crate::Existence::Exists),
        )
    }

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        _reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: crate::zalsa_local::QueryEdge,
        serialized_edges: &mut crate::hash::FxIndexSet<crate::zalsa_local::QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        // An edge to the struct (`Self::report_open`) that is not saved with the struct (one that is saved is kept as it is, by the reader
        // of the edge, which asks whether the dependency is persistable): there is no struct to ask after a restore, and a memo that
        // keeps an edge to what is not restored is not restored itself. What covers the reader is the query that made the struct, which
        // is an edge of the reader's too (the link was read from it), as it was before the struct had an edge.
        let _ = (edge, serialized_edges);
        true
    }

    fn flatten_cycle_head_dependencies(
        &self,
        _zalsa: &Zalsa<Db>,
        _round: Option<&crate::round::Round<'_, Db>>,
        id: Id<Self::Key>,
        flattened_input_outputs: &mut crate::hash::FxIndexSet<crate::zalsa_local::QueryEdge>,
        _seen: &mut crate::hash::FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        flattened_input_outputs.insert(crate::zalsa_local::QueryEdge::input(
            self.database_key_index(id),
        ));
        true
    }

    fn delete_stale(
        &self,
        zalsa: crate::ingredient::OwnZalsa<'_, Db>,
        executor: DatabaseKeyIndex,
        stale_key: crate::Id,
    ) -> bool {
        self.delete_stale_struct(zalsa, executor, stale_key);
        true
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    fn class(&self) -> crate::leaf::Class {
        crate::leaf::Class::TrackedStruct
    }

    #[cfg(feature = "persistence")]
    fn owned_columns(&self) -> Option<&crate::table::column::StructColumns> {
        Some(self.columns_of())
    }

    #[cfg(feature = "persistence")]
    fn push_empty_page(&self, table: &crate::table::Table) -> bool {
        self.push_page_of(table);
        true
    }

    /// Returns memory usage information about any tracked structs.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        let memory_usage = Self::entries(crate::ingredient_cache::Bound::of_own(inspection, self))
            .filter_map(|entry| {
                // Do not read-lock fields just to inspect allocation sizes.
                // The inspection already excludes writers.
                let id = entry.key.key_index();
                entry
                    .ingredient
                    .value(id)
                    .map(|value| value.memory_usage(inspection, id))
            })
            .collect();

        Some(memory_usage)
    }

    fn existence(&self, zalsa: &Zalsa<Db>, id: Id<Self::Key>) -> crate::Existence {
        let id = id.erase();
        self.metadata(zalsa.table(), id)
            .map_or(crate::Existence::Deleted, |metadata| metadata.existence(id))
    }

    #[cfg(feature = "persistence")]
    fn live_struct_ids(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>) -> Vec<Id<Self::Key>> {
        let result: Vec<Id> = {
            Self::entries(crate::ingredient_cache::Bound::of_own(zalsa, self))
                .map(|entry| entry.key().key_index())
                .collect()
        };
        result.into_iter().map(Id::of_kind).collect()
    }

    #[cfg(feature = "persistence")]
    fn slot_count(&self, zalsa: &Zalsa<Db>) -> Option<u64> {
        let _ = zalsa;
        Some(self.pages.iter().count() as u64)
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    fn should_serialize(&self, zalsa: &Zalsa<Db>) -> bool {
        let _ = zalsa;
        C::PERSIST
            && self
                .pages
                .iter()
                // Serialization has exclusive database access, so any value that is not
                // write-locked is live, even if it has not been verified in this revision.
                .any(|(_, value)| value.updated_at().is_some())
    }

    #[cfg(feature = "persistence")]
    fn serialize<'db, S: serde::Serializer>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, Db>,
        form: crate::blob::Form,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(
            &persistence::SerializeIngredient {
                inspection,
                form,
                ingredient: self,
            },
            serializer,
        )
    }

    #[cfg(feature = "persistence")]
    fn deserialize<'de, D: serde::Deserializer<'de>>(
        &mut self,
        zalsa: crate::zalsa::Decoding<'_, Db>,
        deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        let form = zalsa.frame().form();
        let deserialize = persistence::DeserializeIngredient {
            zalsa,
            ingredient: self,
            form,
        };

        serde::de::DeserializeSeed::deserialize(deserialize, deserializer)
    }

    #[cfg(feature = "persistence")]
    fn keeps_fields(&self) -> bool {
        self.cloner.get().is_some()
    }

    #[cfg(feature = "persistence")]
    fn record_kept_fields(&self) {
        self.kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        self.keeping.store(
            self.cloner.get().is_some(),
            std::sync::atomic::Ordering::Release,
        );
    }

    #[cfg(feature = "persistence")]
    fn take_kept_fields(&self) -> Self::Kept {
        self.keeping
            .store(false, std::sync::atomic::Ordering::Release);
        let kept: Vec<(Id, KeptFields<C>)> = std::mem::take(
            &mut *self
                .kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
        .into_iter()
        .collect();
        if kept.is_empty() {
            None
        } else {
            Some(KeptSet::<C, Db> {
                touched: std::sync::Arc::clone(&self.touched),
                entries: kept,
                database: PhantomData,
            })
        }
    }

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    /// Say how the fields of the structs are copied, so that a layer puts them back: what the struct's fields are is the type of the
    /// function, so there is no type to check.
    #[cfg(feature = "persistence")]
    pub(crate) fn keep_fields_with(&self, cloner: FieldCloner<C>) {
        // A cloner that was set stays: it is the one of the same fields, which is all that there is to set.
        let _ = self.cloner.set(cloner);
    }

    fn delete_stale_struct<Db: Database>(
        &self,
        zalsa: crate::ingredient::OwnZalsa<'_, Db>,
        executor: DatabaseKeyIndex,
        stale_key: crate::Id,
    ) {
        let bound = crate::ingredient_cache::Bound::of_own(zalsa, self);
        let zalsa = bound.zalsa();
        // Said as an event, so that a struct that something else made again, and found deleted, can be
        // traced to the memo that deleted it.
        crate::tracing::diag!(DEBUG, target: "salsa::discard",
            struct_kind = C::DEBUG_NAME,
            id = stale_key.as_bits(),
            executor_query = zalsa.ingredient_at(executor.ingredient_index()).debug_name(),
            executor_key = executor.key_index().as_bits(),
            "a tracked struct is deleted: its query does not make it any more"
        );
        // This method is called when, in prior revisions,
        // `executor` creates a tracked struct `salsa_output_key`,
        // but it did not in the current revision.
        // In that case, we can delete `stale_key` and any data associated with it.
        Self::delete_entity(bound, stale_key)
    }
}

#[cfg(feature = "persistence")]
impl<C, Db: Database + crate::zalsa::StoresJar<JarImpl<C>>> crate::ingredient::PersistIngredient<Db>
    for IngredientImpl<C>
where
    C: Configuration,
{
    fn key_is_there(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>, input: Id) -> bool {
        let zalsa = zalsa.zalsa();
        self.metadata(zalsa.table(), input)
            .is_some_and(|metadata| metadata.is_present(input))
    }
    fn prepare_memo_key(&self, _zalsa: crate::ingredient::OwnZalsa<'_, Db>, _input: Id) -> bool {
        // An old tracked key cannot be locked before its creator updates its fields.
        // Ordinary query execution reaches this key after validating its creator.
        false
    }
    fn tracked_output_stamps(
        &self,
        zalsa: crate::ingredient::OwnZalsa<'_, Db>,
        id: Id,
    ) -> Option<Box<[Revision]>> {
        let zalsa = zalsa.zalsa();
        // The pages of the ingredient say whether the id is a slot of it.
        let metadata = self.metadata(zalsa.table(), id)?;
        if !metadata.is_present(id) {
            return None;
        }
        Some(
            (0..C::TRACKED_FIELD_INDICES.len())
                .map(|index| metadata.revisions[index].load())
                .collect(),
        )
    }
    fn tracked_output_fingerprint(
        &self,
        output: crate::function::outputs::OwnOutput<'_, Db>,
    ) -> Option<u64> {
        let zalsa = output.storage();
        let id = output.id();
        if !C::PERSIST
            || !self
                .metadata(zalsa.table(), id)
                .is_some_and(|metadata| metadata.is_present(id))
        {
            return None;
        }
        // The private capability constructor checked membership in the claimed creator's current memo, ingredient and storage. Its
        // borrowed creator claim prevents field writes and deletion, including during serialization. Only the owned fingerprint
        // escapes this borrow. No revision read lock is taken: a mismatch must permit fallback updates.
        let fields = self.value(id)?.fields_in(&output);
        let rows = crate::rows::RowWriter::into_nothing();
        crate::variants::of_serialized(|serializer| C::serialize(fields, &rows, serializer))
    }
    fn unchanged_since_restore(&self) -> bool {
        !self.touched.is_touched()
    }
    fn touched_by(&self) -> Option<String> {
        self.touched.touched_by()
    }
    fn mark_restored(&self) {
        self.touched.clear();
    }
    fn copy_restore_configuration(&self, target: &mut Self) {
        target.cloner = self.cloner.clone();
    }
}

impl<C> std::fmt::Debug for IngredientImpl<C>
where
    C: Configuration,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("ingredient_index", &self.ingredient_index)
            .finish()
    }
}

impl<C> Value<C>
where
    C: Configuration,
{
    /// Fields of this tracked struct, while nothing writes any slot (which `quiet` says).
    ///
    /// They can change across revisions, but they do not change within
    /// a particular revision.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn fields_in<'a>(
        &'a self,
        quiet: &'a impl crate::table::Quiescent,
    ) -> &'a C::Fields {
        &self.state.peek(quiet).fields
    }
}

#[cold]
#[inline(never)]
fn write_lock_taken() -> ! {
    panic!("write lock taken; value leaked across threads or user functions not deterministic")
}

#[cfg(feature = "salsa_unstable")]
impl<C> Value<C>
where
    C: Configuration,
{
    /// Returns memory usage information about the tracked struct that `self` is the slot `id` of.
    fn memory_usage<Db: Database>(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
        id: Id,
    ) -> crate::database::SlotInfo {
        let heap_size = C::heap_size(self.fields_in(&inspection));
        let memos = inspection.memo_memory_usage(id);

        crate::database::SlotInfo {
            debug_name: C::DEBUG_NAME,
            size_of_metadata: mem::size_of::<Self>() - mem::size_of::<C::Fields>(),
            size_of_fields: mem::size_of::<C::Fields>(),
            heap_size_of_fields: heap_size,
            memos,
        }
    }
}

impl<C> Slot for Value<C>
where
    C: Configuration,
{
    fn id_struct_type_id() -> std::any::TypeId {
        std::any::TypeId::of::<C::Struct<'static>>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stamp that is put where it is has not moved, and what the update says is what moved: the save is not told of a slot that was
    /// stamped again with the revision it had.
    #[test]
    fn an_update_counts_the_stamps_that_moved_and_not_those_that_were_put_where_they_were() {
        let start = Revision::start();
        let next = start.next();
        let (first, second, third) = (
            AtomicRevision::new(start),
            AtomicRevision::new(next),
            AtomicRevision::new(start),
        );
        let mut updated = Updated::none();
        assert_eq!(updated, Updated::default());
        updated.stamp(&first, next);
        updated.stamp(&second, next);
        assert_eq!(updated.stamps_moved(), 1);
        assert!(!updated.identity_changed());
        updated.identity(false);
        assert!(!updated.identity_changed());
        updated.stamp(&third, next);
        updated.identity(true);
        updated.identity(false);
        assert_eq!(updated.stamps_moved(), 2);
        assert!(updated.identity_changed());
        assert_eq!([first.load(), second.load(), third.load()], [next; 3]);
    }

    #[test]
    fn disambiguators_are_per_ingredient_and_hash() {
        let mut map = IdentityMap::default();
        let keys = [(0, 0), (0, 1), (1, 0), (1, 1)].map(|(ingredient, hash)| IdentityHash {
            ingredient_index: IngredientIndex::new(ingredient),
            hash,
        });
        let mut expected = Vec::new();
        for n in 0..2 {
            for key in keys {
                let identity = Identity::new(key, Disambiguator(n));
                let id = Id::from_bits(expected.len() as u64 + 1);
                assert_eq!(map.identify(key), (identity, None));
                expected.push((key, identity, id));
            }
        }

        let mut map = IdentityMap::default();
        for &(_, identity, id) in &expected {
            map.seed(&[(identity, id)]);
        }
        for (key, identity, id) in expected {
            assert_eq!(map.identify(key), (identity, Some(id)));
        }
    }

    #[test]
    fn iteration_reserves_active_identities_and_reuses_the_next_stale_id() {
        let hash = IdentityHash {
            ingredient_index: IngredientIndex::new(0),
            hash: 17,
        };
        let ids = [0, 1, 2, 3].map(|n| {
            (
                Identity::new(hash, Disambiguator(n)),
                Id::from_bits(u64::from(n) + 1),
            )
        });
        let mut map = IdentityMap::default();

        // The previous iteration recreated the first two of four structs. A
        // hash table drain can return disambiguator one before zero.
        map.seed(&ids[2..]);
        map.seed(&ids[..2]);
        map.mark_all_active(&[ids[1], ids[0]]);
        assert_eq!(map.identify(hash), (ids[2].0, Some(ids[2].1)));
        let (active, stale) = map.drain();
        assert_eq!(active.len(), 3);
        assert_eq!(stale, [ids[3]]);

        // A new revision starts at zero.
        map.seed(&active);
        assert_eq!(map.identify(hash), (ids[0].0, Some(ids[0].1)));
        assert_eq!(map.identify(hash), (ids[1].0, Some(ids[1].1)));
    }

    #[test]
    #[cfg(not(shuttle))]
    fn tracked_struct_entries_can_be_dropped_or_finish_out_of_order() {
        let mut state =
            crate::zalsa_local::DbLocal::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new();
        use crate::task::Holds as _;
        let tasks = crate::task::Tasks::default();
        let lease = tasks.lease();
        let mut running = crate::zalsa_local::Local::of(&mut state, lease.task());
        let hash = IdentityHash {
            ingredient_index: IngredientIndex::new(0),
            hash: 17,
        };
        let mut frame = running.push_query(DatabaseKeyIndex::of_function(
            IngredientIndex::of_function_made_with(IngredientIndex::new(1)),
            Id::from_bits(1).of_kind(),
        ));
        let old = Id::from_bits(1);
        frame.seed_tracked_struct_ids(&[(Identity::new(hash, Disambiguator(0)), old)]);
        let mut frame = frame.start();
        let mut running = frame.local();
        let zalsa_local = &mut running;
        let (_, first) = TrackedStructEntry::reserve(zalsa_local, hash);
        assert_eq!(first.existing_id, Some(old));
        let replacement = old.next_generation().unwrap();
        first.insert(zalsa_local, replacement);

        // Replacing ID zero must preserve the counter. Abandon reservation one.
        let _ = TrackedStructEntry::reserve(zalsa_local, hash);

        // Nested creations can grow the table before an outer one finishes.
        let entries: Vec<_> = (2..32)
            .map(|i| {
                (
                    TrackedStructEntry::reserve(zalsa_local, hash).1,
                    Id::from_bits(i),
                )
            })
            .collect();
        for (entry, id) in entries.into_iter().rev() {
            entry.insert(zalsa_local, id);
        }

        let pools =
            crate::reading::Pools::<crate::DatabaseImpl<crate::storage_layout::Empty>>::default();
        let completed = frame
            .pop(Default::default(), pools.reading().pools())
            .unwrap();
        assert!(completed.stale_tracked_structs.is_empty());
        let ids = completed.revisions.tracked_struct_ids();
        assert_eq!(ids.len(), 31);
        for &(identity, id) in ids {
            match identity.disambiguator.0 {
                0 => assert_eq!(id, replacement),
                1 => panic!("abandoned identity was published"),
                n => assert_eq!(u64::from(n), id.as_bits()),
            }
        }
    }
}

#[cfg(all(test, feature = "macros", not(shuttle)))]
mod slot_lifecycle_tests {
    use super::*;
    use crate as salsa;
    use crate::zalsa::ZalsaDatabase;
    use crate::{Database, Existence, Setter};

    trait Needs:
        Database
        + salsa::Identity<Is = TestDb>
        + salsa::Has<Source>
        + salsa::Has<Output<'static>>
        + salsa::Has<original>
        + salsa::Has<replacement>
        + salsa::Has<text_of>
        + salsa::Has<text_of_either>
    {
    }

    #[salsa::db(jars(Source, Output<'static>, original, replacement, text_of, text_of_either))]
    #[derive(Clone)]
    struct TestDb {
        storage: crate::Storage<Self>,
    }

    impl TestDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }

    impl Database for TestDb {}

    impl Needs for TestDb {}

    #[salsa::input]
    struct Source {
        present: bool,
    }

    #[salsa::tracked]
    struct Output<'db> {
        name: String,
        #[tracked]
        text: String,
    }

    #[salsa::tracked]
    fn original<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        source: salsa::Branded<'db, 'b, Source>,
    ) -> Result<Option<salsa::Detached<Output<'static>, TestDb>>, salsa::Stopped> {
        Ok(
            (*Source::present_in(query.slotted(source), query)).then(|| {
                let output = Output::new_in(query, "original".into(), "first".into());
                query.detach(output.key())
            }),
        )
    }

    #[salsa::tracked]
    fn replacement<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    ) -> Result<salsa::Detached<Output<'static>, TestDb>, salsa::Stopped> {
        let output = Output::new_in(query, "replacement".into(), "second".into());
        Ok(query.detach(output.key()))
    }

    #[salsa::tracked(returns(clone))]
    fn text_of<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        output: salsa::Branded<'db, 'b, Output<'db>>,
    ) -> Result<String, salsa::Stopped> {
        Ok(Output::text_in(query.slotted(output), query).to_string())
    }

    /// A supertype of the output: a query of it reaches the memos of the slot through the page, not through the type.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
    enum Either<'db> {
        Output(Output<'db>),
    }

    #[salsa::tracked(returns(clone))]
    fn text_of_either<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        either: salsa::Branded<'db, 'b, Either<'db>>,
    ) -> Result<String, salsa::Stopped> {
        Ok(match Either::split(either, query) {
            EitherSplit::Output(output) => {
                Output::text_in(query.slotted(output), query).to_string()
            }
        })
    }

    type Made = salsa::Detached<Output<'static>, TestDb>;

    /// A source that is `present`.
    fn new_source(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        present: bool,
    ) -> salsa::Detached<Source, TestDb> {
        outside
            .session(db, |session| {
                let made = Source::new_in(session, present).key();
                session.detach(made)
            })
            .unwrap()
    }

    /// What `original` gives for `source`.
    fn original_of(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        source: salsa::Detached<Source, TestDb>,
    ) -> Option<Made> {
        outside
            .session(db, |session| {
                *original::in_session(session, session.attach(source).unwrap()).unwrap()
            })
            .unwrap()
    }

    /// What `replacement` gives.
    fn replacement_of(outside: &mut salsa::Outside<TestDb>, db: &TestDb) -> Made {
        outside
            .session(db, |session| *replacement::in_session(session).unwrap())
            .unwrap()
    }

    /// What `text_of` gives for `output`.
    fn text_of_output(outside: &mut salsa::Outside<TestDb>, db: &TestDb, output: Made) -> String {
        outside
            .session(db, |session| {
                let output = session.attach::<Output<'static>>(output).unwrap();
                text_of::in_session(session, output).unwrap()
            })
            .unwrap()
    }

    /// What `text_of_either` gives for `output` seen as the supertype.
    fn text_of_either_output(
        outside: &mut salsa::Outside<TestDb>,
        db: &TestDb,
        output: Made,
    ) -> String {
        outside
            .session(db, |session| {
                let either = session
                    .attach(output.widen::<Either<'static>>().any())
                    .unwrap();
                text_of_either::in_session(session, either).unwrap()
            })
            .unwrap()
    }

    /// The tracked text of an output.
    fn field_text(outside: &mut salsa::Outside<TestDb>, db: &TestDb, output: Made) -> String {
        outside
            .session(db, |session| {
                let output = session.attach::<Output<'static>>(output).unwrap();
                Output::text_in(session.slotted(output), session).clone()
            })
            .unwrap()
    }

    /// The key of the query `name` of the salsa struct `id`.
    fn key_of(db: &TestDb, name: &str, id: Id) -> crate::DatabaseKeyIndex {
        let index = db
            .zalsa()
            .ingredients()
            .find(|ingredient| ingredient.debug_name() == name && ingredient.is_function())
            .expect("the query is registered")
            .ingredient_index();
        crate::DatabaseKeyIndex::new(index, id)
    }

    /// The value, as it is when it was deleted: stamped with none.
    #[cfg(feature = "persistence")]
    fn deleted(value: Value<Output<'static>>) -> Value<Output<'static>> {
        let Value {
            generation,
            revisions,
            durability,
            state,
            #[cfg(feature = "persistence")]
            changed,
            #[cfg(feature = "persistence")]
            dormant,
        } = value;
        let (_, state) = state.into_parts();
        Value::from_parts(Parts {
            #[cfg(feature = "persistence")]
            identity: state.identity,
            updated_at: None,
            generation: generation.into_inner(),
            durability: durability.load(),
            revisions,
            fields: state.fields,
            #[cfg(feature = "persistence")]
            changed: changed.into_inner(),
            #[cfg(feature = "persistence")]
            dormant: dormant.into_inner(),
        })
    }

    fn replacement_value(db: &TestDb, id: Id) -> Value<Output<'static>> {
        Value::from_parts(Parts {
            #[cfg(feature = "persistence")]
            identity: Identity {
                ingredient_index: Output::ingredient(db).ingredient_index,
                hash: 42,
                disambiguator: Disambiguator(0),
            },
            updated_at: Some(db.zalsa().current_revision()),
            generation: id.generation(),
            durability: Durability::LOW,
            revisions: <Output<'static> as Configuration>::new_revisions(
                db.zalsa().current_revision(),
            ),
            fields: ("replacement".into(), "owned fields".into()),
            #[cfg(feature = "persistence")]
            changed: true,
            #[cfg(feature = "persistence")]
            dormant: false,
        })
    }

    #[test]
    fn free_slot_rejects_a_replacement_with_the_wrong_generation() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let id = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        assert!(original_of(&mut outside, &db, source).is_none());
        let ingredient = Output::ingredient_bound(db.zalsa());
        let bound = ingredient;
        let free = IngredientImpl::pop_free(bound).unwrap();
        assert_eq!(
            free.reuse(replacement_value(&db, id)),
            Err(slot::ReuseSlotError::InvalidReplacement),
        );
        assert_eq!(
            ingredient.existence(db.zalsa(), id.of_kind()),
            Existence::Deleted
        );
    }

    /// A memo that depends on a query of a struct is verified after the struct is gone: the key is stale, and what depended
    /// on it has changed. It is not for the key to be looked up in a slot that holds nothing, or something else.
    #[test]
    fn verifying_a_query_of_a_deleted_struct_reports_it_changed() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let output = original_of(&mut outside, &db, source).unwrap();
        let id = output.id();
        assert_eq!(text_of_output(&mut outside, &db, output), "first");
        let verified = db.zalsa().current_revision();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        assert!(original_of(&mut outside, &db, source).is_none());
        assert_eq!(
            Output::ingredient(&db).existence(db.zalsa(), id.of_kind()),
            Existence::Deleted
        );

        let key = key_of(&db, "text_of", id);
        let result = outside.root(&db, |zalsa_local| {
            key.maybe_changed_after(&db, zalsa_local, verified)
        });
        assert!(
            matches!(result, crate::function::VerifyResult::Changed),
            "{result:?}"
        );
    }

    #[test]
    fn verifying_a_query_of_a_deleted_struct_through_a_supertype_reports_it_changed() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let output = original_of(&mut outside, &db, source).unwrap();
        let id = output.id();
        assert_eq!(text_of_either_output(&mut outside, &db, output), "first");
        let verified = db.zalsa().current_revision();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        assert!(original_of(&mut outside, &db, source).is_none());

        let key = key_of(&db, "text_of_either", id);
        let result = outside.root(&db, |zalsa_local| {
            key.maybe_changed_after(&db, zalsa_local, verified)
        });
        assert!(
            matches!(result, crate::function::VerifyResult::Changed),
            "{result:?}"
        );
    }

    #[test]
    fn verifying_a_query_of_a_struct_made_again_in_its_slot_reports_it_changed() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let output = original_of(&mut outside, &db, source).unwrap();
        let id = output.id();
        assert_eq!(text_of_output(&mut outside, &db, output), "first");
        let verified = db.zalsa().current_revision();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        assert!(original_of(&mut outside, &db, source).is_none());
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(true);
        let again = original_of(&mut outside, &db, source).unwrap();
        assert_eq!(again.id().generation(), id.generation() + 1);
        // The struct that is there now has a memo of the same query, which is not the memo of the one that was.
        assert_eq!(text_of_output(&mut outside, &db, again), "first");
        assert_eq!(
            Output::ingredient(&db).existence(db.zalsa(), id.of_kind()),
            Existence::Replaced
        );

        let key = key_of(&db, "text_of", id);
        let result = outside.root(&db, |zalsa_local| {
            key.maybe_changed_after(&db, zalsa_local, verified)
        });
        assert!(
            matches!(result, crate::function::VerifyResult::Changed),
            "{result:?}"
        );
    }

    #[test]
    #[cfg(feature = "persistence")]
    fn restored_deleted_slots_gain_one_reuse_capability_after_order_validation() {
        let (mut db, mut outside) = TestDb::open();
        let index = Output::ingredient(&db).ingredient_index;
        let id = Id::from_bits(1).next_generation().unwrap();
        let value = deleted(replacement_value(&db, id));
        let duplicate = deleted(replacement_value(&db, id));
        {
            let zalsa = db.zalsa_mut_for_inspection(&mut outside);
            // The page of the saved slot is made first, as a restore makes the pages its state says.
            zalsa.restore_pages(&[index.as_u32()]).unwrap();
            let (ingredient, mut decoding) =
                zalsa.decoding_of_jar::<<Output<'static> as crate::plumbing::HasJar<TestDb>>::Jar>(
                    crate::restore::Frame::new(crate::Revision::start(), crate::blob::Form::Blobs),
                );
            RetiredSlot::restore(ingredient, &mut decoding, id, value).unwrap();
            assert_eq!(ingredient.free_list.len(), 1);
            assert!(matches!(
                RetiredSlot::restore(ingredient, &mut decoding, id, duplicate),
                Err(slot::RestoreSlotError::OutOfOrder(_))
            ));
            assert_eq!(ingredient.free_list.len(), 1);
        }
        let new = replacement_of(&mut outside, &db);
        assert_eq!(new.id(), id.next_generation().unwrap());
        assert_eq!(field_text(&mut outside, &db, new), "second");
    }

    /// A saved id in a page no table can have is a typed error, and restoring it does not push the
    /// pages in between.
    #[test]
    #[cfg(feature = "persistence")]
    fn restoring_a_slot_in_a_page_no_table_has_is_refused_without_pushing_pages() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let id = original_of(&mut outside, &db, source).unwrap().id();
        let value = replacement_value(&db, id);
        let far = Id::from_bits(u64::from(u32::MAX));
        let zalsa = db.zalsa_mut_for_inspection(&mut outside);
        let pages = zalsa.table().page_count();
        {
            let (ingredient, mut decoding) =
                zalsa.decoding_of_jar::<<Output<'static> as crate::plumbing::HasJar<TestDb>>::Jar>(
                    crate::restore::Frame::new(crate::Revision::start(), crate::blob::Form::Blobs),
                );
            assert_eq!(
                RetiredSlot::restore(ingredient, &mut decoding, far, value),
                Err(slot::RestoreSlotError::PageOutOfRange)
            );
        }
        assert_eq!(zalsa.table().page_count(), pages);
    }

    #[test]
    fn write_guard_excludes_readers_other_writers_and_deletion_until_publication() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let id = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        let ingredient = Output::ingredient_bound(db.zalsa());
        let mut slot = WriteSlot::new(ingredient, id).unwrap();
        slot.data().fields.1 = "updated through the guard".into();
        assert!(
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), id)
                .is_none()
        );
        assert_eq!(
            WriteSlot::new(ingredient, id).err(),
            Some(WriteSlotError::DeletedOrLocked)
        );
        IngredientImpl::delete_entity(ingredient, id);
        assert!(ingredient.free_list.is_empty());
        assert_eq!(slot.publish().erase(), id);
        let fields =
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), id)
                .unwrap()
                .fields;
        assert_eq!(fields.1, "updated through the guard");
        assert_eq!(
            WriteSlot::new(ingredient, id).err(),
            Some(WriteSlotError::ReadLocked)
        );
        IngredientImpl::delete_entity(ingredient, id);
        assert!(ingredient.free_list.is_empty());
        assert_eq!(fields.1, "updated through the guard");
    }

    #[test]
    fn concurrent_field_read_and_write_acquisition_preserve_the_winning_lock() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let id = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        let ingredient = Output::ingredient_bound(db.zalsa());
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let reader_db = db.clone();
            let barrier = &barrier;
            let reader = scope.spawn(move || {
                barrier.wait();
                let read = ReadSlot::<Output<'static>>::new(
                    Output::ingredient_(reader_db.zalsa()),
                    reader_db.zalsa(),
                    id,
                );
                barrier.wait();
                if let Some(read) = &read {
                    assert_eq!(read.fields.1, "first");
                }
                read.is_some()
            });
            barrier.wait();
            let acquired = match WriteSlot::new(ingredient, id) {
                Ok(mut slot) => {
                    slot.data().fields.1 = "writer won".into();
                    barrier.wait();
                    assert!(!reader.join().unwrap());
                    slot.publish();
                    true
                }
                Err(WriteSlotError::ReadLocked) => {
                    barrier.wait();
                    assert!(reader.join().unwrap());
                    false
                }
                Err(error) => panic!("unexpected write rejection: {error:?}"),
            };
            assert_eq!(
                ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), id)
                    .unwrap()
                    .fields
                    .1,
                if acquired { "writer won" } else { "first" },
            );
        });
    }

    #[test]
    fn unwinding_does_not_publish_or_recycle_partially_updated_fields() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let id = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        let ingredient = Output::ingredient_bound(db.zalsa());
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut slot = WriteSlot::new(ingredient, id).unwrap();
            slot.data().fields.1 = "partially updated".into();
            panic!("a field comparison or layer cloner panicked");
        }));
        assert!(failed.is_err());
        assert!(
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), id)
                .is_none()
        );
        IngredientImpl::delete_entity(ingredient, id);
        assert!(ingredient.free_list.is_empty());
        assert_ne!(replacement_of(&mut outside, &db).id().index(), id.index());
    }

    #[test]
    fn write_guard_rejects_missing_wrongly_typed_and_replaced_slots() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let id = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        assert!(original_of(&mut outside, &db, source).is_none());
        let new = replacement_of(&mut outside, &db).id();
        assert_eq!(new.index(), id.index());
        let ingredient = Output::ingredient_bound(db.zalsa());
        assert_eq!(
            WriteSlot::new(ingredient, id).err(),
            Some(WriteSlotError::Replaced)
        );
        for invalid in [source.id(), Id::from_bits(u64::from(u32::MAX))] {
            assert_eq!(
                WriteSlot::new(ingredient, invalid).err(),
                Some(WriteSlotError::Missing)
            );
        }
        assert_eq!(
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), new)
                .unwrap()
                .fields
                .1,
            "second"
        );
    }

    #[test]
    fn metadata_borrows_survive_deletion_and_slot_reuse() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let old = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        let ingredient = Output::ingredient_bound(db.zalsa());
        let metadata = Output::ingredient_(db.zalsa())
            .metadata(db.zalsa().table(), old)
            .unwrap();
        assert!(original_of(&mut outside, &db, source).is_none());
        assert_eq!(metadata.existence(old), crate::Existence::Deleted);
        assert!(
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), old)
                .is_none()
        );
        let barrier = std::sync::Barrier::new(2);
        let new = std::thread::scope(|scope| {
            scope.spawn(|| {
                barrier.wait();
                metadata.existence(old);
                metadata.is_dormant(old);
                #[cfg(feature = "persistence")]
                metadata.changed.load(std::sync::atomic::Ordering::Acquire);
                metadata.revisions[0].load();
                barrier.wait();
            });
            barrier.wait();
            let new = replacement_of(&mut outside, &db);
            barrier.wait();
            new
        });
        assert_eq!(old.index(), new.id().index());
        assert_ne!(old.generation(), new.id().generation());
        assert_eq!(
            metadata
                .generation
                .load(std::sync::atomic::Ordering::Acquire),
            new.id().generation()
        );
        assert_eq!(metadata.updated_at(), Some(db.zalsa().current_revision()));
        #[cfg(feature = "persistence")]
        assert!(!metadata.dormant.load(std::sync::atomic::Ordering::Acquire));
        #[cfg(feature = "persistence")]
        assert!(metadata.changed.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            ingredient.existence(db.zalsa(), old.of_kind()),
            crate::Existence::Replaced
        );
        assert!(
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), old)
                .is_none()
        );
        assert_eq!(
            ReadSlot::<Output<'static>>::new(Output::ingredient_(db.zalsa()), db.zalsa(), new.id())
                .unwrap()
                .fields
                .1,
            "second"
        );
        assert_eq!(field_text(&mut outside, &db, new), "second");
    }

    #[test]
    fn metadata_rejects_uninitialized_and_wrongly_typed_slots() {
        let (db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        original_of(&mut outside, &db, source);
        for invalid in [source.id(), Id::from_bits(u64::from(u32::MAX))] {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                Output::ingredient_(db.zalsa())
                    .metadata(db.zalsa().table(), invalid)
                    .unwrap()
            }));
            assert!(result.is_err());
        }
    }

    #[test]
    #[cfg(feature = "salsa_unstable")]
    fn enumerated_keys_allow_reuse_and_reject_replaced_value_access() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let old = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        let entry = IngredientImpl::entries(Output::ingredient_bound(db.zalsa()))
            .next()
            .unwrap();
        assert_eq!(entry.key().key_index(), old);
        assert!(original_of(&mut outside, &db, source).is_none());
        let new = replacement_of(&mut outside, &db).id();
        assert_eq!(new.index(), old.index());
        assert_eq!(entry.key().key_index(), old);
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| entry.fields()));
        assert!(rejected.is_err());
    }

    #[test]
    #[cfg(feature = "salsa_unstable")]
    fn enumerated_value_access_keeps_borrowed_fields_alive() {
        let (mut db, mut outside) = TestDb::open();
        let source = new_source(&mut outside, &db, true);
        let old = original_of(&mut outside, &db, source).unwrap().id();
        Source::set_present(&mut outside, source, &mut db)
            .unwrap()
            .to(false);
        let entry = IngredientImpl::entries(Output::ingredient_bound(db.zalsa()))
            .next()
            .unwrap();
        let fields = entry.fields();
        assert_eq!(fields.1, "first");
        assert!(original_of(&mut outside, &db, source).is_none());
        assert_ne!(replacement_of(&mut outside, &db).id().index(), old.index());
        assert_eq!(fields.1, "first");
    }
}

#[cfg(feature = "persistence")]
mod persistence {
    use crate::Database;
    use std::fmt;

    use serde::de;
    use serde::ser::{SerializeMap, SerializeStruct};

    use super::{Configuration, IngredientImpl, Value};
    use crate::Id;
    use crate::revision::OptionalAtomicRevision;

    pub(super) struct SerializeIngredient<'db, C, Db: Database>
    where
        C: Configuration,
    {
        pub inspection: crate::zalsa::IngredientInspection<'db, Db>,
        /// The form the entries are saved in, which the state being saved says.
        pub form: crate::blob::Form,
        pub ingredient: &'db IngredientImpl<C>,
    }

    impl<C, Db: Database> serde::Serialize for SerializeIngredient<'_, C, Db>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let Self {
                inspection,
                form,
                ingredient,
            } = self;
            let mut writer = crate::blob::Writer::new(*form);
            let zalsa = inspection.storage();

            // Deleted values remain allocated for reuse with `updated_at == None`, and a live value may sit in a slot
            // after them, or in one that was reused (its id has a generation): every slot is written, so that
            // restoring allocates them in the same order and gives each the id it had.
            let count = ingredient.pages.iter().count();
            let slots: Vec<(String, &Value<C>)> = ingredient
                .pages
                .iter()
                .map(|(id, value)| {
                    // The id the table gives is of the slot; the generation is the value's. The key is text, as a function
                    // ingredient's is, so that the tool that cuts the entries into chunks can say which are which.
                    let id = id.with_generation(
                        value.generation.load(std::sync::atomic::Ordering::Acquire),
                    );
                    (id.as_bits().to_string(), value)
                })
                .collect();

            // The chunks of the last state, where the tool said how it cut this ingredient: a run of slots that is one of
            // them, none of which changed since, is not encoded again.
            let plan = zalsa.chunk_plan_of(ingredient.ingredient_index);
            let first: crate::hash::FxHashMap<&str, (usize, &crate::chunks::PlannedChunk)> = plan
                .as_ref()
                .map(|plan| {
                    plan.iter()
                        .enumerate()
                        .map(|(index, chunk)| (chunk.first_key.as_str(), (index, chunk)))
                        .collect()
                })
                .unwrap_or_default();
            let unchanged =
                |value: &Value<C>| !value.changed.load(std::sync::atomic::Ordering::Acquire);

            // Each slot, and each run that stands for a chunk, is an entry; the length is not known before the runs are.
            // The fields of a struct are not written with rows of their own: what names a row is a value that a query returns.
            let rows = crate::rows::RowWriter::into_nothing();
            let mut map = serializer.serialize_map(None)?;
            let (mut reused_chunks, mut reused_slots) = (0_u64, 0_u64);
            let mut at = 0;
            while at < slots.len() {
                let (key, value) = &slots[at];
                if unchanged(value)
                    && let Some((index, chunk)) = first.get(key.as_str())
                {
                    let end =
                        at.saturating_add(usize::try_from(chunk.entries).unwrap_or(usize::MAX));
                    if end <= slots.len()
                        && slots[at..end].iter().all(|(_, value)| unchanged(value))
                        && crate::chunks::key_digest(
                            slots[at..end].iter().map(|(key, _)| key.as_str()),
                        ) == chunk.keys
                    {
                        map.serialize_entry(
                            &format!("{}{index}", crate::chunks::REUSED_PREFIX),
                            &(),
                        )?;
                        reused_chunks += 1;
                        reused_slots += chunk.entries;
                        at = end;
                        continue;
                    }
                }
                writer.entry(
                    &mut map,
                    key,
                    &SerializeValue(value, inspection, &rows),
                    serde::ser::Error::custom,
                )?;
                at += 1;
            }
            crate::tracing::diag!(DEBUG, target: "salsa::persistence",
                ingredient = C::DEBUG_NAME,
                slots = count,
                planned_chunks = plan.as_ref().map_or(0, |plan| plan.len()),
                reused_chunks,
                reused_slots,
                "tracked structs saved, where the chunks of the last state that nothing changed in are linked"
            );

            map.end()
        }
    }

    /// A slot as it is saved: its fields are read while `Q` is held, which says that nothing writes them.
    pub(super) struct SerializeValue<'a, 't, C: Configuration, Q: crate::table::Quiescent>(
        pub &'a Value<C>,
        pub &'a Q,
        pub &'a crate::rows::RowWriter<'t>,
    );

    impl<C, Q: crate::table::Quiescent> serde::Serialize for SerializeValue<'_, '_, C, Q>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let mut value = serializer.serialize_struct("Value", 6)?;

            let Value {
                generation: _,
                revisions,
                durability,
                state,
                changed: _,
                dormant,
            } = self.0;
            let contents = state.peek(self.1);

            value.serialize_field("identity", &contents.identity)?;
            value.serialize_field("durability", &durability.load())?;
            value.serialize_field("updated_at", &OptionalAtomicRevision::new(state.stamp()))?;
            value.serialize_field("revisions", &revisions)?;
            value.serialize_field("fields", &SerializeFields::<C>(&contents.fields, self.2))?;
            value.serialize_field(
                "dormant",
                &dormant.load(std::sync::atomic::Ordering::Acquire),
            )?;

            value.end()
        }
    }

    struct SerializeFields<'db, 't, C: Configuration>(
        &'db C::Fields,
        &'db crate::rows::RowWriter<'t>,
    );

    impl<C> serde::Serialize for SerializeFields<'_, '_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            C::serialize(self.0, self.1, serializer)
        }
    }

    pub struct DeserializeIngredient<'db, C, Db: crate::Database>
    where
        C: Configuration,
    {
        pub zalsa: crate::zalsa::Decoding<'db, Db>,
        pub ingredient: &'db mut IngredientImpl<C>,
        /// The form the entries are in, which the state being restored says.
        pub form: crate::blob::Form,
    }

    impl<'de, C, Db: crate::Database> de::DeserializeSeed<'de> for DeserializeIngredient<'_, C, Db>
    where
        C: Configuration,
    {
        type Value = crate::restore::Restored;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_map(self)
        }
    }

    impl<'de, C, Db: crate::Database> de::Visitor<'de> for DeserializeIngredient<'_, C, Db>
    where
        C: Configuration,
    {
        type Value = crate::restore::Restored;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map")
        }

        fn visit_map<M>(self, access: M) -> Result<Self::Value, M::Error>
        where
            M: de::MapAccess<'de>,
        {
            crate::restore::draining_map(access, |mut access| {
                let DeserializeIngredient {
                    mut zalsa,
                    ingredient,
                    form,
                } = self;
                // The fields of a struct name no rows: they are read with a reader of none.
                let none = crate::rows::RowTable::default();
                let rows = crate::rows::RowReader::new(&none);

                let mut restored_before = 0_u64;
                while let Some(id) = access.next_key::<String>()? {
                    let value = crate::restore::refused!(crate::blob::next_seed(
                        &mut access,
                        form,
                        DeserializeValueSeed::<C>::new(&rows),
                    )?);
                    restored_before += 1;
                    let id = Id::from_bits(id.parse::<u64>().map_err(|error| {
                        de::Error::custom(format_args!(
                            "tracked struct `{}`: the key {id:?} is not the bits of an id: {error}",
                            std::any::type_name::<C>(),
                        ))
                    })?);
                    let durability = crate::restore::refused!(value.durability.restore());
                    let deleted = value.updated_at.load().is_none();
                    if !deleted {
                        ingredient.restored.lock().insert(value.identity, id);
                        ingredient
                            .has_restored
                            .store(true, std::sync::atomic::Ordering::Release);
                    }

                    let value = Value::<C>::from_parts(super::Parts {
                        identity: value.identity,
                        updated_at: value.updated_at.load(),
                        generation: id.generation(),
                        durability,
                        revisions: value.revisions,
                        fields: value.fields,
                        changed: false,
                        dormant: value.dormant,
                    });

                    super::RetiredSlot::restore(ingredient, &mut zalsa, id, value).map_err(|error| {
                    match error {
                        super::slot::RestoreSlotError::PageOutOfRange => de::Error::custom(format_args!(
                            "tracked struct `{}`: the serialized id {id:?} (slot {}, generation {}) is in a page past the last that a table can have",
                            std::any::type_name::<C>(),
                            id.index(),
                            id.generation(),
                        )),
                        super::slot::RestoreSlotError::PageFull => de::Error::custom(format_args!(
                            "tracked struct `{}`: the page of the serialized id {id:?} (slot {}, generation {}) has no room for it",
                            std::any::type_name::<C>(),
                            id.index(),
                            id.generation(),
                        )),
                        super::slot::RestoreSlotError::PageOfOtherType => de::Error::custom(format_args!(
                            "tracked struct `{}`: the page of the serialized id {id:?} (slot {}, generation {}) holds another kind of struct",
                            std::any::type_name::<C>(),
                            id.index(),
                            id.generation(),
                        )),
                        super::slot::RestoreSlotError::OutOfOrder(allocated_id) => de::Error::custom(format_args!(
                            "tracked struct `{}`: values must be serialized in allocation order, and the serialized id {id:?} (slot {}, generation {}) was allocated at slot {} (the {} before it in this ingredient)",
                            std::any::type_name::<C>(),
                            id.index(),
                            id.generation(),
                            allocated_id.index(),
                            restored_before,
                        )),
                    }
                })?;
                }

                Ok(Ok(()))
            })
        }
    }

    crate::persist::saved_value! {
        pub struct DeserializeValue / DeserializeValueSeed<C: Configuration> as "Value" {
            before {
                identity: crate::tracked_struct::Identity,
                durability: crate::durability::SavedDurability,
                updated_at: OptionalAtomicRevision,
                revisions: C::Revisions,
            }
            after { dormant: bool }
        }
    }
}
