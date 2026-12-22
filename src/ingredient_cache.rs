use crate::storage_layout::Jars;
use crate::Database;
use crate::zalsa::Zalsa;

/// An ingredient with the storage it was found in: the ingredient is one of that storage's own.
///
/// It is only made by looking an ingredient up in a storage (see [`IngredientCache`]), so whatever
/// the ingredient registered with its storage when it was created, such as the type of the memo
/// at each of its memo indices, is what that storage holds. Code given a `Bound` does not check that
/// the ingredient and the storage belong together; it cannot be given one that does not.
pub struct Bound<'z, I: ?Sized, Db: Database> {
    zalsa: &'z Zalsa<Db>,
    ingredient: &'z I,
}

impl<I: ?Sized, Db: Database> Clone for Bound<'_, I, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<I: ?Sized, Db: Database> Copy for Bound<'_, I, Db> {}

/// A proof, made by the lookup that found an ingredient in a storage, that a storage is the one the ingredient is in.
pub(crate) trait OwnStorage<'z, Db: Database>: Copy {
    fn own_storage(self) -> &'z Zalsa<Db>;
}

impl<'z, Db: Database> OwnStorage<'z, Db> for crate::ingredient::OwnZalsa<'z, Db> {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa<Db> {
        self.zalsa()
    }
}

impl<'z, Db: Database> OwnStorage<'z, Db> for &'z Db {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa<Db> {
        self.zalsa()
    }
}

#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
impl<'z, Db: Database> OwnStorage<'z, Db> for crate::zalsa::IngredientInspection<'z, Db> {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa<Db> {
        self.storage()
    }
}

impl<'z, I, Db: Database> Bound<'z, I, Db> {
    /// The first ingredient of the jar `J` in `zalsa`, with the storage it was found in: the database says it has the jar (`StoresJar`), so
    /// there is nothing to look up and the ingredient is the one of this storage.
    #[inline(always)]
    pub fn of_jar<J: crate::ingredient::Jar<Db>>(zalsa: &'z Zalsa<Db>) -> Self
    where
        Db: crate::zalsa::StoresJar<J>,
        J::Ingredients: crate::storage_layout::Headed<Db, Head = I>,
    {
        Self {
            zalsa,
            ingredient: <J::Ingredients as crate::storage_layout::Headed<Db>>::head(
                <Db as crate::zalsa::StoresJar<J>>::jar(zalsa),
            ),
        }
    }
}

impl<'z, I: ?Sized, Db: Database> Bound<'z, I, Db> {
    /// An ingredient of the jar `J` in `zalsa`, found by `part` in the ingredients of the jar, with the storage it was found in.
    #[inline(always)]
    pub fn of_jar_part<J: crate::ingredient::Jar<Db>>(
        zalsa: &'z Zalsa<Db>,
        part: impl FnOnce(&'z J::Ingredients) -> &'z I,
    ) -> Self
    where
        Db: crate::zalsa::StoresJar<J>,
    {
        Self {
            zalsa,
            ingredient: part(<Db as crate::zalsa::StoresJar<J>>::jar(zalsa)),
        }
    }

    /// The ingredient that a method was called on, with the storage it was given as the one the ingredient was found in (`own`: an
    /// [`OwnStorage`], which only the lookups that find an ingredient in a storage make): the pair is the one the call gave.
    #[inline(always)]
    pub(crate) fn of_own(own: impl OwnStorage<'z, Db>, ingredient: &'z I) -> Self {
        Self {
            zalsa: own.own_storage(),
            ingredient,
        }
    }

    /// The storage that has the ingredient.
    #[inline(always)]
    pub fn zalsa(self) -> &'z Zalsa<Db> {
        self.zalsa
    }

    /// The ingredient, without the storage.
    #[inline(always)]
    pub fn ingredient(self) -> &'z I {
        self.ingredient
    }
}

impl<I: ?Sized, Db: Database> std::ops::Deref for Bound<'_, I, Db> {
    type Target = I;

    #[inline(always)]
    fn deref(&self) -> &I {
        self.ingredient
    }
}
