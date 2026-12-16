use std::any::{Any, TypeId};
use std::fmt;
use std::ops::IndexMut;

pub mod input_field;
pub mod setter;
pub mod singleton;

use input_field::FieldIngredientImpl;

use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::id::{AsId, FromId, FromIdWithDb};
use crate::ingredient::Ingredient;
use crate::input::singleton::{Singleton, SingletonChoice};
use crate::key::DatabaseKeyIndex;
use crate::plumbing::{self, Jar, ZalsaLocal};
use crate::table::memo::{MemoTable, MemoTableTypes};
use crate::table::{Slot, Table};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Durability, Id, Revision, Runtime};

/// An input struct, and the configuration of the ingredient that holds its fields.
pub trait Struct: AsId + Sized + 'static {
    type Configuration: Configuration<Struct = Self>;
}

pub trait Configuration: Any {
    const DEBUG_NAME: &'static str;
    const FIELD_DEBUG_NAMES: &'static [&'static str];
    const LOCATION: crate::ingredient::Location;

    /// Whether this struct should be persisted with the database.
    const PERSIST: bool;

    /// The singleton state for this input if any.
    type Singleton: SingletonChoice + Send + Sync;

    /// The input struct (which wraps an `Id`)
    type Struct: FromId + AsId + 'static + Send + Sync;

    /// A (possibly empty) tuple of the fields for this struct.
    type Fields: 'static + Send + Sync;

    /// A array of [`Revision`], one per each of the value fields.
    #[cfg(feature = "persistence")]
    type Revisions: Send
        + Sync
        + fmt::Debug
        + IndexMut<usize, Output = Revision>
        + plumbing::serde::Serialize
        + for<'de> plumbing::serde::Deserialize<'de>;

    #[cfg(not(feature = "persistence"))]
    type Revisions: Send + Sync + fmt::Debug + IndexMut<usize, Output = Revision>;

    /// A array of [`Durability`], one per each of the value fields.
    #[cfg(feature = "persistence")]
    type Durabilities: Send
        + Sync
        + fmt::Debug
        + IndexMut<usize, Output = Durability>
        + plumbing::serde::Serialize
        + for<'de> plumbing::serde::Deserialize<'de>;

    #[cfg(not(feature = "persistence"))]
    type Durabilities: Send + Sync + fmt::Debug + IndexMut<usize, Output = Durability>;

    /// Returns the size of any heap allocations in the output value, in bytes.
    fn heap_size(_value: &Self::Fields) -> Option<usize> {
        None
    }

    /// Serialize the fields using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn serialize<S>(value: &Self::Fields, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: plumbing::serde::Serializer;

    /// Deserialize the fields using `serde`.
    ///
    /// Panics if the value is not persistable, i.e. `Configuration::PERSIST` is `false`.
    fn deserialize<'de, D>(deserializer: D) -> Result<Self::Fields, D::Error>
    where
        D: plumbing::serde::Deserializer<'de>;
}

pub struct JarImpl<C: Configuration> {
    _phantom: std::marker::PhantomData<C>,
}

impl<C: Configuration> Default for JarImpl<C> {
    fn default() -> Self {
        Self {
            _phantom: Default::default(),
        }
    }
}

impl<C: Configuration> Jar for JarImpl<C> {
    fn create_ingredients(
        _zalsa: &mut Zalsa,
        struct_index: crate::zalsa::IngredientIndex,
    ) -> Vec<Box<dyn Ingredient>> {
        let struct_ingredient: IngredientImpl<C> = IngredientImpl::new(struct_index);

        std::iter::once(Box::new(struct_ingredient) as _)
            .chain((0..C::FIELD_DEBUG_NAMES.len()).map(|field_index| {
                Box::new(<FieldIngredientImpl<C>>::new(struct_index, field_index)) as _
            }))
            .collect()
    }

    fn id_struct_type_id() -> TypeId {
        TypeId::of::<C::Struct>()
    }
}

pub struct IngredientImpl<C: Configuration> {
    ingredient_index: IngredientIndex,
    singleton: C::Singleton,
    memo_table_types: MemoTableTypes,
    touched: crate::generation::Touched,
    /// The entries written since the ingredient was restored.
    dirty: crate::generation::Dirty,
    /// Set when a write changes the durability of a field: which edges a memo is saved with depends on it.
    durability_changed: crate::generation::Touched,
    _phantom: std::marker::PhantomData<C::Struct>,
}

impl<C: Configuration> IngredientImpl<C> {
    pub fn new(index: IngredientIndex) -> Self {
        Self {
            ingredient_index: index,
            singleton: Default::default(),
            memo_table_types: MemoTableTypes::default(),
            touched: Default::default(),
            dirty: Default::default(),
            durability_changed: Default::default(),
            _phantom: std::marker::PhantomData,
        }
    }

    /// A number for what the fields hold, for [`crate::variants`].
    #[cfg(feature = "persistence")]
    fn fingerprint_of(zalsa: &Zalsa, id: Id) -> Option<u64> {
        if !C::PERSIST {
            return None;
        }
        let fields = &Self::data(zalsa, id).fields;
        crate::variants::of_serialized(|serializer| C::serialize(fields, serializer))
    }

    fn data(zalsa: &Zalsa, id: Id) -> &Value<C> {
        zalsa.table().get(id)
    }

    fn data_raw(table: &Table, id: Id) -> *mut Value<C> {
        table.get_raw(id)
    }

    pub fn database_key_index(&self, id: Id) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id)
    }

    pub fn new_input(
        &self,
        zalsa: &Zalsa,
        zalsa_local: &ZalsaLocal,
        fields: C::Fields,
        revisions: C::Revisions,
        durabilities: C::Durabilities,
    ) -> C::Struct {
        self.new_input_slot(zalsa, zalsa_local, fields, revisions, durabilities)
            .0
    }

    /// [`Self::new_input`], and the slot it made.
    #[inline(always)]
    pub(crate) fn new_input_slot<'db>(
        &self,
        zalsa: &'db Zalsa,
        zalsa_local: &ZalsaLocal,
        fields: C::Fields,
        revisions: C::Revisions,
        durabilities: C::Durabilities,
    ) -> (C::Struct, &'db Value<C>) {
        self.touched.touch();
        let (id, value) = self.singleton.with_scope(|| {
            zalsa_local.allocate(zalsa, self.ingredient_index, &self.memo_table_types, |_| {
                Value::<C> {
                    fields,
                    revisions,
                    durabilities,
                    memos: MemoTable::default(),
                }
            })
        });

        (FromIdWithDb::from_id(id, zalsa), value)
    }

    /// Change the value of the field `field_index` to a new value.
    ///
    /// # Parameters
    ///
    /// * `runtime`, the salsa runtiem
    /// * `id`, id of the input struct
    /// * `field_index`, index of the field that will be changed
    /// * `durability`, durability of the new value. If omitted, uses the durability of the previous value.
    /// * `setter`, function that modifies the fields tuple; should only modify the element for `field_index`
    ///
    /// # Panics
    ///
    /// Panics if the field's current durability is [`Durability::NEVER_CHANGE`].
    pub fn set_field<R>(
        &mut self,
        runtime: &mut Runtime,
        id: C::Struct,
        field_index: usize,
        durability: Option<Durability>,
        setter: impl FnOnce(&mut C::Fields) -> R,
    ) -> R {
        self.touched.touch();
        let id: Id = id.as_id();
        self.dirty.mark(id.as_bits());

        let data_raw = Self::data_raw(runtime.table(), id);

        // SAFETY: We hold `&mut` on the runtime so no `&`-references can be active.
        // Also, we don't access any other data from the table while `r` is active.
        let data = unsafe { &mut *data_raw };

        crate::statistics::note_input_write(C::DEBUG_NAME);
        crate::tracing::diag!(DEBUG, target: "salsa::write",
            input = C::DEBUG_NAME,
            field = C::FIELD_DEBUG_NAMES[field_index],
            key = id.as_bits(),
            durability = ?data.durabilities[field_index],
            revision = ?runtime.current_revision(),
            "an input is written"
        );

        assert_ne!(
            data.durabilities[field_index],
            Durability::NEVER_CHANGE,
            "never-changing inputs cannot be mutated"
        );

        data.revisions[field_index] = runtime.current_revision();

        let field_durability = &mut data.durabilities[field_index];
        if *field_durability != Durability::MIN {
            runtime.report_tracked_write(*field_durability);
        }
        if durability.is_some_and(|new| new != *field_durability) {
            self.durability_changed.touch();
        }
        *field_durability = durability.unwrap_or(*field_durability);

        setter(&mut data.fields)
    }

    /// Get the singleton input previously created (if any).
    #[doc(hidden)]
    pub fn get_singleton_input(&self, zalsa: &Zalsa) -> Option<C::Struct>
    where
        C: Configuration<Singleton = Singleton>,
    {
        self.singleton
            .index()
            .map(|id| FromIdWithDb::from_id(id, zalsa))
    }

    /// Access field of an input.
    /// Note that this function returns the entire tuple of value fields.
    /// The caller is responsible for selecting the appropriate element.
    pub fn field<'db>(
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        id: C::Struct,
        field_index: usize,
    ) -> &'db C::Fields {
        let id = id.as_id();
        let (ingredient_index, value) = zalsa.table().get_with_ingredient_index::<Value<C>>(id);
        Self::read_field(zalsa_local, ingredient_index, id, value, field_index)
    }

    /// Finds the slot of `id` and the ingredient it belongs to, for a session to keep.
    #[inline]
    pub fn resolve(zalsa: &Zalsa, id: Id) -> Resolved<'_, C> {
        let (ingredient, value) = zalsa.table().get_with_ingredient_index::<Value<C>>(id);
        Resolved { ingredient, value }
    }

    /// [`Self::field`] for a session that found the slot of `id`.
    #[inline(always)]
    pub fn field_in<'db>(
        zalsa_local: &ZalsaLocal,
        id: Id,
        resolved: Resolved<'db, C>,
        field_index: usize,
    ) -> &'db C::Fields {
        Self::read_field(
            zalsa_local,
            resolved.ingredient,
            id,
            resolved.value,
            field_index,
        )
    }

    /// [`Self::field`] for a caller that has the slot of `id` and the ingredient it belongs to.
    #[inline(always)]
    pub(crate) fn read_field<'db>(
        zalsa_local: &ZalsaLocal,
        ingredient_index: IngredientIndex,
        id: Id,
        value: &'db Value<C>,
        field_index: usize,
    ) -> &'db C::Fields {
        let field_ingredient_index = ingredient_index.successor(field_index);
        let durability = value.durabilities[field_index];
        let revision = value.revisions[field_index];
        zalsa_local.report_tracked_read_simple(
            DatabaseKeyIndex::new(field_ingredient_index, id),
            durability,
            revision,
        );
        &value.fields
    }

    /// Returns all data corresponding to the input struct.
    pub fn entries<'db>(&'db self, zalsa: &'db Zalsa) -> impl Iterator<Item = StructEntry<'db, C>> {
        zalsa
            .table()
            .slots_of::<Value<C>>()
            .map(|(id, value)| StructEntry {
                value,
                key: self.database_key_index(id),
            })
    }

    /// Peek at the field values without recording any read dependency.
    /// Used for debug printouts.
    pub fn leak_fields<'db>(&'db self, zalsa: &'db Zalsa, id: C::Struct) -> &'db C::Fields {
        let id = id.as_id();
        let value = Self::data(zalsa, id);
        &value.fields
    }
}

/// An input struct entry.
pub struct StructEntry<'db, C>
where
    C: Configuration,
{
    #[cfg_attr(not(feature = "salsa_unstable"), allow(dead_code))]
    value: &'db Value<C>,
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

    /// Returns the input struct.
    pub fn as_struct(&self) -> C::Struct {
        FromId::from_id(self.key.key_index())
    }

    #[cfg(feature = "salsa_unstable")]
    pub fn value(&self) -> &'db Value<C> {
        self.value
    }
}

impl<C: Configuration> crate::ingredient::PageOwner for IngredientImpl<C> {
    fn initialize_memo_types(&mut self, types: MemoTableTypes) {
        self.memo_table_types.initialize(types);
    }
}

impl<C: Configuration> IngredientImpl<C> {
    /// The memo types of the pages this ingredient allocates.
    #[cfg(feature = "persistence")]
    pub(crate) fn memo_table_types(&self) -> &MemoTableTypes {
        &self.memo_table_types
    }
}

impl<C: Configuration> Ingredient for IngredientImpl<C> {
    #[cfg(feature = "persistence")]
    fn inspect_ids(&self, inspection: &crate::zalsa::MemoInspection<'_>) -> Vec<Id> {
        self.entries(inspection.storage())
            .map(|entry| entry.key.key_index())
            .collect()
    }

    #[cfg(feature = "persistence")]
    fn trace_values(
        &self,
        inspection: &crate::zalsa::MemoInspection<'_>,
        tracer: &mut dyn crate::Tracer,
    ) {
        inspection.assert_ingredient(self);
        // An input holds no handle (its fields are `'static`), and queries of it keep their memos in its slot.
        for entry in self.entries(inspection.storage()) {
            crate::table::Table::inspected_memos(inspection, entry.key.key_index())
                .trace_memos(inspection, tracer);
        }
    }

    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(&self, inspection: &crate::zalsa::MemoInspection<'_>, id: Id) -> bool {
        let _value = inspection.storage().table().get::<Value<C>>(id);
        id.generation() == 0
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn maybe_changed_after(
        &self,
        _db: crate::key::DbAndStorage<'_>,
        _input: Id,
        _revision: Revision,
    ) -> VerifyResult {
        // Input ingredients are just a counter, they store no data, they are immortal.
        // Their *fields* are stored in function ingredients elsewhere.
        panic!("nothing should ever depend on an input struct directly")
    }

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        _reader: &crate::zalsa::MemoReader<'_>,
        _edge: QueryEdge,
        _serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) {
        panic!("nothing should ever depend on an input struct directly")
    }

    fn flatten_cycle_head_dependencies(
        &self,
        _zalsa: &Zalsa,
        _id: Id,
        _flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
        panic!("nothing should ever depend on an input struct directly")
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

    /// Returns memory usage information about any inputs.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        inspection: &crate::zalsa::MemoInspection<'_>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        inspection.assert_ingredient(self);
        let memory_usage = self
            .entries(inspection.storage())
            .map(|entry| entry.value.memory_usage(inspection, entry.key.key_index()))
            .collect();

        Some(memory_usage)
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    fn should_serialize(&self, zalsa: &Zalsa) -> bool {
        C::PERSIST && self.entries(zalsa).next().is_some()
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
            _ingredient: self,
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
}

#[cfg(feature = "persistence")]
impl<C: Configuration> crate::ingredient::PersistIngredient for IngredientImpl<C> {
    fn shared_memo_ids(&self, zalsa: &Zalsa) -> Vec<Id> {
        self.entries(zalsa)
            .map(|entry| entry.key.key_index())
            .collect()
    }
    fn unchanged_since_restore(&self) -> bool {
        !self.touched.is_touched()
    }
    fn touched_by(&self) -> Option<String> {
        self.touched.touched_by()
    }
    fn mark_restored(&self) {
        self.dirty.restored();
        self.touched.clear();
        self.durability_changed.clear();
    }
    fn changed_durability_by(&self) -> Option<String> {
        self.durability_changed.touched_by()
    }
    fn changed_durability(&self) -> bool {
        self.durability_changed.is_touched()
    }
}

impl<C: Configuration> std::fmt::Debug for IngredientImpl<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("index", &self.ingredient_index)
            .finish()
    }
}

/// The slot of an input and the ingredient it belongs to, found once.
pub struct Resolved<'db, C: Configuration> {
    ingredient: IngredientIndex,
    value: &'db Value<C>,
}

impl<'db, C: Configuration> Resolved<'db, C> {
    pub(crate) fn new(ingredient: IngredientIndex, value: &'db Value<C>) -> Self {
        Self { ingredient, value }
    }
}

impl<C: Configuration> Clone for Resolved<'_, C> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Resolved<'_, C> {}

#[derive(Debug)]
pub struct Value<C>
where
    C: Configuration,
{
    /// Fields of this input struct.
    ///
    /// They can change across revisions, but they do not change within
    /// a particular revision.
    fields: C::Fields,

    /// Revisions of the fields.
    revisions: C::Revisions,

    /// Durabilities of the fields.
    durabilities: C::Durabilities,

    /// Memos
    memos: MemoTable,
}

impl<C> Value<C>
where
    C: Configuration,
{
    /// Fields of this tracked struct.
    ///
    /// They can change across revisions, but they do not change within
    /// a particular revision.
    #[cfg(feature = "salsa_unstable")]
    pub fn fields(&self) -> &C::Fields {
        &self.fields
    }

    /// Returns memory usage information about the input that `self` is the slot `id` of.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        inspection: &crate::zalsa::MemoInspection<'_>,
        id: Id,
    ) -> crate::database::SlotInfo {
        let heap_size = C::heap_size(&self.fields);
        let (memo_array_bytes, memos) = inspection.memo_memory_usage(id);

        crate::database::SlotInfo {
            debug_name: C::DEBUG_NAME,
            size_of_metadata: std::mem::size_of::<Self>() - std::mem::size_of::<C::Fields>()
                + memo_array_bytes,
            size_of_fields: std::mem::size_of::<C::Fields>(),
            heap_size_of_fields: heap_size,
            memos,
        }
    }
}

pub trait HasBuilder {
    type Builder;
}

// SAFETY: `Value<C>` is our private type branded over the unique configuration `C`.
unsafe impl<C> Slot for Value<C>
where
    C: Configuration,
{
    #[inline(always)]
    unsafe fn memos(
        this: *const Self,
        _current_revision: Revision,
    ) -> *const crate::table::memo::MemoTable {
        // SAFETY: The caller provides a valid slot pointer; input slots are not reused or deleted.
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

#[cfg(feature = "persistence")]
mod persistence {
    use std::fmt;

    use serde::ser::{SerializeMap, SerializeStruct};
    use serde::{Deserialize, de};

    use super::{Configuration, IngredientImpl, Value};
    use crate::Id;
    use crate::input::singleton::SingletonChoice;
    use crate::plumbing::Ingredient;
    use crate::table::memo::MemoTable;
    use crate::zalsa::Zalsa;

    pub(super) struct SerializeIngredient<'db, C>
    where
        C: Configuration,
    {
        pub inspection: &'db crate::zalsa::MemoInspection<'db>,
        pub _ingredient: &'db IngredientImpl<C>,
    }

    impl<C> serde::Serialize for SerializeIngredient<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let zalsa = self.inspection.storage();

            let blobs = crate::blob::writing();
            let entries: Vec<(Id, &Value<C>)> = zalsa.table().slots_of::<Value<C>>().collect();

            // How the state this was restored from cut the entries into chunks, when it said: a run of entries that is
            // one of them and that nothing has written since is one entry, a marker that says which (see
            // [`crate::chunks`]).
            let plan = zalsa.chunk_plan_of(self._ingredient.ingredient_index);
            // For each run of the entries, the chunk of the plan it is, or else one entry.
            let mut runs: Vec<(usize, Option<usize>)> = Vec::new();
            if let Some(plan) = plan.as_ref().filter(|plan| !plan.is_empty()) {
                let keys: Vec<String> = entries
                    .iter()
                    .map(|(id, _)| crate::chunks::number_key(id.as_bits()))
                    .collect();
                let clean: Vec<bool> = entries
                    .iter()
                    .map(|(id, _)| self._ingredient.dirty.is_as_restored(id.as_bits()))
                    .collect();
                let first: crate::hash::FxHashMap<&str, usize> = plan
                    .iter()
                    .enumerate()
                    .map(|(index, chunk)| (chunk.first_key.as_str(), index))
                    .collect();
                let mut at = 0;
                while at < entries.len() {
                    if clean[at]
                        && let Some(&index) = first.get(keys[at].as_str())
                    {
                        let chunk = &plan[index];
                        let end =
                            at.saturating_add(usize::try_from(chunk.entries).unwrap_or(usize::MAX));
                        if end <= entries.len()
                            && clean[at..end].iter().all(|clean| *clean)
                            && crate::chunks::key_digest(keys[at..end].iter().map(String::as_str))
                                == chunk.keys
                        {
                            runs.push((at, Some(index)));
                            at = end;
                            continue;
                        }
                    }
                    runs.push((at, None));
                    at += 1;
                }
            } else {
                runs.extend((0..entries.len()).map(|at| (at, None)));
            }

            let mut map = serializer.serialize_map(Some(runs.len()))?;
            for (at, reused) in runs {
                if let Some(index) = reused {
                    map.serialize_entry(&format!("{}{index}", crate::chunks::REUSED_PREFIX), &())?;
                    continue;
                }
                let (id, value) = entries[at];
                crate::blob::serialize_entry(
                    &mut map,
                    blobs,
                    &id.as_bits(),
                    value,
                    serde::ser::Error::custom,
                )?;
            }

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
            let mut value = serializer.serialize_struct("Value", 3)?;

            let Value {
                fields,
                revisions,
                durabilities,
                memos: _,
            } = self;

            value.serialize_field("durabilities", &durabilities)?;
            value.serialize_field("revisions", &revisions)?;
            value.serialize_field("fields", &SerializeFields::<C>(fields))?;

            value.end()
        }
    }

    struct SerializeFields<'db, C: Configuration>(&'db C::Fields);

    impl<C> serde::Serialize for SerializeFields<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            C::serialize(self.0, serializer)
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

            while let Some(id) = access.next_key::<u64>()? {
                let value: DeserializeValue<C> = crate::blob::next_value(&mut access, blobs)?;
                let id = crate::restore::restored_id::<M::Error>(id)?;
                let value = Value::<C> {
                    fields: value.fields.0,
                    revisions: value.revisions,
                    durabilities: value.durabilities,
                    memos: MemoTable::default(),
                };

                // Initialize the slot, and the page that holds it if it is the first.
                let (allocated_id, ()) = ingredient.singleton.try_with_scope(
                    || crate::restore::duplicate_singleton::<M::Error>(id),
                    || {
                        let (allocated, _) = zalsa
                            .table_mut()
                            .allocate_restored::<Value<C>>(
                                id,
                                ingredient.ingredient_index(),
                                ingredient.memo_table_types(),
                                value,
                            )
                            .map_err(|error| {
                                crate::restore::allocation_error::<M::Error>(id, error)
                            })?;
                        Ok((allocated, ()))
                    },
                )?;

                if allocated_id != id {
                    return Err(crate::restore::out_of_order_slot(id, allocated_id));
                }
            }

            Ok(())
        }
    }

    #[derive(Deserialize)]
    #[serde(rename = "Value")]
    pub struct DeserializeValue<C: Configuration> {
        durabilities: C::Durabilities,
        revisions: C::Revisions,
        #[serde(bound = "C: Configuration")]
        fields: DeserializeFields<C>,
    }

    struct DeserializeFields<C: Configuration>(C::Fields);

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
