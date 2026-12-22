#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
mod exclusive;
mod registrar;

#[cfg(feature = "persistence")]
pub(crate) use exclusive::{MemoReclamation, OwnReclamation};
#[cfg(feature = "persistence")]
pub(crate) use exclusive::{MemoSlotSet, OwnedFields, OwnedSlots};
#[doc(hidden)]
pub use registrar::Registrar;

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

use std::any::{Any, TypeId};
use std::hash::BuildHasherDefault;
use std::panic::RefUnwindSafe;

use hashbrown::HashMap;
#[cfg(feature = "persistence")]
use rustc_hash::FxHashMap;

#[cfg(feature = "persistence")]
use crate::DatabaseKeyIndex;
#[cfg(feature = "persistence")]
use crate::hash::FxHashSet;
use crate::hash::TypeIdHasher;
use crate::storage_layout::Jars;
use crate::ingredient::{Ingredient, Jar};
use crate::plumbing::SalsaStructInDb;
use crate::runtime::Runtime;
use crate::table::Table;
use crate::table::column::SlotGuard;
use crate::views::Views;
use crate::zalsa_local::ZalsaLocal;
use crate::{Database, Durability, Id, Revision};

/// Internal plumbing trait.
///
/// [`ZalsaDatabase`] is created automatically when [`#[salsa::db]`](`crate::db`)
/// is attached to a database struct. it Contains methods that give access
/// to the internal data from the `storage` field.
///
/// # Safety
///
/// The system assumes this is implemented by a salsa procedural macro
/// which makes use of private data from the [`Storage`](`crate::storage::Storage`) struct.
/// Do not implement this yourself, instead, apply the [`#[salsa::db]`](`crate::db`) macro
/// to your database.
pub unsafe trait ZalsaDatabase: Any {
    /// The jars of this database: the type that holds its ingredients.
    type Jars: Jars;

    /// Plumbing method: access both zalsa and zalsa-local at once.
    /// More efficient if you need both as it does only a single vtable dispatch.
    #[doc(hidden)]
    fn zalsas(&self) -> (&Zalsa<Self::Jars>, &ZalsaLocal) {
        (self.zalsa(), self.zalsa_local())
    }

    /// Plumbing method: Access the internal salsa methods.
    #[doc(hidden)]
    fn zalsa(&self) -> &Zalsa<Self::Jars>;

    /// Plumbing method: the registry of views of the storage of this database, for this type: what its storage was made for.
    #[doc(hidden)]
    fn views_of(&self) -> crate::views::ViewsOf<'_, Self>
    where
        Self: Sized + Database;

    /// Plumbing method: Access the internal salsa methods for mutating the database.
    ///
    /// **WARNING:** Triggers cancellation to other database handles.
    /// This can lead to deadlock!
    #[doc(hidden)]
    fn zalsa_mut(&mut self) -> &mut Zalsa<Self::Jars>;

    /// Exclusive access for metadata inspection, without changing query state.
    /// Implementations may avoid cancellation when this is the only handle.
    /// Callers must not execute queries or mutate memo values through this access.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn zalsa_mut_for_inspection(&mut self) -> &mut Zalsa<Self::Jars> {
        self.zalsa_mut()
    }

    /// Publish a successfully restored replacement and discard local allocation caches.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn zalsa_commit_restore(&mut self, staged: Zalsa<Self::Jars>);

    /// Access the thread-local state associated with this database
    #[doc(hidden)]
    fn zalsa_local(&self) -> &ZalsaLocal;
}

/// The registry of views of the storage of `db`, for the type of `db`: what a cast registered in it is of.
pub fn views<Db: Database>(db: &Db) -> crate::views::ViewsOf<'_, Db> {
    db.views_of()
}
/// Nonce type representing the underlying database storage.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct StorageNonce;

#[cfg(feature = "persistence")]
static SPILL_STORAGES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

// Generator for storage nonces.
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

    pub fn successor(self, index: usize) -> Self {
        IngredientIndex(self.0 + 1 + index as u32, std::marker::PhantomData)
    }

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
pub(crate) struct Store<L: Jars> {
    ingredients_vec: L,

    /// The runtime for this particular salsa database handle.
    /// Each handle gets its own runtime, but the runtimes have shared state between them.
    runtime: Runtime,

    /// Storages are told apart by it: by the ingredient caches without `inventory`, as upstream, by the
    /// memos and free slots that restoration can move between them with `persistence`, and by a
    /// [`Detached`](crate::Detached) handle, which says whose it is.
    nonce: crate::nonce::Nonce<StorageNonce>,

    /// Tells this database's spilled values from those of the others in the process.
    #[cfg(feature = "persistence")]
    spill_storage: u32,

    /// Strong ownership of all tables referenced by this runtime. The global
    /// registry holds only weak entries, so discarded restores release their data.
    #[cfg(feature = "persistence")]
    pub(crate) restored_dependency_sets: Vec<std::sync::Arc<crate::flatten::RestoredSet>>,

    /// Dependency verdicts belong to this runtime, including across moves. They
    /// must be replaced together with the runtime and its restored sets.
    #[cfg(feature = "persistence")]
    pub(crate) set_answers: std::sync::Mutex<crate::flatten::SetAnswers>,

    #[cfg(feature = "persistence")]
    pub(crate) owner_index: std::sync::Arc<crate::ownership::OwnerIndex>,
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
/// The ingredient being decoded is not here: it is the [`Lease`](crate::registry::Lease) that [`Zalsa::decoding`] gives beside this.
/// The other ingredients are read through [`Others`], where the held one is a `match` arm and not a lookup that can fail. The rest of the
/// storage is not here at all, so decoding cannot reach it, and cannot look up the ingredient it holds.
#[doc(hidden)]
#[cfg(feature = "persistence")]
pub struct Decoding<'z> {
    table: &'z mut Table,
    restored_dependency_sets: &'z mut Vec<std::sync::Arc<crate::flatten::RestoredSet>>,
    owner_index: &'z std::sync::Arc<crate::ownership::OwnerIndex>,
    others: crate::registry::Others<'z>,
}

#[cfg(feature = "persistence")]
impl Decoding<'_> {
    pub(crate) fn table_mut(&mut self) -> &mut Table {
        self.table
    }

    pub(crate) fn restored_dependency_sets(
        &mut self,
    ) -> &mut Vec<std::sync::Arc<crate::flatten::RestoredSet>> {
        self.restored_dependency_sets
    }

    /// Install a decoded memo of `ingredient`, the one that is held. Validate both the serialized input mapping and the slot generation
    /// before publication.
    pub(crate) fn restore_memo<C: crate::function::Configuration>(
        &mut self,
        ingredient: &crate::function::IngredientImpl<C>,
        input: u32,
        id: Id,
        memo: crate::function::Memo<C>,
    ) -> Result<(), crate::RestoreStateError> {
        use crate::ingredient::Ingredient;
        use crate::registry::Pick;

        let query = ingredient.ingredient_index();
        let invalid_key = || crate::RestoreStateError::InvalidMemoKey {
            query: query.as_u32(),
            input,
            key: id,
        };
        let input = IngredientIndex::admit(input).ok_or_else(invalid_key)?;
        // The key of a memo is of an input that is not the query itself: the held index is a `match` arm.
        let Pick::Other(other) = self.others.classify(input) else {
            return Err(invalid_key());
        };
        let Some(input_ingredient) = self.others.try_get(other) else {
            return Err(invalid_key());
        };
        if !self
            .table
            .initialized_owner(id)
            .is_some_and(|(owner, columns)| owner == input && columns.has_query(query))
            || !input_ingredient
                .inspect_slot_matches(exclusive::SlotsStable::of_exclusive(self.table), id)
        {
            return Err(invalid_key());
        }
        memo.attach_restored_ownership(self.owner_index, DatabaseKeyIndex::new(query, id));
        let (_, mut guard) = self.table.ingredient_and_guard_mut(id);
        use crate::table::memo::HasColumn;
        drop(ingredient.column().replace(&mut guard, Box::new(memo)));
        Ok(())
    }
}

pub struct Zalsa<L: Jars> {
    views_of: Views,

    /// This storage, counted among the databases that exist (see [`crate::Sole`]).
    _exists: crate::database::Exists,

    /// Registered accumulator types can emit values on a later execution even
    /// when every currently cached query has an empty accumulator map.
    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    has_accumulators: bool,

    /// Values that belong to this storage and are not a query's result, by their type: made when first asked for.
    #[cfg(feature = "persistence")]
    extensions: std::sync::Mutex<FxHashMap<TypeId, std::sync::Arc<dyn Any + Send + Sync>>>,

    /// The revision a memo layer began recording in.
    #[cfg(feature = "persistence")]
    layer_started: Revision,
    /// Whether a layer is being recorded (see [`Self::record_memo_layer`]).
    #[cfg(feature = "persistence")]
    layer_recording: bool,
    /// The layers that are held outside this storage: what each holds is a root of a collection, and it is said while it is held. A layer
    /// that is dropped is not here for long: its entry is dead, and is removed the next time a layer is registered.
    #[cfg(feature = "persistence")]
    held_layers: Vec<std::sync::Weak<std::sync::Mutex<LayerBody>>>,

    /// Map from the type-id of an `impl Jar` to the index of its first ingredient.
    jar_map: HashMap<TypeId, IngredientIndex, BuildHasherDefault<TypeIdHasher>>,

    /// Factories in their actual registration order, including manually registered jars.
    #[cfg(feature = "persistence")]
    jars: Vec<ErasedJar>,

    /// The ingredients and the table that they keep pointers into, which only move together.
    pub(crate) store: Store<L>,

    /// Indices of ingredients that require reset when a new revision starts.
    ingredients_requiring_reset: Vec<IngredientIndex>,

    /// Counts the times that the database was reached by mutable access: a new revision, or the proof that
    /// nothing else is using it. What a handle keeps for a stretch in which nothing can have been freed
    /// (see [`crate::zalsa_local::Scratch`]) is of one count.
    scratch_epoch: u64,

    event_callback: Option<Box<dyn Fn(crate::Event) + Send + Sync>>,

    #[cfg(feature = "persistence")]
    pub(crate) ownership_resolvers: crate::ownership::Resolvers,

    /// The queries whose value has a saved fingerprint, with the query that is the fingerprint: a
    /// memo that read the first is saved as depending on the second instead of on everything the
    /// first read (see `flatten::cutoff_edge`).
    #[cfg(feature = "persistence")]
    cutoffs: std::sync::RwLock<Vec<(IngredientIndex, IngredientIndex)>>,

    /// What a save has worked out of the dependencies of the memos so far, kept from one ingredient
    /// to the next while the save lasts (see `flatten`), and dropped when the next save begins.
    #[cfg(feature = "persistence")]
    save_flattener: std::sync::Mutex<Option<crate::flatten::EdgeFlattener>>,

    /// How the state this database was restored from cut each ingredient into chunks, by ingredient
    /// index, for the save that follows (see `chunks`).
    #[cfg(feature = "persistence")]
    chunk_plan: std::sync::Mutex<
        crate::hash::FxHashMap<u32, std::sync::Arc<Vec<crate::chunks::PlannedChunk>>>,
    >,
}

/// All fields on Zalsa are locked behind [`Mutex`]es and [`RwLock`]s and cannot enter
/// inconsistent states. The contents of said fields are largely ID mappings, with the exception
/// of [`Runtime::dependency_graph`]. However, [`Runtime::dependency_graph`] does not
/// invoke any queries and as such there will be no panic from code downstream of Salsa. It can only
/// panic if an assertion inside of Salsa fails.
impl<L: Jars> RefUnwindSafe for Zalsa<L> {}

impl<L: Jars> Zalsa<L> {
    pub(crate) fn new<Db: Database>(
        event_callback: Option<Box<dyn Fn(crate::Event) + Send + Sync + 'static>>,
        jars: Vec<ErasedJar>,
    ) -> Self {
        // Made before the jars are collected, as upstream does, so that a database's
        // allocations are laid out as upstream's are.
        let views_of = Views::new::<Db>();

        // Collect and initialize all registered ingredients.
        #[cfg(feature = "inventory")]
        let mut jars = inventory::iter::<ErasedJar>()
            .copied()
            .chain(jars)
            .collect::<Vec<_>>();

        #[cfg(not(feature = "inventory"))]
        let mut jars = jars;

        // The keyed ingredient belongs to every database.
        #[cfg(feature = "persistence")]
        jars.push(ErasedJar::erase::<crate::keyed::KeyedHasJar>());

        // So does the table of rows, which is the last ingredient.
        #[cfg(feature = "persistence")]
        jars.push(ErasedJar::erase::<crate::rows::RowsHasJar>());

        // Group the jars by kind and sort by debug name, to maintain a consistent ordering of the
        // indices across builds. Nothing depends on structs being first: a tracked function adds the
        // jars of its structs before its own, if they are not in (`Jar::dependencies`).
        jars.sort_by(|a, b| a.kind.cmp(&b.kind).then(a.type_name().cmp(b.type_name())));

        Self::with_views(views_of, event_callback, jars)
    }

    fn with_views(
        views_of: Views,
        event_callback: Option<Box<dyn Fn(crate::Event) + Send + Sync + 'static>>,
        jars: Vec<ErasedJar>,
    ) -> Self {
        let mut registrar = Registrar::new();
        for jar in jars {
            registrar.insert_jar(jar);
        }
        let sealed = registrar.seal();

        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        let has_accumulators = sealed
            .ingredients
            .iter()
            .any(|ingredient| ingredient.is_accumulator());

        Self {
            _exists: crate::database::Exists::new(),
            views_of,
            #[cfg(all(feature = "accumulator", feature = "persistence"))]
            has_accumulators,
            jar_map: sealed.jar_map,
            store: Store {
                ingredients_vec: sealed.ingredients,
                runtime: Runtime::default(),
                nonce: NONCE.nonce(),
                #[cfg(feature = "persistence")]
                spill_storage: SPILL_STORAGES.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
                #[cfg(feature = "persistence")]
                restored_dependency_sets: Vec::new(),
                #[cfg(feature = "persistence")]
                set_answers: Default::default(),
                #[cfg(feature = "persistence")]
                owner_index: Default::default(),
            },
            #[cfg(feature = "persistence")]
            jars: sealed.jars,
            ingredients_requiring_reset: sealed.requiring_reset,
            scratch_epoch: 0,
            #[cfg(feature = "persistence")]
            #[cfg(feature = "persistence")]
            layer_started: Revision::start(),
            #[cfg(feature = "persistence")]
            layer_recording: false,
            #[cfg(feature = "persistence")]
            held_layers: Vec::new(),
            event_callback,
            #[cfg(feature = "persistence")]
            ownership_resolvers: Default::default(),
            #[cfg(feature = "persistence")]
            cutoffs: std::sync::RwLock::new(Vec::new()),
            #[cfg(feature = "persistence")]
            save_flattener: std::sync::Mutex::new(None),
            #[cfg(feature = "persistence")]
            chunk_plan: std::sync::Mutex::new(Default::default()),
            #[cfg(feature = "persistence")]
            extensions: std::sync::Mutex::new(FxHashMap::default()),
        }
    }

    /// Build empty storage with the same ingredient layout and host policies.
    #[cfg(feature = "persistence")]
    pub(crate) fn stage_restore(&self) -> Self {
        let mut staged = Self::with_views(self.views_of.clone(), None, self.jars.clone());
        for (source, target) in self
            .store
            .ingredients_vec
            .iter()
            .zip(staged.store.ingredients_vec.iter_mut())
        {
            source
                .as_persist()
                .copy_restore_configuration(&mut **target);
        }
        staged
    }

    /// Replace runtime data only. Host extensions, callbacks, resolvers, views,
    /// and cutoffs remain attached to this database.
    #[cfg(feature = "persistence")]
    pub(crate) fn commit_restore(&mut self, mut staged: Self) -> Self {
        std::mem::swap(&mut self.store, &mut staged.store);
        self.layer_started = self.current_revision();
        self.layer_recording = false;
        *self
            .save_flattener
            .get_mut()
            .unwrap_or_else(|p| p.into_inner()) = None;
        self.chunk_plan
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        for ingredient in self.ingredients() {
            ingredient.as_persist().mark_restored();
        }
        staged
    }

    /// The value of type `T` that belongs to this storage, made with `T::default()` the first time it is asked for.
    /// It is shared by every handle of the storage and dropped with it.
    #[cfg(feature = "persistence")]
    pub fn extension<T: Any + Send + Sync + Default>(&self) -> std::sync::Arc<T> {
        let mut extensions = self
            .extensions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let kept = extensions.entry(TypeId::of::<T>()).or_insert_with(|| {
            std::sync::Arc::new(T::default()) as std::sync::Arc<dyn Any + Send + Sync>
        });
        // What is kept under a `TypeId` is of that type: a value that is not is replaced, not trusted.
        if let Ok(found) = kept.clone().downcast::<T>() {
            return found;
        }
        let made = std::sync::Arc::new(T::default());
        *kept = made.clone();
        made
    }

    pub(crate) fn nonce(&self) -> crate::nonce::Nonce<StorageNonce> {
        self.store.nonce
    }

    /// In-place restoration can replace slots even when decoding later fails.
    /// Retained layers must never reinstall allocations from before that replacement.
    #[cfg(feature = "persistence")]
    pub(crate) fn invalidate_memo_layers(&mut self) {
        self.store.nonce = NONCE.nonce();
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn spill_storage(&self) -> u32 {
        self.store.spill_storage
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
    pub(crate) fn guard_of_live<T: SalsaStructInDb>(&self, id: Id) -> SlotGuard<'_, T::Shape> {
        T::guard(self, id)
    }

    /// The guard of the slot `id` names if it is an initialized slot of the type `T` here, as [`Zalsa::guard`] for an id that was not
    /// made by this storage.
    #[inline]
    pub fn guard_if_of<T: crate::table::Slot>(
        &self,
        id: Id,
    ) -> Option<SlotGuard<'_, crate::table::column::One<T>>> {
        self.table()
            .guard_if_of::<T>(id, self.current_revision_of_storage())
    }

    /// [`Self::guard_if_of`], for a struct whose slots are in the pages that its ingredient owns.
    #[inline]
    pub fn owned_guard_if_of<T: crate::table::Slot>(
        &self,
        id: Id,
    ) -> Option<SlotGuard<'_, crate::table::column::One<T>>> {
        self.table().owned_guard_if_of::<T>(id)
    }

    /// [`Self::guard`], for a struct whose slots are in the pages that its ingredient owns.
    #[inline]
    pub fn owned_guard<T: crate::table::Slot>(
        &self,
        id: Id,
    ) -> SlotGuard<'_, crate::table::column::One<T>> {
        self.table().owned_guard::<T>(id)
    }

    /// Whether `id` is an initialized slot of the kind `T` in this storage, which is what a handle that was made elsewhere may not be.
    #[inline]
    pub fn names_a<T: SalsaStructInDb>(&self, id: Id) -> bool {
        self.table()
            .initialized_slot_type(id)
            .is_some_and(T::is_slot_type)
    }

    /// The guard of the slot `id` names, or why it names none now: for a caller that holds no handle of the struct, so that the id
    /// may be stale.
    #[cfg_attr(feature = "persistence", inline(never))]
    pub(crate) fn open_for<T: SalsaStructInDb>(
        &self,
        id: Id,
    ) -> Result<SlotGuard<'_, T::Shape>, crate::Gone> {
        T::open(self, id)
    }

    /// The guard of the slot `id`, which holds a `T`.
    ///
    /// The table asks for the current revision of the database that owns it, so that a tracked struct
    /// can tell whether its slot is still live. This storage is that owner and knows its own revision,
    /// so a caller cannot supply another.
    ///
    /// # Panics
    ///
    /// If `id` is out of bounds or the slot is not a `T`.
    #[inline]
    pub fn guard<T: crate::table::Slot>(
        &self,
        id: Id,
    ) -> SlotGuard<'_, crate::table::column::One<T>> {
        self.table()
            .guard::<T>(id, self.current_revision_of_storage())
    }

    /// As [`Zalsa::guard`], for an id that may be stale: the guard of the slot `id` names, or why it does not name what is
    /// in the slot now.
    #[inline]
    pub fn try_guard<T: crate::table::Slot>(
        &self,
        id: Id,
    ) -> Result<SlotGuard<'_, crate::table::column::One<T>>, crate::Gone> {
        self.table()
            .try_guard::<T>(id, self.current_revision_of_storage())
    }

    /// As [`Zalsa::try_guard`], of whatever type the slot is.
    #[inline]
    pub fn try_dyn_guard(
        &self,
        id: Id,
    ) -> Result<SlotGuard<'_, crate::table::column::Many>, crate::Gone> {
        self.table()
            .try_dyn_guard(id, self.current_revision_of_storage())
    }

    /// The guard of the slot `id`, of whatever type the slot is: it picks the slot's own
    /// accessor at run time, as [`Zalsa::guard`] picks it from `T`.
    #[inline]
    pub fn dyn_guard(&self, id: Id) -> SlotGuard<'_, crate::table::column::Many> {
        self.table()
            .dyn_guard(id, self.current_revision_of_storage())
    }

    /// Returns the ingredient at the given index, or panics if it is out-of-bounds.
    #[inline]
    pub fn lookup_ingredient(&self, index: IngredientIndex) -> &dyn Ingredient {
        self.store.ingredients_vec[index.as_u32() as usize].as_ref()
    }

    /// The function ingredient at the given index. The indices of cycle heads and of lock owners are of function
    /// ingredients: they are made from the key of a memo, which only a function has. This is the one place that says so.
    #[inline]
    #[track_caller]
    pub(crate) fn lookup_function(
        &self,
        index: IngredientIndex<Function>,
    ) -> crate::function::FunctionIngredientRef<'_> {
        self.lookup_ingredient(index.erase())
            .as_function()
            .expect("the key of a memo is of a function ingredient")
    }

    /// The ingredient with this index, or `None` when this storage has no such one: of an index that
    /// came from a saved state, which is only as good as the state.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn try_lookup_ingredient(&self, index: IngredientIndex) -> Option<&dyn Ingredient> {
        self.store
            .ingredients_vec
            .get(index.as_u32() as usize)
            .map(AsRef::as_ref)
    }

    /// Whether what is read by `key` is a field of a tracked struct, as the struct's slot says. What is read by a key that is no
    /// slot (a keyed dependency) is of no struct, and the table is not asked about it: its pages are not indexed by such a key.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn is_field_of_tracked_struct(&self, key: crate::DatabaseKeyIndex) -> bool {
        self.lookup_ingredient(key.ingredient_index())
            .keys_are_slots()
            && self
                .lookup_ingredient(self.ingredient_index(key.key_index()))
                .is_tracked_struct()
    }

    /// The ingredients that own pages of the table (inputs, interned and tracked structs) with the columns of the queries that have memos
    /// in their slots: what a scan of a query's keys goes over.
    #[cfg(feature = "persistence")]
    pub(crate) fn struct_owners(
        &self,
    ) -> impl Iterator<Item = (IngredientIndex, &crate::table::column::StructColumns)> {
        self.ingredients().filter_map(|ingredient| {
            let owner = ingredient.as_page_owner()?;
            Some((ingredient.ingredient_index(), owner.columns()))
        })
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn memo_key_input(&self, key: DatabaseKeyIndex) -> Option<IngredientIndex> {
        let (input, columns) = self.table().initialized_owner(key.key_index())?;
        columns.has_query(key.ingredient_index()).then_some(input)
    }

    /// Returns the ingredient at the given index.
    ///
    /// # Safety
    ///
    /// The index must be in-bounds.
    #[inline]
    pub(crate) unsafe fn lookup_ingredient_unchecked(
        &self,
        index: IngredientIndex,
    ) -> &dyn Ingredient {
        // SAFETY: Guaranteed by caller.
        unsafe {
            self.store
                .ingredients_vec
                .get_unchecked(index.as_u32() as usize)
                .as_ref()
        }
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
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .find_map(|(known, fingerprint)| (*known == query).then_some(*fingerprint))
    }

    /// Whether some query's value is saved as the value of `ingredient`: its own walk goes through the
    /// query it fingerprints, so what it reaches is not what every other ingredient's does.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_fingerprint(&self, ingredient: IngredientIndex) -> bool {
        self.cutoffs
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|(_, fingerprint)| *fingerprint == ingredient)
    }

    /// Say how the state this database was restored from cut the ingredients into chunks.
    #[cfg(feature = "persistence")]
    pub(crate) fn set_chunk_plan(&self, plan: Vec<(u32, Vec<crate::chunks::PlannedChunk>)>) {
        *self
            .chunk_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = plan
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
        self.chunk_plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&index.as_u32())
            .cloned()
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
    pub(crate) fn save_ends(&self) -> SaveEnds<'_> {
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
    pub(crate) fn register_cutoff(&self, query: IngredientIndex, fingerprint: IngredientIndex) {
        let mut cutoffs = self
            .cutoffs
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !cutoffs.iter().any(|(known, _)| *known == query) {
            cutoffs.push((query, fingerprint));
        }
    }

    #[allow(unused)]
    pub(crate) fn ingredients(&self) -> impl Iterator<Item = &dyn Ingredient> {
        self.store
            .ingredients_vec
            .iter()
            .map(|ingredient| ingredient.as_ref())
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn drain_deferred_memos(&mut self) -> usize {
        self.store
            .ingredients_vec
            .iter_mut()
            .map(|ingredient| ingredient.drain_deferred_memos())
            .sum()
    }

    /// Starts unwinding the stack if the current revision is cancelled.
    ///
    /// This method can be called by query implementations that perform
    /// potentially expensive computations, in order to speed up propagation of
    /// cancellation.
    ///
    /// Cancellation will automatically be triggered by salsa on any query
    /// invocation.
    #[inline]
    pub(crate) fn unwind_if_revision_cancelled(&self, zalsa_local: &ZalsaLocal) {
        self.event(&|| crate::Event::new(crate::EventKind::WillCheckCancellation));
        if zalsa_local.should_trigger_local_cancellation() {
            zalsa_local.unwind_cancelled();
        }
        if self.runtime().load_cancellation_flag() {
            zalsa_local.unwind_pending_write();
        }
    }
}

/// Semver unstable APIs used by the macro expansions
impl<L: Jars> Zalsa<L> {
    /// **NOT SEMVER STABLE**
    pub fn views(&self) -> &Views {
        &self.views_of
    }

    /// **NOT SEMVER STABLE**
    #[inline]
    pub fn lookup_page_type_id(&self, id: Id) -> TypeId {
        self.table().id_struct_type_id(id)
    }

    /// **NOT SEMVER STABLE**
    #[doc(hidden)]
    #[inline]
    pub fn lookup_jar_by_type<J: Jar>(&self) -> IngredientIndex {
        let jar_type_id = TypeId::of::<J>();

        match self.jar_map.get(&jar_type_id) {
            Some(index) => *index,
            None => jar_not_registered(std::any::type_name::<J>()),
        }
    }

    /// The index of the jar `J` in this storage, if it was registered: for a door that is given a jar from outside, which is to say so and
    /// not to panic.
    #[cfg(feature = "persistence")]
    pub(crate) fn try_lookup_jar_by_type<J: Jar>(&self) -> Option<IngredientIndex> {
        self.jar_map.get(&TypeId::of::<J>()).copied()
    }

    /// Type-erased jar lookup used by shared ingredient cache initialization.
    pub(crate) fn lookup_jar_by_type_id(
        &self,
        jar_type_id: TypeId,
        jar_type_name: &'static str,
    ) -> IngredientIndex {
        match self.jar_map.get(&jar_type_id) {
            Some(index) => *index,
            None => jar_not_registered(jar_type_name),
        }
    }

    /// The first ingredient of the jar `J`, exclusively, with the runtime: the jar and its ingredient are found by one look, so a jar that
    /// this storage does not have is the one failure, and no index is handed out to be looked up again.
    ///
    /// **NOT SEMVER STABLE**
    #[doc(hidden)]
    pub fn lookup_jar_ingredient_mut<J: Jar>(&mut self) -> (&mut dyn Ingredient, &mut Runtime) {
        let ingredient = self
            .jar_map
            .get(&TypeId::of::<J>())
            .and_then(|index| self.store.ingredients_vec.get_mut(index.as_u32() as usize));
        match ingredient {
            Some(ingredient) => (ingredient.as_mut(), &mut self.store.runtime),
            None => jar_not_registered(std::any::type_name::<J>()),
        }
    }

    /// The index that a number from outside is, if this storage has an ingredient at it.
    #[cfg(feature = "persistence")]
    pub(crate) fn admit_ingredient(&self, number: u32) -> Option<IngredientIndex> {
        let index = IngredientIndex::admit(number)?;
        ((number as usize) < self.store.ingredients_vec.len()).then_some(index)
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
        let count = self.store.ingredients_vec.len();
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
            let Some(page_owner) = self.lookup_ingredient(index).as_page_owner() else {
                return Err(RestoreStateError::NotPageOwner { page, index: owner });
            };
            page_owner.push_empty_page(table);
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

    /// Exchanges the borrow of the storage for the guarantees of decoding the ingredient at `index`: an exclusive hold of that
    /// ingredient, and what the decode may use of the rest. Nothing is taken out of the registry, so no position moves, and the borrows
    /// ending is what puts everything back.
    ///
    /// # Panics
    ///
    /// If `index` names no ingredient: restore checks an index from outside before it asks (`restore_ingredient_index`).
    #[cfg(feature = "persistence")]
    pub(crate) fn decoding(
        &mut self,
        index: IngredientIndex,
    ) -> (crate::registry::Lease<'_>, Decoding<'_>) {
        let (lease, others) = self.store.ingredients_vec.split(index);
        (
            lease,
            Decoding {
                table: self.store.runtime.table_mut(),
                restored_dependency_sets: &mut self.store.restored_dependency_sets,
                owner_index: &self.store.owner_index,
                others,
            },
        )
    }

    /// This storage's current revision, as the proof that a table asks for.
    ///
    /// This is the only way to make one, so a table is given a revision by a storage, which says
    /// that it is its own. A table is reached through the storage that owns it in every caller.
    #[inline]
    pub(crate) fn current_revision_of_storage(&self) -> CurrentRevision {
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
    /// Obtaining `&mut Zalsa` through a database first cancels and drains other handles.
    /// Memo references borrow the returned guard, so they cannot survive its release.
    #[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
    #[doc(hidden)]
    pub fn exclusive_memos(&mut self) -> ExclusiveMemos<'_, L> {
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

        for ingredient in &self.ingredients_requiring_reset {
            if let Some(resettable) =
                self.store.ingredients_vec[ingredient.as_u32() as usize].as_resettable_mut()
            {
                resettable.reset_for_new_revision(self.store.runtime.table_mut());
            }
        }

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

    /// **NOT SEMVER STABLE**
    ///
    /// Says to `tracer` every handle that this database keeps: those of every query's memo and of the fields of
    /// every tracked and interned struct. Nothing is run, decoded or changed.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn trace_handles(&mut self, tracer: &mut dyn crate::Tracer) {
        self.exclusive_memos().trace_handles(tracer);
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
        crate::ingredient::LinkedZalsa::all(self)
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
            .filter_map(|ingredient| Some((ingredient.debug_name(), ingredient.slot_count(self)?)))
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
        for layered in self
            .ingredients()
            .filter_map(|ingredient| ingredient.as_layered())
        {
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
    pub fn end_memo_layer(&mut self) -> MemoLayer {
        let started = self.layer_started;
        self.layer_recording = false;
        let mut tainted = FxHashMap::default();
        let mut planned: Vec<OwnedSlots> = Vec::new();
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
            let (slots, replaced) = memos.layer_slots(index, &created, emptied);
            let makers: Vec<Id> = replaced
                .into_iter()
                // A maker whose structs the flip left as they were is what it was: only one whose struct has a field the flip changed is run again.
                .filter(|&id| memos.made_structs_changed_after(index, id, started))
                .collect();
            if !makers.is_empty() {
                layer.stale.push((index, makers));
            }
            if let Some(slots) = slots.filter(|slots| slots.len() > 0) {
                planned.push(slots);
            }
        }
        // What the flip's memos read was said while it was in force: each is kept by that and not with the layer, whether the swap takes it out of its slot or leaves it
        // there (one that read nothing that changed, or had no memo before), in which case it is taken out here: whoever asks with the values it read is given it.
        let pending: Vec<(IngredientIndex, Vec<(Id, crate::variants::Read)>)> = self
            .ingredients()
            .filter_map(|ingredient| ingredient.as_layered())
            .map(|layered| (layered.ingredient_index(), layered.take_pending_variants()))
            .filter(|(_, pending)| !pending.is_empty())
            .collect();
        {
            let mut memos = self.exclusive_memos();
            for mut slots in planned {
                slots.swap(&mut memos);
                layer.entries.push(slots);
            }
        }
        for (index, pending) in pending {
            let mut reads: FxHashMap<Id, crate::variants::Read> = pending.into_iter().collect();
            for slots in layer
                .entries
                .iter_mut()
                .filter(|slots| slots.ingredient_index() == index)
            {
                slots.divert_kept(&mut reads);
            }
            // The keys that are left are in their slots: the slots are emptied, and what was in them is kept.
            if !reads.is_empty() {
                let mut memos = self.exclusive_memos();
                let ids: Vec<Id> = reads.keys().copied().collect();
                if let Some(mut slots) = memos.empty_slots(index, ids) {
                    slots.swap(&mut memos);
                    slots.divert_kept(&mut reads);
                }
            }
            if let Some(layered) = self.lookup_ingredient(index).as_layered() {
                layered.drain_kept();
            }
        }
        // And what the flip wrote in the structs whose fields are put back, after what was found out of date by them is.
        let kept: Vec<OwnedFields> = self
            .ingredients()
            .filter_map(|ingredient| ingredient.as_layered()?.take_kept_fields())
            .collect();
        layer.fields = kept;
        self.exchange_fields(&mut layer.fields);
        self.make_layer_stale(&layer.stale);
        self.hold_layer(layer)
    }

    /// A layer that holds `body`, held by the caller and said by this storage's root walk for as long as it is.
    #[cfg(feature = "persistence")]
    fn hold_layer(&mut self, body: LayerBody) -> MemoLayer {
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
    fn exchange_fields(&mut self, fields: &mut [OwnedFields]) {
        let mut access = self.exclusive_memos();
        for entries in fields {
            access.exchange_fields(entries);
        }
    }

    /// Invalidate makers after restoring the layer's fields. Their old output identities remain
    /// available to replay; this neither removes the memo nor evicts its value.
    #[cfg(feature = "persistence")]
    fn make_layer_stale(&mut self, stale: &[(IngredientIndex, Vec<Id>)]) {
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
    pub fn swap_memo_layer(&mut self, layer: MemoLayer) -> MemoLayer {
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
        layer: MemoLayer,
    ) -> Result<MemoLayer, MemoLayerSwapError> {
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
            ..LayerBody::default()
        };
        self.exchange_fields(&mut swapped.fields);
        {
            let mut memos = self.exclusive_memos();
            for mut slots in body.entries {
                slots.swap(&mut memos);
                swapped.entries.push(slots);
            }
        }
        self.make_layer_stale(&swapped.stale);
        Ok(self.hold_layer(swapped))
    }

    /// Remove every memo keyed directly by these ids (see `Database::forget_memos_for_inputs`).
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    pub fn forget_memos_for_inputs(&mut self, inputs: &[Id]) -> u64 {
        let mut planned = Vec::new();
        for &key in inputs {
            for ingredient in self.table().columns_of(key).queries() {
                if self.lookup_ingredient(ingredient).as_function().is_some() {
                    planned.push(DatabaseKeyIndex::new(ingredient, key));
                }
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
                let closure = memo.header().closure();
                let makes_structs = memo.header().tracked_output_ids().next().is_some();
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
            .map(|executor| {
                self.lookup_ingredient(executor.ingredient_index())
                    .debug_name()
            })
            .collect();
        crate::statistics::note_forgotten(&names);
        let mut taken = Vec::new();
        let mut memos = self.exclusive_memos();
        for executor in planned {
            if let Some(memo) = memos.take(executor) {
                taken.push((executor, memo));
            }
        }
        // What a memo made goes with it, as when the query runs again without making it.
        for (executor, memo) in &taken {
            memo.remove_outputs(self, *executor);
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
    /// fn overlap(storage: &mut Zalsa, key: DatabaseKeyIndex) {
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
            let Some(store) = crate::spill::spill_store() else {
                return Ok(crate::spill::SpillReport::default());
            };
            let mut memos = self.exclusive_memos();
            let mut spills = memos.spills(Some(&*store), ignore_encode_errors);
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
        for ingredient in &self.ingredients_requiring_reset {
            if let Some(resettable) =
                self.store.ingredients_vec[ingredient.as_u32() as usize].as_resettable_mut()
            {
                resettable.reset_for_new_revision(self.store.runtime.table_mut());
            }
        }
    }

    #[inline]
    pub fn ingredient_index(&self, id: Id) -> IngredientIndex {
        self.table().ingredient_index(id)
    }

    #[inline(always)]
    pub fn event(&self, event: &dyn Fn() -> crate::Event) {
        if let Some(callback) = &self.event_callback {
            Self::event_cold(callback, event);
        }
    }

    // Avoid inlining, as events are typically only enabled for debugging purposes. It is given the callback that the caller found, so
    // there is nothing to look for again.
    #[cold]
    #[inline(never)]
    fn event_cold(
        callback: &(dyn Fn(crate::Event) + Send + Sync),
        event: &dyn Fn() -> crate::Event,
    ) {
        callback(event());
    }
}

/// A type-erased `Jar`, used for ingredient registration.
#[derive(Clone, Copy)]
pub struct ErasedJar {
    kind: JarKind,
    type_id: fn() -> TypeId,
    type_name: fn() -> &'static str,
    add: fn(&mut Registrar) -> IngredientIndex,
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

impl ErasedJar {
    /// Performs type-erasure of a given ingredient.
    pub const fn erase<I: HasJar>() -> Self {
        Self {
            kind: I::KIND,
            // This is a false positive of the lint on beta, fixed on nightly.
            // FIXME: Remove this when nightly stabilizes.
            #[allow(clippy::incompatible_msrv)]
            type_id: TypeId::of::<I::Jar>,
            type_name: std::any::type_name::<I::Jar>,
            add: Registrar::add_jar::<I::Jar>,
        }
    }

    pub fn type_name(&self) -> &'static str {
        (self.type_name)()
    }
}

/// A database whose storage has the jar `J`: what constructors and queries say they need in a bound on the database. The index is what the
/// storage says; the proof that goes with it, which says whose storage it is, is [`Session::registered`](crate::Session), because a lifetime
/// does not tell storages apart and the session's brand does.
///
/// For now every database is one, by the lookup behind this, which is made here and not at each use. Narrowing it is how
/// `jar_not_registered` becomes a compile error: a database that names its jars implements this for those jars and no others.
#[doc(hidden)]
pub trait StoresJar<J: Jar> {
    /// The index of the first ingredient of the jar in this database's storage.
    fn jar_index(&self) -> IngredientIndex;
}

impl<Db: ?Sized + Database, J: Jar> StoresJar<J> for Db {
    #[inline]
    fn jar_index(&self) -> IngredientIndex {
        self.zalsa().lookup_jar_by_type::<J>()
    }
}

/// A salsa ingredient that can be registered in the database.
///
/// This trait is implemented for tracked functions and salsa structs.
pub trait HasJar {
    /// The [`Jar`] associated with this ingredient.
    type Jar: Jar;

    /// The [`JarKind`] for `Self::Jar`.
    const KIND: JarKind;
}

// Collect jars statically at compile-time if supported.
#[cfg(feature = "inventory")]
inventory::collect!(ErasedJar);

#[cfg(feature = "inventory")]
pub use inventory::submit as register_jar;

#[cfg(not(feature = "inventory"))]
#[macro_export]
#[doc(hidden)]
macro_rules! register_jar {
    ($($_:tt)*) => {};
}

#[cfg(not(feature = "inventory"))]
pub use crate::register_jar;

/// Given a wide pointer `T`, extracts the data pointer (typed as `U`).
///
/// # Safety
///
/// `U` must be correct type for the data pointer.
pub(crate) unsafe fn transmute_data_ptr<T: ?Sized, U>(t: &T) -> &U {
    let t: *const T = t;
    let u: *const U = t as *const U;
    // SAFETY: the caller must guarantee that `T` is a wide pointer for `U`
    unsafe { &*u }
}

/// Given a wide pointer `T`, extracts the data pointer (typed as `U`).
///
/// # Safety
///
/// `U` must be correct type for the data pointer.
pub(crate) unsafe fn transmute_data_mut_ptr<T: ?Sized, U>(t: &mut T) -> &mut U {
    let t: *mut T = t;
    let u: *mut U = t as *mut U;
    // SAFETY: the caller must guarantee that `T` is a wide pointer for `U`
    unsafe { &mut *u }
}

/// The memos of one state of a flip, by query and key: what a flip changed, kept as it was computed, to be put back in the slots when the state comes back.
///
/// What it holds is said by the root walk of the storage that made it for as long as it is held (see [`Zalsa::trace_handles`]): it is put back
/// into that storage, so what it holds handles to must not be freed meanwhile. The storage keeps a weak reference to the body, so a layer that is
/// dropped is not held, and nothing of it is kept alive.
#[cfg(feature = "persistence")]
#[doc(hidden)]
#[derive(Default)]
pub struct MemoLayer {
    /// Absent only for an empty, default-constructed layer.
    storage: Option<crate::nonce::Nonce<StorageNonce>>,
    body: std::sync::Arc<std::sync::Mutex<LayerBody>>,
}

/// What a layer holds.
#[cfg(feature = "persistence")]
#[derive(Default)]
pub(crate) struct LayerBody {
    entries: Vec<OwnedSlots>,
    /// The memos that made tracked structs and that the flip ran again: made out of date at each swap, and not swapped.
    stale: Vec<(IngredientIndex, Vec<Id>)>,
    /// What the other state's structs hold, for the structs whose fields are swapped.
    fields: Vec<OwnedFields>,
}

/// A memo layer cannot be restored into a different database storage.
/// The rejected layer remains available for restoration into its original storage.
#[cfg(feature = "persistence")]
#[derive(Debug)]
pub struct MemoLayerSwapError {
    layer: MemoLayer,
    location: &'static std::panic::Location<'static>,
}

#[cfg(feature = "persistence")]
impl MemoLayerSwapError {
    /// The caller that attempted the swap, including through `#[track_caller]` helpers.
    pub fn location(&self) -> &'static std::panic::Location<'static> {
        self.location
    }

    /// Recover the layer without losing its retained allocations.
    pub fn into_layer(self) -> MemoLayer {
        self.layer
    }
}

#[cfg(feature = "persistence")]
impl std::fmt::Display for MemoLayerSwapError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "memo layer belongs to a different database storage at {}",
            self.location
        )
    }
}

#[cfg(feature = "persistence")]
impl std::error::Error for MemoLayerSwapError {}

#[cfg(feature = "persistence")]
impl std::fmt::Debug for MemoLayer {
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
impl MemoLayer {
    /// How many memos the layer holds.
    #[doc(hidden)]
    #[must_use]
    pub fn len(&self) -> usize {
        self.body().entries.iter().map(|slots| slots.len()).sum()
    }

    /// Whether it holds none.
    #[doc(hidden)]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn body(&self) -> std::sync::MutexGuard<'_, LayerBody> {
        self.body
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// What the layer holds, which it no longer does: it is put back in a storage, which holds what it gave back in a layer of its own.
    fn into_body(self) -> LayerBody {
        std::mem::take(&mut *self.body())
    }
}

/// What ends a save: the things it decided of what it met are forgotten (see `Zalsa::save_ends`).
#[cfg(feature = "persistence")]
pub(crate) struct SaveEnds<'a>(&'a Zalsa);

#[cfg(feature = "persistence")]
impl Drop for SaveEnds<'_> {
    fn drop(&mut self) {
        crate::rows::RowsIngredient::table_of(self.0).forget_decided();
    }
}

/// The one failure of finding a jar: this storage does not have it, which is a jar that was not registered (a database that was not given
/// it, or a build without `inventory` that has not met it yet).
#[cold]
#[inline(never)]
#[track_caller]
fn jar_not_registered(name: &str) -> ! {
    panic!("ingredient `{name}` was not registered")
}
