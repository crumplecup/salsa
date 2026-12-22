use crate::storage_layout::Jars;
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

    fn database_key_index(&self, id: Id) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.ingredient_index, id)
    }
}

impl<C> Ingredient for FieldIngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        self.collect_edges(reader, edge, serialized_edges, flattener);
        true
    }

    fn flatten_cycle_head_dependencies<L: Jars>(
        &self,
        zalsa: &Zalsa<L>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        self.flatten_cycle_head(zalsa, id, flattened_input_outputs, seen);
        true
    }

    #[cfg(feature = "persistence")]
    fn fingerprint(&self, db: crate::ingredient::OwnDatabase<'_>, input: Id) -> Option<u64> {
        let zalsa = db.storage();
        <super::IngredientImpl<C>>::fingerprint_of(zalsa, input)
    }

    fn location(&self) -> &'static crate::ingredient::Location {
        &C::LOCATION
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient_index
    }

    fn maybe_changed_after<L: Jars>(
        &self,
        at: crate::key::Resident<'_, L>,
        input: Id,
        revision: crate::Revision,
    ) -> VerifyResult {
        let zalsa = at.zalsa();
        let metadata = super::SlotMetadata::<C>::new(zalsa.table(), input);
        VerifyResult::changed_if(
            !metadata.is_present(input) || metadata.revisions[self.field_index].load() > revision,
        )
    }

    fn fmt_index(&self, index: crate::Id, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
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

    fn is_persistable(&self) -> bool {
        // Tracked field dependencies are valid as long as the tracked struct is persistable.
        C::PERSIST
    }

    fn should_serialize<L: Jars>(&self, _zalsa: &Zalsa<L>) -> bool {
        // However, they are never serialized directly.
        false
    }

    #[cfg(feature = "persistence")]
    fn as_persist(&self) -> &dyn crate::ingredient::PersistIngredient {
        self
    }
    fn field_changed_at<L: Jars>(&self, zalsa: &crate::zalsa::Zalsa<L>, id: Id) -> Option<crate::Revision> {
        let metadata = super::SlotMetadata::<C>::new(zalsa.table(), id);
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
    fn collect_edges(
        &self,
        _reader: &crate::zalsa::MemoReader<'_>,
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

    fn flatten_cycle_head<L: Jars>(
        &self,
        _zalsa: &Zalsa<L>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<crate::DatabaseKeyIndex>,
    ) {
        flattened_input_outputs.insert(QueryEdge::input(self.database_key_index(id)));
    }
}

#[cfg(feature = "persistence")]
impl<C> crate::ingredient::PersistIngredient for FieldIngredientImpl<C> where C: Configuration {}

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
