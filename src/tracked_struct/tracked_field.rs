use crate::Database;
use std::marker::PhantomData;

use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
use crate::tracked_struct::{Configuration, Value};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Id};

/// Created for each tracked struct.
///
/// This ingredient only stores the "id" fields.
/// It is a kind of "dressed up" interner;
/// the active query + values of id fields are hashed to create the tracked struct id.
/// The value fields are stored in [`crate::function::IngredientImpl`] instances keyed by the tracked struct id.
/// Unlike normal interners, tracked struct indices can be deleted and reused aggressively:
/// when a tracked function re-executes,
/// any tracked structs that it created before but did not create this time can be deleted.
pub struct FieldIngredientImpl<C>
where
    C: Configuration,
{
    /// Index of this ingredient in the database (used to construct database-ids, etc).
    ingredient_index: IngredientIndex,

    /// The index of this field on the tracked struct relative to all other tracked fields.
    field_index: usize,
    phantom: PhantomData<fn() -> Value<C>>,
}

impl<C: Configuration> crate::storage_layout::Counted for FieldIngredientImpl<C> {
    const COUNT: u32 = C::TRACKED_FIELD_INDICES.len() as u32;
}

impl<C> FieldIngredientImpl<C>
where
    C: Configuration,
{
    pub(super) fn new(field_index: usize, ingredient_index: IngredientIndex) -> Self {
        Self {
            field_index,
            ingredient_index,
            phantom: PhantomData,
        }
    }

    fn database_key_index<K>(&self, id: Id<K>) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id.erase())
    }

    /// The ingredient of the struct of this field, in the storage `zalsa`, which has its slots.
    #[inline]
    fn owner<'z, Db: Database + crate::zalsa::StoresJar<super::JarImpl<C>>>(
        &self,
        zalsa: &'z Zalsa<Db>,
    ) -> &'z super::IngredientImpl<C> {
        crate::storage_layout::Headed::<Db>::head(<Db as crate::zalsa::StoresJar<
            super::JarImpl<C>,
        >>::jar(zalsa))
    }
}

impl<C, Db: Database + crate::zalsa::StoresJar<super::JarImpl<C>>> Ingredient<Db>
    for FieldIngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    type Kept = ();

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    type Key = crate::table::column::One<super::Value<C>>;

    fn owner_of_key(&self, zalsa: &Zalsa<Db>, _key: Id<Self::Key>) -> IngredientIndex {
        // The owner of the slot of a field is the struct the field is of, which is the head of its jar.
        crate::ingredient::Ingredient::<Db>::ingredient_index(self.owner::<Db>(zalsa))
    }

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_kept_fields(&self) {}

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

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
    fn fingerprint<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
    ) -> Option<u64> {
        let input = input.erase();
        let zalsa = db.zalsa();
        self.owner(zalsa).fingerprint_of(zalsa, input)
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
        revision: crate::Revision,
    ) -> VerifyResult {
        let input = input.erase();
        let zalsa = db.zalsa();
        let Some(metadata) = self.owner(zalsa).metadata(zalsa.table(), input) else {
            return VerifyResult::changed();
        };
        VerifyResult::changed_if(
            !metadata.is_present(input) || metadata.revisions[self.field_index].load() > revision,
        )
    }

    fn fmt_index(
        &self,
        index: Id<Self::Key>,
        fmt: &mut std::fmt::Formatter<'_>,
    ) -> std::fmt::Result {
        let index = index.erase();
        write!(
            fmt,
            "{}.{}({:?})",
            C::DEBUG_NAME,
            C::TRACKED_FIELD_NAMES[self.field_index],
            index
        )
    }

    fn debug_name(&self) -> &'static str {
        C::TRACKED_FIELD_NAMES[self.field_index]
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    fn class(&self) -> crate::leaf::Class {
        crate::leaf::Class::TrackedField
    }

    fn is_persistable(&self) -> bool {
        // Tracked field dependencies are valid as long as the tracked struct is persistable.
        C::PERSIST
    }

    fn should_serialize(&self, _zalsa: &Zalsa<Db>) -> bool {
        // However, they are never serialized directly.
        false
    }

    #[cfg(feature = "persistence")]
    fn field_changed_at(
        &self,
        zalsa: &crate::zalsa::Zalsa<Db>,
        id: Id<Self::Key>,
    ) -> Option<crate::Revision> {
        let id = id.erase();
        let metadata = self.owner(zalsa).metadata(zalsa.table(), id)?;
        metadata
            .is_present(id)
            .then(|| metadata.revisions[self.field_index].load())
    }
}

impl<C> FieldIngredientImpl<C>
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
        // A tracked field has no transitive dependencies, but it is not covered by the inputs of the
        // query that made it: that query can run again to a value that is equal as a whole (the ids of
        // its structs) while this field changed, and then it is the field that says so. A reader that
        // is saved keeps its edge to the field.
        serialized_edges.insert(edge);
    }

    fn flatten_cycle_head<Db: Database>(
        &self,
        _zalsa: &Zalsa<Db>,
        id: Id<crate::table::column::One<super::Value<C>>>,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<crate::DatabaseKeyIndex>,
    ) {
        flattened_input_outputs.insert(QueryEdge::input(self.database_key_index(id)));
    }
}

#[cfg(feature = "persistence")]
impl<C, Db: Database + crate::zalsa::StoresJar<super::JarImpl<C>>>
    crate::ingredient::PersistIngredient<Db> for FieldIngredientImpl<C>
where
    C: Configuration,
{
}

impl<C> std::fmt::Debug for FieldIngredientImpl<C>
where
    C: Configuration,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("ingredient_index", &self.ingredient_index)
            .field("field_index", &self.field_index)
            .finish()
    }
}
