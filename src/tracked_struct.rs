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
use crate::sync::Arc;
use crate::table::memo::{MemoTable, MemoTableTypes};
use crate::table::{Slot, Table};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Durability, Event, EventKind, Id, Revision};

mod slot;
pub mod tracked_field;
use slot::{ReadSlot, SlotMetadata};

// ANCHOR: Configuration
/// Trait that defines the key properties of a tracked struct.
///
/// Implemented by the `#[salsa::tracked]` macro when applied
/// to a struct.
///
/// # Safety
///
/// For every lifetime `'db`, `Fields<'db>` must be safe for Salsa to retain
/// as `Fields<'static>` and later expose with the lifetime of a database
/// borrow. Both types must have identical layouts and validity invariants.
pub unsafe trait Configuration: Sized + 'static {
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
    free_list: SegQueue<Id>,

    /// Entities whose deletion was asked for in a revision that read them, and the revision it was asked in: they are
    /// deleted in a later one (see [`Self::delete_entity`]).
    deferred_deletions: std::sync::Mutex<Vec<(Id, Revision)>>,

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

    memo_table_types: Arc<MemoTableTypes>,

    /// How the values of the fields are copied, for a struct whose fields a layer puts back (see `Database::keep_fields_over_layers`).
    cloner: std::sync::OnceLock<fn(&C::Fields<'static>) -> C::Fields<'static>>,

    /// While a layer is recorded: what each struct that was written held before the first write of it.
    kept: std::sync::Mutex<crate::hash::FxHashMap<Id, KeptFields<C>>>,

    /// Whether a layer is being recorded: looked at before the log is, so that a write when nothing is recorded takes no lock.
    keeping: std::sync::atomic::AtomicBool,
}

/// The fields of a tracked struct as a layer holds them: their values, and when each was last written with a value that was not the one it had.
struct KeptFields<C: Configuration> {
    generation: u32,
    fields: C::Fields<'static>,
    revisions: Vec<Revision>,
    durability: Durability,
}

/// Defines the identity of a tracked struct.
/// This is the key to a hashmap that is (initially)
/// stored in the [`ActiveQuery`](`crate::active_query::ActiveQuery`)
/// struct and later moved to the [`Memo`](`crate::function::memo::Memo`).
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

/// A map from tracked struct [`Identity`] to their final [`Id`].
#[derive(Default, Debug)]
pub(crate) struct IdentityMap {
    table: FxHashMap<Identity, TrackedEntry>,
}

impl IdentityMap {
    /// Seeds the identity map with the IDs from a previous revision.
    pub(crate) fn seed(&mut self, source: &[(Identity, Id)]) {
        for &(key, id) in source {
            self.insert_entry(key, id, false);
        }
    }

    // Mark all tracked structs in the map as created by the current query.
    pub(crate) fn mark_all_active(&mut self, items: impl IntoIterator<Item = (Identity, Id)>) {
        for (key, id) in items {
            self.insert_entry(key, id, true);
        }
    }

    /// Insert a tracked struct identity into the map with the given ID.
    pub(crate) fn insert(&mut self, key: Identity, id: Id) -> Option<Id> {
        self.insert_entry(key, id, true)
    }

    fn insert_entry(&mut self, key: Identity, id: Id, active: bool) -> Option<Id> {
        self.table
            .insert(key, TrackedEntry { id, active })
            .map(|previous| previous.id)
    }

    /// Reuses an existing identity if it already exists in the map, marking it as active.
    ///
    /// Returns the existing ID, or `None` if no ID for the given identity exists.
    pub(crate) fn reuse(&mut self, key: &Identity) -> Option<Id> {
        self.table.get_mut(key).map(|entry| {
            entry.active = true;
            entry.id
        })
    }

    /// Returns `true` if the given tracked struct key was created in the current query execution.
    pub(crate) fn is_active(&self, key: DatabaseKeyIndex) -> bool {
        self.table
            .iter()
            .find(|(identity, entry)| {
                entry.id == key.key_index() && identity.ingredient_index() == key.ingredient_index()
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
            if entry.active {
                active.push((identity, entry.id));
            } else {
                stale.push((identity, entry.id));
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

/// A tracked struct entry stored in an [`IdentityMap`].
#[derive(Debug)]
struct TrackedEntry {
    /// The current ID of the tracked struct.
    id: Id,

    /// Whether or not this tracked struct was created by the current query.
    ///
    /// Entries where `active` is `false` represent tracked structs that were created
    /// by a previous execution of the query, but not in the current one, and hence can
    /// be collected.
    active: bool,
}

// ANCHOR: ValueStruct
pub struct Value<C>
where
    C: Configuration,
{
    /// The identity this struct was created under, which a saved database keeps so that the struct
    /// has the same id when the query that created it runs again in a process that restored it.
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
    changed: std::sync::atomic::AtomicBool,

    /// Whether the struct is held (see the function ingredient's `held`) and the current run of its maker did not make it: its slot and id are no one else's, and to
    /// whatever asks whether it is there or what it holds it answers as one that is gone. Made again, it is itself.
    dormant: std::sync::atomic::AtomicBool,
}

// ANCHOR_END: ValueStruct

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Copy, Clone, Hash)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "persistence", serde(transparent))]
pub struct Disambiguator(u32);

#[derive(Default, Debug)]
pub(crate) struct DisambiguatorMap {
    // we use a non-hasher hashmap here as our key contains its own hash (in a sense)
    // so we use the raw entry api instead to avoid the overhead of hashing unnecessarily
    map: hashbrown::HashMap<IdentityHash, Disambiguator, ()>,
}

impl DisambiguatorMap {
    pub(crate) fn disambiguate(&mut self, key: IdentityHash) -> Disambiguator {
        use hashbrown::hash_map::RawEntryMut;

        let entry = self.map.raw_entry_mut().from_hash(key.hash, |k| *k == key);
        let disambiguator = match entry {
            RawEntryMut::Occupied(occupied) => occupied.into_mut(),
            RawEntryMut::Vacant(vacant) => {
                vacant
                    .insert_with_hasher(key.hash, key, Disambiguator(0), |k| k.hash)
                    .1
            }
        };
        let result = *disambiguator;
        disambiguator.0 += 1;
        result
    }

    pub(crate) fn seed<'a>(&mut self, identities: impl Iterator<Item = &'a Identity>) {
        for identity in identities {
            self.disambiguate(IdentityHash {
                ingredient_index: identity.ingredient_index,
                hash: identity.hash,
            });
        }
    }

    pub(crate) fn clear(&mut self) {
        self.map.clear()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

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
            touched: Default::default(),
            #[cfg(feature = "persistence")]
            restored: Default::default(),
            #[cfg(feature = "persistence")]
            has_restored: std::sync::atomic::AtomicBool::new(false),
            memo_table_types: Arc::new(MemoTableTypes::default()),
            cloner: Default::default(),
            kept: Default::default(),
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

    pub fn new_struct<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        mut fields: C::Fields<'db>,
    ) -> C::Struct<'db> {
        zalsa.assert_ingredient(self);
        self.touched.touch();
        let identity_hash = IdentityHash {
            ingredient_index: self.ingredient_index,
            hash: crate::hash::hash(&C::untracked_fields(&fields)),
        };

        let (current_deps, identity, existing_id) =
            zalsa_local.identify_tracked_struct(identity_hash);

        // Prefer the creating query's earlier memo, then a saved identity not claimed yet.
        let restored = existing_id.is_none();
        let earlier = existing_id.or_else(|| self.take_restored(&identity));
        if let Some(id) = earlier {
            // The struct already exists in the intern map.
            crate::tracing::trace!(
                "Reuse tracked struct {id:?}",
                id = self.database_key_index(id)
            );

            // SAFETY: The `id` was present in the interned map, so the value must be initialized.
            let update_result = unsafe { self.update(zalsa, id, &current_deps, fields) };
            ::tracing::trace!(
                target: "salsa::create",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                revision = ?zalsa.current_revision(),
                updated = update_result.is_ok(),
                "a tracked struct that a query made before is made again"
            );

            fields = match update_result {
                // Overwrite the previous ID if we are reusing the old slot with new fields.
                Ok(updated_id) if updated_id != id => {
                    zalsa_local.store_tracked_struct_id(identity, updated_id);
                    return FromId::from_id(updated_id);
                }

                // The id has not changed. One taken from the saved database is not in the
                // active query's identity map yet.
                Ok(id) => {
                    if restored {
                        zalsa_local.store_tracked_struct_id(identity, id);
                    }
                    return FromId::from_id(id);
                }

                // Failed to perform the update, we are forced to allocate a new slot.
                Err(fields) => fields,
            };
        }

        // We failed to perform the update, or this is a new tracked struct, so allocate a new entry
        // in the struct map.
        let id = self.allocate(zalsa, zalsa_local, &current_deps, identity, fields);
        ::tracing::trace!(
            target: "salsa::create",
            struct_kind = C::DEBUG_NAME,
            id = id.as_bits(),
            revision = ?zalsa.current_revision(),
            "a tracked struct is made"
        );
        crate::tracing::trace!(
            "Allocated new tracked struct {key:?}",
            key = self.database_key_index(id)
        );
        zalsa_local.store_tracked_struct_id(identity, id);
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
        let current_revision = zalsa.current_revision();
        let value = |id: Id| Value::<C> {
            identity,
            updated_at: OptionalAtomicRevision::new(Some(current_revision)),
            generation: std::sync::atomic::AtomicU32::new(id.generation()),
            durability: current_deps.durability,
            revisions: C::new_revisions(current_deps.changed_at),

            // SAFETY: Guaranteed by `Configuration` and retained only in this tracked value.
            fields: unsafe { std::mem::transmute::<C::Fields<'db>, C::Fields<'static>>(fields) },
            memos: MemoTable::default(),
            changed: std::sync::atomic::AtomicBool::new(true),
            dormant: std::sync::atomic::AtomicBool::new(false),
        };

        while let Some(id) = self.free_list.pop() {
            // Increment the ID generation before reusing it, as if we have allocated a new
            // slot in the table.
            //
            // If the generation would overflow, we are forced to leak the slot. Note that this
            // shouldn't be a problem in general as sufficient bits are reserved for the generation.
            let Some(id) = id.next_generation() else {
                crate::tracing::info!(
                    "leaking tracked struct {:?} due to generation overflow",
                    self.database_key_index(id)
                );

                continue;
            };

            let data = Self::data_raw(zalsa.table(), id);
            let replacement = value(id);
            // SAFETY: Popping the private free list transfers the sole right to
            // reuse this deleted slot. Deletion excluded field/memo borrowers
            // and cleared its memos before publishing the free-list entry.
            // Atomic metadata may still be read through an earlier ID: never
            // borrow the entire slot mutably or replace its atomic objects.
            unsafe {
                assert!(
                    (*data).updated_at.load().is_none(),
                    "free list entry for `{id:?}` does not have `None` for `updated_at`"
                );
                (*data).identity = replacement.identity;
                (*data).durability = replacement.durability;
                (*data).fields = replacement.fields;
                (*data).memos = replacement.memos;
                // Preserve the revision array too: field validation reads its
                // atomic stamps without acquiring a field read lock.
                for index in 0..C::TRACKED_FIELD_INDICES.len() {
                    (&(*data).revisions)[index].store(replacement.revisions[index].load());
                }
                (*data)
                    .generation
                    .store(id.generation(), std::sync::atomic::Ordering::Release);
                (*data)
                    .changed
                    .store(true, std::sync::atomic::Ordering::Release);
                (*data)
                    .dormant
                    .store(false, std::sync::atomic::Ordering::Release);
                // Publish only after all non-atomic fields are initialized.
                (*data).updated_at.swap(Some(current_revision));
            }
            return id;
        }

        let (id, _) = zalsa_local.allocate::<Value<C>>(zalsa, self.ingredient_index, value);

        id
    }

    /// Get mutable access to the data for `id` -- this holds a write lock for the duration
    /// of the returned value.
    ///
    /// # Panics
    ///
    /// * If the value is not present in the map.
    /// * If the value is already updated in this revision.
    ///
    /// # Safety
    ///
    /// The value at the given `id` must be initialized.
    unsafe fn update<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        mut id: Id,
        current_deps: &Stamp,
        fields: C::Fields<'db>,
    ) -> Result<Id, C::Fields<'db>> {
        self.touched.touch();
        let data_raw = Self::data_raw(zalsa.table(), id);

        // An id of an earlier generation of the slot (one a memo lists, or the saved state gave this identity) names a
        // struct that is gone, and the slot holds another one now: what is made is a new struct, and the one in the slot is
        // not touched. Without this, making again what a restored memo lists took over a live struct of another query.
        // SAFETY: `generation` is atomic.
        let slot_generation = unsafe {
            (*data_raw)
                .generation
                .load(std::sync::atomic::Ordering::Acquire)
        };
        if slot_generation != id.generation() {
            ::tracing::debug!(
                target: "salsa::create",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                slot_generation,
                "a tracked struct a memo lists is of an earlier generation of its slot, and is made again as a new one"
            );
            return Err(fields);
        }
        // Made: it is there again.
        // SAFETY: `dormant` and `changed` are atomic.
        unsafe {
            if (*data_raw)
                .dormant
                .swap(false, std::sync::atomic::Ordering::AcqRel)
            {
                (*data_raw)
                    .changed
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }

        // The protocol is:
        //
        // * When we begin updating, we store `None` in the `updated_at` field
        // * When completed, we store `Some(current_revision)` in `updated_at`
        //
        // No matter what mischief users get up to, it should be impossible for us to
        // observe `None` in `updated_at`. The `id` should only be associated with one
        // query and that query can only be running in one thread at a time.
        //
        // We *can* observe `Some(current_revision)` however, which means that this
        // tracked struct is already updated for this revision in two ways.
        // In that case we should not modify or touch it because there may be
        // `&`-references to its contents floating around.
        //
        // Observing `Some(current_revision)` can happen in two scenarios:
        // - leaks, see tests\preverify-struct-with-leaked-data.rs and tests\preverify-struct-with-leaked-data-2.rs
        // - or the following scenario (FIXME verify this? There is no test that covers this behavior):
        //
        // * Revision 1:
        //   * Tracked function F creates tracked struct S
        //   * F reads input I
        // * Revision 2: I is changed, F is re-executed
        //
        // When F is re-executed in rev 2, we first try to validate F's inputs/outputs,
        // which is the list [output: S, input: I]. As no inputs have changed by the time
        // we reach S, we mark it as verified. But then input I is seen to have changed,
        // and so we re-execute F. Note that we *know* that S will have the same value
        // (barring program bugs).
        //
        // Further complicating things: it is possible that F calls F2
        // and gives it (e.g.) S as one of its arguments. Validating F2 may cause F2 to
        // re-execute which means that it may indeed have read from S's fields
        // during the current revision and thus obtained an `&` reference to those fields
        // that is still live.

        {
            // SAFETY: `updated_at` is never exclusively borrowed, so borrowing it is sound
            let last_updated_at = unsafe { (*data_raw).updated_at.load() };
            // A struct that was deleted (by the creating query not making it again, or by its owner deleting it) is not
            // updated: the memo of the query that made it, saved or not, still lists its id, and making it again is
            // making a new one, which takes the slot with the next generation.
            if last_updated_at.is_none() {
                ::tracing::debug!(
                    target: "salsa::create",
                    struct_kind = C::DEBUG_NAME,
                    id = id.as_bits(),
                    "a tracked struct a memo lists was deleted, and is made again as a new one"
                );
                return Err(fields);
            }

            // The value is already read-locked, but we can reuse it safely as per above.
            if last_updated_at == Some(zalsa.current_revision()) {
                return Ok(id);
            }

            // Updating the fields may make it necessary to increment the generation of the ID. In
            // the unlikely case that the ID is already at its maximum generation, we are forced to leak
            // the previous slot and allocate a new value.
            if id.generation() == u32::MAX {
                crate::tracing::info!(
                    "leaking tracked struct {:?} due to generation overflow",
                    self.database_key_index(id)
                );

                return Err(fields);
            }

            // Acquire the write-lock. This can only fail if there is a parallel thread
            // reading from this same `id`, which can only happen if the user has leaked it.
            // Tsk tsk.
            // SAFETY: `updated_at` is never exclusively borrowed, so borrowing it is sound
            let swapped = unsafe { (*data_raw).updated_at.swap(None) };
            if last_updated_at != swapped {
                panic!(
                    "failed to acquire write lock, id `{id:?}` \
                    must have been leaked across threads"
                );
            }
        }

        // What the struct held before the first write of a recorded layer, to be put back as it was.
        if self.keeping.load(std::sync::atomic::Ordering::Acquire)
            && let Some(cloner) = self.cloner.get()
        {
            self.kept
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(id)
                .or_insert_with(|| {
                    // SAFETY: The write lock is held: nothing else reads or writes the fields.
                    let (fields, revisions, durability) = unsafe {
                        (
                            cloner(&(*data_raw).fields),
                            &(*data_raw).revisions,
                            (*data_raw).durability,
                        )
                    };
                    KeptFields {
                        generation: id.generation(),
                        fields,
                        revisions: (0..C::TRACKED_FIELD_INDICES.len())
                            .map(|index| revisions[index].load())
                            .collect(),
                        durability,
                    }
                });
        }

        // SAFETY: We have claimed mutable access by swapping `None` into
        // `updated_at`, so the retained fields are exclusively borrowed.
        // `Configuration` guarantees that restoring the database lifetime is valid.
        let old_fields = unsafe {
            std::mem::transmute::<&mut C::Fields<'static>, &mut C::Fields<'_>>(
                &mut (*data_raw).fields,
            )
        };

        // SAFETY: `revisions` contains `AtomicRevision` values which can be safely accessed
        // concurrently with `tracked_field::maybe_changed_after`.
        let revisions = unsafe { &(*data_raw).revisions };
        let revisions_before: Vec<_> = (0..C::TRACKED_FIELD_INDICES.len())
            .map(|i| revisions[i].load())
            .collect();

        let identity_fields_changed =
            C::update_fields(current_deps.changed_at, revisions, old_fields, fields);

        if identity_fields_changed {
            // Consider this a new tracked struct when any identity field changed.
            // This should be rare and only ever happen if there's a hash collision.
            //
            // Note that we hold the lock and have exclusive access to the tracked struct data,
            // so there should be no live instances of IDs from the previous generation. We clear
            // the memos and return a new ID here as if we have allocated a new slot.
            // SAFETY: We have acquired the write lock by swapping `None` into `updated_at`
            let memo_table = unsafe { &mut (*data_raw).memos };

            // SAFETY: We hold the slot's write lock. Its memos were inserted
            // using this ingredient's type list.
            unsafe { self.clear_memos(zalsa, memo_table, id) };

            id = id
                .next_generation()
                .expect("already verified that generation is not maximum");
            // SAFETY: We hold the write lock, and `generation` is atomic.
            unsafe {
                (*data_raw)
                    .generation
                    .store(id.generation(), std::sync::atomic::Ordering::Release)
            };
        }

        let durability = unsafe { &mut (*data_raw).durability };
        if current_deps.durability < *durability {
            let new_revisions = C::new_revisions(current_deps.changed_at);
            for i in 0..C::TRACKED_FIELD_INDICES.len() {
                revisions[i].store(new_revisions[i].load());
            }
        }
        let durability_changed = *durability != current_deps.durability;
        *durability = current_deps.durability;
        // A field whose value is not the one it had has a revision that moved; what is saved of a slot that is only
        // verified again is as it was.
        if identity_fields_changed
            || durability_changed
            || (0..revisions_before.len()).any(|i| revisions[i].load() != revisions_before[i])
        {
            // SAFETY: `changed` is atomic.
            unsafe {
                (*data_raw)
                    .changed
                    .store(true, std::sync::atomic::Ordering::Release)
            };
        }
        // SAFETY: `updated_at` is never exclusively borrowed, so borrowing it is sound
        // release the lock
        let swapped_out = unsafe { (*data_raw).updated_at.swap(Some(zalsa.current_revision())) };
        assert!(
            swapped_out.is_none(),
            "two concurrent writers to {id:?}, should not be possible"
        );

        Ok(id)
    }

    /// Exchange what each struct holds with what `entries` holds of it, which is then what the struct held: the same whichever way it goes.
    fn exchange(
        &self,
        mut access: crate::zalsa::TrackedFieldMutation<'_>,
        entries: &mut Vec<(Id, KeptFields<C>)>,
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

    /// Fingerprint a creator's output without freezing fallback execution.
    ///
    /// # Safety
    /// The caller must prevent the creator from writing or deleting this output
    /// for the duration of serialization, including calls into its codec.
    #[cfg(feature = "persistence")]
    unsafe fn fingerprint_unlocked(zalsa: &Zalsa, id: Id) -> Option<u64> {
        if !C::PERSIST || !SlotMetadata::<C>::new(zalsa.table(), id).is_present(id) {
            return None;
        }
        let data = Self::data_raw(zalsa.table(), id);
        // SAFETY: The caller's creator claim excludes writes and deletion while
        // the fields are borrowed. Generation and presence were checked above.
        let fields = unsafe { &(*data).fields };
        crate::variants::of_serialized(|serializer| C::serialize(fields, serializer))
    }

    /// Fetch the data for a given id created by this ingredient from the table,
    /// -giving it the appropriate type.
    fn data_raw(table: &Table, id: Id) -> *mut Value<C> {
        table.get_raw(id)
    }

    /// Delete what was left for a later revision, now that one has begun.
    fn delete_what_was_deferred(&self, zalsa: &Zalsa) {
        let current = zalsa.current_revision();
        let ready: Vec<Id> = match self.deferred_deletions.lock() {
            Ok(mut deferred) if deferred.iter().any(|(_, asked)| *asked < current) => {
                let (ready, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut *deferred)
                    .into_iter()
                    .partition(|(_, asked)| *asked < current);
                *deferred = waiting;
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
        let data = Self::data_raw(zalsa.table(), id);

        // An id of an earlier generation of the slot names a struct that is already gone, and the slot holds another one: it
        // is not what is deleted.
        // SAFETY: `generation` is atomic.
        let slot_generation = unsafe {
            (*data)
                .generation
                .load(std::sync::atomic::Ordering::Acquire)
        };
        if slot_generation != id.generation() {
            ::tracing::debug!(
                target: "salsa::discard",
                struct_kind = C::DEBUG_NAME,
                id = id.as_bits(),
                slot_generation,
                "a tracked struct of an earlier generation of its slot is not deleted: the slot is another struct's"
            );
            return;
        }

        // We want to set `updated_at` to `None`, signalling that other field values
        // cannot be read. The current value should be `Some(R0)` for some older revision.
        match unsafe { (*data).updated_at.swap(None) } {
            None => {
                panic!("cannot delete write-locked id `{id:?}`; value leaked across threads");
            }
            Some(r) if r == zalsa.current_revision() => {
                // Read in this revision, so something may still hold what it read of it: it is deleted in a later one,
                // when nothing can. Until then it is what it was, a struct no query makes any longer. Two maps that
                // read each other's modules (crates that depend on each other, by a dev-dependency or a proc macro)
                // read what the other is about to delete, whichever is made second.
                // SAFETY: the read stamp it had is put back, as if it had not been taken.
                unsafe { (*data).updated_at.swap(Some(r)) };
                if let Ok(mut deferred) = self.deferred_deletions.lock() {
                    deferred.push((id, r));
                }
                ::tracing::info!(
                    target: "salsa::deferred",
                    id = ?id,
                    revision = ?r,
                    "the deletion of a tracked struct that was read in this revision is left for a later one"
                );
                return;
            }
            Some(_) => (),
        }

        // SAFETY: We have acquired the write lock by swapping `None` into `updated_at`
        let memo_table = unsafe { &mut (*data).memos };

        // SAFETY: We hold the slot's write lock. Its memos were inserted
        // using this ingredient's type list.
        unsafe { self.clear_memos(zalsa, memo_table, id) };

        // SAFETY: `changed` is atomic.
        unsafe {
            (*data)
                .changed
                .store(true, std::sync::atomic::Ordering::Release)
        };

        // now that all cleanup has occurred, make available for re-use
        self.free_list.push(id);
    }

    /// Clears the given memo table.
    ///
    /// # Safety
    ///
    /// The caller must hold the write lock on the slot at `id`, which owns `memo_table`.
    ///
    /// `self.memo_table_types` must be the same immutable list used to populate
    /// `memo_table`. Its entries determine how to drop each memo, and its length
    /// determines the size of the allocation to free.
    pub(crate) unsafe fn clear_memos(&self, zalsa: &Zalsa, memo_table: &mut MemoTable, id: Id) {
        // SAFETY: The caller guarantees these are the types used for insertion.
        let mut table = unsafe { self.memo_table_types.attach_memos_mut(memo_table) };

        // SAFETY: We have `&mut MemoTable`, so no more references to these memos exist and we are good
        // to drop them.
        unsafe {
            table.take_memos(|memo_ingredient_index, memo| {
                let ingredient_index =
                    zalsa.ingredient_index_for_memo(self.ingredient_index, memo_ingredient_index);

                let executor = DatabaseKeyIndex::new(ingredient_index, id);

                zalsa.event(&|| Event::new(EventKind::DidDiscard { key: executor }));

                memo.remove_outputs(zalsa, executor);
            })
        };
    }

    /// Says, as an event, that the fields of a struct that is gone are about to be read, which is a panic: with the
    /// struct's kind and id and whether it was deleted or its slot was reused, which the panic does not say.
    fn say_if_gone(zalsa: &Zalsa, id: Id) {
        let ingredient = zalsa.lookup_ingredient(zalsa.table().ingredient_index(id));
        let state = ingredient.existence(zalsa, id);
        let dormant = ingredient.is_dormant(zalsa, id);
        if state != crate::Existence::Exists || dormant {
            DEAD_READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            ::tracing::error!(
                target: "salsa::dead_read",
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
        &'db self,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        s: C::Struct<'db>,
        relative_tracked_index: usize,
    ) -> &'db C::Fields<'db> {
        zalsa.assert_ingredient(self);
        let id = AsId::as_id(&s);
        Self::say_if_gone(zalsa, id);
        let field_ingredient_index = self.ingredient_index.successor(relative_tracked_index);
        let slot = ReadSlot::<C>::new(zalsa, id)
            .expect("tracked struct is deleted, replaced, or write-locked");
        let field_changed_at = slot.revisions[relative_tracked_index].load();
        zalsa_local.report_tracked_read_simple(
            DatabaseKeyIndex::new(field_ingredient_index, id),
            slot.durability,
            field_changed_at,
        );

        slot.fields
    }

    /// Access to this untracked field.
    ///
    /// Note that this function returns the entire tuple of value fields.
    /// The caller is responsible for selecting the appropriate element.
    pub fn untracked_field<'db>(zalsa: &'db Zalsa, s: C::Struct<'db>) -> &'db C::Fields<'db> {
        let id = AsId::as_id(&s);
        Self::say_if_gone(zalsa, id);

        // A read of a tracked struct's fields locks it for the revision, and a struct that was read cannot be deleted
        // in it. Said, so that the read that made a deletion impossible can be found.
        ::tracing::trace!(
            target: "salsa::read",
            struct_kind = C::DEBUG_NAME,
            id = id.as_bits(),
            revision = ?zalsa.current_revision(),
            "the fields of a tracked struct are read"
        );
        // Note that we do not need to add a dependency on the tracked struct
        // as IDs that are reused increment their generation, invalidating any
        // dependent queries directly.
        ReadSlot::<C>::new(zalsa, id)
            .expect("tracked struct is deleted, replaced, or write-locked")
            .fields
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
                if metadata.updated_at.load().is_none()
                    || metadata.dormant.load(std::sync::atomic::Ordering::Acquire)
                {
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

impl<C> Ingredient for IngredientImpl<C>
where
    C: Configuration,
{
    fn inspect_ids(&self, inspection: &crate::zalsa::MemoInspection<'_>) -> Vec<Id> {
        self.entries(inspection.storage())
            .map(|entry| entry.key.key_index())
            .collect()
    }

    fn inspect_slot_matches(&self, inspection: &crate::zalsa::MemoInspection<'_>, id: Id) -> bool {
        let value = inspection.storage().table().get::<Value<C>>(id);
        value.generation.load(std::sync::atomic::Ordering::Acquire) == id.generation()
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn keep_fields_with(&self, cloner: Box<dyn std::any::Any>) -> bool {
        cloner
            .downcast::<fn(&C::Fields<'static>) -> C::Fields<'static>>()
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

    fn take_kept_fields(&self) -> Option<Box<dyn std::any::Any + Send>> {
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
            Some(Box::new(kept))
        }
    }

    fn exchange_kept_fields(
        &self,
        access: crate::zalsa::TrackedFieldMutation<'_>,
        entries: &mut Box<dyn std::any::Any + Send>,
    ) {
        if let Some(entries) = entries.downcast_mut::<Vec<(Id, KeptFields<C>)>>() {
            self.exchange(access, entries);
        }
    }

    fn is_tracked_struct(&self) -> bool {
        true
    }

    /// Whether the slot of `input` holds the struct the id is of: its generation, if it does and the struct is there.
    #[cfg(feature = "persistence")]
    fn fingerprint(
        &self,
        zalsa: &Zalsa,
        _db: crate::database::RawDatabase<'_>,
        input: Id,
    ) -> Option<u64> {
        SlotMetadata::<C>::new(zalsa.table(), input)
            .is_present(input)
            .then_some(u64::from(input.generation()))
    }

    #[cfg(feature = "persistence")]
    fn key_is_there(&self, zalsa: &Zalsa, db: crate::database::RawDatabase<'_>, input: Id) -> bool {
        Ingredient::fingerprint(self, zalsa, db, input).is_some()
    }

    #[cfg(feature = "persistence")]
    fn prepare_memo_key(
        &self,
        _zalsa: &Zalsa,
        _db: crate::database::RawDatabase<'_>,
        _input: Id,
    ) -> bool {
        // An old tracked key cannot be locked before its creator updates its fields.
        // Ordinary query execution reaches this key after validating its creator.
        false
    }

    fn set_dormant(&self, zalsa: &Zalsa, id: Id) {
        zalsa.assert_ingredient(self);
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

    fn struct_fields_changed_after(
        &self,
        inspection: &crate::zalsa::MemoInspection<'_>,
        id: Id,
        revision: Revision,
    ) -> bool {
        inspection.assert_ingredient(self);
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

    #[cfg(feature = "persistence")]
    unsafe fn tracked_output_stamps(&self, zalsa: &Zalsa, id: Id) -> Option<Box<[Revision]>> {
        let data = Self::data_raw(zalsa.table(), id);
        // SAFETY: This only reads atomic metadata in a slot owned by this
        // ingredient. Callers capture a verified creator or hold its query
        // claim while matching; only that creator can update these fields.
        // Do not lock the fields: a rejected variant must let its creator update them.
        unsafe {
            if (*data)
                .generation
                .load(std::sync::atomic::Ordering::Acquire)
                != id.generation()
                || (*data).updated_at.load().is_none()
                || (*data).dormant.load(std::sync::atomic::Ordering::Acquire)
            {
                return None;
            }
            Some(
                (0..C::TRACKED_FIELD_INDICES.len())
                    .map(|index| (&(*data).revisions)[index].load())
                    .collect(),
            )
        }
    }

    #[cfg(feature = "persistence")]
    unsafe fn tracked_output_fingerprint(&self, zalsa: &Zalsa, id: Id) -> Option<u64> {
        // SAFETY: The caller prevents writes by the creator. No reference to
        // the fields escapes the fingerprint calculation. In particular, a
        // mismatch must not read-lock fields that fallback execution updates.
        unsafe { Self::fingerprint_unlocked(zalsa, id) }
    }

    unsafe fn maybe_changed_after(
        &self,
        _zalsa: &Zalsa,
        _db: crate::database::RawDatabase<'_>,
        _input: Id,
        _revision: Revision,
    ) -> VerifyResult {
        // Any change to a tracked struct results in a new ID generation, so there
        // are no direct dependencies on the struct, only on its tracked fields.
        panic!("nothing should ever depend on a tracked struct directly")
    }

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
        ::tracing::debug!(
            target: "salsa::discard",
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

    fn memo_table_types(&self) -> &Arc<MemoTableTypes> {
        &self.memo_table_types
    }

    fn memo_table_types_mut(&mut self) -> &mut Arc<MemoTableTypes> {
        &mut self.memo_table_types
    }

    /// Returns memory usage information about any tracked structs.
    #[cfg(feature = "salsa_unstable")]
    unsafe fn memory_usage(
        &self,
        db: &dyn crate::Database,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        let memory_usage = self
            .entries(db.zalsa())
            // SAFETY: Each value's memos were inserted using this ingredient's
            // type list. The caller guarantees exclusive database access.
            .map(|entry| unsafe {
                // Do not read-lock fields just to inspect allocation sizes.
                // The caller's exclusive access already excludes writers.
                entry
                    .zalsa
                    .table()
                    .get::<Value<C>>(entry.key.key_index())
                    .memory_usage(&self.memo_table_types)
            })
            .collect();

        Some(memory_usage)
    }

    fn existence(&self, zalsa: &Zalsa, id: Id) -> crate::Existence {
        SlotMetadata::<C>::new(zalsa.table(), id).existence(id)
    }

    fn live_struct_ids(&self, zalsa: &Zalsa) -> Vec<Id> {
        self.entries(zalsa)
            .map(|entry| entry.key().key_index())
            .collect()
    }

    fn slot_count(&self, zalsa: &Zalsa) -> Option<u64> {
        Some(zalsa.table().slot_ids_of::<Value<C>>().count() as u64)
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    fn unchanged_since_restore(&self) -> bool {
        !self.touched.is_touched()
    }

    fn mark_restored(&self) {
        self.touched.clear();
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
        inspection: &'db crate::zalsa::MemoInspection<'db>,
        f: &mut dyn FnMut(&dyn erased_serde::Serialize),
    ) {
        inspection.assert_ingredient(self);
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
        };

        serde::de::DeserializeSeed::deserialize(deserialize, deserializer)
    }

    #[cfg(feature = "persistence")]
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
        // SAFETY: Guaranteed by `Configuration`; the restored lifetime is
        // bounded by the borrow of this value.
        unsafe { std::mem::transmute::<&C::Fields<'static>, &C::Fields<'_>>(&self.fields) }
    }
}

#[inline]
fn acquire_read_lock(updated_at: &OptionalAtomicRevision, current_revision: Revision) {
    loop {
        match updated_at.load() {
            None => panic!(
                "write lock taken; value leaked across threads or user functions not deterministic"
            ),
            // the read lock was taken by someone else, so we also succeed
            Some(r) if r == current_revision => return,
            Some(r) => {
                if updated_at
                    .compare_exchange(Some(r), Some(current_revision))
                    .is_ok()
                {
                    break;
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
    /// Returns memory usage information about the tracked struct.
    ///
    /// # Safety
    ///
    /// `memo_table_types` must be the same immutable list used to populate
    /// this value's memo table. We use its length to read the array as a slice
    /// and its entries to recover each memo's concrete type.
    /// The caller must have exclusive access to the database's storage.
    unsafe fn memory_usage(&self, memo_table_types: &MemoTableTypes) -> crate::database::SlotInfo {
        let heap_size = C::heap_size(self.fields());
        // SAFETY: The caller guarantees these are the types used for insertion.
        let memos = unsafe { memo_table_types.attach_memos(&self.memos) };
        // SAFETY: The caller guarantees exclusive access to the database's storage.
        let (memo_array_bytes, memos) = unsafe { memos.memory_usage() };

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
        current_revision: Revision,
    ) -> *const crate::table::memo::MemoTable {
        // Acquiring the read lock here with the current revision to ensure that there
        // is no danger of a race when deleting a tracked struct.
        // SAFETY: `this` is a valid pointer given the caller obligation
        unsafe { acquire_read_lock(&(*this).updated_at, current_revision) };
        // SAFETY: `this` is valid, and the read lock prevents slot reuse and deletion.
        unsafe { Self::memos_unchecked(this) }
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
    fn disambiguate_map_works() {
        let mut d = DisambiguatorMap::default();
        // set up all 4 permutations of differing field values
        let h1 = IdentityHash {
            ingredient_index: IngredientIndex::new(0),
            hash: 0,
        };
        let h2 = IdentityHash {
            ingredient_index: IngredientIndex::new(1),
            hash: 0,
        };
        let h3 = IdentityHash {
            ingredient_index: IngredientIndex::new(0),
            hash: 1,
        };
        let h4 = IdentityHash {
            ingredient_index: IngredientIndex::new(1),
            hash: 1,
        };
        assert_eq!(d.disambiguate(h1), Disambiguator(0));
        assert_eq!(d.disambiguate(h1), Disambiguator(1));
        assert_eq!(d.disambiguate(h2), Disambiguator(0));
        assert_eq!(d.disambiguate(h2), Disambiguator(1));
        assert_eq!(d.disambiguate(h3), Disambiguator(0));
        assert_eq!(d.disambiguate(h3), Disambiguator(1));
        assert_eq!(d.disambiguate(h4), Disambiguator(0));
        assert_eq!(d.disambiguate(h4), Disambiguator(1));
    }

    #[test]
    fn identity_map_works() {
        let mut d = IdentityMap::default();
        // set up all 8 permutations of differing field values
        let i1 = Identity {
            ingredient_index: IngredientIndex::new(0),
            hash: 0,
            disambiguator: Disambiguator(0),
        };
        let i2 = Identity {
            ingredient_index: IngredientIndex::new(1),
            hash: 0,
            disambiguator: Disambiguator(0),
        };
        let i3 = Identity {
            ingredient_index: IngredientIndex::new(0),
            hash: 1,
            disambiguator: Disambiguator(0),
        };
        let i4 = Identity {
            ingredient_index: IngredientIndex::new(1),
            hash: 1,
            disambiguator: Disambiguator(0),
        };
        let i5 = Identity {
            ingredient_index: IngredientIndex::new(0),
            hash: 0,
            disambiguator: Disambiguator(1),
        };
        let i6 = Identity {
            ingredient_index: IngredientIndex::new(1),
            hash: 0,
            disambiguator: Disambiguator(1),
        };
        let i7 = Identity {
            ingredient_index: IngredientIndex::new(0),
            hash: 1,
            disambiguator: Disambiguator(1),
        };
        let i8 = Identity {
            ingredient_index: IngredientIndex::new(1),
            hash: 1,
            disambiguator: Disambiguator(1),
        };
        // SAFETY: We don't use the IDs within salsa internals so this is fine
        unsafe {
            assert_eq!(d.insert(i1, Id::from_index(0)), None);
            assert_eq!(d.insert(i2, Id::from_index(1)), None);
            assert_eq!(d.insert(i3, Id::from_index(2)), None);
            assert_eq!(d.insert(i4, Id::from_index(3)), None);
            assert_eq!(d.insert(i5, Id::from_index(4)), None);
            assert_eq!(d.insert(i6, Id::from_index(5)), None);
            assert_eq!(d.insert(i7, Id::from_index(6)), None);
            assert_eq!(d.insert(i8, Id::from_index(7)), None);

            assert_eq!(d.reuse(&i1), Some(Id::from_index(0)));
            assert_eq!(d.reuse(&i2), Some(Id::from_index(1)));
            assert_eq!(d.reuse(&i3), Some(Id::from_index(2)));
            assert_eq!(d.reuse(&i4), Some(Id::from_index(3)));
            assert_eq!(d.reuse(&i5), Some(Id::from_index(4)));
            assert_eq!(d.reuse(&i6), Some(Id::from_index(5)));
            assert_eq!(d.reuse(&i7), Some(Id::from_index(6)));
            assert_eq!(d.reuse(&i8), Some(Id::from_index(7)));
        };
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
    use crate::{Database, Setter};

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
        assert!(!metadata.dormant.load(std::sync::atomic::Ordering::Acquire));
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
    use crate::plumbing::Ingredient;
    use crate::revision::OptionalAtomicRevision;
    use crate::table::memo::MemoTable;
    use crate::zalsa::Zalsa;
    use crate::{Durability, Id};

    pub(super) struct SerializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub inspection: &'db crate::zalsa::MemoInspection<'db>,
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
                map.serialize_entry(key, *value)?;
                at += 1;
            }
            ::tracing::debug!(
                target: "salsa::persistence",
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
            deserializer.deserialize_map(self)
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
            let DeserializeIngredient { zalsa, ingredient } = self;

            let mut restored_before = 0_u64;
            while let Some((id, value)) = access.next_entry::<String, DeserializeValue<C>>()? {
                restored_before += 1;
                let id = Id::from_bits(id.parse::<u64>().map_err(|error| {
                    de::Error::custom(format_args!(
                        "tracked struct `{}`: the key {id:?} is not the bits of an id: {error}",
                        std::any::type_name::<C>(),
                    ))
                })?);
                let (page_idx, _) = crate::table::split_id(id);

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

                // Force initialize the relevant page.
                zalsa.table_mut().force_page::<Value<C>>(
                    page_idx,
                    ingredient.ingredient_index(),
                    ingredient.memo_table_types(),
                );

                // Initialize the slot.
                //
                // SAFETY: We have a mutable reference to the database.
                let (allocated_id, _) = unsafe {
                    zalsa
                        .table()
                        .page::<Value<C>>(page_idx)
                        .allocate(page_idx, |_| value)
                        .map_err(|_| {
                            de::Error::custom(format_args!(
                                "tracked struct `{}`: the page {page_idx:?} of the serialized id {id:?} (slot {}, generation {}) has no room for it",
                                std::any::type_name::<C>(),
                                id.index(),
                                id.generation(),
                            ))
                        })?
                };

                // The slot is where it was; its generation is the value's, as it is at runtime (a slot that was
                // reused has an id with a generation, and a fresh allocation has none).
                if allocated_id.index() != id.index() {
                    return Err(de::Error::custom(format_args!(
                        "tracked struct `{}`: values must be serialized in allocation order, and the serialized id {id:?} (slot {}, generation {}) was allocated at slot {} (the {} before it in this ingredient)",
                        std::any::type_name::<C>(),
                        id.index(),
                        id.generation(),
                        allocated_id.index(),
                        restored_before,
                    )));
                }

                if deleted {
                    // A deleted value is free to be reused, with the next generation after the one it last had.
                    ingredient.free_list.push(id);
                }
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
