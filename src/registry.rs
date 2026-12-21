//! The ingredients of a storage, as guarantees.
//!
//! A [`Registry`] only grows: nothing removes an entry, so the position of an ingredient is its index for as long as the storage lives.
//! What restore needs, an ingredient held exclusively while the others are read, is a split of the one borrow into [`Lease`] and
//! [`Others`], and the borrow ending is what puts it back: nothing is taken out, so there is nothing to put back.
//!
//! Each guarantee is a type that only this module makes:
//!
//! - [`Lease`]: this entry is exclusively held.
//! - [`Others`]: the entries but the held one, read-only.
//! - [`Held`]: this index is the held one. [`OtherIndex`]: this index is not, and [`Others::get`] of it cannot fail.

#[cfg(feature = "persistence")]
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};

use crate::ingredient::Ingredient;
#[cfg(feature = "persistence")]
use crate::zalsa::IngredientIndex;

/// The ingredients of a storage, in the order of their indices.
pub(crate) struct Registry {
    entries: Vec<Box<dyn Ingredient>>,
}

impl Registry {
    pub(crate) const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub(crate) fn push(&mut self, ingredient: Box<dyn Ingredient>) {
        self.entries.push(ingredient);
    }

    #[cfg(feature = "persistence")]
    /// Exchanges the borrow of the registry for an exclusive hold of the entry at `index`, and the others.
    ///
    /// # Panics
    ///
    /// If `index` names no entry.
    pub(crate) fn split(&mut self, index: IngredientIndex) -> (Lease<'_>, Others<'_>) {
        let (before, rest) = self.entries.split_at_mut(index.as_u32() as usize);
        let (held, after) = rest
            .split_first_mut()
            .expect("an ingredient index names an entry of the registry");
        (
            Lease {
                ingredient: &mut **held,
            },
            Others {
                before,
                after,
                held: index,
            },
        )
    }
}

impl Deref for Registry {
    type Target = [Box<dyn Ingredient>];

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl DerefMut for Registry {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.entries
    }
}

#[cfg(feature = "persistence")]
/// An entry held exclusively: nothing else reaches it while this lives.
pub(crate) struct Lease<'a> {
    ingredient: &'a mut (dyn Ingredient + 'static),
}

#[cfg(feature = "persistence")]
impl Lease<'_> {
    pub(crate) fn ingredient(&mut self) -> &mut (dyn Ingredient + 'static) {
        &mut *self.ingredient
    }
}

#[cfg(feature = "persistence")]
/// The index of the entry that is held. Only [`Others::classify`] makes one.
pub(crate) struct Held(());

#[cfg(feature = "persistence")]
/// An index that is not the held one. Only [`Others::classify`] makes one, and only the [`Others`] it was made by takes it.
#[derive(Clone, Copy)]
pub(crate) struct OtherIndex<'o>(IngredientIndex, PhantomData<&'o ()>);

#[cfg(feature = "persistence")]
/// What an index is, relative to the entry that is held.
pub(crate) enum Pick<'o> {
    Held(Held),
    Other(OtherIndex<'o>),
}

#[cfg(feature = "persistence")]
/// The entries of a registry but the one that is held.
pub(crate) struct Others<'a> {
    before: &'a [Box<dyn Ingredient>],
    after: &'a [Box<dyn Ingredient>],
    held: IngredientIndex,
}

#[cfg(feature = "persistence")]
impl Others<'_> {
    /// Says whether `index` is the held entry: the one place an index meets the hold, a `match` and not a lookup that can fail.
    #[inline]
    pub(crate) fn classify(&self, index: IngredientIndex) -> Pick<'_> {
        if index == self.held {
            Pick::Held(Held(()))
        } else {
            Pick::Other(OtherIndex(index, PhantomData))
        }
    }

    /// The entry at `index`, or `None` if it is past the last: a number from outside has not been checked yet (step 2 of the plan
    /// gives an index that has).
    #[inline]
    pub(crate) fn try_get(&self, index: OtherIndex<'_>) -> Option<&dyn Ingredient> {
        let (index, held) = (index.0.as_u32() as usize, self.held.as_u32() as usize);
        if index < held {
            self.before.get(index)
        } else {
            self.after.get(index - held - 1)
        }
        .map(|entry| &**entry)
    }
}
