use crate::Database;
use std::any::Any;
use std::fmt;
use std::ops::IndexMut;

pub mod input_field;
pub mod setter;
pub mod singleton;

use input_field::FieldIngredientImpl;

use crate::function::VerifyResult;
use crate::id::AsId;
use crate::ingredient::Ingredient;
use crate::input::singleton::{Singleton, SingletonChoice};
use crate::key::DatabaseKeyIndex;
use crate::plumbing::{self, Jar};
use crate::table::Slot;
use crate::table::column::StructColumns;
use crate::table::owned::OwnedPages;
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::{Durability, Id, Revision, Runtime};

/// An input struct, and the configuration of the ingredient that holds its fields.
pub trait Struct: AsId + Sized + 'static {
    type Configuration: Configuration<Struct = Self>;
}

pub trait Configuration: Any + Sized {
    const DEBUG_NAME: &'static str;
    const FIELD_DEBUG_NAMES: &'static [&'static str];
    const LOCATION: crate::ingredient::Location;

    /// Whether this struct should be persisted with the database.
    const PERSIST: bool;

    /// The singleton state for this input if any.
    type Singleton: SingletonChoice + Send + Sync;

    /// The input struct (which wraps an `Id`)
    type Struct: crate::id::FromMinted<Kind = crate::table::column::One<Value<Self>>>
        + crate::id::Tagged<Kind = crate::table::column::One<Value<Self>>>
        + AsId
        + 'static
        + Send
        + Sync;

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
        + crate::durability::DurabilitiesOfAState;

    #[cfg(not(feature = "persistence"))]
    type Durabilities: Send + Sync + fmt::Debug + IndexMut<usize, Output = Durability>;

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
        let struct_ingredient: IngredientImpl<C> =
            IngredientImpl::new(struct_index, columns.unwrap_or_default());

        let field_ingredients = crate::storage_layout::Fields::new(|field_index| {
            <FieldIngredientImpl<C>>::new(struct_index, field_index as usize)
        });

        crate::storage_layout::Pair(struct_ingredient, field_ingredients)
    }
}

pub struct IngredientImpl<C: Configuration> {
    ingredient_index: IngredientIndex,
    singleton: C::Singleton,
    columns: StructColumns,
    /// The slots of the inputs, in typed pages that this ingredient owns; the table has their headers.
    pages: OwnedPages<Value<C>>,
    touched: crate::generation::Touched,
    /// The entries written since the ingredient was restored.
    dirty: crate::generation::Dirty,
    /// Set when a write changes the durability of a field: which edges a memo is saved with depends on it.
    durability_changed: crate::generation::Touched,
    _phantom: std::marker::PhantomData<C::Struct>,
}

impl<C: Configuration> IngredientImpl<C> {
    pub fn new(index: IngredientIndex, columns: StructColumns) -> Self {
        Self {
            ingredient_index: index,
            singleton: Default::default(),
            columns,
            pages: OwnedPages::new(),
            touched: Default::default(),
            dirty: Default::default(),
            durability_changed: Default::default(),
            _phantom: std::marker::PhantomData,
        }
    }

    /// A number for what the fields hold, for [`crate::variants`].
    #[cfg(feature = "persistence")]
    pub(super) fn fingerprint_of<Db: Database>(&self, zalsa: &Zalsa<Db>, id: Id) -> Option<u64> {
        if !C::PERSIST {
            return None;
        }
        let fields = &self.data(zalsa, id)?.fields;
        let rows = crate::rows::RowWriter::into_nothing();
        crate::variants::of_serialized(|serializer| C::serialize(fields, &rows, serializer))
    }

    /// The value that the key `id` of a table names, if the table names one of this input: a key that came from a saved state is only as
    /// good as the state, and it names nothing here if the state's pages do not have it.
    pub(super) fn data<'db, Db: Database>(
        &'db self,
        _zalsa: &'db Zalsa<Db>,
        id: Id,
    ) -> Option<&'db Value<C>> {
        self.pages.get(id)
    }

    pub fn database_key_index<K>(&self, id: Id<K>) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id.erase())
    }

    /// Makes an input, and gives back the slot it made.
    #[inline(always)]
    pub(crate) fn new_input_slot<
        'db,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        fields: C::Fields,
        revisions: C::Revisions,
        durabilities: C::Durabilities,
    ) -> <C::Singleton as SingletonChoice>::Made<(C::Struct, &'db Value<C>)> {
        self.touched.touch();
        let made = self.singleton.with_scope(|| {
            zalsa_local.allocate(
                zalsa,
                self.ingredient_index,
                &self.columns,
                &self.pages,
                |_| Value::<C> {
                    fields,
                    revisions,
                    durabilities,
                },
            )
        });

        <C::Singleton as SingletonChoice>::made(made, |(id, value)| {
            (crate::id::FromMinted::from_minted(id), value)
        })
    }

    /// The right to write the field `field_index` of the input `tag`, or the refusal that the field never changes: the durability of
    /// the field is what says, and it is read here once, so that what writes does not check it again.
    pub fn writable(
        &mut self,
        tag: Id<<C::Struct as crate::id::Tagged>::Kind>,
        field_index: usize,
    ) -> Result<Writable<'_, C>, crate::durability::NeverChanges> {
        let changeable = self.pages.at(tag).durabilities[field_index].changeable()?;
        Ok(Writable {
            ingredient: self,
            tag,
            field_index,
            changeable,
        })
    }

    /// Get the singleton input previously created (if any).
    #[doc(hidden)]
    pub fn get_singleton_input(&self) -> Option<C::Struct>
    where
        C: Configuration<Singleton = Singleton>,
    {
        self.singleton
            .index()
            .and_then(|id| self.pages.get_tagged(id))
            .map(|(tag, _)| crate::id::FromMinted::from_minted(tag))
    }

    /// The singleton, if it was made, as the key that says which database it is of: that of the storage it was found in.
    pub fn singleton_of<Db: Database + crate::Identity>(
        &self,
        _storage: &crate::zalsa::Zalsa<Db>,
    ) -> Option<crate::Detached<C::Struct, Db::Is>>
    where
        C: Configuration<Singleton = Singleton>,
        C::Struct:
            crate::salsa_struct::SalsaStructInDb<Shape = <C::Struct as crate::id::Tagged>::Kind>,
    {
        self.get_singleton_input()
            .map(|key| crate::Detached::of_id(crate::id::Tagged::tag(key)))
    }

    /// Finds the slot of `id` and the ingredient it belongs to, for a session to keep.
    #[inline]
    pub fn resolve<'db, Db: Database>(
        &'db self,
        _zalsa: &'db Zalsa<Db>,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> Resolved<'db, C> {
        Resolved {
            ingredient: self.ingredient_index,
            value: self.pages.at(tag),
        }
    }

    /// [`Self::resolve`] for an id that nothing has proved: nothing if it is no slot of this ingredient.
    #[inline]
    pub fn resolve_if_of<'db, Db: Database>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        id: Id,
    ) -> Option<Resolved<'db, C>> {
        let _ = zalsa;
        Some(Resolved {
            ingredient: self.ingredient_index,
            value: self.pages.get(id)?,
        })
    }

    /// Reads a field for a session that found the slot of `id`.
    #[inline(always)]
    pub fn field_in<
        'db,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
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
    pub(crate) fn read_field<
        'db,
        Db: Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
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
    pub fn entries<'db>(&'db self) -> impl Iterator<Item = StructEntry<'db, C>> {
        self.pages.iter().map(|(id, value)| StructEntry {
            value,
            key: self.database_key_index(id.erase()),
            tag: id,
        })
    }

    /// The guard of the slot `tag` names, which this storage made.
    #[inline(always)]
    pub fn guard(
        &self,
        tag: Id<crate::table::column::One<Value<C>>>,
    ) -> crate::table::column::SlotGuard<'_, crate::table::column::One<Value<C>>> {
        self.pages.at_guarded(tag).1
    }

    /// Peek at the field values without recording any read dependency. Used for debug printouts.
    pub fn leak_fields(&self, s: C::Struct) -> &C::Fields {
        &self.pages.at(crate::id::Tagged::tag(s)).fields
    }
}

/// The right to write one field of one input, which [`IngredientImpl::writable`] gives when the field can change. It holds the ingredient
/// exclusively, so the field is as it was when the right was given, and writing spends it.
pub struct Writable<'a, C: Configuration> {
    ingredient: &'a mut IngredientImpl<C>,
    tag: Id<<C::Struct as crate::id::Tagged>::Kind>,
    field_index: usize,
    /// The durability the field has, which is not one that never changes.
    changeable: crate::durability::Changeable,
}

impl<C: Configuration> Writable<'_, C> {
    /// Change the value of the field to a new value, and say what the write did.
    ///
    /// * `runtime`, the levels of durability that the write raises
    /// * `now`, the revision that the write takes effect at, which is the present
    /// * `durability`, durability of the new value. If omitted, uses the durability of the previous value.
    /// * `setter`, function that modifies the fields tuple; should only modify the element for the field
    pub fn write<R>(
        self,
        runtime: &mut Runtime,
        now: crate::zalsa::CurrentRevision,
        durability: Option<Durability>,
        setter: impl FnOnce(&mut C::Fields) -> R,
    ) -> Written<R> {
        let Self {
            ingredient,
            tag,
            field_index,
            changeable,
        } = self;
        ingredient.touched.touch();
        let id: Id = tag.erase();
        ingredient.dirty.mark(id.as_bits());

        // The ingredient is held exclusively: it is the only access to the pages.
        let data = ingredient.pages.at_mut(tag);

        runtime.counts_mut().note_input_write(C::DEBUG_NAME);
        crate::tracing::diag!(DEBUG, target: "salsa::write",
            input = C::DEBUG_NAME,
            field = C::FIELD_DEBUG_NAMES[field_index],
            key = id.as_bits(),
            durability = ?data.durabilities[field_index],
            revision = ?now.revision(),
            "an input is written"
        );

        data.revisions[field_index] = now.revision();

        // The levels that the value could have been depended on at are raised, by the durability it has until this write.
        let raised = runtime.report_tracked_write(changeable, now);
        let field_durability = &mut data.durabilities[field_index];
        if durability.is_some_and(|new| new != *field_durability) {
            ingredient.durability_changed.touch();
        }
        *field_durability = durability.unwrap_or(*field_durability);
        let durability = *field_durability;

        Written {
            previous: setter(&mut data.fields),
            durability,
            raised,
        }
    }
}

/// What a write did: the value it replaced, the durability the field has now, and what it raised of the runtime. Only a write makes one,
/// so it is the word of the write that all of it was done.
pub struct Written<T> {
    previous: T,
    durability: Durability,
    raised: crate::runtime::Raised,
}

impl<T> Written<T> {
    /// The value that the write replaced.
    pub fn previous(&self) -> &T {
        &self.previous
    }

    /// The value that the write replaced.
    pub fn into_previous(self) -> T {
        self.previous
    }

    /// The revision that the write took effect at.
    pub fn revision(&self) -> Revision {
        self.raised.revision()
    }

    /// The durability the field has after the write.
    pub fn durability(&self) -> Durability {
        self.durability
    }

    /// The levels of durability that the write raised.
    pub fn raised(&self) -> crate::runtime::Raised {
        self.raised
    }
}

impl<T> fmt::Debug for Written<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Written")
            .field("revision", &self.revision())
            .field("durability", &self.durability)
            .field("raised", &self.raised)
            .finish_non_exhaustive()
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

    /// Returns the input struct.
    pub fn as_struct(&self) -> C::Struct {
        crate::id::FromMinted::from_minted(self.tag)
    }

    #[cfg(feature = "salsa_unstable")]
    pub fn value(&self) -> &'db Value<C> {
        self.value
    }
}

#[cfg(feature = "persistence")]
impl<C: Configuration> IngredientImpl<C> {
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

impl<C: Configuration, Db: Database> Ingredient<Db> for IngredientImpl<C> {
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

    fn entry_keys(&self, _zalsa: crate::ingredient::OwnZalsa<'_, Db>) -> Vec<DatabaseKeyIndex> {
        self.entries().map(|entry| entry.key()).collect()
    }

    #[cfg(feature = "persistence")]
    fn inspect_ids(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id<Self::Key>> {
        let result: Vec<Id> = self.entries().map(|entry| entry.key.key_index()).collect();
        result.into_iter().map(Id::of_kind).collect()
    }

    #[cfg(feature = "persistence")]
    fn inspect_slot_matches(
        &self,
        _slots: crate::zalsa::SlotsStable<'_>,
        id: Id<Self::Key>,
    ) -> bool {
        let id = id.erase();
        self.pages.get(id).is_some() && id.generation() == 0
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn maybe_changed_after<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        _input: Id<Self::Key>,
        _revision: Revision,
    ) -> VerifyResult {
        // Input ingredients are just a counter, they store no data, they are immortal.
        // Their *fields* are stored in function ingredients elsewhere.
        // Nothing makes an edge to an input struct: what is read of one is a field. If one is found, what it holds is not known, which is
        // what changed means: the query that has the edge runs again.
        debug_assert!(
            false,
            "nothing should ever depend on an input struct directly"
        );
        VerifyResult::changed()
    }

    fn debug_name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    fn class(&self) -> crate::leaf::Class {
        crate::leaf::Class::Other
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

    /// Returns memory usage information about any inputs.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        let memory_usage = self
            .entries()
            .map(|entry| entry.value.memory_usage(inspection, entry.key.key_index()))
            .collect();

        Some(memory_usage)
    }

    fn is_persistable(&self) -> bool {
        C::PERSIST
    }

    fn should_serialize(&self, _zalsa: &Zalsa<Db>) -> bool {
        C::PERSIST && self.entries().next().is_some()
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
                _ingredient: self,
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
}

#[cfg(feature = "persistence")]
impl<C: Configuration, Db: Database> crate::ingredient::PersistIngredient<Db>
    for IngredientImpl<C>
{
    fn shared_memo_ids(&self, _zalsa: crate::ingredient::OwnZalsa<'_, Db>) -> Vec<Id> {
        self.entries().map(|entry| entry.key.key_index()).collect()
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
    fn memory_usage<Db: Database>(
        &self,
        inspection: crate::zalsa::IngredientInspection<'_, Db>,
        id: Id,
    ) -> crate::database::SlotInfo {
        let heap_size = C::heap_size(&self.fields);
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

pub trait HasBuilder {
    type Builder;
}

impl<C> Slot for Value<C>
where
    C: Configuration,
{
    fn id_struct_type_id() -> std::any::TypeId {
        std::any::TypeId::of::<C::Struct>()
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
    use crate::input::singleton::SingletonChoice;

    pub(super) struct SerializeIngredient<'db, C, Db: Database>
    where
        C: Configuration,
    {
        pub inspection: crate::zalsa::IngredientInspection<'db, Db>,
        /// The form the entries are saved in, which the state being saved says.
        pub form: crate::blob::Form,
        pub _ingredient: &'db IngredientImpl<C>,
    }

    impl<C, Db: Database> serde::Serialize for SerializeIngredient<'_, C, Db>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let zalsa = self.inspection.storage();

            let mut writer = crate::blob::Writer::new(self.form);
            // The fields of a struct are not written with rows of their own: what names a row is a value that a query returns.
            let rows = crate::rows::RowWriter::into_nothing();
            let entries: Vec<(Id, &Value<C>)> = self
                ._ingredient
                .pages
                .iter()
                .map(|(id, value)| (id.erase(), value))
                .collect();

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
                writer.entry(
                    &mut map,
                    &id.as_bits(),
                    &SavedValue(value, &rows),
                    serde::ser::Error::custom,
                )?;
            }

            map.end()
        }
    }

    /// A value as it is saved, with the writer that its fields are written with.
    struct SavedValue<'a, 't, C: Configuration>(&'a Value<C>, &'a crate::rows::RowWriter<'t>);

    impl<C> serde::Serialize for SavedValue<'_, '_, C>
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
            } = self.0;

            value.serialize_field("durabilities", &durabilities)?;
            value.serialize_field("revisions", &revisions)?;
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
                // The fields of a struct name no rows: they are read with a reader of none.
                let none = crate::rows::RowTable::default();
                let rows = crate::rows::RowReader::new(&none);

                while let Some(id) = access.next_key::<u64>()? {
                    let value = crate::restore::refused!(crate::blob::next_seed(
                        &mut access,
                        form,
                        DeserializeValueSeed::<C>::new(&rows),
                    )?);
                    let id = crate::restore::refused!(crate::restore::restored_id(id));
                    let durabilities = crate::restore::refused!(
                        <C::Durabilities as crate::durability::DurabilitiesOfAState>::restore(
                            value.durabilities
                        )
                    );
                    let value = Value::<C> {
                        fields: value.fields,
                        revisions: value.revisions,
                        durabilities,
                    };

                    // Initialize the slot, in the page that the saved state made for it.
                    let allocated = ingredient.singleton.try_with_scope(
                        || crate::restore::duplicate_singleton(id),
                        || {
                            let allocated = zalsa
                                .table_mut()
                                .allocate_restored_owned(
                                    &ingredient.pages,
                                    ingredient.ingredient_index,
                                    id,
                                    |_| value,
                                )
                                .map_err(|error| crate::restore::allocation_error(id, error))?;
                            Ok((allocated.0.erase(), ()))
                        },
                    );
                    let (allocated_id, ()) = crate::restore::refused!(allocated);

                    if allocated_id != id {
                        return Ok(Err(crate::restore::out_of_order_slot(id, allocated_id)));
                    }
                }

                Ok(Ok(()))
            })
        }
    }

    crate::persist::saved_value! {
        pub struct DeserializeValue / DeserializeValueSeed<C: Configuration> as "Value" {
            before {
                durabilities: <C::Durabilities as crate::durability::DurabilitiesOfAState>::Saved,
                revisions: C::Revisions,
            }
            after { }
        }
    }
}
