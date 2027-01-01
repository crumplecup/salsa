//! The ingredient at an index, as a handle: every method of [`Ingredient`] is an exhaustive `match` on the slot that the index was admitted into.
//!
//! An index that is not of the database (which only a saved state that is not this database's can make) is an absent ingredient: it
//! answers as an ingredient with no capability does.

use crate::Database;
use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::Ingredient;
#[cfg(feature = "persistence")]
use crate::ingredient::Location;
use crate::ingredient::OwnZalsa;
#[cfg(feature = "accumulator")]
use crate::storage_layout::DispatchLocal;
use crate::storage_layout::{Absent, Dispatch, HasJars, Jars};
#[cfg(feature = "persistence")]
use crate::zalsa::JarKind;
use crate::zalsa::{IngredientIndex, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Id, Revision};

/// What an operation holds of the borrows and the database it is made for.
type Marker<'o, Db> = ::std::marker::PhantomData<(&'o (), fn() -> Db)>;

/// The ingredient at an index of the database `Db`.
pub struct IngredientAt<'z, Db: Database> {
    zalsa: &'z Zalsa<Db>,
    jars: &'z <Db as HasJars>::Jars,
    index: IngredientIndex,
    slot: Option<<<Db as HasJars>::Jars as Jars<Db>>::Slot>,
    placed: Placed<'z, Db>,
}

/// The ingredient at an index of the jars, without the storage it is in: what is done to an ingredient that needs no storage (what is
/// given the slot of a memo, say) can be done while the storage is borrowed in pieces.
pub struct Placed<'z, Db: Database> {
    jars: &'z <Db as HasJars>::Jars,
    slot: Option<<<Db as HasJars>::Jars as Jars<Db>>::Slot>,
}

impl<'z, Db: Database> Clone for Placed<'z, Db> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<'z, Db: Database> Copy for Placed<'z, Db> {}

impl<'z, Db: Database> Placed<'z, Db> {
    /// The ingredient at `index` of `jars`.
    pub(crate) fn new(jars: &'z <Db as HasJars>::Jars, index: IngredientIndex) -> Self {
        Self {
            jars,
            slot: <<Db as HasJars>::Jars as Jars<Db>>::admit(index),
        }
    }
}

impl<'z, Db: Database> std::ops::Deref for IngredientAt<'z, Db> {
    type Target = Placed<'z, Db>;

    fn deref(&self) -> &Placed<'z, Db> {
        &self.placed
    }
}

impl<'z, Db: Database> Clone for IngredientAt<'z, Db> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<'z, Db: Database> Copy for IngredientAt<'z, Db> {}

impl<'z, Db: Database> std::fmt::Debug for IngredientAt<'z, Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("IngredientAt").field(&self.index).finish()
    }
}

impl<'z, Db: Database> IngredientAt<'z, Db> {
    /// The ingredient at `index` of `zalsa`: the storage is the one the ingredient is in, which is what the methods that read through the
    /// storage are given.
    pub(crate) fn new(zalsa: &'z Zalsa<Db>, index: IngredientIndex) -> Self {
        let placed = Placed::new(zalsa.jars(), index);
        Self {
            zalsa,
            jars: zalsa.jars(),
            index,
            slot: placed.slot,
            placed,
        }
    }

    pub(crate) fn entry_keys(&self) -> Vec<DatabaseKeyIndex> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Vec<DatabaseKeyIndex>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.entry_keys(self._zalsa)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<DatabaseKeyIndex> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<DatabaseKeyIndex> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn set_dormant(&self, _id: Id) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.set_dormant(self._zalsa, self._id.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "accumulator")]
    pub(crate) fn memo(&self, _input: Id) -> Option<crate::function::MemoRef<'z, Db>> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<crate::function::MemoRef<'a, Db>>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.memo(self._zalsa, self._input.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<crate::function::MemoRef<'a, Db>> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<crate::function::MemoRef<'z, Db>> as Absent>::absent(),
        }
    }

    pub(crate) fn mark_validated_output(&self, _executor: DatabaseKeyIndex, _output_key: Id) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _executor: DatabaseKeyIndex,
            _output_key: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.mark_validated_output(self._zalsa, self._executor, self._output_key)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _executor,
                    _output_key,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    pub(crate) fn claim_word(&self, _key: Id) -> Option<&'z crate::sync::atomic::AtomicU64> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _key: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<&'a crate::sync::atomic::AtomicU64>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.claim_word(self._zalsa, self._key.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                None
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _key,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => None,
        }
    }

    pub(crate) fn delete_stale(&self, _executor: DatabaseKeyIndex, _stale_key: Id) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _executor: DatabaseKeyIndex,
            _stale_key: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.delete_stale(self._zalsa, self._executor, self._stale_key)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _executor,
                    _stale_key,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    pub(crate) fn flatten_cycle_head_dependencies(
        &self,
        _round: Option<&crate::round::Round<'_, Db>>,
        _id: Id,
        _flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _round: Option<&'o crate::round::Round<'o, Db>>,
            _id: Id,
            _flattened_input_outputs: &'o mut FxIndexSet<QueryEdge>,
            _seen: &'o mut FxHashSet<DatabaseKeyIndex>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.flatten_cycle_head_dependencies(
                    self._zalsa,
                    self._round,
                    self._id.of_kind(),
                    self._flattened_input_outputs,
                    self._seen,
                )
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _round,
                    _id,
                    _flattened_input_outputs,
                    _seen,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(any(test, feature = "persistence", feature = "salsa_unstable"))]
    pub(crate) fn ingredient_index(&self) -> IngredientIndex {
        self.index
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn slot_count(&self) -> Option<u64> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<u64>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.slot_count(self._zalsa)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<u64> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<u64> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn live_struct_ids(&self) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient
                    .live_struct_ids(self._zalsa)
                    .into_iter()
                    .map(Id::erase)
                    .collect()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    /// The ingredient that owns the page of `key`, a key of this ingredient: what the ingredient says, in terms of the kind of its keys.
    #[cfg(feature = "persistence")]
    pub(crate) fn owner_of_key(&self, key: Id) -> IngredientIndex {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            zalsa: &'o Zalsa<Db>,
            key: Id,
            own: IngredientIndex,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = IngredientIndex
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.owner_of_key(self.zalsa, self.key.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                self.own
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    zalsa: self.zalsa,
                    key,
                    own: self.index,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => self.index,
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn existence(&self, _id: Id) -> crate::Existence {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = crate::Existence
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.existence(self._zalsa, self._id.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <crate::Existence as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <crate::Existence as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn should_serialize(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.should_serialize(self._zalsa)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn field_changed_at(&self, _id: Id) -> Option<Revision> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<Revision>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.field_changed_at(self._zalsa, self._id.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<Revision> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<Revision> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn shared_memo_ids(&self) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.shared_memo_ids(self._zalsa)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn unsaved_reads(&self, _input: Id) -> Option<Vec<crate::zalsa_local::QueryEdge>> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<Vec<crate::zalsa_local::QueryEdge>>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.unsaved_reads(self._zalsa, self._input)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<Vec<crate::zalsa_local::QueryEdge>> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<Vec<crate::zalsa_local::QueryEdge>> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn unverified_persisted(&self, _into: &mut Vec<crate::DatabaseKeyIndex>) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _into: &'o mut Vec<crate::DatabaseKeyIndex>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.unverified_persisted(self._zalsa, self._into)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _into,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn key_is_there(&self, _input: Id) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.key_is_there(self._zalsa, self._input)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn prepare_memo_key(&self, input: Id) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            zalsa: OwnZalsa<'p0, Db>,
            input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.prepare_memo_key(self.zalsa, self.input)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_output_stamps(&self, _id: Id) -> Option<Box<[Revision]>> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: OwnZalsa<'p0, Db>,
            _id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Option<Box<[Revision]>>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.tracked_output_stamps(self._zalsa, self._id)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<Box<[Revision]>> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: crate::ingredient::OwnZalsa::new(self.zalsa),
                    _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<Box<[Revision]>> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn watermarked(&self, _input: Id) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.watermarked(self._zalsa, self._input)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn is_lowest_durability(&self, _input: Id) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.is_lowest_durability(self._zalsa, self._input)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn all_verified_now(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.all_verified_now(self._zalsa)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa: self.zalsa,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }
}

impl<'z, Db: Database> Placed<'z, Db> {
    pub(crate) fn debug_name(&self) -> &'static str {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = &'static str
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.debug_name()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <&'static str as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <&'static str as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn location(&self) -> &'static Location {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = &'static Location
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.location()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <&'static Location as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <&'static Location as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn jar_kind(&self) -> JarKind {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = JarKind
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.jar_kind()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <JarKind as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <JarKind as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn inspect_ids(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient
                    .inspect_ids(self._inspection)
                    .into_iter()
                    .map(Id::erase)
                    .collect()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn inspect_slot_matches(
        &self,
        _slots: crate::zalsa::SlotsStable<'_>,
        _id: Id,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _slots: crate::zalsa::SlotsStable<'p0>,
            _id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.inspect_slot_matches(self._slots, self._id.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _slots,
                    _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    pub(crate) fn maybe_changed_after(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        input: Id,
        revision: Revision,
    ) -> VerifyResult {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            db: &'o Db,
            zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            input: Id,
            revision: Revision,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = VerifyResult
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.maybe_changed_after(
                    self.db,
                    self.zalsa_local,
                    self.input.of_kind(),
                    self.revision,
                )
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <VerifyResult as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    db,
                    zalsa_local,
                    input,
                    revision,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <VerifyResult as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn fingerprint(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        _input: Id,
    ) -> Option<u64> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _db: &'o Db,
            _zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<u64>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.fingerprint(self._db, self._zalsa_local, self._input.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<u64> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _db,
                    _zalsa_local,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<u64> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn is_tracked_struct(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.is_tracked_struct()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keys_are_slots(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.keys_are_slots()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn struct_fields_changed_after(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _id: Id,
        _revision: Revision,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _id: Id,
            _revision: Revision,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.struct_fields_changed_after(
                    self._inspection,
                    self._id.of_kind(),
                    self._revision,
                )
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _id,
                    _revision,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    pub(crate) fn is_function(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.is_function()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn accumulator_summary_changed(&self) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.accumulator_summary_changed()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn accumulated_revisions(
        &self,
        db: &'z Db,
        zalsa_local: crate::zalsa_local::Local<'_, 'z, Db>,
        key_index: Id,
    ) -> Result<Option<&'z crate::zalsa_local::QueryRevisions<Db>>, crate::Stopped> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            db: &'o Db,
            key_index: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> DispatchLocal<Db> for Op<'o, Db> {
            type Out<'a>
                = Result<Option<&'a crate::zalsa_local::QueryRevisions<Db>>, crate::Stopped>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(
                self,
                ingredient: &'a I,
                zalsa_local: crate::zalsa_local::Local<'_, 'a, Db>,
            ) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.accumulated_revisions(self.db, zalsa_local, self.key_index.of_kind())
            }
            fn absent<'a>(
                self,
                _zalsa_local: crate::zalsa_local::Local<'_, 'a, Db>,
            ) -> Self::Out<'a>
            where
                Self: 'a,
            {
                Ok(<Option<&'a crate::zalsa_local::QueryRevisions<Db>> as Absent>::absent())
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch_local(
                self.jars,
                slot,
                Op {
                    db,
                    key_index,
                    _o: ::std::marker::PhantomData,
                },
                zalsa_local,
            ),
            None => Ok(None),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn inspected_memo(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'z, Db>,
        _input: Id,
    ) -> Option<crate::function::MemoRef<'z, Db>> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Option<crate::function::MemoRef<'a, Db>>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.inspected_memo(self._inspection, self._input.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<crate::function::MemoRef<'a, Db>> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<crate::function::MemoRef<'z, Db>> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn sync_table(&self) -> Option<&'z crate::function::SyncTable> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<&'a crate::function::SyncTable>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.sync_table()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<&'a crate::function::SyncTable> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<&'z crate::function::SyncTable> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_memo_outputs(
        &self,
        _guard: &mut crate::table::column::SlotGuardMut<'_>,
        _reading: crate::reading::Reading<'_, Db>,
    ) -> Option<crate::table::column::StaleOutputs> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _guard: &'o mut crate::table::column::SlotGuardMut<'p0>,
            _reading: crate::reading::Reading<'o, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Option<crate::table::column::StaleOutputs>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.take_memo_outputs(self._guard, self._reading)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<crate::table::column::StaleOutputs> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _guard,
                    _reading,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<crate::table::column::StaleOutputs> as Absent>::absent(),
        }
    }

    pub(crate) fn discard_memo(
        &self,
        _zalsa: &Zalsa<Db>,
        _guard: &mut crate::table::column::SlotGuardMut<'_>,
        _executor: Option<Id>,
    ) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _zalsa: &'o Zalsa<Db>,
            _guard: &'o mut crate::table::column::SlotGuardMut<'p0>,
            _executor: Option<Id>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.discard_memo(self._zalsa, self._guard, self._executor)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _zalsa,
                    _guard,
                    _executor,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn memo_memory_usage(
        &self,
        _guard: &crate::table::column::SlotGuard<'_, crate::table::column::Erased>,
        _reading: crate::reading::Reading<'_, Db>,
    ) -> Option<crate::database::MemoInfo> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _guard: &'o crate::table::column::SlotGuard<'p0, crate::table::column::Erased>,
            _reading: crate::reading::Reading<'o, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Option<crate::database::MemoInfo>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.memo_memory_usage(self._guard, self._reading)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<crate::database::MemoInfo> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _guard,
                    _reading,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<crate::database::MemoInfo> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn record_replaced_memos(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_, Db>,
        _on: bool,
    ) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, 'p1, Db: Database> {
            _access: crate::zalsa::OwnReclamation<'p0, 'p1, Db>,
            _on: bool,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, 'p1, Db: Database> Dispatch<Db> for Op<'o, 'p0, 'p1, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.record_replaced_memos(self._access, self._on)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _on,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn layer_slots(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_, Db>,
        _created: &crate::hash::FxHashSet<Id>,
        _emptied: Vec<Id>,
    ) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, 'p1, Db: Database> {
            _access: crate::zalsa::OwnReclamation<'p0, 'p1, Db>,
            _created: &'o crate::hash::FxHashSet<Id>,
            _emptied: Vec<Id>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, 'p1, Db: Database> Dispatch<Db> for Op<'o, 'p0, 'p1, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient
                    .layer_slots(
                        self._access,
                        &self._created.iter().map(|id| id.of_kind()).collect(),
                        self._emptied.into_iter().map(Id::of_kind).collect(),
                    )
                    .into_iter()
                    .map(Id::erase)
                    .collect()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _created,
                    _emptied,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn empty_slots(
        &self,
        _access: crate::zalsa::OwnReclamation<'_, '_, Db>,
        _ids: Vec<Id>,
    ) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, 'p1, Db: Database> {
            _access: crate::zalsa::OwnReclamation<'p0, 'p1, Db>,
            _ids: Vec<Id>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, 'p1, Db: Database> Dispatch<Db> for Op<'o, 'p0, 'p1, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.empty_slots(
                    self._access,
                    self._ids.into_iter().map(Id::of_kind).collect(),
                )
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _ids,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_created_memo_keys(&self) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient
                    .take_created_memo_keys()
                    .into_iter()
                    .map(Id::erase)
                    .collect()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_restored_pins(&self) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.take_restored_pins()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn pin_restored(&self, _id: Id) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.pin_restored(self.id)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    id: _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn collect_minimum_serialized_edges(
        &self,
        _reader: &crate::zalsa::MemoReader<'_, Db>,
        _edge: QueryEdge,
        _serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _reader: &'o crate::zalsa::MemoReader<'p0, Db>,
            _edge: QueryEdge,
            _serialized_edges: &'o mut FxIndexSet<QueryEdge>,
            _flattener: &'o mut crate::flatten::EdgeFlattener,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.collect_minimum_serialized_edges(
                    self._reader,
                    self._edge,
                    self._serialized_edges,
                    self._flattener,
                )
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _reader,
                    _edge,
                    _serialized_edges,
                    _flattener,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn push_empty_page(&self, _table: &crate::table::Table) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _table: &'o crate::table::Table,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.push_empty_page(self._table)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _table,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(all(feature = "accumulator", feature = "persistence"))]
    pub(crate) fn accumulated_in(
        &self,
        db: &'z Db,
        zalsa_local: crate::zalsa_local::Local<'_, 'z, Db>,
        key_index: Id,
    ) -> crate::accumulator::accumulated_map::ReadAccumulated<'z, Db> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            db: &'o Db,
            key_index: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> DispatchLocal<Db> for Op<'o, Db> {
            type Out<'a>
                = crate::accumulator::accumulated_map::ReadAccumulated<'a, Db>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(
                self,
                ingredient: &'a I,
                zalsa_local: crate::zalsa_local::Local<'_, 'a, Db>,
            ) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.accumulated_in(self.db, zalsa_local, self.key_index.of_kind())
            }
            fn absent<'a>(
                self,
                _zalsa_local: crate::zalsa_local::Local<'_, 'a, Db>,
            ) -> Self::Out<'a>
            where
                Self: 'a,
            {
                Ok(<(
                    Option<&'a crate::accumulator::accumulated_map::AccumulatedMap<Db>>,
                    crate::accumulator::accumulated_map::InputAccumulatedValues,
                ) as Absent>::absent())
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch_local(
                self.jars,
                slot,
                Op {
                    db,
                    key_index,
                    _o: ::std::marker::PhantomData,
                },
                zalsa_local,
            ),
            None => Ok(<(
                Option<&'z crate::accumulator::accumulated_map::AccumulatedMap<Db>>,
                crate::accumulator::accumulated_map::InputAccumulatedValues,
            ) as Absent>::absent()),
        }
    }

    #[cfg(feature = "accumulator")]
    #[cfg(not(feature = "persistence"))]
    pub(crate) fn accumulated(
        &self,
        db: &'z Db,
        zalsa_local: crate::zalsa_local::Local<'_, 'z, Db>,
        key_index: Id,
    ) -> crate::accumulator::accumulated_map::ReadAccumulated<'z, Db> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            db: &'o Db,
            key_index: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> DispatchLocal<Db> for Op<'o, Db> {
            type Out<'a>
                = crate::accumulator::accumulated_map::ReadAccumulated<'a, Db>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(
                self,
                ingredient: &'a I,
                zalsa_local: crate::zalsa_local::Local<'_, 'a, Db>,
            ) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.accumulated(self.db, zalsa_local, self.key_index.of_kind())
            }
            fn absent<'a>(
                self,
                _zalsa_local: crate::zalsa_local::Local<'_, 'a, Db>,
            ) -> Self::Out<'a>
            where
                Self: 'a,
            {
                Ok(<(
                    Option<&'a crate::accumulator::accumulated_map::AccumulatedMap<Db>>,
                    crate::accumulator::accumulated_map::InputAccumulatedValues,
                ) as Absent>::absent())
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch_local(
                self.jars,
                slot,
                Op {
                    db,
                    key_index,
                    _o: ::std::marker::PhantomData,
                },
                zalsa_local,
            ),
            None => Ok(<(
                Option<&'z crate::accumulator::accumulated_map::AccumulatedMap<Db>>,
                crate::accumulator::accumulated_map::InputAccumulatedValues,
            ) as Absent>::absent()),
        }
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn memory_usage(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Option<Vec<crate::database::SlotInfo>> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Option<Vec<crate::database::SlotInfo>>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.memory_usage(self._inspection)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<Vec<crate::database::SlotInfo>> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<Vec<crate::database::SlotInfo>> as Absent>::absent(),
        }
    }

    pub(crate) fn recovers_from_cycles(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.recovers_from_cycles()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                false
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => false,
        }
    }

    pub(crate) fn enter(
        &self,
        db: &'z Db,
        _zalsa_local: crate::zalsa_local::Local<'_, 'z, Db>,
        _key: Id,
    ) -> Result<(), crate::Stopped> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            db: &'o Db,
            _zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            _key: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Result<(), crate::Stopped>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.enter(self.db, self._zalsa_local, self._key.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                Ok(())
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    db,
                    _zalsa_local,
                    _key,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => Ok(()),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn is_persistable(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.is_persistable()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn values_in_memory(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _inputs: Option<&FxHashSet<Id>>,
    ) -> u64 {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, 'p1, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _inputs: Option<&'p1 FxHashSet<Id>>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, 'p1, Db: Database> Dispatch<Db> for Op<'o, 'p0, 'p1, Db> {
            type Out<'a>
                = u64
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.values_in_memory(self._inspection, self._inputs)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <u64 as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _inputs,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <u64 as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn drop_value_in_memory(
        &self,
        _access: crate::zalsa::OwnMemo<'_, Db>,
        _include_persisted: bool,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _access: crate::zalsa::OwnMemo<'p0, Db>,
            _include_persisted: bool,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.drop_value_in_memory(self._access, self._include_persisted)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _include_persisted,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn retire_owned_value(
        &self,
        _access: crate::zalsa::OwnMemo<'_, Db>,
        _batch: Option<
            &mut crate::spill::SpillBatch<'_, <Db as crate::storage_layout::HasJars>::Spill>,
        >,
        _report: &mut crate::OwnerRetirementReport,
    ) -> Result<(), crate::ownership::RetireError> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, 'p1, 'p2, Db: Database> {
            _access: crate::zalsa::OwnMemo<'p0, Db>,
            _batch: Option<
                &'p2 mut crate::spill::SpillBatch<
                    'p1,
                    <Db as crate::storage_layout::HasJars>::Spill,
                >,
            >,
            _report: &'o mut crate::OwnerRetirementReport,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, 'p1, 'p2, Db: Database> Dispatch<Db> for Op<'o, 'p0, 'p1, 'p2, Db> {
            type Out<'a>
                = Result<(), crate::ownership::RetireError>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.retire_owned_value(self._access, self._batch, self._report)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Result<(), crate::ownership::RetireError> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _batch,
                    _report,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Result<(), crate::ownership::RetireError> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn invalidate_memo(&self, _access: crate::zalsa::OwnMemo<'_, Db>) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _access: crate::zalsa::OwnMemo<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.invalidate_memo(self._access)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn touch_memos(&self) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.touch_memos()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn serialize<S: serde::Serializer>(
        &self,
        inspection: crate::zalsa::IngredientInspection<'z, Db>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'p0, Db: Database, S> {
            inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            serializer: S,
        }
        impl<'p0, Db: Database, S: serde::Serializer> Dispatch<Db> for Op<'p0, Db, S> {
            type Out<'a>
                = Result<S::Ok, S::Error>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.serialize(self.inspection, self.serializer)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                Err(serde::ser::Error::custom(
                    "the storage has no ingredient at this index",
                ))
            }
        }
        let op = Op {
            inspection,
            serializer,
        };
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(self.jars, slot, op),
            None => <Op<'_, Db, S> as Dispatch<Db>>::absent(op),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn serialize_with_errors<S: serde::Serializer>(
        &self,
        inspection: crate::zalsa::IngredientInspection<'z, Db>,
        errors: &'z crate::save::SaveContext,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database, S> {
            inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            errors: &'o crate::save::SaveContext,
            serializer: S,
        }
        impl<'o, 'p0, Db: Database, S: serde::Serializer> Dispatch<Db> for Op<'o, 'p0, Db, S> {
            type Out<'a>
                = Result<S::Ok, S::Error>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.serialize_with_errors(self.inspection, self.errors, self.serializer)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                Err(serde::ser::Error::custom(
                    "the storage has no ingredient at this index",
                ))
            }
        }
        let op = Op {
            inspection,
            errors,
            serializer,
        };
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(self.jars, slot, op),
            None => <Op<'_, '_, Db, S> as Dispatch<Db>>::absent(op),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn validate_interned(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _id: Id,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _id: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.validate_interned(self._inspection, self._id.of_kind())
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _id,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn answers_without_a_revision(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.answers_without_a_revision()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keeps_fields(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.keeps_fields()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn record_kept_fields(&self) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.record_kept_fields()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn age_kept(&self, _now: u64) -> u64 {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _now: u64,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = u64
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.age_kept(self._now)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <u64 as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _now,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <u64 as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn kept_idle_since(&self, _into: &mut Vec<Option<u64>>) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _into: &'o mut Vec<Option<u64>>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.kept_idle_since(self._into)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _into,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn keep_variants(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        _pass: &crate::variants::KeepPass<Db>,
    ) -> (u64, u64) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _db: &'o Db,
            _zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            _pass: &'o crate::variants::KeepPass<Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = (u64, u64)
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.keep_variants(self._db, self._zalsa_local, self._pass)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <(u64, u64) as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _db,
                    _zalsa_local,
                    _pass,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <(u64, u64) as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take_pending_variants(&self) -> Vec<(Id, crate::variants::Read<Db>)> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Vec<(Id, crate::variants::Read<Db>)>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient
                    .take_pending_variants()
                    .into_iter()
                    .map(|(id, read)| (id.erase(), read))
                    .collect()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<(Id, crate::variants::Read<Db>)> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<(Id, crate::variants::Read<Db>)> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn drain_kept(&self, _reading: crate::reading::Reading<'_, Db>) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _reading: crate::reading::Reading<'o, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.drain_kept(self._reading)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _reading,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn verify_persisted_key(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        _input: Id,
    ) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _db: &'o Db,
            _zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            _input: Id,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.verify_persisted_key(self._db, self._zalsa_local, self._input)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _db,
                    _zalsa_local,
                    _input,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_output_fingerprint(
        &self,
        _output: crate::function::outputs::OwnOutput<'_, Db>,
    ) -> Option<u64> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _output: crate::function::outputs::OwnOutput<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Option<u64>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.tracked_output_fingerprint(self._output)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<u64> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _output,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<u64> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn spill_persisted(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
        _batch: &mut crate::spill::SpillBatch<'_, <Db as crate::storage_layout::HasJars>::Spill>,
        _inputs: Option<&FxHashSet<Id>>,
    ) -> Result<(), crate::SpillWriteError> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, 'p1, 'p2, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _batch: &'o mut crate::spill::SpillBatch<
                'p1,
                <Db as crate::storage_layout::HasJars>::Spill,
            >,
            _inputs: Option<&'p2 FxHashSet<Id>>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, 'p1, 'p2, Db: Database> Dispatch<Db> for Op<'o, 'p0, 'p1, 'p2, Db> {
            type Out<'a>
                = Result<(), crate::SpillWriteError>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.spill_persisted(self._inspection, self._batch, self._inputs)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Result<(), crate::SpillWriteError> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _batch,
                    _inputs,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Result<(), crate::SpillWriteError> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn commit_spill(
        &self,
        _access: crate::zalsa::OwnMemo<'_, Db>,
        _flushed: &mut crate::spill::FlushedSpills,
        _counters: &crate::spill::SpillCounters,
    ) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _access: crate::zalsa::OwnMemo<'p0, Db>,
            _flushed: &'o mut crate::spill::FlushedSpills,
            _counters: &'o crate::spill::SpillCounters,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.commit_spill(self._access, self._flushed, self._counters)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _access,
                    _flushed,
                    _counters,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn verify_persisted(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        _part: usize,
        _parts: usize,
    ) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _db: &'o Db,
            _zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            _part: usize,
            _parts: usize,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.verify_persisted(self._db, self._zalsa_local, self._part, self._parts)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _db,
                    _zalsa_local,
                    _part,
                    _parts,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn verify_persisted_by_closure(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
    ) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _db: &'o Db,
            _zalsa_local: crate::zalsa_local::Local<'o, 'o, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.verify_persisted_by_closure(self._db, self._zalsa_local)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _db,
                    _zalsa_local,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn unchanged_since_restore(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.unchanged_since_restore()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn touched_by(&self) -> Option<String> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<String>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.touched_by()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<String> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<String> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn mark_restored(&self) {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = ()
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.mark_restored()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <() as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <() as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    #[cfg(feature = "accumulator")]
    pub(crate) fn restored_accumulator_replays(
        &self,
        _inspection: crate::zalsa::IngredientInspection<'_, Db>,
    ) -> Vec<Id> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, 'p0, Db: Database> {
            _inspection: crate::zalsa::IngredientInspection<'p0, Db>,
            _o: Marker<'o, Db>,
        }
        impl<'o, 'p0, Db: Database> Dispatch<Db> for Op<'o, 'p0, Db> {
            type Out<'a>
                = Vec<Id>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.restored_accumulator_replays(self._inspection)
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Vec<Id> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _inspection,
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Vec<Id> as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn changed_durability(&self) -> bool {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = bool
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.changed_durability()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <bool as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <bool as Absent>::absent(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn changed_durability_by(&self) -> Option<String> {
        // The operation: what the visit does with the ingredient it is given.
        struct Op<'o, Db: Database> {
            _o: Marker<'o, Db>,
        }
        impl<'o, Db: Database> Dispatch<Db> for Op<'o, Db> {
            type Out<'a>
                = Option<String>
            where
                Self: 'a;
            fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
            where
                Self: 'a,
            {
                ingredient.changed_durability_by()
            }
            fn absent<'a>(self) -> Self::Out<'a>
            where
                Self: 'a,
            {
                <Option<String> as Absent>::absent()
            }
        }
        match self.slot {
            Some(slot) => <<Db as HasJars>::Jars as Jars<Db>>::dispatch(
                self.jars,
                slot,
                Op {
                    _o: ::std::marker::PhantomData,
                },
            ),
            None => <Option<String> as Absent>::absent(),
        }
    }
}
