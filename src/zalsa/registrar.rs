//! The construction of a storage's ingredients: what is registered, in what order, and what the registered things were told of each other.
//!
//! A [`Registrar`] is the only thing that adds an ingredient. It is made before the [`Zalsa`](super::Zalsa) it is for, and [`seal`](Registrar::seal)
//! is what it ends in: the [`Sealed`] it makes has no way to add anything, so that a storage's ingredients, jars and per-struct tables do not
//! grow after the storage is made is a fact of the types, not of the one loop that calls `insert_jar`.

use std::any::TypeId;
use std::hash::BuildHasherDefault;

use hashbrown::HashMap;
use rustc_hash::FxHashMap;

use super::ErasedJar;
use crate::hash::TypeIdHasher;
use crate::ingredient::Jar;
use crate::registry::Registry;
use crate::table::column::{ErasedColumn, StructColumns};
use crate::zalsa::IngredientIndex;

/// The registration of a storage's jars.
pub struct Registrar {
    ingredients: Registry,
    jar_map: HashMap<TypeId, IngredientIndex, BuildHasherDefault<TypeIdHasher>>,
    id_struct_types: FxHashMap<IngredientIndex, TypeId>,
    #[cfg(feature = "persistence")]
    jars: Vec<ErasedJar>,
    requiring_reset: Vec<IngredientIndex>,
    #[cfg(feature = "persistence")]
    memo_ingredient_indices: Vec<Vec<IngredientIndex>>,
    columns: FxHashMap<IngredientIndex, StructRow>,
}

/// What the registrar holds of a struct: the cell its ingredient reads its columns from, and the columns gathered for it.
#[derive(Default)]
struct StructRow {
    columns: StructColumns,
    pending: Vec<crate::sync::Arc<dyn ErasedColumn>>,
}

/// What a [`Registrar`] ends in: the ingredients and what was learned of them, with no way to add to them.
pub(crate) struct Sealed {
    pub(crate) ingredients: Registry,
    pub(crate) jar_map: HashMap<TypeId, IngredientIndex, BuildHasherDefault<TypeIdHasher>>,
    pub(crate) id_struct_types: FxHashMap<IngredientIndex, TypeId>,
    #[cfg(feature = "persistence")]
    pub(crate) jars: Vec<ErasedJar>,
    pub(crate) requiring_reset: Vec<IngredientIndex>,
    #[cfg(feature = "persistence")]
    pub(crate) memo_ingredient_indices: Vec<Vec<IngredientIndex>>,
}

impl Registrar {
    pub(crate) fn new() -> Self {
        Self {
            ingredients: Registry::new(),
            jar_map: HashMap::default(),
            id_struct_types: FxHashMap::default(),
            #[cfg(feature = "persistence")]
            jars: Vec::new(),
            requiring_reset: Vec::new(),
            #[cfg(feature = "persistence")]
            memo_ingredient_indices: Vec::new(),
            columns: FxHashMap::default(),
        }
    }

    /// Adds `jar` after what it depends on, once, and says the index of its first ingredient: a jar that is in is not added again, and says
    /// where it is.
    #[doc(hidden)]
    pub fn insert_jar(&mut self, jar: ErasedJar) -> IngredientIndex {
        if let Some(&index) = self.jar_map.get(&(jar.type_id)()) {
            return index;
        }
        let index = (jar.add)(self);
        #[cfg(feature = "persistence")]
        self.jars.push(jar);
        index
    }

    /// Adds the jar `J`: what it depends on is added first, so the index it takes is the one after them, and what it was given of them is
    /// what it asked for. Called only through [`ErasedJar`], which is made only for a jar that is not in yet.
    pub(crate) fn add_jar<J: Jar>(&mut self) -> IngredientIndex {
        let deps = J::dependencies(self);
        let index = IngredientIndex::new(self.ingredients.len() as u32);
        let ingredients = J::create_ingredients(self, index, deps);
        for mut ingredient in ingredients {
            let expected_index = ingredient.ingredient_index();
            if ingredient.as_resettable_mut().is_some() {
                self.requiring_reset.push(expected_index);
            }

            crate::statistics::note_ingredient_name(expected_index, ingredient.debug_name());
            self.ingredients.push(ingredient);

            let actual_index = self.ingredients.len() - 1;
            assert_eq!(
                expected_index.as_u32() as usize,
                actual_index,
                "ingredient `{:?}` was predicted to have index `{:?}` but actually has index `{:?}`",
                self.ingredients[actual_index],
                expected_index.as_u32(),
                actual_index,
            );
        }

        self.jar_map.insert(TypeId::of::<J>(), index);
        self.id_struct_types.insert(index, J::id_struct_type_id());
        index
    }

    /// The cell that the struct at `struct_ingredient_index` reads the columns of its queries from: the ingredient of the struct is made
    /// with it, and the columns that functions register for it are given to it as the registrar ends. It is the same cell whichever of the
    /// struct and a function asks first, so there is no order, and no struct that is looked for and not found.
    pub fn columns_for(&mut self, struct_ingredient_index: IngredientIndex) -> StructColumns {
        self.columns
            .entry(struct_ingredient_index)
            .or_default()
            .columns
            .shared()
    }

    /// Gives the struct at `struct_ingredient_index` a column: what acts on the memos of a function in the struct's slots without their type.
    pub(crate) fn register_column(
        &mut self,
        struct_ingredient_index: IngredientIndex,
        column: crate::sync::Arc<dyn ErasedColumn>,
    ) {
        self.columns
            .entry(struct_ingredient_index)
            .or_default()
            .pending
            .push(column);
    }

    /// Says that the function at `ingredient_index` has memos in the slots of the struct at `struct_ingredient_index`.
    #[cfg(feature = "persistence")]
    pub(crate) fn register_function_of(
        &mut self,
        struct_ingredient_index: IngredientIndex,
        ingredient_index: IngredientIndex,
    ) {
        let idx = struct_ingredient_index.as_u32() as usize;
        if self.memo_ingredient_indices.len() <= idx {
            self.memo_ingredient_indices.resize_with(idx + 1, Vec::new);
        }
        self.memo_ingredient_indices[idx].push(ingredient_index);
    }

    /// Ends the registration: the columns of each struct are given to it once, and shared with every page of it.
    pub(crate) fn seal(self) -> Sealed {
        for row in self.columns.into_values() {
            row.columns.freeze(row.pending);
        }
        Sealed {
            ingredients: self.ingredients,
            jar_map: self.jar_map,
            id_struct_types: self.id_struct_types,
            #[cfg(feature = "persistence")]
            jars: self.jars,
            requiring_reset: self.requiring_reset,
            #[cfg(feature = "persistence")]
            memo_ingredient_indices: self.memo_ingredient_indices,
        }
    }
}
