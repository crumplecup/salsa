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

// ANCHOR: DatabaseKeyIndex
/// An integer that uniquely identifies a particular query instance within the
/// database. Used to track input and output dependencies between queries. Fully
/// ordered and equatable but those orderings are arbitrary, and meant to be used
/// only for inserting into maps and the like.
#[derive(Copy, Clone, PartialEq, Eq, Hash)]
pub struct DatabaseKeyIndex {
    key_index: Id,
    ingredient_index: IngredientIndex,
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

    pub const fn ingredient_index(self) -> IngredientIndex {
        self.ingredient_index
    }

    pub const fn key_index(self) -> Id {
        self.key_index
    }

    pub(crate) fn maybe_changed_after(
        &self,
        db: DbAndStorage<'_>,
        last_verified_at: crate::Revision,
    ) -> VerifyResult {
        db.zalsa()
            .lookup_ingredient(self.ingredient_index())
            .maybe_changed_after(db, self.key_index(), last_verified_at)
    }

    pub(crate) fn remove_stale_output(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex) {
        zalsa
            .lookup_ingredient(self.ingredient_index())
            .remove_stale_output(zalsa, executor, self.key_index())
    }

    pub(crate) fn mark_validated_output(
        &self,
        zalsa: &Zalsa,
        database_key_index: DatabaseKeyIndex,
    ) {
        zalsa
            .lookup_ingredient(self.ingredient_index())
            .mark_validated_output(zalsa, database_key_index, self.key_index())
    }
}

#[cfg(feature = "persistence")]
impl serde::Serialize for DatabaseKeyIndex {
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

impl fmt::Debug for DatabaseKeyIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        crate::attach::with_attached_database(|db| {
            let ingredient = db.zalsa().lookup_ingredient(self.ingredient_index());
            ingredient.fmt_index(self.key_index(), f)
        })
        .unwrap_or_else(|| {
            f.debug_tuple("DatabaseKeyIndex")
                .field(&self.ingredient_index())
                .field(&self.key_index())
                .finish()
        })
    }
}
