use crate::Database;
use std::borrow::Cow;
use std::cell::UnsafeCell;
use std::fmt;
use std::hash::{BuildHasher, Hash};
use std::marker::PhantomData;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use crossbeam_utils::CachePadded;
use rustc_hash::FxBuildHasher;
use smallvec::SmallVec;

use crate::durability::{AtomicDurability, Durability};
use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::id::AsId;
use crate::ingredient::Ingredient;
use crate::plumbing::{self, Jar};
use crate::revision::AtomicRevision;
use crate::sync::{Arc, Mutex, max_parallelism};
use crate::table::Slot;
use crate::table::column::StructColumns;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Event, EventKind, Id, Revision};

mod lru;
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
pub trait Configuration: Sized + 'static {
    const LOCATION: crate::ingredient::Location;
    const DEBUG_NAME: &'static str;

    /// Whether this struct should be persisted with the database.
    const PERSIST: bool;

    // The minimum number of revisions that must pass before a stale value is garbage collected.
    const REVISIONS: NonZeroUsize = NonZeroUsize::new(DEFAULT_REVISIONS).unwrap();

    /// The fields of the struct being interned.
    type Fields: InternedData + 'static;

    /// The end user struct
    type Struct<'db>: Copy
        + crate::id::FromMinted<Kind = crate::table::column::One<Value<Self>>>
        + crate::id::Tagged<Kind = crate::table::column::One<Value<Self>>>
        + AsId;

    /// Returns the size of any heap allocations in the output value, in bytes.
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

/// Gives back the pins that the fields of a value hold, where the value is dropped from a slot that is reused. Written by the macro: for a
/// struct with no field that is a [`Pinned`](crate::Pinned) it is for every database and does nothing; for one with, it is for the
/// databases of the identity that the `Pinned` fields name, which the `where` clause says.
///
/// It is for the configuration `C` itself (`C: ReleasesPins<Db, C>`) and is not a subtrait of `Configuration`: a bound that has the
/// configuration of a struct with type parameters as a supertrait hides the impl of `Configuration` the struct's own associated types
/// come from.
pub trait ReleasesPins<Db: Database, C: Configuration> {
    fn release_pins(fields: &C::Fields, zalsa: &Zalsa<Db>);
}

/// What the fields of an interned struct are. Not `Clone`: a [`Pinned`](crate::Pinned) field is not, which is what makes the pin it
/// holds the one that is given back where the value that holds it is dropped.
pub trait InternedData: Sized + Eq + Hash + Sync + Send {}
impl<T: Eq + Hash + Sync + Send> InternedData for T {}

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

    /// The slots that the pinned links in the values restored into this ingredient name, until everything is restored and they take their pins.
    #[cfg(feature = "persistence")]
    restored_pins: Mutex<Vec<Id>>,

    _marker: PhantomData<fn() -> C>,
}

struct IngredientShard {
    /// Maps from data to the existing interned value for that data.
    ///
    /// It holds the slot and the hash of each value, and the values are found through the ingredient's pages.
    key_map: KeyMap,

    /// The ends of the list of values that can be reused, least recently used at the back: the links are in the values.
    lru: lru::Ends,
}

impl Default for IngredientShard {
    fn default() -> Self {
        Self {
            lru: lru::Ends::empty(),
            key_map: KeyMap::new(),
        }
    }
}

// SAFETY: `shard` is immutable. IDs are protected by the shard lock.
// Revision and durability are atomic and only published after the fields are ready.
// `fields` is mutated only while holding that lock after stale-slot reuse guarantees no references
// remain, and is read only while holding the lock or after `assert_validated` prevents reuse.
unsafe impl<C: Configuration> Sync for Value<C> {}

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

    /// Takes a pin on the slot: it is retained for `'db`, so the scan for a stale slot is not choosing it, and it is not reused until the
    /// pin is given back. A count at the most stays: the slot is leaked, not reused.
    #[inline]
    pub fn pin(self) {
        let _ = self.0.pins.try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |pins| (pins != u8::MAX).then(|| pins + 1),
        );
    }

    /// The slot.
    #[cfg(any(feature = "salsa_unstable", all(test, feature = "persistence")))]
    pub(super) fn value(self) -> &'db Value<C> {
        self.0
    }

    /// The fields of the value.
    #[inline(always)]
    pub fn fields(self) -> &'db C::Fields {
        // SAFETY: Reusable interned values are only exposed if they have been validated
        // in the current revision, which `resolve`, the only maker of a `Resolved`, does, so that
        // they are not reused while being accessed. Non-reusable values are never reused.
        unsafe { &*self.0.fields.get() }
    }
}

/// Struct storing the interned fields.
///
/// `lru` is first, and the order of the fields is kept by `repr(C)`: a field that is out of place costs every value of every
/// configuration padding (an earlier order cost 24 bytes each), which `SIZE_IS_PACKED` checks.
#[repr(C)]
pub struct Value<C>
where
    C: Configuration,
{
    /// The state used by the LRU scan.
    lru: LruEntry<crate::table::column::One<Value<C>>>,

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

    /// How many values hold a [`Pinned`](crate::Pinned) link to this slot. A slot that is pinned is not reused: it is taken for retained
    /// where the revision does not say so, and the scan for a stale slot passes it over. A pin is taken by one that holds proof that the slot
    /// is retained at that moment (so the scan is not choosing it), and released where the value that holds it is dropped. A count that
    /// reaches the most is never released, which leaks the slot rather than reusing it.
    pins: std::sync::atomic::AtomicU8,

    /// The interned fields for this value.
    ///
    /// These are valid for read-only access as long as the lock is held
    /// or the value has been validated in the current revision.
    fields: UnsafeCell<C::Fields>,
}

/// The state of a value in the LRU list.
struct LruEntry<K = crate::id::Erased> {
    /// The neighbours towards the front and the back of the list, or `Unlinked` for both when the value is not in it. Accessed
    /// only while holding the owning shard lock.
    prev: lru::AtomicLink,
    next: lru::AtomicLink,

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
    id: crate::id::AtomicId<K>,

    /// The revision the value was most recently interned in. Writers hold the shard lock
    /// and release-publish this only after the fields and memos are ready to read.
    last_interned_at: AtomicRevision,
}

impl<C: Configuration> Value<C> {
    /// The value is the entry, the small fields in the eight bytes after it, and the fields.
    const SIZE_IS_PACKED: () = {
        let align = if std::mem::align_of::<C::Fields>() > 8 {
            std::mem::align_of::<C::Fields>()
        } else {
            8
        };
        let head = (std::mem::size_of::<LruEntry>() + 8).next_multiple_of(align);
        // Shuttle's atomics are larger than the ones salsa runs with, so the size says nothing there.
        assert!(
            cfg!(shuttle)
                || std::mem::size_of::<Self>()
                    <= head + std::mem::size_of::<C::Fields>().next_multiple_of(align)
        );
    };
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
fn report_tracked_read_if_reusable<
    C: Configuration,
    Db: Database,
    W: crate::zalsa_local::Walks,
    T: crate::zalsa_local::Top<Db>,
>(
    zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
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
        pages.iter().map(|(_, value)| {
            (
                value.lru.id.load().erase(),
                Inspected::of(value, inspection),
            )
        })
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
            size_of_metadata: std::mem::size_of::<Self>() - std::mem::size_of::<C::Fields>(),
            size_of_fields: std::mem::size_of::<C::Fields>(),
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
    #[cfg(all(not(shuttle), feature = "salsa_unstable"))]
    pub(crate) fn internal_fields(&self) -> &'a C::Fields {
        // SAFETY: As above: an `Inspected` is made only with an inspection.
        unsafe { &*self.0.fields.get() }
    }

    /// The fields.
    #[cfg(all(not(shuttle), feature = "salsa_unstable"))]
    pub(crate) fn fields(&self) -> &'a C::Fields {
        self.internal_fields()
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
            #[cfg(feature = "persistence")]
            restored_pins: Mutex::new(Vec::new()),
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
        // A `ShardIndex` is made only by `shard`, below the number of shards, so the bounds check that this is does not fail.
        let mut guard = self.shards[shard.0].lock();
        f(Locked {
            shard: &mut guard,
            ingredient: self,
            index: shard.0,
            brand: PhantomData,
        })
    }

    /// Intern data to a unique reference.
    ///
    /// If `key` is already interned, returns the existing [`Id`] for the interned data.
    pub fn intern_id<
        'db,
        Key,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        key: Key,
    ) -> Id<crate::table::column::One<Value<C>>>
    where
        C: ReleasesPins<Db, C>,
        Key: Hash,
        // We'd want the following predicate, but this currently implies `'static` due to a rustc
        // bug
        // for<'db> C::Data<'db>: HashEqLike<Key>,
        // so instead we go with this and transmute the lifetime in the `eq` closure
        C::Fields: HashEqLike<Key>,
        Key: Lookup<C::Fields>,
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
                let index = self.database_key_index(id.erase());

                // Validate the value in this revision to avoid reuse.
                if value.lru.last_interned_at.load() < current_revision {
                    value.lru.last_interned_at.store(current_revision);

                    zalsa.event(|| {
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
                report_tracked_read_if_reusable::<C, Db, _, _>(
                    zalsa_local,
                    index,
                    current_revision,
                    durability,
                );

                return id;
            }

            // Fill up the table for the first few revisions without attempting garbage collection. Once it is full, reusing a stale slot is
            // its own function, so that the path that finds a value again does not share registers with it.
            let key = if self.revision_queue.is_primed() {
                match self.intern_id_reuse(
                    key,
                    zalsa,
                    zalsa_local,
                    &mut locked,
                    hash,
                    current_revision,
                ) {
                    Ok(id) => return id,
                    Err(key) => key,
                }
            } else {
                key
            };
            // The one place a new slot is allocated, so that it is inlined here.
            self.intern_id_cold(key, zalsa, zalsa_local, &mut locked, hash)
        })
    }

    /// Interns a value that was not found, in a table that is full, in a stale slot: the key is given back if there is none.
    #[inline(never)]
    fn intern_id_reuse<
        'db,
        Key,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &'db self,
        key: Key,
        zalsa: &'db Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        locked: &mut Locked<'_, 'db, C>,
        hash: u64,
        current_revision: Revision,
    ) -> Result<Id<crate::table::column::One<Value<C>>>, Key>
    where
        C: ReleasesPins<Db, C>,
        Key: Hash,
        C::Fields: HashEqLike<Key>,
        Key: Lookup<C::Fields>,
    {
        // Otherwise, try to reuse a stale slot.
        let Some(mut stale) = locked.oldest_reusable(&self.revision_queue, current_revision) else {
            // If we could not find a stale slot, we are forced to allocate a new one.
            return Err(key);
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
        let new_fields = key.into_owned();

        let old_hash = locked.hash_of(&stale.member);

        let index = self.database_key_index(stale.new_id.erase());

        // Record a dependency on the new value if its slot can be reused.
        //
        // See `intern_id_cold` for why we need to use `current_revision` here.
        report_tracked_read_if_reusable::<C, Db, _, _>(
            zalsa_local,
            index,
            current_revision,
            durability,
        );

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

        // The pins the old fields held are given back before they go: what they named can be reused from here on.
        <C as ReleasesPins<Db, C>>::release_pins(&old_fields, zalsa);
        drop(old_fields);

        zalsa.event(|| {
            Event::new(EventKind::DidReuseInternedValue {
                key: index,
                revision: current_revision,
            })
        });

        Ok(stale.new_id)
    }

    /// The cold path for interning a value, allocating a new slot.
    ///
    /// Returns `true` if the current thread interned the value.
    fn intern_id_cold<
        'db,
        Key,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &'db self,
        key: Key,
        zalsa: &Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        locked: &mut Locked<'_, 'db, C>,
        hash: u64,
    ) -> Id<crate::table::column::One<Value<C>>>
    where
        Key: Hash,
        C::Fields: HashEqLike<Key>,
        Key: Lookup<C::Fields>,
    {
        self.touched.touch();
        let () = Value::<C>::SIZE_IS_PACKED;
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
            |id| Value::<C> {
                shard,
                lru: LruEntry {
                    prev: lru::AtomicLink::new(lru::Link::Unlinked),
                    next: lru::AtomicLink::new(lru::Link::Unlinked),
                    id: crate::id::AtomicId::new(id),
                    last_interned_at: AtomicRevision::new(last_interned_at),
                },
                fields: UnsafeCell::new(fields),
                durability: AtomicDurability::new(durability),
                pins: std::sync::atomic::AtomicU8::new(0),
                #[cfg(feature = "persistence")]
                changed: std::sync::atomic::AtomicBool::new(true),
            },
        );

        // Insert the newly allocated value.
        locked.insert(hash, value);

        let index = self.database_key_index(id.erase());

        // Record a dependency on the newly interned value if its slot can be reused.
        //
        // Note that the ID is unique to this use of the interned slot, so it seems logical to use
        // `Revision::start()` here. However, it is possible that the ID we read is different from
        // the previous execution of this query if the previous slot has been reused. In that case,
        // the query has changed without a corresponding input changing. Using `current_revision`
        // for dependencies on interned values encodes the fact that interned IDs are not stable
        // across revisions.
        report_tracked_read_if_reusable::<C, Db, _, _>(
            zalsa_local,
            index,
            current_revision,
            durability,
        );

        zalsa.event(|| {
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
        self.columns.discard_slot(zalsa, &mut guard, id.erase());
    }

    /// Returns the database key index for an interned value with the given id.
    #[inline]
    pub fn database_key_index<K>(&self, id: Id<K>) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id.erase())
    }

    /// Lookup the data for an interned value from the tag of its slot.
    #[inline]
    pub fn data<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> &'db C::Fields {
        self.resolve(zalsa, tag).fields()
    }

    /// Lookup the fields from an interned struct.
    ///
    /// Note that this is not "leaking" since no dependency edge is required.
    #[inline]
    pub fn fields<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        s: C::Struct<'db>,
    ) -> &'db C::Fields {
        self.resolve(zalsa, crate::id::Tagged::tag(s)).fields()
    }

    #[inline]
    pub fn fields_by_id<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> &'z C::Fields {
        self.resolve(zalsa, tag).fields()
    }

    /// The guard of the slot of `id`, which is validated in the current revision, so that it is not reused while its memos are borrowed.
    #[inline(always)]
    pub fn guard<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>> {
        let (value, guard) = self.pages.at_guarded(tag);
        value.assert_validated(zalsa.current_revision());
        guard
    }

    /// The guard of a slot that something has proved retained, as a pin that a retained value holds does: not asked again, a debug build
    /// asserts it.
    #[inline(always)]
    pub fn guard_admitted<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>> {
        let (value, guard) = self.pages.at_guarded(tag);
        debug_assert!(
            value.is_retained(zalsa.current_revision()) && value.lru.id.is(tag),
            "a pinned slot of `{}` is not retained",
            C::DEBUG_NAME,
        );
        guard
    }

    /// The guard of the slot `tag` names, for a link that is not a value that a verified memo gave: the door of a kind whose slots are
    /// reused. It does not wait for a lock (a writer may hold the shard while it cleans a slot up), so it lets in only a slot that is
    /// already retained for this revision, which is what keeps it from being reused until the next.
    ///
    /// What is not let in is told apart without reading anything of the slot: one that holds another generation was
    /// [`Replaced`](crate::Gone::Replaced), and one that holds this generation but is not retained is
    /// [`Unretained`](crate::Gone::Unretained), for which reading what made the link is what retains it.
    #[inline(always)]
    pub fn try_guard<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> Result<crate::table::column::SlotGuard<'z, crate::table::column::One<Value<C>>>, crate::Gone>
    {
        let (value, guard) = self.pages.at_guarded(tag);
        // Retained first, and the generation after: a retained slot cannot be reused, so the generation read is the one that stays.
        if value.is_retained(zalsa.current_revision()) && value.lru.id.is(tag) {
            return Ok(guard);
        }
        Err(if value.lru.id.is(tag) {
            crate::Gone::Unretained
        } else {
            crate::Gone::Replaced
        })
    }

    /// What a running query depends on when it opens the slot of a link that it holds: the slot, as interning the value in it would, so
    /// that verifying the query retains the slot again (or finds it reused, and runs the query again). Without it, a result that was
    /// made from the slot of a link would be verified with nothing to say whether the slot is still the value it was made from.
    #[inline]
    pub fn report_open<
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &self,
        zalsa: &Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) {
        let value = self.pages.at(tag);
        report_tracked_read_if_reusable::<C, Db, _, _>(
            zalsa_local,
            self.database_key_index(tag.erase()),
            zalsa.current_revision(),
            value.durability.load(),
        );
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

    /// [`Self::resolve`] for an id that nothing has proved: nothing if it is no slot of this ingredient.
    #[inline]
    pub fn resolve_if_of<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        id: Id,
    ) -> Option<Resolved<'z, C>> {
        let value = self.pages.get(id)?;
        value.assert_validated(zalsa.current_revision());
        Some(Resolved::retained(value))
    }

    /// [`Self::resolve`] for a tag that a door has let in (`Branded`, `Slotted`): every door that makes one has the slot's guard, which
    /// asserted that the slot is retained for this revision, and the borrow of the database keeps the revision from ending, so the slot
    /// cannot be reused while it is read. What the door proved is not asked again where the fields are read: a debug build asserts it.
    #[inline]
    pub fn resolve_admitted<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> Resolved<'z, C> {
        let value = self.pages.at(tag);
        debug_assert!(
            value.is_retained(zalsa.current_revision()) && value.lru.id.is(tag),
            "Interned ID for `{}` was let in without its slot being retained",
            C::DEBUG_NAME,
        );
        Resolved::retained(value)
    }

    /// Gives back a pin that was taken on the slot `tag` names, by a value that is rid of it. The slot was not reused while it was held.
    pub fn unpin<Db: Database>(
        &self,
        zalsa: &Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) {
        let _ = zalsa;
        let value = self.pages.at(tag);
        debug_assert!(
            value.lru.id.is(tag),
            "a pinned slot of `{}` was reused",
            C::DEBUG_NAME
        );
        // A count at the most is never given back, and a count of none has nothing to give back.
        let _ = value.pins.try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |pins| (pins != u8::MAX && pins != 0).then(|| pins - 1),
        );
    }

    /// Finds the slot of `id`, which is validated in the current revision, for what reads its fields.
    #[inline]
    pub fn resolve<'z, Db: Database>(
        &'z self,
        zalsa: &'z Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> Resolved<'z, C> {
        let value = self.pages.at(tag);
        value.assert_validated(zalsa.current_revision());

        debug_assert_eq!(
            tag,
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
                    tag: value.lru.id.load(),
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

/// A value in the key map of its shard: the slot that it is in, and the hash that its fields had when it was put in, so that the map
/// rehashes without reading any value.
#[derive(Clone, Copy)]
struct KeyEntry {
    hash: u64,
    /// The id of the value when it was put in: the slot is found by its index, which does not change when the slot is reused.
    slot: Id,
}

/// The map from the fields of a value to its slot.
struct KeyMap(hashbrown::HashTable<KeyEntry>);

impl KeyMap {
    fn new() -> Self {
        Self(hashbrown::HashTable::new())
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    /// Whether a value under `hash` is one that `eq` says is the one: `eq` is told the slot of each that has the hash.
    fn find(&self, hash: u64, mut eq: impl FnMut(Id) -> bool) -> bool {
        self.0
            .find(hash, |found| found.hash == hash && eq(found.slot))
            .is_some()
    }

    /// Takes the slot out, if it is there.
    fn remove(&mut self, hash: u64, slot: Id) -> bool {
        match self
            .0
            .find_entry(hash, |found| found.slot.index() == slot.index())
        {
            Ok(entry) => {
                entry.remove();
                true
            }
            Err(_) => false,
        }
    }

    /// Makes room for a slot.
    fn reserve(&mut self) {
        self.0.reserve(1, |found| found.hash);
    }

    fn insert(&mut self, hash: u64, slot: Id) {
        self.0
            .insert_unique(hash, KeyEntry { hash, slot }, |found| found.hash);
    }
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
    old_id: Id<crate::table::column::One<Value<C>>>,
    new_id: Id<crate::table::column::One<Value<C>>>,
}

/// A stale value is held as its type says: no one is using its fields or memos, and no one can until the lock of its
/// shard is released (it was not interned in this revision, which `Locked::oldest_stale` has checked before it makes one).
impl<C: Configuration> crate::table::SlotExclusion for Stale<'_, '_, C> {
    type Shape = crate::table::column::One<Value<C>>;

    fn slot(&self) -> Id<Self::Shape> {
        self.old_id
    }
}

impl<'g, 'db, C: Configuration> Locked<'g, 'db, C> {
    /// The index of the shard, as a value records it.
    fn index(&self) -> u16 {
        ShardIndex(self.index).as_u16()
    }

    /// The value of the shard that has these fields.
    fn find<Key>(&self, hash: u64, key: &Key) -> Option<Member<'g, 'db, C>>
    where
        C::Fields: HashEqLike<Key>,
    {
        let mut found = None;
        self.shard.key_map.find(hash, |slot: Id| {
            let Some(member) = self.member_of(slot) else {
                return false;
            };
            // SAFETY: The lock of the shard of `slot` is held, since `self` is it, and the fields are read
            // here and not kept.
            let fields = unsafe { &*member.value.fields.get() };
            let is = HashEqLike::eq(fields, key);
            if is {
                found = Some(member);
            }
            is
        });
        found
    }

    /// The value that a slot of the key map of this shard is of.
    #[inline(always)]
    fn member_of(&self, slot: Id) -> Option<Member<'g, 'db, C>> {
        // The slots of the key map of a shard are values of this shard: they are put in it only through `keep_key`, for a value of the
        // shard, and taken out before the value is.
        let value = self.ingredient.pages.get(slot)?;
        Some(Member {
            value,
            brand: PhantomData,
        })
    }

    /// The fields of the value.
    fn fields_of(&self, member: &Member<'g, 'db, C>) -> &C::Fields {
        // SAFETY: The fields are protected by the lock of the shard of the value, which `self` is, and are
        // changed only through `replace_fields`, which takes `&mut self`.
        unsafe { &*member.value.fields.get() }
    }

    /// The id of the value.
    fn id(&self, member: &Member<'g, 'db, C>) -> crate::Id<crate::table::column::One<Value<C>>> {
        member.value.lru.id.load()
    }

    /// Hashes the fields of the value.
    fn hash_of(&self, member: &Member<'g, 'db, C>) -> u64 {
        self.ingredient.hasher.hash_one(self.fields_of(member))
    }

    /// The entry of a value of this ingredient that a link names.
    #[inline]
    fn entry(&self, id: Id) -> Option<&'db LruEntry<crate::table::column::One<Value<C>>>> {
        self.ingredient.pages.get(id).map(|value| &value.lru)
    }

    /// Takes the value out of the LRU list, if it is in it: a value that can never be reused is not.
    fn unlink(&mut self, member: &Member<'g, 'db, C>) {
        let entry = &member.value.lru;
        let (prev, next) = (entry.prev.load(), entry.next.load());
        if prev == lru::Link::Unlinked {
            return;
        }
        match prev {
            lru::Link::To(id) => {
                if let Some(before) = self.entry(id) {
                    before.next.store(next);
                }
            }
            _ => self.shard.lru.front = next,
        }
        match next {
            lru::Link::To(id) => {
                if let Some(after) = self.entry(id) {
                    after.prev.store(prev);
                }
            }
            _ => self.shard.lru.back = prev,
        }
        entry.prev.store(lru::Link::Unlinked);
        entry.next.store(lru::Link::Unlinked);
    }

    /// Puts the value at the front of the LRU list.
    fn push_front(&mut self, member: &Member<'g, 'db, C>) {
        self.link_front(member.value);
    }

    /// Puts a value of the shard, that is not in the list, at the front of it.
    fn link_front(&mut self, value: &Value<C>) {
        let me = lru::Link::To(value.lru.id.load().erase());
        let old = self.shard.lru.front;
        value.lru.prev.store(lru::Link::End);
        value.lru.next.store(old);
        match old {
            lru::Link::To(id) => {
                if let Some(first) = self.entry(id) {
                    first.prev.store(me);
                }
            }
            _ => self.shard.lru.back = me,
        }
        self.shard.lru.front = me;
    }

    /// Moves the value to the front of the LRU list, if it is in it.
    fn bump(&mut self, member: &Member<'g, 'db, C>) {
        if member.value.lru.prev.load() != lru::Link::Unlinked {
            self.unlink(member);
            self.push_front(member);
        }
    }

    /// [`Self::oldest_stale`] that is not pinned: a slot that a value holds a pin on is not reused, and the scan goes on past it. A scan of
    /// its own and out of line, which the path that finds a value again does not share a function with.
    #[inline(always)]
    fn oldest_reusable(
        &mut self,
        revision_queue: &RevisionQueue,
        current_revision: Revision,
    ) -> Option<Stale<'g, 'db, C>> {
        loop {
            let stale = self.oldest_stale(revision_queue, current_revision)?;
            if !self.passed_over_if_pinned(stale.member.value, current_revision) {
                return Some(stale);
            }
        }
    }

    /// Passes over a value if it is pinned, which says whether it was: it is as if it were interned now, and goes to the front. Out of line,
    /// as pinned values are rare and the scan is inlined where values are interned.
    #[inline(never)]
    fn passed_over_if_pinned(&mut self, value: &'db Value<C>, current_revision: Revision) -> bool {
        if !value.is_pinned() {
            return false;
        }
        value.lru.last_interned_at.store(current_revision);
        self.bump(&Member {
            value,
            brand: PhantomData,
        });
        true
    }

    /// The least recently used value that can be reused and has not been read in the current revision, if any,
    /// with the id that it would have if it were. A value that cannot be given another id is taken out of the
    /// list.
    fn oldest_stale(
        &mut self,
        revision_queue: &RevisionQueue,
        current_revision: Revision,
    ) -> Option<Stale<'g, 'db, C>> {
        while let lru::Link::To(back) = self.shard.lru.back {
            let value = self.ingredient.pages.get(back)?;
            let last_interned_at = value.lru.last_interned_at.load();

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

            let old_id = value.lru.id.load();
            let member = Member {
                value,
                brand: PhantomData,
            };

            // Increment the generation of the ID, as if we allocated a new slot.
            //
            // If the ID is at its maximum generation, we are forced to leak the slot.
            if let Some(new_id) = old_id.next_generation() {
                return Some(Stale {
                    member,
                    old_id,
                    new_id,
                });
            }

            // This slot can never be reused. Remove it and retry with the previous element.
            self.unlink(&member);
        }

        None
    }

    /// Makes room for a value in the key map, which does not call user code again until it is inserted.
    fn reserve(&mut self) {
        self.shard.key_map.reserve();
    }

    /// Clears the memos of a stale value, which no one is using.
    fn clear_memos<Db: Database>(&mut self, zalsa: &Zalsa<Db>, stale: &mut Stale<'g, 'db, C>) {
        self.ingredient.clear_memos(zalsa, stale);
    }

    /// Takes the key of a value out of the key map, where it is under the hash that its fields had.
    fn forget(&mut self, hash: u64, member: &Member<'g, 'db, C>) {
        let removed = self
            .shard
            .key_map
            .remove(hash, member.value.lru.id.load().erase());
        assert!(removed, "interned value in LRU so must be in key_map");
    }

    /// Puts the key of a value into the key map under this hash, which is the hash of its fields.
    fn remember(&mut self, hash: u64, member: &Member<'g, 'db, C>) {
        self.keep_key(hash, member.value);
    }

    /// Puts the key of a value of the shard into the key map.
    fn keep_key(&mut self, hash: u64, value: &Value<C>) {
        self.shard.key_map.insert(hash, value.lru.id.load().erase());
    }

    /// Replaces the fields of a stale value, and gives back the old.
    fn replace_fields(&mut self, stale: &Stale<'g, 'db, C>, fields: C::Fields) -> C::Fields {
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
    tag: Id<crate::table::column::One<Value<C>>>,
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
        crate::id::FromMinted::from_minted(self.tag)
    }

    #[cfg(feature = "salsa_unstable")]
    pub fn value(&self) -> &'db Value<C> {
        self.slot.value()
    }

    /// Borrow the fields of this entry's retained generation.
    #[cfg(feature = "salsa_unstable")]
    pub fn fields(&self) -> &'db C::Fields {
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
    #[cfg(feature = "persistence")]
    type Kept = ();

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    type Key = crate::table::column::One<Value<C>>;

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_kept_fields(&self) {}

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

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
        _round: Option<&crate::round::Round<'_, Db>>,
        id: Id<Self::Key>,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        self.flatten_cycle_head(zalsa, id, flattened_input_outputs, seen);
        true
    }

    #[cfg(feature = "persistence")]
    fn inspect_ids(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id<Self::Key>> {
        let result: Vec<Id> = {
            Value::<C>::inspected(&self.pages, &inspection)
                .map(|(id, _)| id)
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
        let Some(value) = self.pages.get(id) else {
            return false;
        };
        value.lru.id.load().erase() == id
    }

    /// An interned value that is never reused is what it was for as long as the state is; the slot of one that may be reused is told by what it holds, which is what
    /// it was read for (the arguments of a query among them).
    #[cfg(feature = "persistence")]
    fn fingerprint<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
    ) -> Option<u64> {
        let input = input.erase();
        if !C::PERSIST {
            return None;
        }
        let slot = ValidatedSlot::new(crate::ingredient_cache::Bound::of_own(db, self), input)?;
        if C::REVISIONS == IMMORTAL {
            return Some(0);
        }
        let rows = crate::rows::RowWriter::into_nothing();
        crate::variants::of_serialized(|serializer| C::serialize(slot.fields(), &rows, serializer))
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn maybe_changed_after<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
        _revision: Revision,
    ) -> VerifyResult {
        Self::validate_interned_key(
            crate::ingredient_cache::Bound::of_own(db, self),
            input.erase(),
        )
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    fn class(&self) -> crate::leaf::Class {
        crate::leaf::Class::Interned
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

    #[cfg(feature = "persistence")]
    fn take_restored_pins(&self) -> Vec<Id> {
        std::mem::take(&mut *self.restored_pins.lock())
    }

    #[cfg(feature = "persistence")]
    fn pin_restored(&self, id: Id) {
        if let Some(value) = self.pages.get(id) {
            // Nothing runs while a state is restored, so the slot is not being reused; a count at the most stays.
            let _ = value.pins.try_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |pins| (pins != u8::MAX).then(|| pins + 1),
            );
        }
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    fn should_serialize(&self, zalsa: &Zalsa<Db>) -> bool {
        let _ = zalsa;
        C::PERSIST && self.pages.iter().next().is_some()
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
    #[cfg(feature = "persistence")]
    fn validate_interned(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
        id: Id<Self::Key>,
    ) -> bool {
        let id = id.erase();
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
        id: Id<crate::table::column::One<Value<C>>>,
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
    /// Whether this slot cannot be reused until the next revision: it was interned in this one, or its durability keeps it from being
    /// reused at all. Read before the generation, so that the generation read is the one that stays.
    #[inline(always)]
    fn is_retained(&self, current_revision: Revision) -> bool {
        C::REVISIONS == IMMORTAL
            || self.lru.last_interned_at.load() >= current_revision
            || !is_reusable::<C>(self.durability.load())
            || self.is_pinned()
    }

    /// Whether a value holds a pin on this slot, which is then not reused.
    #[inline(always)]
    fn is_pinned(&self) -> bool {
        self.pins.load(std::sync::atomic::Ordering::Acquire) != 0
    }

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
            panic_unless_pinned(&self.pins, C::DEBUG_NAME);
        }
    }
}

/// A slot that is not retained by the revision or its durability is let in if it is pinned, which is rare: so it is asked here and not in
/// the check, which is on every door.
#[cold]
#[inline(never)]
#[track_caller]
fn panic_unless_pinned(pins: &std::sync::atomic::AtomicU8, name: &'static str) {
    if pins.load(std::sync::atomic::Ordering::Acquire) == 0 {
        panic_unvalidated(name);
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

    use serde::de;
    use serde::ser::{SerializeMap, SerializeStruct};

    use super::{AtomicDurability, AtomicRevision, Configuration, IngredientImpl, LruEntry, Value};
    use crate::Revision;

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
            let mut writer = crate::blob::Writer::new(form);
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
                    &SavedValue(value, &rows),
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

    /// A value as it is saved, with the writer that its fields are written with.
    struct SavedValue<'a, 'c, 't, C: Configuration>(
        &'a Inspected<'c, C>,
        &'a crate::rows::RowWriter<'t>,
    );

    impl<C> serde::Serialize for SavedValue<'_, '_, '_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let Value {
                fields,
                lru,
                durability,
                shard: _,
                changed: _,
                pins: _,
            } = self.0.0;
            let mut value = serializer.serialize_struct("Value,", 3)?;
            let LruEntry {
                prev: _,
                next: _,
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
            value.serialize_field("fields", &SerializeFields::<C>(fields, self.1))?;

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
                let frame = zalsa.frame();
                // The fields of a struct name no rows: they are read with a reader of none.
                let none = crate::rows::RowTable::default();
                let rows = crate::rows::RowReader::new(&none);
                // The slots that the pinned links in what is read name: they take their pins when everything is restored, as what they name may not be yet.
                let mut pinned = Pins::default();

                while let Some(id) = access.next_key::<String>()? {
                    let value = crate::restore::refused!(crate::blob::next_seed(
                        &mut access,
                        form,
                        DeserializeValueSeed::<C>::new(&rows),
                    )?);
                    let id = crate::restore::refused!(crate::restore::restored_id(
                        id.parse::<u64>().map_err(de::Error::custom)?,
                    ));
                    let durability = crate::restore::refused!(value.durability.restore());
                    C::held(&value.fields, &mut pinned);
                    // Determine the value shard.
                    let hash = ingredient.hasher.hash_one(&value.fields);
                    let shard_index = ingredient.shard(hash);

                    let saved_generation = id;
                    let value = |tag: crate::Id<crate::table::column::One<Value<C>>>| Value::<C> {
                        shard: shard_index.as_u16(),
                        lru: LruEntry {
                            prev: super::lru::AtomicLink::new(super::lru::Link::Unlinked),
                            next: super::lru::AtomicLink::new(super::lru::Link::Unlinked),
                            id: crate::id::AtomicId::new(tag.in_generation_of(saved_generation)),
                            // A value that never expires stays so; any other was interned as of the
                            // save, in a state saved with canonical stamps.
                            last_interned_at: AtomicRevision::new(
                                if value.last_interned_at != Revision::max() {
                                    frame.saved_at()
                                } else {
                                    value.last_interned_at
                                },
                            ),
                        },
                        fields: UnsafeCell::new(value.fields),
                        durability: AtomicDurability::new(durability),
                        changed: std::sync::atomic::AtomicBool::new(false),
                        // Taken again, once everything is restored, by the values that hold them (see `Zalsa::restore_pins`).
                        pins: std::sync::atomic::AtomicU8::new(0),
                    };

                    // Initialize the slot, in the page that the saved state made for it.
                    let allocated = zalsa.table_mut().allocate_restored_owned(
                        &ingredient.pages,
                        ingredient.ingredient_index,
                        id,
                        value,
                    );
                    let (allocated_id, value) = crate::restore::refused!(
                        allocated.map_err(|error| crate::restore::allocation_error(id, error))
                    );

                    if allocated_id.index() != id.index() {
                        return Ok(Err(crate::restore::out_of_order_slot(
                            id,
                            allocated_id.erase(),
                        )));
                    }

                    // Insert the newly allocated value into our ingredient.
                    (*ingredient).with_shard(shard_index, |mut locked| locked.insert(hash, value));
                }

                if !pinned.0.is_empty() {
                    ingredient.restored_pins.lock().extend(pinned.0);
                }

                Ok(Ok(()))
            })
        }
    }

    /// The slots that the values read hold a pin on: what a pinned link says of itself to a visit of the value that holds it.
    #[derive(Default)]
    struct Pins(Vec<crate::Id>);

    impl crate::Holds for Pins {
        fn handle(&mut self, _: crate::Id) {}

        fn pinned(&mut self, id: crate::Id) {
            self.0.push(id);
        }
    }

    crate::persist::saved_value! {
        pub struct DeserializeValue / DeserializeValueSeed<C: Configuration> as "Value" {
            before { durability: crate::durability::SavedDurability, last_interned_at: Revision }
            after { }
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

    #[derive(Clone, Copy)]
    struct DummyStruct(Id<plumbing::One<Value<DummyConfiguration>>>);

    impl plumbing::AsId for DummyStruct {
        fn as_id(&self) -> Id {
            self.0.erase()
        }
    }

    impl plumbing::Tagged for DummyStruct {
        type Kind = plumbing::One<Value<DummyConfiguration>>;

        fn tag(self) -> Id<Self::Kind> {
            self.0
        }
    }

    impl plumbing::FromMinted for DummyStruct {
        type Kind = plumbing::One<Value<DummyConfiguration>>;

        fn from_minted(tag: Id<Self::Kind>) -> Self {
            Self(tag)
        }
    }

    struct DummyConfiguration;

    impl Configuration for DummyConfiguration {
        const LOCATION: crate::ingredient::Location =
            crate::ingredient::Location { file: "", line: 0 };
        const DEBUG_NAME: &'static str = "";
        const PERSIST: bool = false;

        type Fields = [u8; 1];

        type Struct<'db> = DummyStruct;

        fn serialize<S>(
            _: &Self::Fields,
            _: &plumbing::RowWriter<'_>,
            _: S,
        ) -> Result<S::Ok, S::Error>
        where
            S: plumbing::serde::Serializer,
        {
            unimplemented!()
        }

        fn deserialize<'de, D>(_: &plumbing::RowReader<'_>, _: D) -> Result<Self::Fields, D::Error>
        where
            D: plumbing::serde::Deserializer<'de>,
        {
            unimplemented!()
        }

        fn held<H: plumbing::Holds>(_: &Self::Fields, _: &mut H) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy)]
    struct TestStruct(Id<plumbing::One<Value<TestConfiguration>>>);

    impl plumbing::AsId for TestStruct {
        fn as_id(&self) -> Id {
            self.0.erase()
        }
    }

    impl plumbing::Tagged for TestStruct {
        type Kind = plumbing::One<Value<TestConfiguration>>;

        fn tag(self) -> Id<Self::Kind> {
            self.0
        }
    }

    impl plumbing::FromMinted for TestStruct {
        type Kind = plumbing::One<Value<TestConfiguration>>;

        fn from_minted(tag: Id<Self::Kind>) -> Self {
            Self(tag)
        }
    }

    struct TestConfiguration;

    impl Configuration for TestConfiguration {
        const LOCATION: crate::ingredient::Location = crate::ingredient::Location {
            file: file!(),
            line: line!(),
        };
        const DEBUG_NAME: &'static str = "TestConfiguration";
        const PERSIST: bool = false;
        const REVISIONS: NonZeroUsize = NonZeroUsize::new(2).unwrap();

        type Fields = ();
        type Struct<'db> = TestStruct;

        fn serialize<S>(
            _value: &Self::Fields,
            _rows: &plumbing::RowWriter<'_>,
            _serializer: S,
        ) -> Result<S::Ok, S::Error>
        where
            S: plumbing::serde::Serializer,
        {
            unimplemented!()
        }

        fn deserialize<'de, D>(
            _rows: &plumbing::RowReader<'_>,
            _deserializer: D,
        ) -> Result<Self::Fields, D::Error>
        where
            D: plumbing::serde::Deserializer<'de>,
        {
            unimplemented!()
        }

        fn held<H: plumbing::Holds>(_: &Self::Fields, _: &mut H) {}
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
