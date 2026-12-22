use crate::Database;
use std::borrow::Cow;
use std::cell::UnsafeCell;
use std::fmt;
use std::hash::{BuildHasher, Hash};
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use crossbeam_utils::CachePadded;
use intrusive_collections::{LinkedList, LinkedListLink, UnsafeRef, intrusive_adapter};
use rustc_hash::FxBuildHasher;
use smallvec::SmallVec;

use crate::durability::{AtomicDurability, Durability};
use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::id::{AsId, FromId};
use crate::ingredient::Ingredient;
use crate::plumbing::{self, Jar, ZalsaLocal};
use crate::revision::AtomicRevision;
use crate::sync::{Arc, Mutex, max_parallelism};
use crate::table::Slot;
use crate::table::column::StructColumns;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Event, EventKind, Id, Revision};

mod slot;
use slot::ValidatedSlot;

#[cfg(not(test))]
const DEFAULT_REVISIONS: usize = 3;

// More aggressive garbage collection by default when testing.
#[cfg(test)]
const DEFAULT_REVISIONS: usize = 1;

/// Trait that defines the key properties of an interned struct.
///
/// Implemented by the `#[salsa::interned]` macro when applied to
/// a struct.
///
/// What may be held at `'static` is not promised by the implementor: [`Self::fields_erasure`] is the proof of it.
pub trait Configuration: Sized + 'static {
    const LOCATION: crate::ingredient::Location;
    const DEBUG_NAME: &'static str;

    /// Whether this struct should be persisted with the database.
    const PERSIST: bool;

    // The minimum number of revisions that must pass before a stale value is garbage collected.
    const REVISIONS: NonZeroUsize = NonZeroUsize::new(DEFAULT_REVISIONS).unwrap();

    /// The fields of the struct being interned.
    type Fields<'db>: InternedData;

    /// The proof that the fields may be held by the ingredient at `'static`, and read at the lifetime of the borrow of it
    /// (see [`Erasure`](crate::erasure::Erasure)): the macros make it, from what each field is.
    fn fields_erasure() -> crate::erasure::Erasure<crate::erasure::InternedFieldsOf<Self>>
    where
        Self: Sized;

    /// The end user struct
    type Struct<'db>: Copy + FromId + AsId;

    /// Says every handle that `fields` holds to `tracer`. There is no default: the macros generate this from
    /// the field types, so a field that holds handles is not left out.
    fn trace_fields<'db>(fields: &Self::Fields<'db>, tracer: &mut dyn crate::Tracer);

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

pub trait InternedData: Sized + Eq + Hash + Clone + Sync + Send {}
impl<T: Eq + Hash + Clone + Sync + Send> InternedData for T {}

pub struct JarImpl<C: Configuration> {
    phantom: PhantomData<C>,
}

/// The interned ingredient hashes values of type `C::Fields` to produce an `Id`.
///
/// It used to store interned structs but also to store the ID fields of a tracked struct.
/// Interned values are garbage collected and their memory reused based on an LRU heuristic.
// Keep `shift` next to `shards` because `intern_id` reads both to select the shard.
#[repr(C)]
pub struct IngredientImpl<C: Configuration> {
    /// Index of this ingredient in the database (used to construct database-IDs, etc).
    ingredient_index: IngredientIndex,

    /// A hasher for the sharded ID maps.
    hasher: FxBuildHasher,

    /// A shift used to determine the shard for a given hash.
    shift: u32,

    /// Sharded data that can only be accessed through a lock.
    shards: Box<[CachePadded<Mutex<IngredientShard>>]>,

    /// A queue of recent revisions in which values were interned.
    revision_queue: RevisionQueue,

    columns: StructColumns,

    /// The slots of the values: this ingredient's own, and not the table's.
    pages: crate::table::owned::OwnedPages<Value<C>>,

    touched: crate::generation::Touched,

    _marker: PhantomData<fn() -> C>,
}

struct IngredientShard {
    /// Maps from data to the existing interned value for that data.
    ///
    /// The pointer is stable for the lifetime of the database. Storing it directly avoids a table
    /// lookup when hashing or comparing an existing entry.
    key_map: KeyMap,

    /// An intrusive linked list for LRU.
    lru: LinkedList<LruEntryAdapter>,
}

impl Default for IngredientShard {
    fn default() -> Self {
        Self {
            lru: LinkedList::default(),
            key_map: KeyMap::new(),
        }
    }
}

// SAFETY: `IngredientShard` is only accessed through its mutex. Its LRU contains pointers to live,
// stable values from this ingredient, and those pointers and their links are accessed only while
// holding that mutex.
unsafe impl Send for IngredientShard {}

// SAFETY: `shard` is immutable. LRU links and IDs are protected by the shard lock.
// Revision and durability are atomic and only published after the fields are ready.
// `fields` is mutated only while holding that lock after stale-slot reuse guarantees no references
// remain, and is read only while holding the lock or after `assert_validated` prevents reuse.
unsafe impl<C: Configuration> Sync for Value<C> {}

intrusive_adapter!(LruEntryAdapter = UnsafeRef<LruEntry>: LruEntry { link => LinkedListLink });

/// The slot of an interned value that was validated in the current revision, which the database borrow
/// does not let end: it is not reused for as long as it is held, and its fields can be read.
pub struct Resolved<'db, C: Configuration>(&'db Value<C>);

impl<C: Configuration> Clone for Resolved<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Resolved<'_, C> {}

impl<'db, C: Configuration> Resolved<'db, C> {
    /// A value that is not reused for as long as `'db`: made by `resolve`, which validated it in the current revision, and by the
    /// slot that retained it (`ValidatedSlot`), the only two ways to such a value.
    pub(super) fn retained(value: &'db Value<C>) -> Self {
        Self(value)
    }

    /// The slot.
    #[cfg(any(feature = "salsa_unstable", all(test, feature = "persistence")))]
    pub(super) fn value(self) -> &'db Value<C> {
        self.0
    }

    /// The fields of the value.
    #[inline(always)]
    pub fn fields(self) -> &'db C::Fields<'db> {
        // SAFETY: Reusable interned values are only exposed if they have been validated
        // in the current revision, which `resolve`, the only maker of a `Resolved`, does, so that
        // they are not reused while being accessed. Non-reusable values are never reused.
        unsafe { IngredientImpl::<C>::from_internal_data(&*self.0.fields.get()) }
    }
}

/// Struct storing the interned fields.
///
/// `lru` is first: the LRU list holds the entries of values of every configuration alike, and a value is its entry's address (see
/// `LRU_IS_FIRST`), so that nothing has to know the offset of the entry in a value of its configuration to find the value.
#[repr(C)]
pub struct Value<C>
where
    C: Configuration,
{
    /// Type-erased state used by the LRU scan.
    lru: LruEntry,

    /// The index of the shard containing this value.
    ///
    /// This is immutable after construction and may be read to locate the protecting shard lock.
    shard: u16,

    /// The minimum durability of all inputs consumed by the creator query.
    ///
    /// Durability determines whether the value is added to the LRU list, but the LRU scan does
    /// not read it. Keeping this byte outside `LruEntry` lets it occupy padding in the outer value;
    /// adding it to the already aligned entry would increase the entry's size.
    /// Writers hold the shard lock. Readers may observe non-reusable durability without the
    /// lock, so it must only be published after initializing the fields and memos and removing
    /// the value from the LRU. A non-reusable value never becomes reusable again.
    durability: AtomicDurability,

    /// Whether what is saved of the slot is not what the state it was restored from has for it, so that the chunk it is in is not taken from that state: set where
    /// the fields or the durability are written, which is all that is saved besides a stamp every save writes alike.
    #[cfg(feature = "persistence")]
    changed: std::sync::atomic::AtomicBool,

    /// The interned fields for this value.
    ///
    /// These are valid for read-only access as long as the lock is held
    /// or the value has been validated in the current revision.
    fields: UnsafeCell<C::Fields<'static>>,
}

/// Type-erased state stored in the intrusive LRU list.
struct LruEntry {
    /// Intrusive links, accessed only while holding the owning shard lock.
    link: LinkedListLink,

    /// The interned ID for this value.
    ///
    /// Storing this on the value itself is necessary to identify slots
    /// from the LRU list, as well as keep track of the generation.
    ///
    /// Values that are reused increment the ID generation, as if they had
    /// allocated a new slot. This eliminates the need for dependency edges
    /// on queries that *read* from an interned value, as any memos dependent
    /// on the previous value will not match the new ID.
    ///
    /// However, reusing a slot invalidates the previous ID, so queries that
    /// *create* a reusable interned value record dependency edges to ensure the
    /// value is re-interned with a new ID.
    /// Only accessed while holding the shard lock or with exclusive database access.
    id: crate::id::AtomicId,

    /// The revision the value was most recently interned in. Writers hold the shard lock
    /// and release-publish this only after the fields and memos are ready to read.
    last_interned_at: AtomicRevision,
}

impl<C: Configuration> Value<C> {
    /// The entry is at the start of the value, which is what makes the address of one the address of the other, and the value is
    /// the entry, the small fields in the eight bytes after it, and the fields: `repr(C)` keeps the order that is written, so a
    /// field that is out of place here costs every value of every configuration padding (an earlier order cost 24 bytes each).
    const LRU_IS_FIRST: () = {
        assert!(std::mem::offset_of!(Value<C>, lru) == 0);
        let align = if std::mem::align_of::<C::Fields<'static>>() > 8 {
            std::mem::align_of::<C::Fields<'static>>()
        } else {
            8
        };
        let head = (std::mem::size_of::<LruEntry>() + 8).next_multiple_of(align);
        assert!(
            std::mem::size_of::<Self>()
                <= head + std::mem::size_of::<C::Fields<'static>>().next_multiple_of(align)
        );
    };
}

impl LruEntry {
    /// The entry of `value`, which is at its address.
    #[inline]
    fn ptr_from_value<C: Configuration>(value: &Value<C>) -> *const Self {
        let () = Value::<C>::LRU_IS_FIRST;
        std::ptr::from_ref(value).cast()
    }

    /// Recovers a value from its LRU entry.
    ///
    /// # Safety
    ///
    /// `entry` must have been produced by `Self::ptr_from_value` for the same configuration, and
    /// its value must remain live for the returned lifetime.
    #[inline]
    unsafe fn value_from_ptr<'a, C: Configuration>(entry: *const Self) -> &'a Value<C> {
        let () = Value::<C>::LRU_IS_FIRST;
        // SAFETY: `ptr_from_value` made `entry` from the address of the value, and the entry is at the start of the value, so it is the
        // address of the value. The other requirements are guaranteed by the caller.
        unsafe { &*entry.cast::<Value<C>>() }
    }
}

/// Returns `true` if a value slot with the given durability can be reused when interning.
///
/// This intentionally remains generic so the compiler specializes the immortal and reusable
/// configurations instead of branching on `REVISIONS` at runtime.
fn is_reusable<C: Configuration>(durability: Durability) -> bool {
    // Garbage collection is disabled.
    if C::REVISIONS == IMMORTAL {
        return false;
    }

    // Collecting higher durability values requires invalidating the revision for their
    // durability (see `Database::synthetic_write`, which requires a mutable reference to
    // the database) to avoid short-circuiting calls to `maybe_changed_after`. This is
    // necessary because `maybe_changed_after` for interned values is not "pure"; it updates
    // the `last_interned_at` field before validating a given value to ensure that it is not
    // reused after read in the current revision.
    durability == Durability::LOW
}

/// Record a dependency on this value if its slot can be reused.
fn report_tracked_read_if_reusable<C: Configuration>(
    zalsa_local: &ZalsaLocal,
    index: DatabaseKeyIndex,
    current_revision: Revision,
    durability: Durability,
) {
    if is_reusable::<C>(durability) {
        zalsa_local.report_tracked_read_simple(index, durability, current_revision);
    } else {
        // The value cannot be reused, so the dependency edge is unnecessary. Its durability
        // is derived from the active query, but its revision must still contribute to the
        // query's stamp because the interned ID may have changed due to reuse.
        zalsa_local.report_tracked_read_revision(current_revision);
    }
}

impl<C> Value<C>
where
    C: Configuration,
{
    /// The slots of this type in the inspected storage, each with the id of the value it holds.
    ///
    /// The values are the inspection's own storage's, and its exclusive borrow excludes slot reuse,
    /// the only writer of a slot's id, for as long as it is held. Only the owned id is read: no
    /// field is borrowed and no key lifetime is extended.
    #[cfg(feature = "persistence")]
    fn inspected<'a, Db: Database>(
        pages: &'a crate::table::owned::OwnedPages<Value<C>>,
        inspection: &'a crate::zalsa::MemoInspection<'_, Db>,
    ) -> impl Iterator<Item = (Id, Inspected<'a, C>)> + 'a {
        pages
            .iter()
            .map(|(_, value)| (value.lru.id.load(), Inspected::of(value, inspection)))
    }

    /// Returns memory usage information about the interned value that `self` is the slot `id` of.
    #[cfg(all(not(shuttle), feature = "salsa_unstable"))]
    fn memory_usage<Db: Database>(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
        id: Id,
    ) -> crate::database::SlotInfo {
        let heap_size = C::heap_size(Inspected::of(self, &inspection).fields());
        let memos = inspection.memo_memory_usage(id);

        crate::database::SlotInfo {
            debug_name: C::DEBUG_NAME,
            size_of_metadata: std::mem::size_of::<Self>()
                - std::mem::size_of::<C::Fields<'static>>(),
            size_of_fields: std::mem::size_of::<C::Fields<'static>>(),
            heap_size_of_fields: heap_size,
            memos,
        }
    }
}

#[cfg(any(feature = "persistence", all(not(shuttle), feature = "salsa_unstable")))]
/// A value of the inspected storage, which can be saved because the inspection that it was made
/// with is held: `Value::inspected` is the only way to have one.
pub(crate) struct Inspected<'a, C: Configuration>(&'a Value<C>);

#[cfg(any(feature = "persistence", all(not(shuttle), feature = "salsa_unstable")))]
impl<'a, C: Configuration> Inspected<'a, C> {
    /// `value`, which `inspection` is of the storage of.
    pub(crate) fn of<Db: Database>(
        value: &'a Value<C>,
        _inspection: &'a crate::zalsa::MemoInspection<'_, Db>,
    ) -> Self {
        Self(value)
    }

    /// The fields as they are held: the inspection holds the exclusive guard of the storage, so nothing reuses the slot or writes
    /// its fields while this lives.
    pub(crate) fn internal_fields(&self) -> &'a C::Fields<'static> {
        // SAFETY: As above: an `Inspected` is made only with an inspection.
        unsafe { &*self.0.fields.get() }
    }

    /// The fields, as `from_internal_data` restores their lifetime.
    pub(crate) fn fields(&self) -> &'a C::Fields<'a> {
        IngredientImpl::<C>::from_internal_data(self.internal_fields())
    }
}

#[cfg(any(feature = "persistence", all(not(shuttle), feature = "salsa_unstable")))]
impl<C: Configuration> std::ops::Deref for Inspected<'_, C> {
    type Target = Value<C>;

    fn deref(&self) -> &Value<C> {
        self.0
    }
}

impl<C: Configuration> Default for JarImpl<C> {
    fn default() -> Self {
        Self {
            phantom: PhantomData,
        }
    }
}

impl<Db: crate::Database, C: Configuration> Jar<Db> for JarImpl<C> {
    type Deps = Box<JarImpl<C>>;
    type Ingredients = IngredientImpl<C>;

    fn create_ingredients<W: crate::storage_layout::Wires<Self::Deps>>(
        first_index: IngredientIndex,
        wiring: &W,
    ) -> IngredientImpl<C> {
        let mut columns = None;
        wiring.each(&mut |wired| columns = Some(wired.columns()));
        IngredientImpl::<C>::new(first_index, columns.unwrap_or_default())
    }
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    pub fn new(ingredient_index: IngredientIndex, columns: StructColumns) -> Self {
        let shards = new_shards();
        let shift = usize::BITS - shards.len().trailing_zeros();

        Self {
            ingredient_index,
            hasher: FxBuildHasher,
            columns,
            pages: crate::table::owned::OwnedPages::new(),
            revision_queue: RevisionQueue::new(C::REVISIONS),
            shift,
            shards,
            touched: Default::default(),
            _marker: PhantomData,
        }
    }
    /// Validate an interned identity and retain it for this revision under its shard lock.
    fn validate_interned_key<Db: Database>(
        bound: crate::ingredient_cache::Bound<'_, Self, Db>,
        input: Id,
    ) -> VerifyResult {
        VerifyResult::changed_if(ValidatedSlot::new(bound, input).is_none())
    }

    /// Returns the shard for a given hash.
    #[inline]
    fn shard(&self, hash: u64) -> ShardIndex {
        // https://github.com/xacrimon/dashmap/blob/366ce7e7872866a06de66eb95002fa6cf2c117a7/src/lib.rs#L421
        // The shift leaves a number below the number of shards, which is a power of two.
        ShardIndex(((hash as usize) << 7) >> self.shift)
    }

    /// Runs `f` with the lock of the shard held. What `f` is given is the lock, and the only way to a value
    /// of the shard that the lock lets it use: a value that was found, made or taken in one lock cannot be
    /// used with another, because `'g` is a different lifetime for each, and one that nothing can name.
    #[inline(always)]
    fn with_shard<'db, R>(
        &'db self,
        shard: ShardIndex,
        f: impl for<'g> FnOnce(Locked<'g, 'db, C>) -> R,
    ) -> R {
        // SAFETY: A `ShardIndex` is made only by `shard`, below the number of shards.
        let mut guard = unsafe { self.shards.get_unchecked(shard.0) }.lock();
        f(Locked {
            shard: &mut guard,
            ingredient: self,
            index: shard.0,
            brand: PhantomData,
        })
    }

    /// # Safety
    ///
    /// The `from_internal_data` function must be called to restore the correct lifetime
    /// before access.
    unsafe fn to_internal_data<'db>(&'db self, data: C::Fields<'db>) -> C::Fields<'static> {
        C::fields_erasure().erase(data)
    }

    fn from_internal_data<'db>(data: &'db C::Fields<'static>) -> &'db C::Fields<'db> {
        C::fields_erasure().restore(data)
    }

    /// Intern data to a unique reference.
    ///
    /// If `key` is already interned, returns the existing [`Id`] for the interned data.
    pub fn intern<'db, Key, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        zalsa_local: &'db ZalsaLocal,
        key: Key,
    ) -> C::Struct<'db>
    where
        Key: Hash,
        C::Fields<'db>: HashEqLike<Key>,
        Key: Lookup<C::Fields<'db>>,
    {
        FromId::from_id(self.intern_id(zalsa, zalsa_local, key))
    }

    /// Intern data to a unique reference.
    ///
    /// If `key` is already interned, returns the existing [`Id`] for the interned data.
    pub fn intern_id<'db, Key, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        zalsa_local: &'db ZalsaLocal,
        key: Key,
    ) -> crate::Id
    where
        Key: Hash,
        // We'd want the following predicate, but this currently implies `'static` due to a rustc
        // bug
        // for<'db> C::Data<'db>: HashEqLike<Key>,
        // so instead we go with this and transmute the lifetime in the `eq` closure
        C::Fields<'db>: HashEqLike<Key>,
        Key: Lookup<C::Fields<'db>>,
    {
        // Record the current revision as active.
        let current_revision = zalsa.current_revision();
        if C::REVISIONS != IMMORTAL {
            self.revision_queue.record(current_revision);
        }

        // Hash the value before acquiring the lock.
        let hash = self.hasher.hash_one(&key);

        self.with_shard(self.shard(hash), |mut locked| {
            // Attempt a fast-path lookup of already interned data.
            if let Some(member) = locked.find(hash, &key) {
                let value = member.value;
                let id = locked.id(&member);
                let mut durability = value.durability.load();
                let index = self.database_key_index(id);

                // Validate the value in this revision to avoid reuse.
                if value.lru.last_interned_at.load() < current_revision {
                    value.lru.last_interned_at.store(current_revision);

                    zalsa.event(&|| {
                        Event::new(EventKind::DidValidateInternedValue {
                            key: index,
                            revision: current_revision,
                        })
                    });

                    if is_reusable::<C>(durability) {
                        // Move the value to the front of the LRU list.
                        locked.bump(&member);
                    }
                }

                // Non-reusable slots need only contribute their revision to the active query.
                if !is_reusable::<C>(durability) {
                    if let Some(query_durability) =
                        zalsa_local.report_tracked_read_revision(current_revision)
                        && query_durability > durability
                    {
                        value.durability.store(query_durability);
                    }
                    return id;
                }

                if let Some((_, stamp)) = zalsa_local.active_query()
                    && stamp.durability > durability
                {
                    // Record the maximum durability across all queries that intern this value.
                    durability = stamp.durability;

                    // Remove the value from the LRU before publishing a non-reusable durability.
                    if !is_reusable::<C>(durability) {
                        locked.unlink(&member);
                    }
                    #[cfg(feature = "persistence")]
                    if value.durability.load() != durability {
                        value
                            .changed
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                    value.durability.store(durability);
                }

                // Record a dependency on the value if its slot can be reused.
                //
                // See `intern_id_cold` for why we need to use `current_revision` here. Note that just
                // because this value was previously interned does not mean it was previously interned
                // by *our query*, so the same considerations apply.
                report_tracked_read_if_reusable::<C>(
                    zalsa_local,
                    index,
                    current_revision,
                    durability,
                );

                return id;
            }

            // Fill up the table for the first few revisions without attempting garbage collection.
            if !self.revision_queue.is_primed() {
                return self.intern_id_cold(key, zalsa, zalsa_local, &mut locked, hash);
            }

            // Otherwise, try to reuse a stale slot.
            let Some(mut stale) = locked.oldest_stale(&self.revision_queue, current_revision)
            else {
                // If we could not find a stale slot, we are forced to allocate a new one.
                return self.intern_id_cold(key, zalsa, zalsa_local, &mut locked, hash);
            };
            let value = stale.member.value;

            // Record the durability of the current query on the interned value.
            let (durability, last_interned_at) = zalsa_local
                .active_query()
                .map(|(_, stamp)| (stamp.durability, current_revision))
                // If there is no active query this durability does not actually matter.
                // `last_interned_at` needs to be `Revision::MAX`, see the `intern_access_in_different_revision` test.
                .unwrap_or((Durability::MAX, Revision::max()));

            // Assemble and hash the replacement before mutating the existing slot. Both operations
            // can invoke user code and panic.
            // SAFETY: We call `from_internal_data` to restore the correct lifetime before access.
            let new_fields = unsafe { self.to_internal_data(key.into_owned()) };

            let old_hash = locked.hash_of(&stale.member);

            let index = self.database_key_index(stale.new_id);

            // Record a dependency on the new value if its slot can be reused.
            //
            // See `intern_id_cold` for why we need to use `current_revision` here.
            report_tracked_read_if_reusable::<C>(zalsa_local, index, current_revision, durability);

            // Reserve space while the old slot is still intact. Resizing can invoke user hashing, so
            // doing it before mutating the slot leaves the old value reachable if that panics. Once
            // capacity is available, replacing the pointer entry cannot invoke user code.
            locked.reserve();

            // Clear the old memos before publishing either a current revision or a non-reusable
            // durability. If a callback panics, the old fields, ID and key-map entry remain intact;
            // `clear_memos` drops the remaining memos during unwinding.
            locked.clear_memos(zalsa, &mut stale);

            // Remove the value from the LRU list.
            locked.unlink(&stale.member);

            // Remove the previous value from the key map.
            //
            // The pointer stays the same when a slot is reused, but the fields and thus the hash can
            // change, so we need to re-insert it. The old and new hashes map to the same shard, because
            // we selected the LRU list based on the new fields.
            locked.forget(old_hash, &stale.member);

            self.touched.touch();
            // Replace the fields without dropping the previous value until the slot is consistent.
            let old_fields = locked.replace_fields(&stale, new_fields);

            locked.set_id(&stale);

            locked.remember(hash, &stale.member);

            if is_reusable::<C>(durability) {
                // Move the value to the front of the LRU list.
                locked.push_front(&stale.member);
            }

            // Either atomic can allow a reader to access the slot without locking. Publish only
            // after the new fields, empty memo table and LRU membership are consistent. Doing this
            // before dropping the old fields also leaves a valid slot if their destructor panics.
            #[cfg(feature = "persistence")]
            value
                .changed
                .store(true, std::sync::atomic::Ordering::Release);
            value.durability.store(durability);
            value.lru.last_interned_at.store(last_interned_at);

            drop(old_fields);

            zalsa.event(&|| {
                Event::new(EventKind::DidReuseInternedValue {
                    key: index,
                    revision: current_revision,
                })
            });

            stale.new_id
        })
    }

    /// The cold path for interning a value, allocating a new slot.
    ///
    /// Returns `true` if the current thread interned the value.
    fn intern_id_cold<'db, Key, Db: Database>(
        &'db self,
        key: Key,
        zalsa: &Zalsa<Db>,
        zalsa_local: &ZalsaLocal,
        locked: &mut Locked<'_, 'db, C>,
        hash: u64,
    ) -> crate::Id
    where
        Key: Hash,
        C::Fields<'db>: HashEqLike<Key>,
        Key: Lookup<C::Fields<'db>>,
    {
        self.touched.touch();
        let current_revision = zalsa.current_revision();

        // Record the durability of the current query on the interned value.
        let (durability, last_interned_at) = zalsa_local
            .active_query()
            .map(|(_, stamp)| (stamp.durability, current_revision))
            // If there is no active query this durability does not actually matter.
            // `last_interned_at` needs to be `Revision::MAX`, see the `intern_access_in_different_revision` test.
            .unwrap_or((Durability::MAX, Revision::max()));

        // Converting a borrowed key can call user code. Finish before the page selects
        // a slot so that a reentrant allocation cannot select the same slot.
        let fields = key.into_owned();

        let shard = locked.index();
        let (id, value) = zalsa_local.allocate(
            zalsa,
            self.ingredient_index,
            &self.columns,
            &self.pages,
            |id| {
                Value::<C> {
                    shard,
                    lru: LruEntry {
                        link: LinkedListLink::new(),
                        id: crate::id::AtomicId::new(id),
                        last_interned_at: AtomicRevision::new(last_interned_at),
                    },
                    // SAFETY: We call `from_internal_data` to restore the correct lifetime before access.
                    fields: UnsafeCell::new(unsafe { self.to_internal_data(fields) }),
                    durability: AtomicDurability::new(durability),
                    #[cfg(feature = "persistence")]
                    changed: std::sync::atomic::AtomicBool::new(true),
                }
            },
        );

        // Insert the newly allocated value.
        locked.insert(hash, value);

        let id = id.erase();
        let index = self.database_key_index(id);

        // Record a dependency on the newly interned value if its slot can be reused.
        //
        // Note that the ID is unique to this use of the interned slot, so it seems logical to use
        // `Revision::start()` here. However, it is possible that the ID we read is different from
        // the previous execution of this query if the previous slot has been reused. In that case,
        // the query has changed without a corresponding input changing. Using `current_revision`
        // for dependencies on interned values encodes the fact that interned IDs are not stable
        // across revisions.
        report_tracked_read_if_reusable::<C>(zalsa_local, index, current_revision, durability);

        zalsa.event(&|| {
            Event::new(EventKind::DidInternValue {
                key: index,
                revision: current_revision,
            })
        });

        id
    }

    /// Clears the memos of the slot that `exclusion` holds, which this ingredient made.
    ///
    /// The columns are those of this ingredient's own queries, and the guard is the claim on the slot.
    pub(crate) fn clear_memos<Db: Database>(
        &self,
        zalsa: &Zalsa<Db>,
        exclusion: &mut impl crate::table::SlotExclusion,
    ) {
        let id = exclusion.slot();
        let mut guard = zalsa.table().exclusive_guard(exclusion);
        self.columns
            .discard_slot(&mut guard, |ingredient_index, memo| {
                let executor = DatabaseKeyIndex::new(ingredient_index, id);

                zalsa.event(&|| Event::new(EventKind::DidDiscard { key: executor }));

                if let Some(header) = memo.header() {
                    header.remove_outputs(zalsa, executor);
                }
            });
    }

    /// Returns the database key index for an interned value with the given id.
    #[inline]
    pub fn database_key_index(&self, id: Id) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id)
    }

    /// Lookup the data for an interned value based on its ID.
    #[inline]
    pub fn data<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        id: Id,
    ) -> &'db C::Fields<'db> {
        self.fields_by_id(zalsa, id)
    }

    /// Lookup the fields from an interned struct.
    ///
    /// Note that this is not "leaking" since no dependency edge is required.
    #[inline]
    pub fn fields<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        s: C::Struct<'db>,
    ) -> &'db C::Fields<'db> {
        self.fields_by_id(zalsa, AsId::as_id(&s))
    }

    #[inline]
    pub fn fields_by_id<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        id: Id,
    ) -> &'z C::Fields<'z> {
        self.resolve(zalsa, id).fields()
    }

    /// The guard of the slot of `id`, which is validated in the current revision, so that it is not reused while its memos are borrowed.
    #[inline(always)]
    pub fn guard<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        id: Id,
    ) -> crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>> {
        let Some((value, guard)) = self.pages.get_guarded(id) else {
            self.pages.get_or_foreign(zalsa.table(), id);
            unreachable!("a handle that is no slot of its ingredient is reported by the table")
        };
        value.assert_validated(zalsa.current_revision());
        guard
    }

    /// As [`Self::guard`], for an id that this storage may not have made: nothing if it is not a slot of this ingredient.
    #[inline(always)]
    pub fn guard_if_of<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        id: Id,
    ) -> Option<crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>>> {
        let (value, guard) = self.pages.get_guarded(id)?;
        value.assert_validated(zalsa.current_revision());
        Some(guard)
    }

    /// Finds the slot of `id`, which is validated in the current revision, for what reads its fields.
    #[inline]
    pub fn resolve<'z, Db: Database>(&'z self, zalsa: &'z Zalsa<Db>, id: Id) -> Resolved<'z, C> {
        let value = self.pages.get_or_foreign(zalsa.table(), id);
        value.assert_validated(zalsa.current_revision());

        debug_assert_eq!(
            id,
            value.lru.id.load(),
            "Interned ID for `{}` refers to a reused slot",
            C::DEBUG_NAME,
        );

        Resolved::retained(value)
    }

    pub fn reset<Db: Database>(&mut self, zalsa_mut: &mut Zalsa<Db>) {
        _ = zalsa_mut;

        for shard in self.shards.iter_mut() {
            // We can clear the key maps now that we have cancelled all other handles.
            shard.get_mut().key_map.clear();
        }
    }

    /// Returns all data corresponding to the interned struct.
    pub fn entries<'db, Db: Database>(
        bound: crate::ingredient_cache::Bound<'db, Self, Db>,
    ) -> impl Iterator<Item = StructEntry<'db, C>> {
        bound
            .ingredient()
            .pages
            .iter()
            .filter_map(move |(_, value)| {
                let slot = ValidatedSlot::current(bound, value)?;
                Some(StructEntry {
                    key: bound.database_key_index(slot.id()),
                    slot,
                })
            })
    }
}

/// Creates the sharded storage outside of the generic [`IngredientImpl::new`] context.
///
/// Keeping this helper non-generic avoids monomorphizing the iterator machinery for every interned
/// struct configuration.
fn new_shards() -> Box<[CachePadded<Mutex<IngredientShard>>]> {
    let shard_count = (max_parallelism() * 4).next_power_of_two();
    (0..shard_count).map(|_| Default::default()).collect()
}

/// A stable pointer to an interned value of `C` allocated in the database table: the key of the key map, as the shard's lock hands it out.
#[repr(transparent)]
struct ValueKey<C: Configuration>(NonNull<Value<C>>);

impl<C: Configuration> Clone for ValueKey<C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for ValueKey<C> {}

impl<C: Configuration> ValueKey<C> {
    fn new(value: &Value<C>) -> Self {
        Self(NonNull::from(value))
    }

    /// # Safety
    ///
    /// The ingredient that has this key must still be alive, which keeps the table that it is in.
    unsafe fn value<'db>(&self) -> &'db Value<C> {
        // SAFETY: Guaranteed by the caller.
        unsafe { &*self.0.as_ptr() }
    }

    fn erased(self) -> RawKey {
        RawKey(self.0.cast())
    }
}

/// A key as the key map holds it: a pointer to a value, with no configuration, so that what is done to the table (growing, rehashing)
/// is made once and not for each configuration. It is made only by [`ValueKey::erased`] and read only by [`RawKey::of`], which are
/// generic, and a shard is reached only through [`Locked`], which is of one configuration: the shard of an ingredient holds the keys of
/// its own values and no others.
#[repr(transparent)]
#[derive(Clone, Copy)]
struct RawKey(NonNull<()>);

impl RawKey {
    fn of<C: Configuration>(self) -> ValueKey<C> {
        ValueKey(self.0.cast())
    }
}

// SAFETY: Values remain allocated until after the ingredient and its key map are dropped.
// Access to their mutable state is synchronized by the corresponding shard lock.
unsafe impl Send for RawKey {}
// SAFETY: See the `Send` implementation above.
unsafe impl Sync for RawKey {}

/// The map from the fields of a value to its key.
struct KeyMap(hashbrown::HashTable<RawKey>);

impl KeyMap {
    fn new() -> Self {
        Self(hashbrown::HashTable::new())
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn find<C: Configuration>(
        &self,
        hash: u64,
        mut eq: impl FnMut(&ValueKey<C>) -> bool,
    ) -> Option<ValueKey<C>> {
        self.0
            .find(hash, |found| eq(&found.of::<C>()))
            .map(|found| found.of::<C>())
    }

    /// Takes the key out, if it is there.
    fn remove<C: Configuration>(&mut self, hash: u64, key: ValueKey<C>) -> bool {
        match self.0.find_entry(hash, |found| found.0 == key.0.cast()) {
            Ok(entry) => {
                entry.remove();
                true
            }
            Err(_) => false,
        }
    }

    fn reserve<C: Configuration>(&mut self, hasher: &dyn Fn(&ValueKey<C>) -> u64) {
        reserve_erased(&mut self.0, &|found| hasher(&found.of::<C>()));
    }

    fn insert<C: Configuration>(
        &mut self,
        hash: u64,
        key: ValueKey<C>,
        hasher: &dyn Fn(&ValueKey<C>) -> u64,
    ) {
        insert_unique_erased(&mut self.0, hash, key.erased(), &|found| {
            hasher(&found.of::<C>())
        });
    }
}

/// Makes room for a key, with the growing and rehashing independent of `C`.
fn reserve_erased(table: &mut hashbrown::HashTable<RawKey>, hasher: &dyn Fn(&RawKey) -> u64) {
    table.reserve(1, hasher);
}

/// Inserts a key, with the growing and rehashing independent of `C`.
fn insert_unique_erased(
    table: &mut hashbrown::HashTable<RawKey>,
    hash: u64,
    key: RawKey,
    hasher: &dyn Fn(&RawKey) -> u64,
) {
    table.insert_unique(hash, key, hasher);
}

/// The index of a shard of an ingredient. Made only by `shard`, so it is below the number of shards.
#[derive(Clone, Copy)]
struct ShardIndex(usize);

impl ShardIndex {
    /// What is recorded in a value of the shard that it is in.
    fn as_u16(self) -> u16 {
        self.0 as u16
    }
}

/// The type of a brand: a lifetime that nothing else has, so that what is branded with it is of one lock and no
/// other.
type Brand<'g> = PhantomData<fn(&'g ()) -> &'g ()>;

/// A shard of an ingredient with its lock held, which is held until this is dropped.
///
/// A shard's lock protects the ids, the fields and the memos of the values in it, and the LRU list of those
/// of them that can be reused. This is that: the only way to any of them, and so the only place that
/// they are used on the assumption that the lock is held. A value is in the shard if it was found, made or
/// taken by this lock, which is what a [`Member`] says; each is branded with `'g`, which is a
/// different lifetime for each lock (see `with_shard`), so a `Member` of one lock cannot be used with
/// another.
struct Locked<'g, 'db, C: Configuration> {
    shard: &'g mut IngredientShard,
    ingredient: &'db IngredientImpl<C>,
    index: usize,
    brand: Brand<'g>,
}

/// The lock `'g` is held. The key map calls back while it rehashes, with the keys of this shard and no one else's, and that is all
/// that hashing a key needs.
#[derive(Clone, Copy)]
struct LockHeld<'g>(Brand<'g>);

impl LockHeld<'_> {
    /// Hashes the value by its fields, as the key map does.
    fn hash_key<C: Configuration>(self, ingredient: &IngredientImpl<C>, key: &ValueKey<C>) -> u64 {
        // SAFETY: The keys of the key map of a shard are values of this shard, which are good for as long as the ingredient is, and
        // the lock of the shard is held, which is what protects their fields.
        unsafe { ingredient.hasher.hash_one(&*key.value().fields.get()) }
    }
}

/// A value that is in the shard of the lock `'g`.
struct Member<'g, 'db, C: Configuration> {
    value: &'db Value<C>,
    brand: Brand<'g>,
}

impl<C: Configuration> Clone for Member<'_, '_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Member<'_, '_, C> {}

/// A value that is in the shard of the lock `'g`, and was the least recently used of those that can be
/// reused, and is stale: no one is using its fields or memos, and no one can until the lock is released.
struct Stale<'g, 'db, C: Configuration> {
    member: Member<'g, 'db, C>,
    old_id: Id,
    new_id: Id,
}

/// A stale value is held as its type says: no one is using its fields or memos, and no one can until the lock of its
/// shard is released (it was not interned in this revision, which `Locked::oldest_stale` has checked before it makes one).
impl<C: Configuration> crate::table::SlotExclusion for Stale<'_, '_, C> {
    fn slot(&self) -> Id {
        self.old_id
    }
}

impl<'g, 'db, C: Configuration> Locked<'g, 'db, C> {
    /// The index of the shard, as a value records it.
    fn index(&self) -> u16 {
        ShardIndex(self.index).as_u16()
    }

    /// The proof, for what is given to the key map to call back (it rehashes with it), that this lock is held.
    fn held(&self) -> LockHeld<'g> {
        LockHeld(PhantomData)
    }

    /// The value of the shard that has these fields.
    fn find<Key>(&self, hash: u64, key: &Key) -> Option<Member<'g, 'db, C>>
    where
        C::Fields<'db>: HashEqLike<Key>,
    {
        let found = self.shard.key_map.find(hash, |found: &ValueKey<C>| {
            let member = self.member_of(found);
            // SAFETY: The lock of the shard of `found` is held, since `self` is it, and the fields are read
            // here and not kept, at the lifetime that `from_internal_data` restores for the comparison.
            let fields = unsafe { &*member.value.fields.get() };
            HashEqLike::eq(IngredientImpl::<C>::from_internal_data(fields), key)
        })?;
        Some(self.member_of(&found))
    }

    /// The value that a key of the key map of this shard is of.
    fn member_of(&self, key: &ValueKey<C>) -> Member<'g, 'db, C> {
        // SAFETY: The keys of the key map of a shard are values of this shard, which are good for as long as the
        // ingredient is: they are put in it only through `keep_key`, for a value of the shard, and taken out
        // before the value is.
        let value = unsafe { key.value() };
        Member {
            value,
            brand: PhantomData,
        }
    }

    /// The fields of the value.
    fn fields_of(&self, member: &Member<'g, 'db, C>) -> &C::Fields<'static> {
        // SAFETY: The fields are protected by the lock of the shard of the value, which `self` is, and are
        // changed only through `replace_fields`, which takes `&mut self`.
        unsafe { &*member.value.fields.get() }
    }

    /// The id of the value.
    fn id(&self, member: &Member<'g, 'db, C>) -> Id {
        member.value.lru.id.load()
    }

    /// Hashes the fields of the value.
    fn hash_of(&self, member: &Member<'g, 'db, C>) -> u64 {
        self.ingredient.hasher.hash_one(self.fields_of(member))
    }

    /// Takes the value out of the LRU list, if it is in it: a value that can never be reused is not.
    fn unlink(&mut self, member: &Member<'g, 'db, C>) {
        if member.value.lru.link.is_linked() {
            // SAFETY: The value is in the shard of this lock, and its link is linked, so it is in this shard's list,
            // the only list that a value of the shard is in. The lock protects the list.
            unsafe {
                self.shard
                    .lru
                    .cursor_mut_from_ptr(&member.value.lru)
                    .remove()
            };
        }
    }

    /// Puts the value at the front of the LRU list.
    fn push_front(&mut self, member: &Member<'g, 'db, C>) {
        self.link_front(member.value);
    }

    /// Puts a value of the shard at the front of the LRU list.
    fn link_front(&mut self, value: &Value<C>) {
        // SAFETY: The entry was made from the value, which is good for as long as the ingredient is, which the
        // list is part of, and it is taken out of the list before the value is taken from the table. The lock
        // protects the list.
        unsafe {
            self.shard
                .lru
                .push_front(UnsafeRef::from_raw(LruEntry::ptr_from_value(value)))
        };
    }

    /// Moves the value to the front of the LRU list, if it is in it.
    fn bump(&mut self, member: &Member<'g, 'db, C>) {
        if member.value.lru.link.is_linked() {
            self.unlink(member);
            self.push_front(member);
        }
    }

    /// The least recently used value that can be reused and has not been read in the current revision, if any,
    /// with the id that it would have if it were. A value that cannot be given another id is taken out of the
    /// list.
    fn oldest_stale(
        &mut self,
        revision_queue: &RevisionQueue,
        current_revision: Revision,
    ) -> Option<Stale<'g, 'db, C>> {
        let mut cursor = self.shard.lru.back_mut();

        while let Some(entry) = cursor.as_cursor().clone_pointer() {
            let entry = UnsafeRef::into_raw(entry);

            // SAFETY: Every entry of the list was made from a value of the shard, which is good for as long as the
            // ingredient is.
            let entry_ref = unsafe { &*entry };
            let last_interned_at = entry_ref.last_interned_at.load();

            // The value must not have been read in the current revision to be collected
            // soundly, but we also do not want to collect values that have been read recently.
            //
            // Note that the list is sorted by LRU, so if the tail of the list is not stale, we
            // will not find any stale slots.
            if !revision_queue.is_stale(last_interned_at) {
                return None;
            }

            // We should never reuse a value that was accessed in the current revision.
            assert!(last_interned_at < current_revision);

            let old_id = entry_ref.id.load();

            // Increment the generation of the ID, as if we allocated a new slot.
            //
            // If the ID is at its maximum generation, we are forced to leak the slot.
            if let Some(new_id) = old_id.next_generation() {
                // SAFETY: The entry was made by `ptr_from_value` from a value of this ingredient
                // (`push_front`, `insert`), which is good for as long as it is.
                let value = unsafe { LruEntry::value_from_ptr::<C>(entry) };
                return Some(Stale {
                    member: Member {
                        value,
                        brand: PhantomData,
                    },
                    old_id,
                    new_id,
                });
            }

            // This slot can never be reused. Remove it and retry with the previous element.
            cursor.remove().unwrap();
            cursor = self.shard.lru.back_mut();
        }

        None
    }

    /// Makes room for a value in the key map, which does not call user code again until it is inserted.
    fn reserve(&mut self) {
        let (ingredient, held) = (self.ingredient, self.held());
        let hasher = move |key: &ValueKey<C>| held.hash_key(ingredient, key);
        self.shard.key_map.reserve(&hasher);
    }

    /// Clears the memos of a stale value, which no one is using.
    fn clear_memos<Db: Database>(&mut self, zalsa: &Zalsa<Db>, stale: &mut Stale<'g, 'db, C>) {
        self.ingredient.clear_memos(zalsa, stale);
    }

    /// Takes the key of a value out of the key map, where it is under the hash that its fields had.
    fn forget(&mut self, hash: u64, member: &Member<'g, 'db, C>) {
        let removed = self.shard.key_map.remove(hash, ValueKey::new(member.value));
        assert!(removed, "interned value in LRU so must be in key_map");
    }

    /// Puts the key of a value into the key map under this hash, which is the hash of its fields.
    fn remember(&mut self, hash: u64, member: &Member<'g, 'db, C>) {
        self.keep_key(hash, member.value);
    }

    /// Puts the key of a value of the shard into the key map.
    fn keep_key(&mut self, hash: u64, value: &Value<C>) {
        let (ingredient, held) = (self.ingredient, self.held());
        let hasher = move |key: &ValueKey<C>| held.hash_key(ingredient, key);
        self.shard
            .key_map
            .insert(hash, ValueKey::new(value), &hasher);
    }

    /// Replaces the fields of a stale value, and gives back the old.
    fn replace_fields(
        &mut self,
        stale: &Stale<'g, 'db, C>,
        fields: C::Fields<'static>,
    ) -> C::Fields<'static> {
        // SAFETY: A stale value has no references to its fields remaining, and no one can make one while this
        // lock is held, which they are protected by.
        unsafe { std::mem::replace(&mut *stale.member.value.fields.get(), fields) }
    }

    /// Gives a stale value the id that it is to have now.
    fn set_id(&mut self, stale: &Stale<'g, 'db, C>) {
        stale.member.value.lru.id.store(stale.new_id);
    }

    /// Puts a newly allocated value into the key map, and into the LRU list if it can be reused.
    ///
    /// The value must be the one made for this shard, which it says.
    fn insert(&mut self, hash: u64, value: &Value<C>) {
        assert_eq!(
            usize::from(value.shard),
            self.index,
            "a value is put in the shard that it was made for"
        );
        if is_reusable::<C>(value.durability.load()) {
            self.link_front(value);
        }
        self.keep_key(hash, value);
    }
}

/// An interned struct entry.
pub struct StructEntry<'db, C>
where
    C: Configuration,
{
    #[cfg_attr(not(feature = "salsa_unstable"), allow(dead_code))]
    slot: ValidatedSlot<'db, C>,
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

    /// Returns the interned struct.
    pub fn as_struct(&self) -> C::Struct<'_> {
        FromId::from_id(self.key.key_index())
    }

    #[cfg(feature = "salsa_unstable")]
    pub fn value(&self) -> &'db Value<C> {
        self.slot.value()
    }

    /// Borrow the fields of this entry's retained generation.
    #[cfg(feature = "salsa_unstable")]
    pub fn fields(&self) -> &'db C::Fields<'db> {
        self.slot.fields()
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

impl<C, Db: Database> Ingredient<Db> for IngredientImpl<C>
where
    C: Configuration,
{
    fn entry_keys(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>) -> Vec<DatabaseKeyIndex> {
        Self::entries(crate::ingredient_cache::Bound::of_own(zalsa, self))
            .map(|entry| entry.key())
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        self.collect_edges(reader, edge, serialized_edges, flattener);
        true
    }

    fn flatten_cycle_head_dependencies(
        &self,
        zalsa: &Zalsa<Db>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        self.flatten_cycle_head(zalsa, id, flattened_input_outputs, seen);
        true
    }

    #[cfg(feature = "persistence")]
    fn inspect_ids(&self, inspection: crate::zalsa::IngredientInspection<'_, Db>) -> Vec<Id> {
        Value::<C>::inspected(&self.pages, &inspection)
            .map(|(id, _)| id)
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn trace_values(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
        tracer: &mut dyn crate::Tracer,
    ) {
        // Only initialized slots, whose fields the inspection keeps from being reused.
        for (id, value) in Value::<C>::inspected(&self.pages, &inspection) {
            C::trace_fields(value.fields(), tracer);
            // The memos of queries that are asked of this value are in its slot: found here, once, and not by each query.
            self.columns.trace_slot(
                &crate::table::Table::inspected_guard(&inspection, id),
                tracer,
            );
        }
    }

    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(&self, _slots: crate::zalsa::SlotsStable<'_>, id: Id) -> bool {
        let Some(value) = self.pages.get(id) else {
            return false;
        };
        value.lru.id.load() == id
    }

    /// An interned value that is never reused is what it was for as long as the state is; the slot of one that may be reused is told by what it holds, which is what
    /// it was read for (the arguments of a query among them).
    #[cfg(feature = "persistence")]
    fn fingerprint(&self, db: &Db, input: Id) -> Option<u64> {
        if !C::PERSIST {
            return None;
        }
        let slot = ValidatedSlot::new(crate::ingredient_cache::Bound::of_own(db, self), input)?;
        if C::REVISIONS == IMMORTAL {
            return Some(0);
        }
        crate::variants::of_serialized(|serializer| C::serialize(slot.fields(), serializer))
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn maybe_changed_after(&self, db: &Db, input: Id, _revision: Revision) -> VerifyResult {
        Self::validate_interned_key(crate::ingredient_cache::Bound::of_own(db, self), input)
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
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

    /// Returns memory usage information about any interned values.
    #[cfg(all(not(shuttle), feature = "salsa_unstable"))]
    fn memory_usage(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        let memory_usage = self
            .pages
            .iter()
            .map(|(id, value)| value.memory_usage(inspection, id.erase()))
            .collect();

        Some(memory_usage)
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
        C::PERSIST && self.pages.iter().next().is_some()
    }

    #[cfg(feature = "persistence")]
    fn serialize<'db>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, Db>,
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
        zalsa: crate::zalsa::Decoding<'_>,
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
    #[cfg(feature = "persistence")]
    fn validate_interned(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
        id: Id,
    ) -> bool {
        Self::validate_interned_key(crate::ingredient_cache::Bound::of_own(inspection, self), id)
            .is_unchanged()
    }
    fn answers_without_a_revision(&self) -> bool {
        true
    }
}

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    fn collect_edges<Db: Database>(
        &self,
        _reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) {
        if C::PERSIST && C::REVISIONS != IMMORTAL {
            // If the interned struct is being persisted, it may be reachable through transitive queries.
            // Additionally, interned struct dependencies are impure in that garbage collection can
            // invalidate a dependency without a base input necessarily being updated. Thus, we must
            // preserve the transitive dependency on the interned struct, if garbage collection is
            // enabled.
            serialized_edges.insert(edge);
        }

        // Otherwise, the dependency is covered by the base inputs.
    }

    fn flatten_cycle_head<Db: Database>(
        &self,
        _zalsa: &Zalsa<Db>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
        flattened_input_outputs.insert(QueryEdge::input(self.database_key_index(id)));
    }
}

#[cfg(feature = "persistence")]
impl<C, Db: Database> crate::ingredient::PersistIngredient<Db> for IngredientImpl<C>
where
    C: Configuration,
{
    fn shared_memo_ids(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>) -> Vec<Id> {
        Self::entries(crate::ingredient_cache::Bound::of_own(zalsa, self))
            .map(|entry| entry.key.key_index())
            .collect()
    }
    /// Validate the immutable identity independently of any value codec.
    fn key_is_there(&self, zalsa: crate::ingredient::OwnZalsa<'_, Db>, input: Id) -> bool {
        Self::validate_interned_key(crate::ingredient_cache::Bound::of_own(zalsa, self), input)
            .is_unchanged()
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
}

impl<C> std::fmt::Debug for IngredientImpl<C>
where
    C: Configuration,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("index", &self.ingredient_index)
            .finish()
    }
}

// SAFETY: `Value<C>` is our private type branded over the unique configuration `C`.
impl<C> Slot for Value<C>
where
    C: Configuration,
{
    fn id_struct_type_id() -> std::any::TypeId {
        std::any::TypeId::of::<C::Struct<'static>>()
    }
}

impl<C> Value<C>
where
    C: Configuration,
{
    /// Assert that this slot cannot be reused while its fields or memos are borrowed.
    #[inline]
    fn assert_validated(&self, current_revision: Revision) {
        // Either acquire load independently establishes that initialization and memo cleanup
        // finished: a current revision prevents reuse until the next revision, and a
        // non-reusable durability prevents reuse permanently. No atomic snapshot is needed.
        if C::REVISIONS != IMMORTAL
            && self.lru.last_interned_at.load() < current_revision
            && is_reusable::<C>(self.durability.load())
        {
            panic_unvalidated(C::DEBUG_NAME);
        }
    }
}

#[cold]
#[track_caller]
fn panic_unvalidated(name: &'static str) -> ! {
    panic!(
        "Data for reusable `{name}` was not interned in the latest revision for its durability."
    );
}

/// Keep track of revisions in which interned values were read, to determine staleness.
///
/// An interned value is considered stale if it has not been read in the past `REVS`
/// revisions. However, we only consider revisions in which interned values were actually
/// read, as revisions may be created in bursts.
struct RevisionQueue {
    lock: Mutex<()>,
    /// Recent revisions, stored inline for the default configuration.
    revisions: SmallVec<[AtomicRevision; DEFAULT_REVISIONS]>,
}

// `#[salsa::interned(revisions = usize::MAX)]` disables garbage collection.
const IMMORTAL: NonZeroUsize = NonZeroUsize::MAX;

impl RevisionQueue {
    fn new(capacity: NonZeroUsize) -> Self {
        let revisions = if capacity == IMMORTAL {
            SmallVec::new()
        } else {
            (0..capacity.get())
                .map(|_| AtomicRevision::start())
                .collect()
        };

        Self {
            lock: Mutex::new(()),
            revisions,
        }
    }

    /// Record the given revision as active.
    #[inline]
    fn record(&self, revision: Revision) {
        debug_assert!(
            !self.revisions.is_empty(),
            "cannot record revisions when interned garbage collection is disabled"
        );

        // Fast-path: We already recorded this revision.
        if self.revisions[0].load() >= revision {
            return;
        }

        self.record_cold(revision);
    }

    #[cold]
    fn record_cold(&self, revision: Revision) {
        let _lock = self.lock.lock();

        // Another thread may have recorded this revision while we waited for the lock.
        if self.revisions[0].load() >= revision {
            return;
        }

        // Otherwise, update the queue, maintaining sorted order.
        //
        // Note that this should only happen once per revision.
        for i in (1..self.revisions.len()).rev() {
            self.revisions[i].store(self.revisions[i - 1].load());
        }

        self.revisions[0].store(revision);
    }

    /// Returns `true` if the given revision is old enough to be considered stale.
    #[inline]
    fn is_stale(&self, revision: Revision) -> bool {
        let Some(oldest) = self.revisions.last() else {
            return false;
        };
        let oldest = oldest.load();

        // If we have not recorded `REVS` revisions yet, nothing can be stale.
        if oldest == Revision::start() {
            return false;
        }

        revision < oldest
    }

    /// Returns `true` if the configured number of revisions have been recorded as active,
    /// i.e. enough data has been recorded to start garbage collection.
    #[inline]
    fn is_primed(&self) -> bool {
        self.revisions
            .last()
            .is_some_and(|oldest| oldest.load() > Revision::start())
    }
}

/// A trait for types that hash and compare like `O`.
pub trait HashEqLike<O> {
    fn eq(&self, data: &O) -> bool;
}

/// The `Lookup` trait is a more flexible variant on [`std::borrow::Borrow`]
/// and [`std::borrow::ToOwned`].
///
/// It is implemented by "some type that can be used as the lookup key for `O`".
/// This means that `self` can be hashed and compared for equality with values
/// of type `O` without actually creating an owned value. It `self` needs to be interned,
/// it can be converted into an equivalent value of type `O`.
///
/// The canonical example is `&str: Lookup<String>`. However, this example
/// alone can be handled by [`std::borrow::Borrow`][]. In our case, we may have
/// multiple keys accumulated into a struct, like `ViewStruct: Lookup<(K1, ...)>`,
/// where `struct ViewStruct<L1: Lookup<K1>...>(K1...)`. The `Borrow` trait
/// requires that `&(K1...)` be convertible to `&ViewStruct` which just isn't
/// possible. `Lookup` instead offers direct `hash` and `eq` methods.
pub trait Lookup<O> {
    fn into_owned(self) -> O;
}

impl<T> Lookup<T> for T {
    fn into_owned(self) -> T {
        self
    }
}

impl<T> HashEqLike<T> for T
where
    T: Hash + Eq,
{
    fn eq(&self, data: &T) -> bool {
        self == data
    }
}

impl<T> HashEqLike<T> for &T
where
    T: Hash + Eq,
{
    fn eq(&self, data: &T) -> bool {
        **self == *data
    }
}

impl<T> HashEqLike<&T> for T
where
    T: Hash + Eq,
{
    fn eq(&self, data: &&T) -> bool {
        *self == **data
    }
}

impl<T> Lookup<T> for &T
where
    T: Clone,
{
    fn into_owned(self) -> T {
        Clone::clone(self)
    }
}

impl<'a, T> HashEqLike<&'a T> for Box<T>
where
    T: ?Sized + Hash + Eq,
    Box<T>: From<&'a T>,
{
    fn eq(&self, data: &&T) -> bool {
        **self == **data
    }
}

impl<'a, T> Lookup<Box<T>> for &'a T
where
    T: ?Sized + Hash + Eq,
    Box<T>: From<&'a T>,
{
    fn into_owned(self) -> Box<T> {
        Box::from(self)
    }
}

impl<'a, T> HashEqLike<&'a T> for Arc<T>
where
    T: ?Sized + Hash + Eq,
    Arc<T>: From<&'a T>,
{
    fn eq(&self, data: &&T) -> bool {
        **self == **data
    }
}

impl<'a, T> Lookup<Arc<T>> for &'a T
where
    T: ?Sized + Hash + Eq,
    Arc<T>: From<&'a T>,
{
    fn into_owned(self) -> Arc<T> {
        Arc::from(self)
    }
}

#[cfg(feature = "triomphe")]
impl<'a, T> HashEqLike<&'a T> for triomphe::Arc<T>
where
    T: ?Sized + Hash + Eq,
    triomphe::Arc<T>: From<&'a T>,
{
    fn eq(&self, data: &&T) -> bool {
        **self == **data
    }
}

#[cfg(feature = "triomphe")]
impl<'a, T> Lookup<triomphe::Arc<T>> for &'a T
where
    T: ?Sized + Hash + Eq,
    triomphe::Arc<T>: From<&'a T>,
{
    fn into_owned(self) -> triomphe::Arc<T> {
        triomphe::Arc::from(self)
    }
}

impl Lookup<String> for &str {
    fn into_owned(self) -> String {
        self.to_owned()
    }
}

#[cfg(feature = "compact_str")]
impl Lookup<compact_str::CompactString> for &str {
    fn into_owned(self) -> compact_str::CompactString {
        compact_str::CompactString::new(self)
    }
}

#[cfg(feature = "compact_str")]
impl HashEqLike<&str> for compact_str::CompactString {
    fn eq(&self, data: &&str) -> bool {
        self == *data
    }
}

#[cfg(feature = "compact_str")]
impl HashEqLike<Cow<'_, str>> for compact_str::CompactString {
    fn eq(&self, data: &Cow<'_, str>) -> bool {
        self.as_str() == data.as_ref()
    }
}

#[cfg(feature = "compact_str")]
impl Lookup<compact_str::CompactString> for Cow<'_, str> {
    fn into_owned(self) -> compact_str::CompactString {
        compact_str::CompactString::new(Cow::into_owned(self))
    }
}

impl HashEqLike<&str> for String {
    fn eq(&self, data: &&str) -> bool {
        self == *data
    }
}

impl<A, T: Hash + Eq + PartialEq<A>> HashEqLike<&[A]> for Vec<T> {
    fn eq(&self, data: &&[A]) -> bool {
        self.len() == data.len() && data.iter().enumerate().all(|(i, a)| &self[i] == a)
    }
}

impl<A: Hash + Eq + PartialEq<T> + Clone + Lookup<T>, T> Lookup<Vec<T>> for &[A] {
    fn into_owned(self) -> Vec<T> {
        self.iter().map(|a| Lookup::into_owned(a.clone())).collect()
    }
}

impl<const N: usize, A, T: Hash + Eq + PartialEq<A>> HashEqLike<[A; N]> for Vec<T> {
    fn eq(&self, data: &[A; N]) -> bool {
        self.len() == data.len() && data.iter().enumerate().all(|(i, a)| &self[i] == a)
    }
}

impl<const N: usize, A: Hash + Eq + PartialEq<T> + Clone + Lookup<T>, T> Lookup<Vec<T>> for [A; N] {
    fn into_owned(self) -> Vec<T> {
        self.into_iter()
            .map(|a| Lookup::into_owned(a.clone()))
            .collect()
    }
}

impl HashEqLike<&Path> for PathBuf {
    fn eq(&self, data: &&Path) -> bool {
        self == data
    }
}

impl Lookup<PathBuf> for &Path {
    fn into_owned(self) -> PathBuf {
        self.to_owned()
    }
}

impl<T: Hash + Eq + Clone> HashEqLike<Cow<'_, T>> for T {
    fn eq(&self, data: &Cow<'_, T>) -> bool {
        self == data.as_ref()
    }
}

impl<T: Clone> Lookup<T> for Cow<'_, T> {
    fn into_owned(self) -> T {
        Cow::into_owned(self)
    }
}

impl HashEqLike<Cow<'_, str>> for String {
    fn eq(&self, data: &Cow<'_, str>) -> bool {
        self.as_str() == data.as_ref()
    }
}

impl Lookup<String> for Cow<'_, str> {
    fn into_owned(self) -> String {
        Cow::into_owned(self)
    }
}

impl HashEqLike<Cow<'_, Path>> for PathBuf {
    fn eq(&self, data: &Cow<'_, Path>) -> bool {
        self.as_path() == data.as_ref()
    }
}

impl Lookup<PathBuf> for Cow<'_, Path> {
    fn into_owned(self) -> PathBuf {
        Cow::into_owned(self)
    }
}

impl<T: Hash + Eq + Clone> HashEqLike<Cow<'_, [T]>> for Box<[T]> {
    fn eq(&self, data: &Cow<'_, [T]>) -> bool {
        self.as_ref() == data.as_ref()
    }
}

impl<T: Clone> Lookup<Box<[T]>> for Cow<'_, [T]> {
    fn into_owned(self) -> Box<[T]> {
        Cow::into_owned(self).into_boxed_slice()
    }
}

impl<T: Hash + Eq + Clone> HashEqLike<Cow<'_, [T]>> for Vec<T> {
    fn eq(&self, data: &Cow<'_, [T]>) -> bool {
        self.as_slice() == data.as_ref()
    }
}

impl<T: Clone> Lookup<Vec<T>> for Cow<'_, [T]> {
    fn into_owned(self) -> Vec<T> {
        Cow::into_owned(self)
    }
}

#[cfg(feature = "persistence")]
mod persistence {
    use crate::Database;
    use std::cell::UnsafeCell;
    use std::fmt;
    use std::hash::BuildHasher;

    use intrusive_collections::LinkedListLink;
    use serde::ser::{SerializeMap, SerializeStruct};
    use serde::{Deserialize, de};

    use super::{AtomicDurability, AtomicRevision, Configuration, IngredientImpl, LruEntry, Value};
    use crate::{Durability, Revision};

    pub(super) struct SerializeIngredient<'db, C, Db: Database>
    where
        C: Configuration,
    {
        pub inspection: crate::zalsa::IngredientInspection<'db, Db>,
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
                ingredient,
            } = *self;
            let zalsa = inspection.storage();

            // Every slot is written, in the order they were allocated, so that restoring gives each the id it had. The key is text, as a memo's is, so that the tool
            // that cuts the entries into chunks can say which are which.
            let slots: Vec<(String, Inspected<'_, C>)> =
                Value::<C>::inspected(&ingredient.pages, &inspection)
                    .map(|(id, value)| (id.as_bits().to_string(), value))
                    .collect();

            // The chunks of the last state, where the tool said how it cut this ingredient: a run of slots that is one of them, none of which changed since, is not
            // encoded again.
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
            let unchanged = |value: &Inspected<'_, C>| {
                !value.changed.load(std::sync::atomic::Ordering::Acquire)
            };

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
                    value,
                    serde::ser::Error::custom,
                )?;
                at += 1;
            }
            crate::tracing::diag!(DEBUG, target: "salsa::persistence",
                ingredient = C::DEBUG_NAME,
                slots = slots.len(),
                planned_chunks = plan.as_ref().map_or(0, |plan| plan.len()),
                reused_chunks,
                reused_slots,
                "interned values saved, where the chunks of the last state that nothing changed in are linked"
            );

            map.end()
        }
    }

    use super::Inspected;

    impl<C> serde::Serialize for Inspected<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let mut value = serializer.serialize_struct("Value,", 3)?;

            let Value {
                fields,
                lru,
                durability,
                shard: _,
                changed: _,
            } = self.0;
            let LruEntry {
                link: _,
                id: _,
                last_interned_at,
            } = lru;

            // SAFETY: An `Inspected` is made with an inspection, which holds the storage's exclusive guard:
            // nothing writes the fields while this is saved.
            let fields = unsafe { &*fields.get() };

            let durability = durability.load();
            let last_interned_at = last_interned_at.load();

            value.serialize_field("durability", &durability)?;
            // When the slot was last used says nothing a dependency is compared with: written as the same for every save.
            value.serialize_field(
                "last_interned_at",
                &crate::stamps::stamp(last_interned_at.as_usize()),
            )?;
            value.serialize_field("fields", &SerializeFields::<C>(fields))?;

            value.end()
        }
    }

    struct SerializeFields<'db, C: Configuration>(&'db C::Fields<'static>);

    impl<C> serde::Serialize for SerializeFields<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            C::serialize(IngredientImpl::<C>::from_internal_data(self.0), serializer)
        }
    }

    pub struct DeserializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub zalsa: crate::zalsa::Decoding<'db>,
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
                mut zalsa,
                ingredient,
                blobs,
            } = self;

            while let Some(id) = access.next_key::<String>()? {
                let value: DeserializeValue<C> = crate::blob::next_value(&mut access, blobs)?;
                let id = crate::restore::restored_id::<M::Error>(
                    id.parse::<u64>().map_err(de::Error::custom)?,
                )?;
                // Determine the value shard.
                let hash = ingredient.hasher.hash_one(&value.fields.0);
                let shard_index = ingredient.shard(hash);

                let value = Value::<C> {
                    shard: shard_index.as_u16(),
                    lru: LruEntry {
                        link: LinkedListLink::new(),
                        id: crate::id::AtomicId::new(id),
                        // A value that never expires stays so; any other was interned as of the
                        // save, in a state saved with canonical stamps.
                        last_interned_at: AtomicRevision::new(
                            match crate::stamps::restored_current() {
                                Some(current) if value.last_interned_at != Revision::max() => {
                                    current
                                }
                                _ => value.last_interned_at,
                            },
                        ),
                    },
                    fields: UnsafeCell::new(value.fields.0),
                    durability: AtomicDurability::new(value.durability),
                    changed: std::sync::atomic::AtomicBool::new(false),
                };

                // Initialize the slot, in the page that the saved state made for it.
                let (allocated_id, value) = zalsa
                    .table_mut()
                    .allocate_restored_owned(
                        &ingredient.pages,
                        ingredient.ingredient_index,
                        id,
                        value,
                    )
                    .map_err(|error| crate::restore::allocation_error::<M::Error>(id, error))?;

                if allocated_id.index() != id.index() {
                    return Err(crate::restore::out_of_order_slot(id, allocated_id.erase()));
                }

                // Insert the newly allocated value into our ingredient.
                (*ingredient).with_shard(shard_index, |mut locked| locked.insert(hash, value));
            }

            Ok(())
        }
    }

    #[derive(Deserialize)]
    #[serde(rename = "Value")]
    pub struct DeserializeValue<C: Configuration> {
        durability: Durability,
        last_interned_at: Revision,
        #[serde(bound = "C: Configuration")]
        fields: DeserializeFields<C>,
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
            // The fields of an interned value are held by its slot, which the walk of the database says.
            let _decoding = crate::restoring::Decoding::of_a_value_the_walk_keeps();
            C::deserialize(deserializer)
                .map(DeserializeFields)
                .map_err(de::Error::custom)
        }
    }
}

#[cfg(all(not(shuttle), target_pointer_width = "64"))]
mod _static_assertions {
    use std::mem;

    use super::LruEntry;
    use super::{Configuration, Value};
    use crate::{Id, plumbing};

    const _: [(); mem::size_of::<LruEntry>()] = [(); mem::size_of::<[usize; 4]>()];

    const _: [(); mem::size_of::<Value<DummyConfiguration>>()] = [(); mem::size_of::<[usize; 5]>()];

    struct DummyConfiguration;

    impl Configuration for DummyConfiguration {
        const LOCATION: crate::ingredient::Location =
            crate::ingredient::Location { file: "", line: 0 };
        const DEBUG_NAME: &'static str = "";
        const PERSIST: bool = false;

        type Fields<'db> = [u8; 1];

        fn fields_erasure() -> crate::erasure::Erasure<crate::erasure::InternedFieldsOf<Self>> {
            crate::erasure::Erasure::lifetime_free()
        }

        fn trace_fields<'db>(_: &Self::Fields<'db>, _: &mut dyn crate::Tracer) {}
        type Struct<'db> = Id;

        fn serialize<S>(_: &Self::Fields<'_>, _: S) -> Result<S::Ok, S::Error>
        where
            S: plumbing::serde::Serializer,
        {
            unimplemented!()
        }

        fn deserialize<'de, D>(_: D) -> Result<Self::Fields<'static>, D::Error>
        where
            D: plumbing::serde::Deserializer<'de>,
        {
            unimplemented!()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestConfiguration;

    impl Configuration for TestConfiguration {
        const LOCATION: crate::ingredient::Location = crate::ingredient::Location {
            file: file!(),
            line: line!(),
        };
        const DEBUG_NAME: &'static str = "TestConfiguration";
        const PERSIST: bool = false;
        const REVISIONS: NonZeroUsize = NonZeroUsize::new(2).unwrap();

        type Fields<'db> = ();
        type Struct<'db> = Id;

        fn fields_erasure() -> crate::erasure::Erasure<crate::erasure::InternedFieldsOf<Self>> {
            crate::erasure::Erasure::lifetime_free()
        }

        fn trace_fields<'db>(_: &Self::Fields<'db>, _: &mut dyn crate::Tracer) {}

        fn serialize<S>(_value: &Self::Fields<'_>, _serializer: S) -> Result<S::Ok, S::Error>
        where
            S: plumbing::serde::Serializer,
        {
            unimplemented!()
        }

        fn deserialize<'de, D>(_deserializer: D) -> Result<Self::Fields<'static>, D::Error>
        where
            D: plumbing::serde::Deserializer<'de>,
        {
            unimplemented!()
        }
    }

    #[test]
    fn revision_queue_records_each_revision_once() {
        crate::in_execution(|| {
            let queue = RevisionQueue::new(TestConfiguration::REVISIONS);
            let revision = Revision::start().next();

            // Simulate two threads that both passed the fast-path check before taking the lock.
            queue.record_cold(revision);
            queue.record_cold(revision);

            assert_eq!(queue.revisions[0].load(), revision);
            assert_eq!(queue.revisions[1].load(), Revision::start());
        });
    }
}
