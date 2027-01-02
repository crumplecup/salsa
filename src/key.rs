use crate::Database;
use std::fmt;

use crate::Id;
use crate::function::VerifyResult;
use crate::zalsa::{IngredientIndex, Zalsa};

// ANCHOR: DatabaseKeyIndex
/// An integer that uniquely identifies a particular query instance within the
/// database. Used to track input and output dependencies between queries. Fully
/// ordered and equatable but those orderings are arbitrary, and meant to be used
/// only for inserting into maps and the like.
///
/// `K` says what is known of the kind of the ingredient (see [`IngredientIndex`]): a `DatabaseKeyIndex<Function>` is the key of a function
/// query, and the code that holds one does not check that it is.
pub struct DatabaseKeyIndex<K = crate::zalsa::AnyKind> {
    key_index: Id,
    ingredient_index: IngredientIndex<K>,
}

impl<K> Clone for DatabaseKeyIndex<K> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<K> Copy for DatabaseKeyIndex<K> {}

impl<K> PartialEq for DatabaseKeyIndex<K> {
    #[inline(always)]
    fn eq(&self, other: &Self) -> bool {
        self.key_index == other.key_index && self.ingredient_index == other.ingredient_index
    }
}

impl<K> Eq for DatabaseKeyIndex<K> {}

impl<K> std::hash::Hash for DatabaseKeyIndex<K> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key_index.hash(state);
        self.ingredient_index.hash(state);
    }
}

impl<K: crate::zalsa::Kind> DatabaseKeyIndex<K> {
    #[inline]
    pub const fn ingredient_index(self) -> IngredientIndex<K> {
        self.ingredient_index
    }

    #[inline]
    pub const fn key_index(self) -> Id {
        self.key_index
    }

    /// The key printed as the name of its ingredient and the id, `query(Id(0))`: for diagnostics, where the index alone says nothing.
    pub(crate) fn named<Db: crate::Database>(
        self,
        zalsa: &crate::zalsa::Zalsa<Db>,
    ) -> crate::event::Named<'_, Db> {
        crate::event::Named(zalsa, self.erase())
    }

    /// Forgets the kind: free.
    #[inline(always)]
    pub(crate) const fn erase(self) -> DatabaseKeyIndex {
        DatabaseKeyIndex {
            key_index: self.key_index,
            ingredient_index: self.ingredient_index.erase(),
        }
    }
}

impl DatabaseKeyIndex<crate::zalsa::Function> {
    /// The slot that the key is of: a function's key is the slot of a struct (the constructor takes no other), so this is a fact of the type.
    #[inline(always)]
    pub(crate) fn slot(self) -> Id<crate::table::column::Many> {
        self.key_index.of_kind()
    }

    /// The key `key_index` of the function ingredient `ingredient_index`: a function's key is made from the function's own index.
    #[inline]
    pub(crate) const fn of_function(
        ingredient_index: IngredientIndex<crate::zalsa::Function>,
        key_index: Id<crate::table::column::Many>,
    ) -> Self {
        Self {
            key_index: key_index.erase(),
            ingredient_index,
        }
    }
}
// ANCHOR_END: DatabaseKeyIndex

impl DatabaseKeyIndex {
    #[inline]
    pub(crate) const fn new<K: crate::zalsa::Kind>(
        ingredient_index: IngredientIndex<K>,
        key_index: Id,
    ) -> Self {
        Self {
            key_index,
            ingredient_index: ingredient_index.erase(),
        }
    }

    pub(crate) fn maybe_changed_after<
        Db: crate::Database,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<Db>,
    >(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        last_verified_at: crate::Revision,
    ) -> VerifyResult {
        db.zalsa()
            .ingredient_at(self.ingredient_index())
            .maybe_changed_after(db, zalsa_local, self.key_index(), last_verified_at)
    }

    /// Deletes the tracked struct that `executor` made and does not make any more.
    pub(crate) fn delete_stale_struct<Db: Database>(
        &self,
        zalsa: &Zalsa<Db>,
        executor: DatabaseKeyIndex,
    ) {
        let ingredient = zalsa.ingredient_at(self.ingredient_index());
        // Only a tracked struct is in the identity map of a query.
        let deleted = ingredient.delete_stale(executor, self.key_index());
        debug_assert!(
            deleted,
            "{:?} is made by a query and cannot be deleted",
            self.ingredient_index()
        );
    }

    /// The value that `database_key_index` specified is valid in the current revision.
    pub(crate) fn mark_validated_output<Db: Database>(
        &self,
        zalsa: &Zalsa<Db>,
        database_key_index: DatabaseKeyIndex,
    ) {
        let ingredient = zalsa.ingredient_at(self.ingredient_index());
        // Only a query specifies a value. An edge restored from a saved state names an ingredient only by its number, so one that is
        // not a function's is a state that is wrong and not a bug here: it vouches for nothing.
        if ingredient.is_function() {
            ingredient.mark_validated_output(database_key_index, self.key_index());
        }
    }
}

#[cfg(feature = "persistence")]
impl<K> serde::Serialize for DatabaseKeyIndex<K> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serde::Serialize::serialize(&(self.key_index, self.ingredient_index), serializer)
    }
}

#[cfg(feature = "persistence")]
impl<'de> serde::Deserialize<'de> for DatabaseKeyIndex {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let (key_index, ingredient_index) = serde::Deserialize::deserialize(deserializer)?;

        Ok(DatabaseKeyIndex {
            key_index,
            ingredient_index,
        })
    }
}

impl<K: crate::zalsa::Kind> fmt::Debug for DatabaseKeyIndex<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Without a database to ask, the name is what the index says.
        f.debug_tuple("DatabaseKeyIndex")
            .field(&self.ingredient_index().erase())
            .field(&self.key_index())
            .finish()
    }
}
