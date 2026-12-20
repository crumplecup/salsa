#![allow(clippy::undocumented_unsafe_blocks)] // TODO(#697) document safety

use std::any::TypeId;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
#[cfg(feature = "salsa_unstable")]
use std::mem;
use std::ops::Index;
use std::{fmt, iter};

use crossbeam_queue::SegQueue;
use thin_vec::ThinVec;
use tracked_field::FieldIngredientImpl;

use crate::function::VerifyResult;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::id::{AsId, FromId};
use crate::ingredient::{Ingredient, Jar};
use crate::key::DatabaseKeyIndex;
use crate::plumbing::{self, ZalsaLocal};
use crate::revision::{AtomicRevision, OptionalAtomicRevision};
use crate::runtime::Stamp;
use crate::salsa_struct::SalsaStructInDb;
use crate::table::Slot;
#[cfg(feature = "persistence")]
use crate::table::Table;
use crate::table::memo::{MemoTable, MemoTableTypes};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Durability, Event, Id, Revision};

mod slot;
pub mod tracked_field;
use slot::{FreeSlot, ReadSlot, SlotMetadata, WriteSlot, WriteSlotError};

// ANCHOR: Configuration
/// Trait that defines the key properties of a tracked struct.
///
/// Implemented by the `#[salsa::tracked]` macro when applied
/// to a struct.
///
/// What may be held at `'static` is not promised by the implementor: [`Self::fields_erasure`] is the proof of it.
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
    type Fields<'db>: Send + Sync;

    /// The proof that the fields may be held by the tracked value at `'static`, and read at the lifetime of the borrow of
    /// it (see [`Erasure`](crate::erasure::Erasure)): the macros make it, from what each field is.
    fn fields_erasure() -> crate::erasure::Erasure<crate::erasure::TrackedFieldsOf<Self>>
    where
        Self: Sized;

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

    type Struct<'db>: Copy + FromId + AsId;

    fn untracked_fields(fields: &Self::Fields<'_>) -> impl Hash;

    /// Create a new value revision array where each element is set to `current_revision`.
    fn new_revisions(current_revision: Revision) -> Self::Revisions;

    /// Update the field data and, if the value has changed,
    /// the appropriate entry in the `revisions` array (tracked fields only).
    ///
    /// Returns `true` if any identity field changed and the struct should be
    /// considered re-created.
    ///
    fn update_fields<'db>(
        current_revision: Revision,
        revisions: &Self::Revisions,
        old_fields: &mut Self::Fields<'db>,
        new_fields: Self::Fields<'db>,
    ) -> bool;

    /// Returns the size of any heap allocations in the output value, in bytes.
    /// Says every handle that `fields` holds to `tracer`. There is no default: the macros generate this from
    /// the field types, so a field that holds handles is not left out.
    fn trace_fields<'db>(fields: &Self::Fields<'db>, tracer: &mut dyn crate::Tracer);

    fn heap_size(_value: &Self::Fields<'_>) -> Option<usize> {
        None
    }

    /// Serialize the fields using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn serialize<S>(value: &Self::Fields<'_>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: plumbing::serde::Serializer;

    /// Deserialize the fields using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn deserialize<'de, D>(deserializer: D) -> Result<Self::Fields<'static>, D::Error>
    where
        D: plumbing::serde::Deserializer<'de>;
}
// ANCHOR_END: Configuration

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

impl<C: Configuration> Jar for JarImpl<C> {
    fn create_ingredients(
        _zalsa: &mut Zalsa,
        struct_index: crate::zalsa::IngredientIndex,
    ) -> Vec<Box<dyn Ingredient>> {
        let struct_ingredient = <IngredientImpl<C>>::new(struct_index);

        let tracked_field_ingredients =
            C::TRACKED_FIELD_INDICES
                .iter()
                .copied()
                .map(|tracked_index| {
                    Box::new(<FieldIngredientImpl<C>>::new(
                        tracked_index,
                        struct_index.successor(tracked_index),
                    )) as _
                });

        iter::once(Box::new(struct_ingredient) as _)
            .chain(tracked_field_ingredients)
            .collect()
    }

    fn id_struct_type_id() -> TypeId {
        TypeId::of::<C::Struct<'static>>()
    }
}

pub trait TrackedStructInDb: SalsaStructInDb {
    /// Converts the identifier for this tracked struct into a `DatabaseKeyIndex`.
    fn database_key_index(zalsa: &Zalsa, id: Id) -> DatabaseKeyIndex;
}

/// How the values of a struct's fields are copied, for a struct whose fields a layer puts back.
#[cfg(feature = "persistence")]
type FieldCloner<C> =
    fn(&<C as Configuration>::Fields<'static>) -> <C as Configuration>::Fields<'static>;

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

    /// Phantom data: we fetch `Value<C>` out from `Table`
    phantom: PhantomData<fn() -> Value<C>>,

    /// Store freed ids
    free_list: SegQueue<FreeSlot<C>>,

    /// Entities whose deletion was asked for in a revision that read them, and the revision it was asked in: they are
    /// deleted in a later one (see [`Self::delete_entity`]).
    deferred_deletions: std::sync::Mutex<Vec<(Id, Revision)>>,

    /// Whether `deferred_deletions` may hold anything, so that a deletion need not lock it to
    /// find it empty. Set after a push and cleared under the lock when the list empties. A
    /// deferral is ready only in a later revision, and beginning one takes the database
    /// exclusively, so a push and its flag are seen by every deletion after it.
    has_deferred: std::sync::atomic::AtomicBool,

    touched: crate::generation::Touched,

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

    memo_table_types: MemoTableTypes,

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
    fields: C::Fields<'static>,
    revisions: Vec<Revision>,
    durability: Durability,
}

/// What a layer holds of the structs of one tracked struct ingredient: the fields of each, as they were.
#[cfg(feature = "persistence")]
struct KeptSet<C: Configuration>(Vec<(Id, KeptFields<C>)>);

#[cfg(feature = "persistence")]
impl<C: Configuration> crate::ingredient::KeptFieldSet for KeptSet<C> {
    fn trace_fields(&self, tracer: &mut dyn crate::Tracer) {
        for (_, kept) in &self.0 {
            C::trace_fields(&kept.fields, tracer);
        }
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Defines the identity of a tracked struct.
/// The active query maps each identity to an ID. The memo retains the
/// identity and ID pairs to seed the map on the next execution.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Copy, Clone)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct Identity {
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

    /// Returns `true` if the given tracked struct key was created in the current query execution.
    pub(crate) fn is_active(&self, key: DatabaseKeyIndex) -> bool {
        self.table
            .iter()
            .find(|(identity, entry)| {
                entry.id == Some(key.key_index())
                    && identity.ingredient_index() == key.ingredient_index()
            })
            .is_some_and(|(_, entry)| entry.active)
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

    pub(crate) fn clear(&mut self) {
        self.table.clear()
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
    fn reserve(zalsa_local: &ZalsaLocal, key: IdentityHash) -> (Stamp, Self) {
        zalsa_local
            .with_tracked_struct_ids(|ids, _query_key| {
                let (identity, existing_id) = ids.identify(key);
                Self {
                    identity,
                    existing_id,
                    #[cfg(debug_assertions)]
                    query_key: _query_key,
                }
            })
            .expect("cannot create a tracked struct disambiguator outside of a tracked function")
    }

    /// Record a new or replacement ID in the query that reserved the identity.
    #[inline]
    #[track_caller]
    fn insert(self, zalsa_local: &ZalsaLocal, id: Id) {
        zalsa_local
            .with_tracked_struct_ids(|ids, _query_key| {
                #[cfg(debug_assertions)]
                debug_assert_eq!(_query_key, self.query_key);
                // Nested creations may have grown the table since reservation.
                ids.table
                    .get_mut(&self.identity)
                    .expect("identity was reserved when creating this tracked struct")
                    .id = Some(id);
            })
            .expect("cannot store a tracked struct ID outside of a tracked function");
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
    /// The identity this struct was created under, which a saved database keeps so that the struct
    /// has the same id when the query that created it runs again in a process that restored it.
    #[cfg(feature = "persistence")]
    identity: Identity,

    /// The revision when this tracked struct was last updated.
    /// This field also acts as a kind of "lock" over the `value` field. Once it is equal
    /// to `Some(current_revision)`, the fields are locked and
    /// cannot change further. This makes it safe to give out `&`-references
    /// so long as they do not live longer than the current revision
    /// (which is assured by tying their lifetime to the lifetime of an `&`-ref
    /// to the database).
    ///
    /// The struct is updated from an older revision `R0` to the current revision `R1`
    /// when the struct is first accessed in `R1`, whether that be because the original
    /// query re-created the struct (i.e., by user calling `Struct::new`) or because
    /// the struct was read from. (Structs may not be recreated in the new revision if
    /// the inputs to the query have not changed.)
    ///
    /// When re-creating the struct, the field is temporarily set to `None`.
    /// This is signal that there is an active `&mut` modifying the other fields:
    /// even reading from those fields in that situation would create UB.
    /// This `None` value should never be observable by users unless they have
    /// leaked a reference across threads somehow.
    updated_at: OptionalAtomicRevision,

    /// The generation of the id this slot holds: an id of an earlier generation names a struct that is gone,
    /// whether or not the slot has been reused.
    generation: std::sync::atomic::AtomicU32,

    /// The durability minimum durability of all inputs consumed
    /// by the creator query prior to creating this tracked struct.
    /// If any of those inputs changes, then the creator query may
    /// create this struct with different values.
    durability: Durability,

    /// The revision information for each field: when did this field last change.
    /// When tracked structs are re-created, this revision may be updated to the
    /// current revision if the value is different.
    revisions: C::Revisions,

    /// Fields of this tracked struct. They can change across revisions,
    /// but they do not change within a particular revision.
    ///
    /// TODO: Consider whether we need a more explicit aliasing barrier or whether
    /// this should be restructured (e.g., with a nested struct for `fields` + `memos`)
    /// to make the aliasing guarantees more obvious. See PR #741 for prior discussion.
    fields: C::Fields<'static>,

    /// Memo table storing the results of query functions etc.
    /*unsafe */
    memos: MemoTable,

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
    fn new(index: IngredientIndex) -> Self {
        Self {
            ingredient_index: index,
            phantom: PhantomData,
            free_list: Default::default(),
            deferred_deletions: Default::default(),
            has_deferred: Default::default(),
            touched: Default::default(),
            #[cfg(feature = "persistence")]
            restored: Default::default(),
            #[cfg(feature = "persistence")]
            has_restored: std::sync::atomic::AtomicBool::new(false),
            memo_table_types: MemoTableTypes::default(),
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

    /// Returns the database key index for a tracked struct with the given id.
    pub fn database_key_index(&self, id: Id) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id)
    }

    /// Makes the struct. `zalsa` is the storage of `self`, which `Bound` says, so nothing is checked: [`WriteSlot`] and
    /// retirement rely on it.
    fn make_struct<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        mut fields: C::Fields<'db>,
    ) -> C::Struct<'db> {
        self.touched.touch();
        let identity_hash = IdentityHash {
            ingredient_index: self.ingredient_index,
            hash: crate::hash::hash(&C::untracked_fields(&fields)),
        };

        let (current_deps, entry) = TrackedStructEntry::reserve(zalsa_local, identity_hash);

        // Prefer the creating query's earlier memo, then a saved identity not claimed yet.
        let restored = entry.existing_id.is_none();
        let earlier = entry
            .existing_id
            .or_else(|| self.take_restored(&entry.identity));
        if let Some(id) = earlier {
            // The struct already exists in the identity map, or in the database that was saved.
            crate::tracing::trace!(
                "Reuse tracked struct {id:?}",
                id = self.database_key_index(id)
            );

            let update_result = self.update(zalsa, id, &current_deps, fields);
            crate::tracing::diag!(TRACE, target: "salsa::create",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                revision = ?zalsa.current_revision(),
                updated = update_result.is_ok(),
                "a tracked struct that a query made before is made again"
            );

            fields = match update_result {
                Ok(updated_id) if updated_id != id => {
                    entry.insert(zalsa_local, updated_id);
                    return FromId::from_id(updated_id);
                }

                // The id has not changed. One taken from the saved database is not in the
                // active query's identity map yet.
                Ok(id) => {
                    if restored {
                        entry.insert(zalsa_local, id);
                    }
                    return FromId::from_id(id);
                }

                // Failed to perform the update, we are forced to allocate a new slot.
                Err(fields) => fields,
            };
        }

        // We failed to perform the update, or this is a new tracked struct, so allocate a new entry
        // in the struct map.
        let id = self.allocate(zalsa, zalsa_local, &current_deps, entry.identity, fields);
        crate::tracing::diag!(TRACE, target: "salsa::create",
            struct_kind = C::DEBUG_NAME,
            id = id.as_bits(),
            revision = ?zalsa.current_revision(),
            "a tracked struct is made"
        );
        crate::tracing::trace!(
            "Allocated new tracked struct {key:?}",
            key = self.database_key_index(id)
        );
        entry.insert(zalsa_local, id);
        FromId::from_id(id)
    }

    fn allocate<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        current_deps: &Stamp,
        identity: Identity,
        fields: C::Fields<'db>,
    ) -> Id {
        #[cfg(not(feature = "persistence"))]
        let _ = identity;
        let current_revision = zalsa.current_revision();
        let value = |id: Id| Value::<C> {
            #[cfg(feature = "persistence")]
            identity,
            updated_at: OptionalAtomicRevision::new(Some(current_revision)),
            generation: std::sync::atomic::AtomicU32::new(id.generation()),
            durability: current_deps.durability,
            revisions: C::new_revisions(current_deps.changed_at),

            fields: C::fields_erasure().erase(fields),
            memos: MemoTable::default(),
            #[cfg(feature = "persistence")]
            changed: std::sync::atomic::AtomicBool::new(true),
            #[cfg(feature = "persistence")]
            dormant: std::sync::atomic::AtomicBool::new(false),
        };

        while let Some(free) = self.free_list.pop() {
            let Some(id) = free.next_id() else {
                crate::tracing::info!(
                    "leaking tracked struct {:?} due to generation overflow",
                    self.database_key_index(free.retired_id())
                );
                continue;
            };
            return free
                .reuse(self, zalsa, value(id))
                .expect("the free list owns deleted slots in this storage");
        }

        let (id, _) = zalsa_local.allocate::<Value<C>>(
            zalsa,
            self.ingredient_index,
            &self.memo_table_types,
            value,
        );

        id
    }

    /// Update an earlier incarnation through a generation-checked write guard.
    /// A slot already read in this revision keeps its old fields: validation of
    /// a later dependency may have caused the creator to execute again after
    /// another query borrowed those fields (see the preverify/leaked-data tests).
    fn update<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        id: Id,
        current_deps: &Stamp,
        fields: C::Fields<'db>,
    ) -> Result<Id, C::Fields<'db>> {
        self.touched.touch();
        let mut slot = match WriteSlot::new(self, zalsa, id) {
            Ok(slot) => slot,
            Err(WriteSlotError::ReadLocked) => {
                // The current-revision read lock also prevents generation changes.
                #[cfg(feature = "persistence")]
                let metadata = SlotMetadata::<C>::new(zalsa.table(), id);
                #[cfg(feature = "persistence")]
                if metadata
                    .dormant
                    .swap(false, std::sync::atomic::Ordering::AcqRel)
                {
                    metadata
                        .changed
                        .store(true, std::sync::atomic::Ordering::Release);
                }
                return Ok(id);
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
                self.database_key_index(id)
            );
            slot.publish();
            return Err(fields);
        }
        slot.revive();

        // Capture a layer's original fields while the guard excludes readers.
        #[cfg(feature = "persistence")]
        if self.keeping.load(std::sync::atomic::Ordering::Acquire)
            && let Some(cloner) = self.cloner.get()
        {
            self.kept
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
                        durability: *data.durability,
                    }
                });
        }

        let (identity_fields_changed, saved_state_changed) = {
            let data = slot.data();
            // What a save writes of the slot changes with its stamps and durability. Updating
            // stamps a field only with `changed_at`, so the stamps changed exactly when more of
            // them are `changed_at` after than before: counting is enough, and copies nothing.
            #[cfg(feature = "persistence")]
            let stamped_before = Self::stamped_at(data.revisions, current_deps.changed_at);
            let identity_fields_changed =
                C::update_fields(current_deps.changed_at, data.revisions, data.fields, fields);
            if current_deps.durability < *data.durability {
                let new_revisions = C::new_revisions(current_deps.changed_at);
                for i in 0..C::TRACKED_FIELD_INDICES.len() {
                    data.revisions[i].store(new_revisions[i].load());
                }
            }
            #[cfg(feature = "persistence")]
            let durability_changed = *data.durability != current_deps.durability;
            *data.durability = current_deps.durability;
            #[cfg(feature = "persistence")]
            let saved_state_changed = durability_changed
                || Self::stamped_at(data.revisions, current_deps.changed_at) != stamped_before;
            #[cfg(not(feature = "persistence"))]
            let saved_state_changed = false;
            (identity_fields_changed, saved_state_changed)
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

    /// How many of the tracked fields' stamps are `revision`.
    #[cfg(feature = "persistence")]
    #[inline]
    fn stamped_at(revisions: &C::Revisions, revision: Revision) -> usize {
        (0..C::TRACKED_FIELD_INDICES.len())
            .filter(|&i| revisions[i].load() == revision)
            .count()
    }

    /// Exchange what each struct holds with what `entries` holds of it, which is then what the struct held: the same whichever way it goes.
    #[cfg(feature = "persistence")]
    fn exchange(
        &self,
        mut access: crate::zalsa::TrackedFieldMutation<'_>,
        entries: &mut [(Id, KeptFields<C>)],
    ) {
        let table = access.table_for(self);
        for (id, kept) in entries.iter_mut() {
            if table.initialized_ingredient_index(*id) != Some(self.ingredient_index) {
                continue;
            }
            let data = Self::data_raw(table, *id);
            // SAFETY: The capability binds this ingredient to its own exclusively borrowed
            // table. The slot is initialized with this type; generation is checked before
            // fields are accessed. Project individual fields to preserve memo/LRU pointers.
            unsafe {
                if (*data)
                    .generation
                    .load(std::sync::atomic::Ordering::Acquire)
                    != kept.generation
                {
                    // The slot is another struct's since: what was held is not its.
                    continue;
                }
                std::mem::swap(&mut (*data).fields, &mut kept.fields);
                let revisions = &(*data).revisions;
                for (index, held) in kept.revisions.iter_mut().enumerate() {
                    let now = revisions[index].load();
                    revisions[index].store(*held);
                    *held = now;
                }
                std::mem::swap(&mut (*data).durability, &mut kept.durability);
                (*data)
                    .changed
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        if !entries.is_empty() {
            self.touched.touch();
        }
    }

    /// A number for what the fields hold, for [`crate::variants`].
    #[cfg(feature = "persistence")]
    fn fingerprint_of(zalsa: &Zalsa, id: Id) -> Option<u64> {
        if !C::PERSIST {
            return None;
        }
        let metadata = SlotMetadata::<C>::new(zalsa.table(), id);
        if !metadata.is_present(id) {
            return None;
        }
        let slot = ReadSlot::<C>::new(zalsa, id)?;
        crate::variants::of_serialized(|serializer| C::serialize(slot.fields, serializer))
    }

    /// Fetch the data for a given id created by this ingredient from the table,
    /// -giving it the appropriate type.
    #[cfg(feature = "persistence")]
    fn data_raw(table: &Table, id: Id) -> *mut Value<C> {
        table.get_raw(id).as_ptr()
    }

    /// Delete what was left for a later revision, now that one has begun.
    /// Leave the deletion of `id`, which was read in this revision, for a later one: its readers
    /// keep its fields alive, and their read lock is never removed.
    #[cold]
    #[inline(never)]
    fn defer_deletion(&self, zalsa: &Zalsa, id: Id) {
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
    fn delete_what_was_deferred(&self, zalsa: &Zalsa) {
        if self.has_deferred.load(std::sync::atomic::Ordering::Acquire) {
            self.delete_what_was_deferred_cold(zalsa);
        }
    }

    #[cold]
    #[inline(never)]
    fn delete_what_was_deferred_cold(&self, zalsa: &Zalsa) {
        let current = zalsa.current_revision();
        let ready: Vec<Id> = match self.deferred_deletions.lock() {
            Ok(mut deferred) if deferred.iter().any(|(_, asked)| *asked < current) => {
                let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut *deferred)
                    .into_iter()
                    .partition(|(_, asked)| *asked < current);
                *deferred = waiting;
                if deferred.is_empty() {
                    self.has_deferred
                        .store(false, std::sync::atomic::Ordering::Release);
                }
                ready.into_iter().map(|(id, _)| id).collect()
            }
            _ => return,
        };
        for id in ready {
            self.delete_entity(zalsa, id);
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
    pub(crate) fn delete_entity(&self, zalsa: &Zalsa, id: Id) {
        zalsa.assert_ingredient(self);
        self.delete_what_was_deferred(zalsa);
        zalsa.event(&|| {
            Event::new(crate::EventKind::DidDiscard {
                key: self.database_key_index(id),
            })
        });

        self.touched.touch();
        match WriteSlot::new(self, zalsa, id) {
            Ok(slot) => slot.retire(),
            Err(WriteSlotError::ReadLocked) => self.defer_deletion(zalsa, id),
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
    fn say_if_gone(zalsa: &Zalsa, id: Id) {
        let ingredient = zalsa.lookup_ingredient(zalsa.table().ingredient_index(id));
        let state = ingredient.existence(zalsa, id);
        let dormant = ingredient.is_dormant(zalsa, id);
        if state != crate::Existence::Exists || dormant {
            DEAD_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(ERROR, target: "salsa::dead_read",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                state = ?state,
                dormant,
                revision = ?zalsa.current_revision(),
                queries = %crate::Backtrace::capture().map(|stack| stack.to_string()).unwrap_or_default(),
                "the fields of a tracked struct that is gone are read"
            );
        }
    }

    /// Return reference to the field data ignoring dependency tracking.
    /// Used for debugging.
    pub fn leak_fields<'db>(zalsa: &'db Zalsa, s: C::Struct<'db>) -> &'db C::Fields<'db> {
        Self::untracked_field(zalsa, s)
    }

    /// Access to this tracked field.
    ///
    /// Note that this function returns the entire tuple of value fields.
    /// The caller is responsible for selecting the appropriate element.
    pub fn tracked_field<'db>(
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        s: C::Struct<'db>,
        relative_tracked_index: usize,
    ) -> &'db C::Fields<'db> {
        let id = AsId::as_id(&s);
        let slot = Self::read_slot(zalsa, id);
        Self::read_tracked_field(zalsa_local, id, slot, relative_tracked_index)
    }

    /// [`Self::tracked_field`] for a session that read-locked the slot of `id`.
    #[inline(always)]
    pub fn tracked_field_in<'db>(
        zalsa_local: &ZalsaLocal,
        id: Id,
        resolved: Resolved<'db, C>,
        relative_tracked_index: usize,
    ) -> &'db C::Fields<'db> {
        Self::read_tracked_field(zalsa_local, id, resolved.0, relative_tracked_index)
    }

    #[inline(always)]
    fn read_tracked_field<'db>(
        zalsa_local: &ZalsaLocal,
        id: Id,
        slot: ReadSlot<'db, C>,
        relative_tracked_index: usize,
    ) -> &'db C::Fields<'db> {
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
    pub fn resolve(zalsa: &Zalsa, id: Id) -> Resolved<'_, C> {
        Resolved(Self::read_slot(zalsa, id))
    }

    /// [`Self::untracked_field`] for a session that read-locked the slot.
    #[inline(always)]
    pub fn untracked_field_in<'db>(resolved: Resolved<'db, C>) -> &'db C::Fields<'db> {
        resolved.0.fields
    }

    /// Access to this untracked field.
    ///
    /// Note that this function returns the entire tuple of value fields.
    /// The caller is responsible for selecting the appropriate element.
    pub fn untracked_field<'db>(zalsa: &'db Zalsa, s: C::Struct<'db>) -> &'db C::Fields<'db> {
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
        Self::read_slot(zalsa, id).fields
    }

    /// Read-lock the fields of `id`, saying so if the struct is gone or dormant.
    #[inline]
    fn read_slot(zalsa: &Zalsa, id: Id) -> ReadSlot<'_, C> {
        match ReadSlot::<C>::new(zalsa, id) {
            Some(slot) => {
                if slot.is_dormant() {
                    Self::say_if_gone(zalsa, id);
                }
                slot
            }
            None => {
                Self::say_if_gone(zalsa, id);
                panic!("tracked struct is deleted, replaced, or write-locked")
            }
        }
    }

    /// Enumerate live entry handles without locking their fields. Accessing an
    /// entry's value takes a revision read lock and checks that its ID is current.
    pub fn entries<'db>(&'db self, zalsa: &'db Zalsa) -> impl Iterator<Item = StructEntry<'db, C>> {
        zalsa.assert_ingredient(self);
        zalsa
            .table()
            .slot_ids_of::<Value<C>>()
            .filter_map(move |id| {
                let metadata = SlotMetadata::<C>::new(zalsa.table(), id);
                // Deleted values remain allocated for reuse with `updated_at == None`; a dormant one is allocated and not there.
                if metadata.updated_at.load().is_none() || metadata.holds_dormant() {
                    return None;
                }
                // The id the table gives is of the slot; the generation is the value's.
                Some(StructEntry {
                    zalsa,
                    phantom: PhantomData,
                    key: self.database_key_index(
                        id.with_generation(
                            metadata
                                .generation
                                .load(std::sync::atomic::Ordering::Acquire),
                        ),
                    ),
                })
            })
    }
}

/// A tracked struct entry.
pub struct StructEntry<'db, C>
where
    C: Configuration,
{
    #[cfg_attr(not(feature = "salsa_unstable"), allow(dead_code))]
    zalsa: &'db Zalsa,
    phantom: PhantomData<fn() -> C>,
    key: DatabaseKeyIndex,
}

impl<'db, C> StructEntry<'db, C>
where
    C: Configuration,
{
    /// Returns the `DatabaseKeyIndex` for this entry.
    pub fn key(&self) -> DatabaseKeyIndex {
        self.key
    }

    /// Returns the tracked struct.
    pub fn as_struct(&self) -> C::Struct<'_> {
        FromId::from_id(self.key.key_index())
    }

    #[cfg(feature = "salsa_unstable")]
    /// Read this entry's value, keeping its fields alive for the database borrow.
    /// Panics if its slot was deleted or reused since enumeration.
    pub fn value(&self) -> &'db Value<C> {
        // Reading a value deliberately freezes its fields for this revision;
        // merely enumerating entry keys must leave its creator free to run.
        ReadSlot::<C>::new(self.zalsa, self.key.key_index())
            .expect("tracked entry is deleted, replaced, or write-locked");
        self.zalsa.table().get::<Value<C>>(self.key.key_index())
    }
}

impl<C> crate::ingredient::PageOwner for IngredientImpl<C>
where
    C: Configuration,
{
    fn initialize_memo_types(&mut self, types: MemoTableTypes) {
        self.memo_table_types.initialize(types);
    }
}

impl<'db, C> crate::ingredient_cache::Bound<'db, IngredientImpl<C>>
where
    C: Configuration,
{
    /// Makes a tracked struct with these fields in the running query. The ingredient is shown to be of the storage by
    /// being `Bound` to it.
    pub fn new_struct(
        self,
        zalsa_local: &'db ZalsaLocal,
        fields: C::Fields<'db>,
    ) -> C::Struct<'db> {
        self.ingredient()
            .make_struct(self.zalsa(), zalsa_local, fields)
    }
}

impl<C> Ingredient for IngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    fn inspect_ids(&self, inspection: crate::zalsa::IngredientInspection<'_>) -> Vec<Id> {
        self.entries(inspection.storage())
            .map(|entry| entry.key.key_index())
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn trace_values(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_>,
        tracer: &mut dyn crate::Tracer,
    ) {
        // The inspection excludes writers and slot reuse, so no field is read while it changes.
        for entry in self.entries(inspection.storage()) {
            let id = entry.key.key_index();
            let value = entry.zalsa.table().get::<Value<C>>(id);
            C::trace_fields(value.fields(), tracer);
            crate::table::Table::inspected_memos(&inspection, id).trace_memos(&inspection, tracer);
        }
        // What a layer being recorded has taken out of the structs to put back: the fields as they were, which are not in the structs.
        for kept in self
            .kept
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
        {
            C::trace_fields(&kept.fields, tracer);
        }
    }

    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_>,
        id: Id,
    ) -> bool {
        let value = inspection.storage().table().get::<Value<C>>(id);
        value.generation.load(std::sync::atomic::Ordering::Acquire) == id.generation()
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
    fn fingerprint(&self, db: crate::ingredient::OwnDatabase<'_>, input: Id) -> Option<u64> {
        let zalsa = db.storage();
        SlotMetadata::<C>::new(zalsa.table(), input)
            .is_present(input)
            .then_some(u64::from(input.generation()))
    }

    #[cfg(feature = "persistence")]
    fn set_dormant(&self, zalsa: crate::ingredient::OwnZalsa<'_>, id: Id) {
        let zalsa = zalsa.zalsa();
        let metadata = SlotMetadata::<C>::new(zalsa.table(), id);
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

    fn is_dormant(&self, zalsa: &Zalsa, id: Id) -> bool {
        SlotMetadata::<C>::new(zalsa.table(), id).is_dormant(id)
    }

    #[cfg(feature = "persistence")]
    fn struct_fields_changed_after(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_>,
        id: Id,
        revision: Revision,
    ) -> bool {
        let table = inspection.storage().table();
        if table.initialized_ingredient_index(id) != Some(self.ingredient_index) {
            return true;
        }
        // Inspection excludes query execution and wholesale slot reuse. A checked,
        // shared slot borrow is sufficient; no raw field projection is needed.
        let data = table.get::<Value<C>>(id);
        if data.generation.load(std::sync::atomic::Ordering::Acquire) != id.generation()
            || data.updated_at.load().is_none()
            || data.dormant.load(std::sync::atomic::Ordering::Acquire)
        {
            return true;
        }
        (0..C::TRACKED_FIELD_INDICES.len()).any(|index| data.revisions[index].load() > revision)
    }

    fn maybe_changed_after(
        &self,
        _at: crate::key::Resident<'_>,
        _input: Id,
        _revision: Revision,
    ) -> VerifyResult {
        // Any change to a tracked struct results in a new ID generation, so there
        // are no direct dependencies on the struct, only on its tracked fields.
        panic!("nothing should ever depend on a tracked struct directly")
    }

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        _reader: &crate::zalsa::MemoReader<'_>,
        _edge: QueryEdge,
        _serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) {
        // Note that tracked structs are referenced by the identity map, but that
        // only matters if we are serializing the creating query, in which case
        // the dependency edge will be serialized directly.
        //
        // TODO: We could flatten the identity map here if the tracked struct is being
        // persisted, in order to more aggressively preserve the tracked struct IDs if
        // the transitive query is re-executed.
        panic!("nothing should ever depend on a tracked struct directly")
    }

    fn flatten_cycle_head_dependencies(
        &self,
        _zalsa: &Zalsa,
        _id: Id,
        _flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
        panic!("nothing should ever depend on a tracked struct directly")
    }

    fn remove_stale_output(
        &self,
        zalsa: &Zalsa,
        executor: DatabaseKeyIndex,
        stale_output_key: crate::Id,
    ) {
        // Said as an event, so that a struct that something else made again, and found deleted, can be
        // traced to the memo that deleted it.
        crate::tracing::diag!(DEBUG, target: "salsa::discard",
            struct_kind = C::DEBUG_NAME,
            id = stale_output_key.as_bits(),
            executor_query = zalsa.lookup_ingredient(executor.ingredient_index()).debug_name(),
            executor_key = executor.key_index().as_bits(),
            "a tracked struct is deleted: its query does not make it any more"
        );
        // This method is called when, in prior revisions,
        // `executor` creates a tracked struct `salsa_output_key`,
        // but it did not in the current revision.
        // In that case, we can delete `stale_output_key` and any data associated with it.
        self.delete_entity(zalsa, stale_output_key)
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    fn as_page_owner_mut(&mut self) -> Option<&mut dyn crate::ingredient::PageOwner> {
        Some(self)
    }

    /// Returns memory usage information about any tracked structs.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        let memory_usage = self
            .entries(inspection.storage())
            .map(|entry| {
                // Do not read-lock fields just to inspect allocation sizes.
                // The inspection already excludes writers.
                let id = entry.key.key_index();
                entry
                    .zalsa
                    .table()
                    .get::<Value<C>>(id)
                    .memory_usage(inspection, id)
            })
            .collect();

        Some(memory_usage)
    }

    fn existence(&self, zalsa: &Zalsa, id: Id) -> crate::Existence {
        SlotMetadata::<C>::new(zalsa.table(), id).existence(id)
    }

    #[cfg(feature = "persistence")]
    fn live_struct_ids(&self, zalsa: &Zalsa) -> Vec<Id> {
        self.entries(zalsa)
            .map(|entry| entry.key().key_index())
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn slot_count(&self, zalsa: &Zalsa) -> Option<u64> {
        Some(zalsa.table().slot_ids_of::<Value<C>>().count() as u64)
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    fn should_serialize(&self, zalsa: &Zalsa) -> bool {
        C::PERSIST
            && zalsa
                .table()
                .slots_of::<Value<C>>()
                // Serialization has exclusive database access, so any value that is not
                // write-locked is live, even if it has not been verified in this revision.
                .any(|(_, value)| value.updated_at.load().is_some())
    }

    #[cfg(feature = "persistence")]
    fn serialize<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db>,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        f(&persistence::SerializeIngredient {
            inspection,
            ingredient: self,
        })
    }

    #[cfg(feature = "persistence")]
    fn deserialize(
        &mut self,
        zalsa: &mut Zalsa,
        deserializer: &mut dyn erased_serde::Deserializer,
    ) -> Result<(), erased_serde::Error> {
        let deserialize = persistence::DeserializeIngredient {
            zalsa,
            ingredient: self,
            blobs: false,
        };

        serde::de::DeserializeSeed::deserialize(deserialize, deserializer)
    }

    #[cfg(feature = "persistence")]
    fn as_persist(&self) -> &dyn crate::ingredient::PersistIngredient {
        self
    }

    #[cfg(feature = "persistence")]
    fn as_layered(&self) -> Option<&dyn crate::ingredient::LayeredIngredient> {
        Some(self)
    }
}

#[cfg(feature = "persistence")]
impl<C> crate::ingredient::LayeredIngredient for IngredientImpl<C>
where
    C: Configuration,
{
    fn keep_fields_with(&self, cloner: Box<dyn std::any::Any>) -> bool {
        cloner
            .downcast::<FieldCloner<C>>()
            .is_ok_and(|cloner| self.cloner.set(*cloner).is_ok() || self.cloner.get().is_some())
    }

    fn keeps_fields(&self) -> bool {
        self.cloner.get().is_some()
    }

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

    fn take_kept_fields(&self) -> Option<crate::zalsa::OwnedFields> {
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
            Some(Box::new(KeptSet(kept)))
        }
    }

    fn exchange_kept_fields(
        &self,
        access: crate::zalsa::TrackedFieldMutation<'_>,
        entries: &mut dyn crate::ingredient::KeptFieldSet,
    ) {
        if let Some(KeptSet(entries)) = entries.as_any_mut().downcast_mut::<KeptSet<C>>() {
            self.exchange(access, entries);
        }
    }
}

#[cfg(feature = "persistence")]
impl<C> crate::ingredient::PersistIngredient for IngredientImpl<C>
where
    C: Configuration,
{
    fn key_is_there(&self, zalsa: crate::ingredient::OwnZalsa<'_>, input: Id) -> bool {
        let zalsa = zalsa.zalsa();
        SlotMetadata::<C>::new(zalsa.table(), input).is_present(input)
    }
    fn prepare_memo_key(&self, _zalsa: crate::ingredient::OwnZalsa<'_>, _input: Id) -> bool {
        // An old tracked key cannot be locked before its creator updates its fields.
        // Ordinary query execution reaches this key after validating its creator.
        false
    }
    fn tracked_output_stamps(
        &self,
        zalsa: crate::ingredient::OwnZalsa<'_>,
        id: Id,
    ) -> Option<Box<[Revision]>> {
        let zalsa = zalsa.zalsa();
        if zalsa.table().initialized_ingredient_index(id) != Some(self.ingredient_index) {
            return None;
        }
        let metadata = SlotMetadata::<C>::new(zalsa.table(), id);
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
        output: &crate::function::outputs::ClaimedOutput<'_>,
    ) -> Option<u64> {
        let zalsa = output.storage(self);
        let id = output.id();
        if !C::PERSIST || !SlotMetadata::<C>::new(zalsa.table(), id).is_present(id) {
            return None;
        }
        let data = Self::data_raw(zalsa.table(), id);
        // SAFETY: The private capability constructor checked membership in the
        // claimed creator's current memo, ingredient and storage. Its borrowed
        // creator claim prevents field writes and deletion, including during
        // serialization. Only the owned fingerprint escapes this borrow.
        // Avoid a revision read lock: a mismatch must permit fallback updates.
        let fields = unsafe { &(*data).fields };
        crate::variants::of_serialized(|serializer| C::serialize(fields, serializer))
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
    fn copy_restore_configuration(&self, target: &mut dyn Ingredient) {
        target.assert_type_mut::<Self>().cloner = self.cloner.clone();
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
    /// Fields of this tracked struct.
    ///
    /// They can change across revisions, but they do not change within
    /// a particular revision.
    #[cfg_attr(not(feature = "salsa_unstable"), doc(hidden))]
    pub fn fields(&self) -> &C::Fields<'_> {
        C::fields_erasure().restore(&self.fields)
    }
}

#[inline]
fn acquire_read_lock(updated_at: &OptionalAtomicRevision, current_revision: Revision) {
    if updated_at.load() != Some(current_revision)
        && try_acquire_read_lock_slow(updated_at, current_revision).is_err()
    {
        write_lock_taken();
    }
}

#[cold]
#[inline(never)]
fn write_lock_taken() -> ! {
    panic!("write lock taken; value leaked across threads or user functions not deterministic")
}

/// Take the read lock of a slot for the current revision, or find that the slot is deleted: the write lock of a slot is
/// held from its deletion until it is reused.
#[cold]
fn try_acquire_read_lock_slow(
    updated_at: &OptionalAtomicRevision,
    current_revision: Revision,
) -> Result<(), crate::Gone> {
    loop {
        match updated_at.load() {
            None => return Err(crate::Gone::Deleted),
            // the read lock was taken by someone else, so we also succeed
            Some(r) if r == current_revision => return Ok(()),
            Some(r) => {
                if updated_at
                    .compare_exchange(Some(r), Some(current_revision))
                    .is_ok()
                {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(feature = "salsa_unstable")]
impl<C> Value<C>
where
    C: Configuration,
{
    /// Returns memory usage information about the tracked struct that `self` is the slot `id` of.
    fn memory_usage(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_>,
        id: Id,
    ) -> crate::database::SlotInfo {
        let heap_size = C::heap_size(self.fields());
        let (memo_array_bytes, memos) = inspection.memo_memory_usage(id);

        crate::database::SlotInfo {
            debug_name: C::DEBUG_NAME,
            size_of_metadata: mem::size_of::<Self>() - mem::size_of::<C::Fields<'static>>()
                + memo_array_bytes,
            size_of_fields: mem::size_of::<C::Fields<'static>>(),
            heap_size_of_fields: heap_size,
            memos,
        }
    }
}

// SAFETY: `Value<C>` is our private type branded over the unique configuration `C`.
unsafe impl<C> Slot for Value<C>
where
    C: Configuration,
{
    #[inline(always)]
    unsafe fn memos(
        this: *const Self,
        current_revision: crate::zalsa::CurrentRevision,
    ) -> *const crate::table::memo::MemoTable {
        // Acquiring the read lock here with the current revision to ensure that there
        // is no danger of a race when deleting a tracked struct.
        // SAFETY: `this` is a valid pointer given the caller obligation
        unsafe { acquire_read_lock(&(*this).updated_at, current_revision.revision()) };
        // SAFETY: `this` is valid, and the read lock prevents slot reuse and deletion.
        unsafe { Self::memos_unchecked(this) }
    }

    #[inline(always)]
    unsafe fn try_memos(
        this: *const Self,
        current_revision: crate::zalsa::CurrentRevision,
        id: Id,
    ) -> Result<*const crate::table::memo::MemoTable, crate::Gone> {
        // SAFETY: `this` is valid given the caller obligation.
        let updated_at = unsafe { &(*this).updated_at };
        if updated_at.load() != Some(current_revision.revision()) {
            try_acquire_read_lock_slow(updated_at, current_revision.revision())?;
        }
        // With the read lock held the slot cannot be deleted or reused in this revision, so what it holds is settled:
        // the generation is compared after, because a slot that was reused between a comparison and the lock would be
        // another struct's, locked for the id of one that is gone.
        // SAFETY: `this` is valid, and the read lock was taken.
        if unsafe {
            (*this)
                .generation
                .load(std::sync::atomic::Ordering::Acquire)
        } != id.generation()
        {
            return Err(crate::Gone::Replaced);
        }
        // SAFETY: `this` is valid, and the read lock prevents slot reuse and deletion.
        Ok(unsafe { Self::memos_unchecked(this) })
    }

    #[inline(always)]
    unsafe fn memos_unchecked(this: *const Self) -> *const crate::table::memo::MemoTable {
        // SAFETY: The caller provides an initialized slot and prevents reuse and deletion.
        unsafe { &raw const (*this).memos }
    }

    #[inline(always)]
    fn memos_mut(&mut self) -> &mut crate::table::memo::MemoTable {
        &mut self.memos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    #[cfg(not(feature = "shuttle"))]
    fn tracked_struct_entries_can_be_dropped_or_finish_out_of_order() {
        let zalsa_local = ZalsaLocal::new();
        let hash = IdentityHash {
            ingredient_index: IngredientIndex::new(0),
            hash: 17,
        };
        let frame = zalsa_local.push_query(DatabaseKeyIndex::new(
            IngredientIndex::new(1),
            Id::from_bits(1),
        ));
        let old = Id::from_bits(1);
        frame.seed_tracked_struct_ids(&[(Identity::new(hash, Disambiguator(0)), old)]);
        let (_, first) = TrackedStructEntry::reserve(&zalsa_local, hash);
        assert_eq!(first.existing_id, Some(old));
        let replacement = old.next_generation().unwrap();
        first.insert(&zalsa_local, replacement);

        // Replacing ID zero must preserve the counter. Abandon reservation one.
        let _ = TrackedStructEntry::reserve(&zalsa_local, hash);

        // Nested creations can grow the table before an outer one finishes.
        let entries: Vec<_> = (2..32)
            .map(|i| {
                (
                    TrackedStructEntry::reserve(&zalsa_local, hash).1,
                    Id::from_bits(i),
                )
            })
            .collect();
        for (entry, id) in entries.into_iter().rev() {
            entry.insert(&zalsa_local, id);
        }

        let completed = frame.pop(Default::default());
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

#[cfg(all(
    test,
    feature = "macros",
    feature = "inventory",
    not(feature = "shuttle")
))]
mod slot_lifecycle_tests {
    use super::*;
    use crate as salsa;
    use crate::zalsa::ZalsaDatabase;
    use crate::{Database, Existence, Setter};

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
    fn original(db: &dyn Database, source: Source) -> Option<Output<'_>> {
        (*source.present(db)).then(|| Output::new(db, "original".into(), "first".into()))
    }

    #[salsa::tracked]
    fn replacement(db: &dyn Database) -> Output<'_> {
        Output::new(db, "replacement".into(), "second".into())
    }

    #[salsa::tracked(returns(clone))]
    fn text_of<'db>(db: &'db dyn Database, output: Output<'db>) -> String {
        output.text(db).to_string()
    }

    /// A supertype of the output: a query of it reaches the memos of the slot through the page, not through the type.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
    enum Either<'db> {
        Output(Output<'db>),
    }

    #[salsa::tracked(returns(clone))]
    fn text_of_either<'db>(db: &'db dyn Database, either: Either<'db>) -> String {
        match either {
            Either::Output(output) => output.text(db).to_string(),
        }
    }

    /// The key of the query `name` of the salsa struct `id`.
    fn key_of(db: &crate::DatabaseImpl, name: &str, id: Id) -> crate::DatabaseKeyIndex {
        let index = db
            .zalsa()
            .ingredients()
            .find(|ingredient| {
                ingredient.debug_name() == name && ingredient.as_function().is_some()
            })
            .expect("the query is registered")
            .ingredient_index();
        crate::DatabaseKeyIndex::new(index, id)
    }

    fn replacement_value(db: &crate::DatabaseImpl, id: Id) -> Value<Output<'static>> {
        Value {
            #[cfg(feature = "persistence")]
            identity: Identity {
                ingredient_index: Output::ingredient(db).ingredient_index,
                hash: 42,
                disambiguator: Disambiguator(0),
            },
            updated_at: OptionalAtomicRevision::new(Some(db.zalsa().current_revision())),
            generation: std::sync::atomic::AtomicU32::new(id.generation()),
            durability: Durability::LOW,
            revisions: <Output<'static> as Configuration>::new_revisions(
                db.zalsa().current_revision(),
            ),
            fields: ("replacement".into(), "owned fields".into()),
            memos: MemoTable::default(),
            #[cfg(feature = "persistence")]
            changed: std::sync::atomic::AtomicBool::new(true),
            #[cfg(feature = "persistence")]
            dormant: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Only restoration moves an ingredient's free list between storages.
    #[cfg(feature = "persistence")]
    #[test]
    fn free_slot_rejects_foreign_storage_without_touching_live_fields() {
        let mut owner = crate::DatabaseImpl::default();
        let source = Source::new(&owner, true);
        let old = original(&owner, source).unwrap().as_id();
        source.set_present(&mut owner).to(false);
        assert!(original(&owner, source).is_none());
        let free = Output::ingredient(&owner).free_list.pop().unwrap();
        assert_eq!(free.retired_id(), old);
        let other = crate::DatabaseImpl::default();
        let input = Source::new(&other, true);
        let live = original(&other, input).unwrap();
        let fields = live.text(&other);
        assert_eq!(
            free.reuse(
                Output::ingredient(&other),
                other.zalsa(),
                replacement_value(&other, old.next_generation().unwrap())
            ),
            Err(slot::ReuseSlotError::ForeignStorage),
        );
        assert_eq!(fields, "first");
        assert_eq!(live.text(&other), "first");
        assert_eq!(
            Output::ingredient(&owner).existence(owner.zalsa(), old),
            Existence::Deleted
        );
    }

    /// Two databases of one type give their ingredient the same index, so the index alone does not say
    /// whose slot it is. A guard is refused to an ingredient that did not make the slot, and nothing is locked.
    #[test]
    fn a_write_guard_is_refused_to_an_ingredient_that_did_not_make_the_slot() {
        let owner = crate::DatabaseImpl::default();
        let source = Source::new(&owner, true);
        let id = original(&owner, source).unwrap().as_id();
        let other = crate::DatabaseImpl::default();
        let input = Source::new(&other, true);
        let _ = original(&other, input).unwrap();
        let foreign = Output::ingredient(&other);
        assert_eq!(
            foreign.ingredient_index,
            Output::ingredient(&owner).ingredient_index
        );
        assert_eq!(
            WriteSlot::new(foreign, owner.zalsa(), id).err(),
            Some(WriteSlotError::Missing)
        );
        // The refusal did not lock the slot: it is still only read-locked by this revision.
        assert_eq!(
            WriteSlot::new(Output::ingredient(&owner), owner.zalsa(), id).err(),
            Some(WriteSlotError::ReadLocked)
        );
    }

    #[test]
    fn free_slot_rejects_a_replacement_with_the_wrong_generation() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let id = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        assert!(original(&db, source).is_none());
        let ingredient = Output::ingredient(&db);
        let free = ingredient.free_list.pop().unwrap();
        assert_eq!(
            free.reuse(ingredient, db.zalsa(), replacement_value(&db, id)),
            Err(slot::ReuseSlotError::InvalidReplacement),
        );
        assert_eq!(ingredient.existence(db.zalsa(), id), Existence::Deleted);
    }

    /// A memo that depends on a query of a struct is verified after the struct is gone: the key is stale, and what depended
    /// on it has changed. It is not for the key to be looked up in a slot that holds nothing, or something else.
    #[test]
    fn verifying_a_query_of_a_deleted_struct_reports_it_changed() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let output = original(&db, source).unwrap();
        let id = output.as_id();
        assert_eq!(text_of(&db, output), "first");
        let verified = db.zalsa().current_revision();
        source.set_present(&mut db).to(false);
        assert!(original(&db, source).is_none());
        assert_eq!(
            Output::ingredient(&db).existence(db.zalsa(), id),
            Existence::Deleted
        );

        let key = key_of(&db, "text_of", id);
        let result = key.maybe_changed_after(crate::key::DbAndStorage::new(&db), verified);
        assert!(
            matches!(result, crate::function::VerifyResult::Changed),
            "{result:?}"
        );
    }

    #[test]
    fn verifying_a_query_of_a_deleted_struct_through_a_supertype_reports_it_changed() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let output = original(&db, source).unwrap();
        let id = output.as_id();
        assert_eq!(text_of_either(&db, Either::Output(output)), "first");
        let verified = db.zalsa().current_revision();
        source.set_present(&mut db).to(false);
        assert!(original(&db, source).is_none());

        let key = key_of(&db, "text_of_either", id);
        let result = key.maybe_changed_after(crate::key::DbAndStorage::new(&db), verified);
        assert!(
            matches!(result, crate::function::VerifyResult::Changed),
            "{result:?}"
        );
    }

    #[test]
    fn verifying_a_query_of_a_struct_made_again_in_its_slot_reports_it_changed() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let output = original(&db, source).unwrap();
        let id = output.as_id();
        assert_eq!(text_of(&db, output), "first");
        let verified = db.zalsa().current_revision();
        source.set_present(&mut db).to(false);
        assert!(original(&db, source).is_none());
        source.set_present(&mut db).to(true);
        let again = original(&db, source).unwrap();
        assert_eq!(again.as_id().generation(), id.generation() + 1);
        // The struct that is there now has a memo of the same query, which is not the memo of the one that was.
        assert_eq!(text_of(&db, again), "first");
        assert_eq!(
            Output::ingredient(&db).existence(db.zalsa(), id),
            Existence::Replaced
        );

        let key = key_of(&db, "text_of", id);
        let result = key.maybe_changed_after(crate::key::DbAndStorage::new(&db), verified);
        assert!(
            matches!(result, crate::function::VerifyResult::Changed),
            "{result:?}"
        );
    }

    #[test]
    #[cfg(feature = "persistence")]
    fn restored_deleted_slots_gain_one_reuse_capability_after_order_validation() {
        let mut db = crate::DatabaseImpl::default();
        let index = Output::ingredient(&db).ingredient_index;
        let id = Id::from_bits(1).next_generation().unwrap();
        let mut value = replacement_value(&db, id);
        value.updated_at = OptionalAtomicRevision::new(None);
        let mut duplicate = replacement_value(&db, id);
        duplicate.updated_at = OptionalAtomicRevision::new(None);
        {
            let zalsa = db.zalsa_mut_for_inspection();
            let mut erased = zalsa.take_ingredient(index);
            let ingredient = erased.assert_type_mut::<IngredientImpl<Output<'static>>>();
            FreeSlot::restore(ingredient, zalsa, id, value).unwrap();
            assert_eq!(ingredient.free_list.len(), 1);
            assert!(matches!(
                FreeSlot::restore(ingredient, zalsa, id, duplicate),
                Err(slot::RestoreSlotError::OutOfOrder(_))
            ));
            assert_eq!(ingredient.free_list.len(), 1);
            zalsa.replace_ingredient(index, erased);
        }
        let new = replacement(&db);
        assert_eq!(new.as_id(), id.next_generation().unwrap());
        assert_eq!(new.text(&db), "second");
    }

    /// A saved id in a page no table can have is a typed error, and restoring it does not push the
    /// pages in between.
    #[test]
    #[cfg(feature = "persistence")]
    fn restoring_a_slot_in_a_page_no_table_has_is_refused_without_pushing_pages() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let id = original(&db, source).unwrap().as_id();
        let index = Output::ingredient(&db).ingredient_index;
        let value = replacement_value(&db, id);
        let far = Id::from_bits(u64::from(u32::MAX));
        let zalsa = db.zalsa_mut_for_inspection();
        let pages = zalsa.table().page_count();
        let mut erased = zalsa.take_ingredient(index);
        let ingredient = erased.assert_type_mut::<IngredientImpl<Output<'static>>>();
        assert_eq!(
            FreeSlot::restore(ingredient, zalsa, far, value),
            Err(slot::RestoreSlotError::PageOutOfRange)
        );
        assert_eq!(zalsa.table().page_count(), pages);
        zalsa.replace_ingredient(index, erased);
    }

    #[test]
    fn write_guard_excludes_readers_other_writers_and_deletion_until_publication() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let id = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        let ingredient = Output::ingredient(&db);
        let mut slot = WriteSlot::new(ingredient, db.zalsa(), id).unwrap();
        slot.data().fields.1 = "updated through the guard".into();
        assert!(ReadSlot::<Output<'static>>::new(db.zalsa(), id).is_none());
        assert_eq!(
            WriteSlot::new(ingredient, db.zalsa(), id).err(),
            Some(WriteSlotError::DeletedOrLocked)
        );
        ingredient.delete_entity(db.zalsa(), id);
        assert!(ingredient.free_list.is_empty());
        assert_eq!(slot.publish(), id);
        let fields = ReadSlot::<Output<'static>>::new(db.zalsa(), id)
            .unwrap()
            .fields;
        assert_eq!(fields.1, "updated through the guard");
        assert_eq!(
            WriteSlot::new(ingredient, db.zalsa(), id).err(),
            Some(WriteSlotError::ReadLocked)
        );
        ingredient.delete_entity(db.zalsa(), id);
        assert!(ingredient.free_list.is_empty());
        assert_eq!(fields.1, "updated through the guard");
    }

    #[test]
    fn concurrent_field_read_and_write_acquisition_preserve_the_winning_lock() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let id = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        let ingredient = Output::ingredient(&db);
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let reader_db = db.clone();
            let barrier = &barrier;
            let reader = scope.spawn(move || {
                barrier.wait();
                let read = ReadSlot::<Output<'static>>::new(reader_db.zalsa(), id);
                barrier.wait();
                if let Some(read) = &read {
                    assert_eq!(read.fields.1, "first");
                }
                read.is_some()
            });
            barrier.wait();
            let acquired = match WriteSlot::new(ingredient, db.zalsa(), id) {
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
                ReadSlot::<Output<'static>>::new(db.zalsa(), id)
                    .unwrap()
                    .fields
                    .1,
                if acquired { "writer won" } else { "first" },
            );
        });
    }

    #[test]
    fn unwinding_does_not_publish_or_recycle_partially_updated_fields() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let id = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        let ingredient = Output::ingredient(&db);
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut slot = WriteSlot::new(ingredient, db.zalsa(), id).unwrap();
            slot.data().fields.1 = "partially updated".into();
            panic!("a field comparison or layer cloner panicked");
        }));
        assert!(failed.is_err());
        assert!(ReadSlot::<Output<'static>>::new(db.zalsa(), id).is_none());
        ingredient.delete_entity(db.zalsa(), id);
        assert!(ingredient.free_list.is_empty());
        assert_ne!(replacement(&db).as_id().index(), id.index());
    }

    #[test]
    fn write_guard_rejects_missing_wrongly_typed_and_replaced_slots() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let id = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        assert!(original(&db, source).is_none());
        let new = replacement(&db).as_id();
        assert_eq!(new.index(), id.index());
        let ingredient = Output::ingredient(&db);
        assert_eq!(
            WriteSlot::new(ingredient, db.zalsa(), id).err(),
            Some(WriteSlotError::Replaced)
        );
        for invalid in [source.as_id(), Id::from_bits(u64::from(u32::MAX))] {
            assert_eq!(
                WriteSlot::new(ingredient, db.zalsa(), invalid).err(),
                Some(WriteSlotError::Missing)
            );
        }
        assert_eq!(
            ReadSlot::<Output<'static>>::new(db.zalsa(), new)
                .unwrap()
                .fields
                .1,
            "second"
        );
    }

    #[test]
    fn metadata_borrows_survive_deletion_and_slot_reuse() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let old = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        let ingredient = Output::ingredient(&db);
        let metadata = SlotMetadata::<Output<'static>>::new(db.zalsa().table(), old);
        assert!(original(&db, source).is_none());
        assert_eq!(metadata.existence(old), crate::Existence::Deleted);
        assert!(ReadSlot::<Output<'static>>::new(db.zalsa(), old).is_none());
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
            let new = replacement(&db);
            barrier.wait();
            new
        });
        assert_eq!(old.index(), new.as_id().index());
        assert_ne!(old.generation(), new.as_id().generation());
        assert_eq!(
            metadata
                .generation
                .load(std::sync::atomic::Ordering::Acquire),
            new.as_id().generation()
        );
        assert_eq!(
            metadata.updated_at.load(),
            Some(db.zalsa().current_revision())
        );
        #[cfg(feature = "persistence")]
        assert!(!metadata.dormant.load(std::sync::atomic::Ordering::Acquire));
        #[cfg(feature = "persistence")]
        assert!(metadata.changed.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(
            ingredient.existence(db.zalsa(), old),
            crate::Existence::Replaced
        );
        assert!(ReadSlot::<Output<'static>>::new(db.zalsa(), old).is_none());
        assert_eq!(
            ReadSlot::<Output<'static>>::new(db.zalsa(), new.as_id())
                .unwrap()
                .fields
                .1,
            "second"
        );
        assert_eq!(new.text(&db), "second");
    }

    #[test]
    fn metadata_rejects_uninitialized_and_wrongly_typed_slots() {
        let db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        original(&db, source);
        for invalid in [source.as_id(), Id::from_bits(u64::from(u32::MAX))] {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                SlotMetadata::<Output<'static>>::new(db.zalsa().table(), invalid)
            }));
            assert!(result.is_err());
        }
    }

    #[test]
    #[cfg(feature = "salsa_unstable")]
    fn enumerated_keys_allow_reuse_and_reject_replaced_value_access() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let old = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        let entry = Output::ingredient(&db).entries(db.zalsa()).next().unwrap();
        assert_eq!(entry.key().key_index(), old);
        assert!(original(&db, source).is_none());
        let new = replacement(&db).as_id();
        assert_eq!(new.index(), old.index());
        assert_eq!(entry.key().key_index(), old);
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| entry.value()));
        assert!(rejected.is_err());
    }

    #[test]
    #[cfg(feature = "salsa_unstable")]
    fn enumerated_value_access_keeps_borrowed_fields_alive() {
        let mut db = crate::DatabaseImpl::default();
        let source = Source::new(&db, true);
        let old = original(&db, source).unwrap().as_id();
        source.set_present(&mut db).to(false);
        let entry = Output::ingredient(&db).entries(db.zalsa()).next().unwrap();
        let fields = entry.value().fields();
        assert_eq!(fields.1, "first");
        assert!(original(&db, source).is_none());
        assert_ne!(replacement(&db).as_id().index(), old.index());
        assert_eq!(fields.1, "first");
    }
}

#[cfg(feature = "persistence")]
mod persistence {
    use std::fmt;

    use serde::ser::{SerializeMap, SerializeStruct};
    use serde::{Deserialize, de};

    use super::{Configuration, IngredientImpl, Value};
    use crate::revision::OptionalAtomicRevision;
    use crate::table::memo::MemoTable;
    use crate::zalsa::Zalsa;
    use crate::{Durability, Id};

    pub(super) struct SerializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub inspection: crate::zalsa::IngredientInspection<'db>,
        pub ingredient: &'db IngredientImpl<C>,
    }

    impl<C> serde::Serialize for SerializeIngredient<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let Self {
                inspection,
                ingredient,
            } = self;
            let zalsa = inspection.storage();

            // Deleted values remain allocated for reuse with `updated_at == None`, and a live value may sit in a slot
            // after them, or in one that was reused (its id has a generation): every slot is written, so that
            // restoring allocates them in the same order and gives each the id it had.
            let count = zalsa.table().slots_of::<Value<C>>().count();
            let slots: Vec<(String, &Value<C>)> = zalsa
                .table()
                .slots_of::<Value<C>>()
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
            let blobs = crate::blob::writing();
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
                crate::blob::serialize_entry(
                    &mut map,
                    blobs,
                    key,
                    *value,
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

    impl<C> serde::Serialize for Value<C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let mut value = serializer.serialize_struct("Value", 6)?;

            let Value {
                identity,
                durability,
                updated_at,
                generation: _,
                revisions,
                fields: _,
                memos: _,
                changed: _,
                dormant,
            } = self;

            value.serialize_field("identity", &identity)?;
            value.serialize_field("durability", &durability)?;
            value.serialize_field("updated_at", &updated_at)?;
            value.serialize_field("revisions", &revisions)?;
            value.serialize_field("fields", &SerializeFields(self))?;
            value.serialize_field(
                "dormant",
                &dormant.load(std::sync::atomic::Ordering::Acquire),
            )?;

            value.end()
        }
    }

    struct SerializeFields<'db, C: Configuration>(&'db Value<C>);

    impl<C> serde::Serialize for SerializeFields<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            C::serialize(self.0.fields(), serializer)
        }
    }

    pub struct DeserializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub zalsa: &'db mut Zalsa,
        pub ingredient: &'db mut IngredientImpl<C>,
        /// Whether the values are saved as bytes of their own: set from the deserializer that reads them.
        pub blobs: bool,
    }

    impl<'de, C> de::DeserializeSeed<'de> for DeserializeIngredient<'_, C>
    where
        C: Configuration,
    {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let blobs = crate::blob::reading();
            deserializer.deserialize_map(Self { blobs, ..self })
        }
    }

    impl<'de, C> de::Visitor<'de> for DeserializeIngredient<'_, C>
    where
        C: Configuration,
    {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map")
        }

        fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
        where
            M: de::MapAccess<'de>,
        {
            let DeserializeIngredient {
                zalsa,
                ingredient,
                blobs,
            } = self;

            let mut restored_before = 0_u64;
            while let Some(id) = access.next_key::<String>()? {
                let value: DeserializeValue<C> = crate::blob::next_value(&mut access, blobs)?;
                restored_before += 1;
                let id = Id::from_bits(id.parse::<u64>().map_err(|error| {
                    de::Error::custom(format_args!(
                        "tracked struct `{}`: the key {id:?} is not the bits of an id: {error}",
                        std::any::type_name::<C>(),
                    ))
                })?);
                let deleted = value.updated_at.load().is_none();
                if !deleted {
                    ingredient.restored.lock().insert(value.identity, id);
                    ingredient
                        .has_restored
                        .store(true, std::sync::atomic::Ordering::Release);
                }

                let value = Value::<C> {
                    identity: value.identity,
                    updated_at: value.updated_at,
                    generation: std::sync::atomic::AtomicU32::new(id.generation()),
                    durability: value.durability,
                    revisions: value.revisions,
                    fields: value.fields.0,
                    memos: MemoTable::default(),
                    changed: std::sync::atomic::AtomicBool::new(false),
                    dormant: std::sync::atomic::AtomicBool::new(value.dormant),
                };

                super::FreeSlot::restore(ingredient, zalsa, id, value).map_err(|error| {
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

            Ok(())
        }
    }

    #[derive(Deserialize)]
    #[serde(rename = "Value")]
    pub struct DeserializeValue<C: Configuration> {
        identity: crate::tracked_struct::Identity,
        durability: Durability,
        updated_at: OptionalAtomicRevision,
        revisions: C::Revisions,
        #[serde(bound = "C: Configuration")]
        fields: DeserializeFields<C>,
        dormant: bool,
    }

    struct DeserializeFields<C: Configuration>(C::Fields<'static>);

    impl<'de, C> serde::Deserialize<'de> for DeserializeFields<C>
    where
        C: Configuration,
    {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            C::deserialize(deserializer)
                .map(DeserializeFields)
                .map_err(de::Error::custom)
        }
    }
}
