pub use imp::IngredientCache;

use crate::storage_layout::Jars;
use crate::zalsa::Zalsa;

/// An ingredient with the storage it was found in: the ingredient is one of that storage's own.
///
/// It is only made by looking an ingredient up in a storage (see [`IngredientCache`]), so whatever
/// the ingredient registered with its storage when it was created, such as the type of the memo
/// at each of its memo indices, is what that storage holds. Code given a `Bound` does not check that
/// the ingredient and the storage belong together; it cannot be given one that does not.
pub struct Bound<'z, I: ?Sized, L: Jars> {
    zalsa: &'z Zalsa<L>,
    ingredient: &'z I,
}

impl<I: ?Sized, L: Jars> Clone for Bound<'_, I, L> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<I: ?Sized, L: Jars> Copy for Bound<'_, I, L> {}

/// A proof, made by the lookup that found an ingredient in a storage, that a storage is the one the ingredient is in.
pub(crate) trait OwnStorage<'z>: Copy {
    fn own_storage<L: Jars>(self) -> &'z Zalsa<L>;
}

impl<'z, L: Jars> OwnStorage<'z> for crate::ingredient::OwnZalsa<'z, L> {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa<L> {
        self.zalsa()
    }
}

#[cfg(feature = "persistence")]
impl<'z> OwnStorage<'z> for crate::ingredient::OwnDatabase<'z> {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa {
        self.storage()
    }
}

impl<'z, L: Jars> OwnStorage<'z> for crate::key::Resident<'z, L> {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa<L> {
        self.zalsa()
    }
}

#[cfg(any(feature = "persistence", feature = "salsa_unstable"))]
impl<'z, L: Jars> OwnStorage<'z> for crate::zalsa::IngredientInspection<'z, L> {
    #[inline(always)]
    fn own_storage(self) -> &'z Zalsa<L> {
        self.storage()
    }
}

impl<'z, I: ?Sized, L: Jars> Bound<'z, I, L> {
    /// The ingredient that a method was called on, with the storage it was given as the one the ingredient was found in (`own`: an
    /// [`OwnStorage`], which only the lookups that find an ingredient in a storage make): the pair is the one the call gave.
    #[inline(always)]
    pub(crate) fn of_own(own: impl OwnStorage<'z>, ingredient: &'z I) -> Self {
        Self {
            zalsa: own.own_storage(),
            ingredient,
        }
    }

    /// The storage that has the ingredient.
    #[inline(always)]
    pub fn zalsa(self) -> &'z Zalsa<L> {
        self.zalsa
    }

    /// The ingredient, without the storage.
    #[inline(always)]
    pub fn ingredient(self) -> &'z I {
        self.ingredient
    }
}

impl<I: ?Sized, L: Jars> std::ops::Deref for Bound<'_, I, L> {
    type Target = I;

    #[inline(always)]
    fn deref(&self) -> &I {
        self.ingredient
    }
}

/// What a jar says is at `index` is looked at here, the one place it is: the ingredient is of type `I`.
///
/// A cache holds an index only after it has been through this, so the lookup that follows the cache needs
/// no promise from whoever asks for the ingredient: it cannot be given a position that is not an `I`.
///
/// # Panics
///
/// If `index` is not in this storage, or what is there is not an `I`: the jar and the type that was asked
/// for disagree, which is a bug of the macros that wrote them.
#[inline]
fn shown_to_be<I: crate::ingredient::Ingredient, L: Jars>(zalsa: &Zalsa<L>, index: crate::IngredientIndex) {
    let _: &I = zalsa.lookup_ingredient(index).assert_type::<I>();
}

#[cfg(feature = "inventory")]
mod imp {
    use crate::storage_layout::Jars;
    use super::Bound;
    use crate::IngredientIndex;
    use crate::plumbing::{Ingredient, Jar};
    use crate::sync::atomic::{self, AtomicU32, Ordering};
    use crate::zalsa::Zalsa;

    use std::any::{TypeId, type_name};
    use std::marker::PhantomData;

    /// Caches an ingredient index.
    ///
    /// Note that all ingredients are statically registered with `inventory`, so their
    /// indices should be stable across any databases.
    pub struct IngredientCache<I>
    where
        I: Ingredient,
    {
        ingredient_index: AtomicU32,
        phantom: PhantomData<fn() -> I>,
    }

    impl<I> Default for IngredientCache<I>
    where
        I: Ingredient,
    {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<I> IngredientCache<I>
    where
        I: Ingredient,
    {
        const UNINITIALIZED: u32 = u32::MAX;

        /// Create a new cache
        pub const fn new() -> Self {
            Self {
                ingredient_index: atomic::AtomicU32::new(Self::UNINITIALIZED),
                phantom: PhantomData,
            }
        }

        /// Get the ingredient in the database, with the storage it is of.
        ///
        /// If the ingredient is not already in the cache, it will be created.
        ///
        /// That ingredient `OFFSET` in `J` has type `I` is not promised by the caller: it is looked at when
        /// the index is first cached, and a cache holds no other.
        ///
        /// # Panics
        ///
        /// If ingredient `OFFSET` in `J` does not have type `I`.
        #[inline(always)]
        pub fn get_or_create<'db, J: Jar, const OFFSET: usize, L: Jars>(
            &self,
            zalsa: &'db Zalsa<L>,
        ) -> Bound<'db, I, L> {
            let mut ingredient_index = self.ingredient_index.load(Ordering::Acquire);
            if ingredient_index == Self::UNINITIALIZED {
                ingredient_index = get_or_create_index_slow(
                    &self.ingredient_index,
                    super::shown_to_be::<I>,
                    zalsa,
                    TypeId::of::<J>(),
                    type_name::<J>(),
                    OFFSET,
                )
                .as_u32();
            };

            let ingredient_index = IngredientIndex::from_stored(ingredient_index);

            // SAFETY: There are a two cases here:
            // - The jar was looked up because the data was uncached. In this case,
            //   `get_or_create_index_slow` showed the index is in-bounds and has the correct type
            //   before it was given back, and before it was cached.
            // - The index was cached, so it was shown the same way. While the current database might
            //   not be the same database the ingredient was initially loaded from, the `inventory`
            //   feature is enabled, so ingredient indices are stable across databases. Thus the
            //   index is still in-bounds and has the correct type.
            let ingredient = unsafe {
                zalsa
                    .lookup_ingredient_unchecked(ingredient_index)
                    .assert_type_unchecked()
            };
            Bound { zalsa, ingredient }
        }
    }

    #[cold]
    #[inline(never)]
    fn get_or_create_index_slow<L: Jars>(
        cached_index: &AtomicU32,
        shown: fn(&Zalsa<L>, IngredientIndex),
        zalsa: &Zalsa<L>,
        jar_type_id: TypeId,
        jar_type_name: &'static str,
        ingredient_offset: usize,
    ) -> IngredientIndex {
        let ingredient_index = zalsa
            .lookup_jar_by_type_id(jar_type_id, jar_type_name)
            .at_offset(ingredient_offset);

        // The only look at what the jar says is at the offset: nothing is cached that was not shown to be an `I`.
        shown(zalsa, ingredient_index);

        // It doesn't matter if we overwrite any stores, as the jar lookup should
        // always return the same index when the `inventory` feature is enabled.
        cached_index.store(ingredient_index.as_u32(), Ordering::Release);

        ingredient_index
    }
}

#[cfg(not(feature = "inventory"))]
mod imp {
    use super::Bound;
    use crate::IngredientIndex;
    use crate::nonce::Nonce;
    use crate::plumbing::{Ingredient, Jar};
    use crate::sync::atomic::{AtomicU64, Ordering};
    use crate::zalsa::{StorageNonce, Zalsa};

    use std::any::{TypeId, type_name};
    use std::marker::PhantomData;
    use std::mem;

    const UNINITIALIZED: u64 = 0;

    /// Caches an ingredient index.
    ///
    /// With manual registration, ingredient indices can vary across databases,
    /// but we can retain most of the benefit by optimizing for the the case of
    /// a single database.
    pub struct IngredientCache<I>
    where
        I: Ingredient,
    {
        // A packed representation of `Option<(Nonce<StorageNonce>, IngredientIndex)>`.
        //
        // This allows us to replace a lock in favor of an atomic load. This works thanks to `Nonce`
        // having a niche, which means the entire type can fit into an `AtomicU64`.
        cached_data: AtomicU64,
        phantom: PhantomData<fn() -> I>,
    }

    impl<I> Default for IngredientCache<I>
    where
        I: Ingredient,
    {
        fn default() -> Self {
            Self::new()
        }
    }

    impl<I> IngredientCache<I>
    where
        I: Ingredient,
    {
        /// Create a new cache
        pub const fn new() -> Self {
            Self {
                cached_data: AtomicU64::new(UNINITIALIZED),
                phantom: PhantomData,
            }
        }

        /// Get the ingredient in the database, with the storage it is of.
        ///
        /// If the ingredient is not already in the cache, it will be created.
        ///
        /// That ingredient `OFFSET` in `J` has type `I` is not promised by the caller: it is looked at each
        /// time an index is made from the jar, and a cache holds no other.
        ///
        /// # Panics
        ///
        /// If ingredient `OFFSET` in `J` does not have type `I`.
        #[inline(always)]
        pub fn get_or_create<'db, J: Jar, const OFFSET: usize>(
            &self,
            zalsa: &'db Zalsa,
        ) -> Bound<'db, I> {
            let index = self.get_or_create_index::<J, OFFSET>(zalsa);

            // SAFETY: There are a two cases here:
            // - The jar was looked up because the data was uncached for the provided database.
            //   In this case, the index was shown to be in-bounds and of the correct type where
            //   it was made.
            // - We verified the index was cached for the same database, by the nonce check.
            //   Thus the initial safety argument still applies.
            let ingredient = unsafe {
                zalsa
                    .lookup_ingredient_unchecked(index)
                    .assert_type_unchecked::<I>()
            };
            Bound { zalsa, ingredient }
        }

        fn get_or_create_index<J: Jar, const OFFSET: usize>(
            &self,
            zalsa: &Zalsa,
        ) -> IngredientIndex {
            const _: () = assert!(
                mem::size_of::<(Nonce<StorageNonce>, IngredientIndex)>() == mem::size_of::<u64>()
            );

            let cached_data = self.cached_data.load(Ordering::Acquire);
            if cached_data == UNINITIALIZED {
                return get_or_create_index_slow(
                    &self.cached_data,
                    super::shown_to_be::<I>,
                    zalsa,
                    TypeId::of::<J>(),
                    type_name::<J>(),
                    OFFSET,
                );
            };

            // Unpack our `u64` into the nonce and index.
            //
            let index = IngredientIndex::from_stored(cached_data as u32);

            let nonce = (cached_data >> u32::BITS) as u32;

            // The data was cached for a different database, we have to ensure the ingredient was
            // created in ours. Keep this call statically dispatched because this is the hot path
            // for programs that use multiple databases.
            if zalsa.nonce().into_u32().get() != nonce {
                let index = zalsa.lookup_jar_by_type::<J>().at_offset(OFFSET);
                super::shown_to_be::<I>(zalsa, index);
                return index;
            }

            index
        }
    }

    #[cold]
    #[inline(never)]
    fn get_or_create_index_slow(
        cache: &AtomicU64,
        shown: fn(&Zalsa, IngredientIndex),
        zalsa: &Zalsa,
        jar_type_id: TypeId,
        jar_type_name: &'static str,
        ingredient_offset: usize,
    ) -> IngredientIndex {
        let index = zalsa
            .lookup_jar_by_type_id(jar_type_id, jar_type_name)
            .at_offset(ingredient_offset);

        // The only look at what the jar says is at the offset: nothing is cached that was not shown to be an `I`.
        shown(zalsa, index);
        let nonce = zalsa.nonce().into_u32().get() as u64;
        let packed = (nonce << u32::BITS) | (index.as_u32() as u64);
        debug_assert_ne!(packed, UNINITIALIZED);

        // Discard the result, whether we won over the cache or not doesn't matter.
        _ = cache.compare_exchange(UNINITIALIZED, packed, Ordering::Release, Ordering::Relaxed);

        // Use our locally computed index regardless of which one was cached.
        index
    }
}
