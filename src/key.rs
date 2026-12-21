use std::fmt;

use crate::Id;
use crate::function::VerifyResult;
use crate::zalsa::{IngredientIndex, Zalsa};

/// A database with its storage, resolved once and passed down a chain of verifications, so that
/// verifying each edge does not ask the database for its storage again.
///
/// It is made only from the database, so the storage in it is that database's. Its views are the ones
/// that storage made, which cast the database's own type, and are asked of the proof and of nothing else:
/// so a view of the database cannot be had from a cast that was made for another type of database.
#[derive(Clone, Copy)]
pub struct DbAndStorage<'db> {
    // The thin pointer, so that the two together are two words and are passed in registers.
    db: crate::database::RawDatabase<'db>,
    zalsa: &'db Zalsa,
}

impl<'db> DbAndStorage<'db> {
    #[inline]
    pub(crate) fn new(db: &'db dyn crate::Database) -> Self {
        Self {
            db: db.into(),
            zalsa: crate::zalsa::ZalsaDatabase::zalsa(db),
        }
    }

    #[inline]
    pub(crate) fn zalsa(self) -> &'db Zalsa {
        self.zalsa
    }

    /// The database as `V`, by the cast that its own storage registered for `V`.
    ///
    /// # Panics
    ///
    /// If its storage has no view registered for `V`.
    #[cfg(feature = "accumulator")]
    #[inline]
    pub(crate) fn view<V: ?Sized + std::any::Any>(self) -> &'db V {
        // SAFETY: `zalsa` is the storage of `db`, and a storage registers casts only from the type of the
        // database that it is in (`Views::add` asserts it), which `ZalsaDatabase` promises `db` is, as the
        // `#[salsa::db]` macro writes it from that storage.
        unsafe {
            self.zalsa
                .views()
                .downcaster_for::<V>()
                .downcast_unchecked(self.db)
        }
    }
}

impl<'db> DbAndStorage<'db> {
    /// Every ingredient of this storage, as [`Self::ingredient`] finds one.
    #[cfg(feature = "persistence")]
    pub(crate) fn ingredients(self) -> impl Iterator<Item = Located<'db>> {
        self.zalsa.ingredients().map(move |ingredient| Located {
            ingredient,
            at: Resident(self),
        })
    }

    /// The ingredient at `index` of this storage, as it is asked about an edge: it is read out of this storage, and nothing else
    /// makes a [`Located`], so what the ingredient is given is the proof that it is this storage's own.
    #[inline]
    pub(crate) fn ingredient(self, index: IngredientIndex) -> Located<'db> {
        Located {
            ingredient: self.zalsa.lookup_ingredient(index),
            at: Resident(self),
        }
    }
}

/// An ingredient that was found in the storage of a database, with the database and the proof that it is of it.
#[derive(Clone, Copy)]
pub(crate) struct Located<'db> {
    ingredient: &'db dyn crate::ingredient::Ingredient,
    at: Resident<'db>,
}

impl<'db> Located<'db> {
    /// The ingredient, and the proof that it was found in the storage of the database.
    #[cfg(feature = "persistence")]
    pub(crate) fn into_parts(self) -> (&'db dyn crate::ingredient::Ingredient, Resident<'db>) {
        (self.ingredient, self.at)
    }
}

impl Located<'_> {
    /// Has the value for `input` in the ingredient changed after `revision`?
    #[inline]
    pub(crate) fn maybe_changed_after(self, input: Id, revision: crate::Revision) -> VerifyResult {
        self.ingredient
            .maybe_changed_after(self.at, input, revision)
    }
}

/// A database with its storage, given to the ingredient that [`DbAndStorage::ingredient`] found in that storage, and to no other.
///
/// That is what an ingredient may rely on to keep what it derived from its storage: the cast of the database to the view that its
/// queries are written against is made once, from the storage the ingredient is of, and is the cast of the database of every
/// [`Resident`] it is ever given. Only [`Located`] makes one, and it makes it for the ingredient it holds.
#[derive(Clone, Copy)]
pub struct Resident<'db>(DbAndStorage<'db>);

impl<'db> Resident<'db> {
    #[inline]
    pub(crate) fn zalsa(self) -> &'db Zalsa {
        self.0.zalsa
    }

    /// The database as `V`, by the cast in `cache`, which belongs to the ingredient that this was given to: it is filled from
    /// the storage the ingredient is of when it is empty.
    ///
    /// # Panics
    ///
    /// If it is empty and the storage has no view registered for `V`.
    #[inline]
    pub(crate) fn view<V: ?Sized + std::any::Any>(
        self,
        cache: &std::sync::OnceLock<crate::views::DatabaseDownCaster<V>>,
    ) -> &'db V {
        let caster = match cache.get() {
            Some(caster) => caster,
            None => self.fill(cache),
        };
        self.cast(caster)
    }

    /// [`Self::view`], or `None` if the storage has no view registered for `V` (and the cache is empty): a restored memo can be
    /// verified before the view of its query is, and then there is nothing to verify it with.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(crate) fn try_view<V: ?Sized + std::any::Any>(
        self,
        cache: &std::sync::OnceLock<crate::views::DatabaseDownCaster<V>>,
    ) -> Option<&'db V> {
        let caster = match cache.get() {
            Some(caster) => caster,
            None => self.try_fill(cache)?,
        };
        Some(self.cast(caster))
    }

    /// The database as the view `caster` casts to.
    #[inline(always)]
    fn cast<V: ?Sized + std::any::Any>(
        self,
        caster: &crate::views::DatabaseDownCaster<V>,
    ) -> &'db V {
        // SAFETY: the caster is from the cache of the ingredient that this was given to, and the ingredient is of the storage of
        // `db` (`Located` found it there and gave it this), so the cast in it was made by that storage, or is the one it was
        // filled with from it. A storage registers casts only from the type of the database that it is in (`Views::add` asserts
        // it), which `ZalsaDatabase` promises `db` is, as the `#[salsa::db]` macro writes it from that storage.
        unsafe { caster.downcast_unchecked(self.0.db) }
    }

    #[cfg(feature = "persistence")]
    #[cold]
    #[inline(never)]
    fn try_fill<V: ?Sized + std::any::Any>(
        self,
        cache: &std::sync::OnceLock<crate::views::DatabaseDownCaster<V>>,
    ) -> Option<&crate::views::DatabaseDownCaster<V>> {
        let caster = self.0.zalsa.views().try_downcaster_for::<V>()?;
        Some(cache.get_or_init(|| *caster))
    }

    #[cold]
    #[inline(never)]
    fn fill<V: ?Sized + std::any::Any>(
        self,
        cache: &std::sync::OnceLock<crate::views::DatabaseDownCaster<V>>,
    ) -> &crate::views::DatabaseDownCaster<V> {
        cache.get_or_init(|| *self.0.zalsa.views().downcaster_for::<V>())
    }
}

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
    /// The key `key_index` of the function ingredient `ingredient_index`: a function's key is made from the function's own index.
    #[inline]
    pub(crate) const fn of_function(
        ingredient_index: IngredientIndex<crate::zalsa::Function>,
        key_index: Id,
    ) -> Self {
        Self {
            key_index,
            ingredient_index,
        }
    }
}
// ANCHOR_END: DatabaseKeyIndex

impl DatabaseKeyIndex {
    #[inline]
    pub(crate) const fn new(ingredient_index: IngredientIndex, key_index: Id) -> Self {
        Self {
            key_index,
            ingredient_index,
        }
    }

    pub(crate) fn maybe_changed_after(
        &self,
        db: DbAndStorage<'_>,
        last_verified_at: crate::Revision,
    ) -> VerifyResult {
        db.ingredient(self.ingredient_index())
            .maybe_changed_after(self.key_index(), last_verified_at)
    }

    /// Deletes the tracked struct that `executor` made and does not make any more.
    pub(crate) fn delete_stale_struct(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex) {
        let ingredient = zalsa.lookup_ingredient(self.ingredient_index());
        let Some(deletable) = ingredient.as_deletable() else {
            // Only a tracked struct is in the identity map of a query.
            debug_assert!(
                false,
                "{ingredient:?} is made by a query and cannot be deleted"
            );
            return;
        };
        deletable.delete_stale(zalsa, executor, self.key_index());
    }

    /// The value that `database_key_index` specified is valid in the current revision.
    pub(crate) fn mark_validated_output(
        &self,
        zalsa: &Zalsa,
        database_key_index: DatabaseKeyIndex,
    ) {
        let ingredient = zalsa.lookup_ingredient(self.ingredient_index());
        let Some(function) = ingredient.as_function() else {
            // Only a query specifies a value.
            debug_assert!(false, "{ingredient:?} specifies no value");
            return;
        };
        function.mark_validated_output(zalsa, database_key_index, self.key_index());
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
        crate::attach::with_attached_database(|db| {
            let ingredient = db
                .zalsa()
                .lookup_ingredient(self.ingredient_index().erase());
            ingredient.fmt_index(self.key_index(), f)
        })
        .unwrap_or_else(|| {
            f.debug_tuple("DatabaseKeyIndex")
                .field(&self.ingredient_index().erase())
                .field(&self.key_index())
                .finish()
        })
    }
}
