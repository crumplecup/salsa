use crate::Database;
use std::fmt;
use std::marker::PhantomData;

use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
use crate::input::{Configuration, IngredientImpl, Value};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Id, Revision};

/// Ingredient used to represent the fields of a `#[salsa::input]`.
///
/// These fields can only be mutated by a call to a setter with an `&mut`
/// reference to the database, and therefore cannot be mutated during a tracked
/// function or in parallel.
/// However for on-demand inputs to work the fields must be able to be set via
/// a shared reference, so some locking is required.
/// Altogether this makes the implementation somewhat simpler than tracked
/// structs.
pub struct FieldIngredientImpl<C: Configuration> {
    index: IngredientIndex,
    field_index: usize,
    phantom: PhantomData<fn() -> Value<C>>,
}

impl<C: Configuration> crate::storage_layout::Counted for FieldIngredientImpl<C> {
    const COUNT: u32 = C::FIELD_DEBUG_NAMES.len() as u32;
}

impl<C> FieldIngredientImpl<C>
where
    C: Configuration,
{
    pub(super) fn new(struct_index: IngredientIndex, field_index: usize) -> Self {
        Self {
            index: struct_index.successor(field_index),
            field_index,
            phantom: PhantomData,
        }
    }

    /// The ingredient of the struct of this field, in the storage `zalsa`.
    #[inline]
    fn owner<'z, Db: Database + crate::zalsa::StoresJar<super::JarImpl<C>>>(
        &self,
        zalsa: &'z Zalsa<Db>,
    ) -> &'z IngredientImpl<C> {
        crate::storage_layout::Headed::<Db>::head(<Db as crate::zalsa::StoresJar<
            super::JarImpl<C>,
        >>::jar(zalsa))
    }

    fn database_key_index<K>(&self, id: Id<K>) -> DatabaseKeyIndex {
        DatabaseKeyIndex::new(self.index, id.erase())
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
        self.index
    }

    fn maybe_changed_after<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        _zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        input: Id<Self::Key>,
        revision: Revision,
    ) -> VerifyResult {
        let input = input.erase();
        let zalsa = db.zalsa();
        let Some(value) = self.owner(zalsa).data(zalsa, input) else {
            // A key that names no input of this storage has changed: nothing is there to say it has not.
            return VerifyResult::changed();
        };
        VerifyResult::changed_if(value.revisions[self.field_index] > revision)
    }

    fn fmt_index(&self, index: Id<Self::Key>, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        let index = index.erase();
        write!(
            fmt,
            "{input}.{field}({id:?})",
            input = C::DEBUG_NAME,
            field = C::FIELD_DEBUG_NAMES[self.field_index],
            id = index
        )
    }

    fn debug_name(&self) -> &'static str {
        C::FIELD_DEBUG_NAMES[self.field_index]
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    fn class(&self) -> crate::leaf::Class {
        crate::leaf::Class::InputField
    }

    fn is_persistable(&self) -> bool {
        // Input field dependencies are valid as long as the input is persistable.
        C::PERSIST
    }

    fn should_serialize(&self, _zalsa: &Zalsa<Db>) -> bool {
        // However, they are never serialized directly.
        false
    }

    #[cfg(feature = "persistence")]
    fn field_changed_at(&self, zalsa: &Zalsa<Db>, id: Id<Self::Key>) -> Option<Revision> {
        let id = id.erase();
        Some(self.owner(zalsa).data(zalsa, id)?.revisions[self.field_index])
    }
}

impl<C> FieldIngredientImpl<C>
where
    C: Configuration,
{
    #[cfg(feature = "persistence")]
    fn collect_edges<Db: Database + crate::zalsa::StoresJar<super::JarImpl<C>>>(
        &self,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) {
        assert!(
            C::PERSIST,
            "the inputs of a persistable tracked function must be persistable: `{}` is not persistable",
            C::DEBUG_NAME
        );

        // Input dependencies are the leaves of the minimum dependency tree; the ones that
        // rarely change are covered by one edge.
        #[cfg(feature = "persistence")]
        if crate::ingredient::PersistIngredient::watermarked(
            self,
            reader.storage(),
            edge.key().key_index(),
        ) {
            serialized_edges.insert(QueryEdge::watermark());
            return;
        }
        #[cfg(not(feature = "persistence"))]
        let _ = reader;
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
    fn watermarked(&self, zalsa: &Zalsa<Db>, input: Id) -> bool {
        self.owner(zalsa).data(zalsa, input).is_some_and(|value| {
            value.durabilities[self.field_index] >= crate::flatten::WATERMARK_DURABILITY
        })
    }
    fn is_lowest_durability(&self, zalsa: &Zalsa<Db>, input: Id) -> bool {
        self.owner(zalsa)
            .data(zalsa, input)
            .is_some_and(|value| value.durabilities[self.field_index] == crate::Durability::LOW)
    }
}

impl<C> std::fmt::Debug for FieldIngredientImpl<C>
where
    C: Configuration,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct(std::any::type_name::<Self>())
            .field("index", &self.index)
            .finish()
    }
}
