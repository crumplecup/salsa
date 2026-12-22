//! The ingredients of a database as a type: what the database names, in the order of their indices.
//!
//! A [`Jars`] is a struct of the typed ingredients of the jars a database names. Nothing is erased:
//!
//! - what an ingredient *can do* is chosen by the ingredient, statically, through the [`Visitor`] method it calls from
//!   [`Ingredient::accept`]: there is no `Option` of a capability and no trait object;
//! - an index that is data (an edge of a dependency, a number in a saved state) is admitted once, into a [`Jars::Slot`], an enum with
//!   a variant for each ingredient, and dispatch on a slot is an exhaustive `match`: the only check is the one that makes the slot.

use crate::function::VerifyResult;
use crate::ingredient::Ingredient;
use crate::zalsa::IngredientIndex;
use crate::{Database, Id, Revision};

/// What is done to an ingredient, by the kind of ingredient it is. An ingredient calls the method of its own kind from
/// [`Ingredient::accept`], so a visitor says what to do for each kind and nothing is asked of an ingredient that cannot do it.
pub trait Visitor<Db: Database>: Sized {
    /// What the visit gives back.
    type Out;

    /// An ingredient with no capability beyond [`Ingredient`]: inputs' fields, accumulators, the keyed and row ingredients.
    fn other<I: Ingredient<Db>>(self, ingredient: &I) -> Self::Out;

    /// A struct that owns pages of the table (an input, an interned struct, a tracked struct).
    fn owner<I: Ingredient<Db>>(self, ingredient: &I) -> Self::Out;

    /// A tracked function.
    fn function<I: Ingredient<Db>>(self, ingredient: &I) -> Self::Out;
}

/// The slots of one jar's ingredients: one for each, so dispatch on a slot cannot miss.
pub trait JarSlots: Copy + 'static {
    /// How many ingredients the jar has.
    const COUNT: u32;

    /// The slot of the `local`th ingredient of the jar, or `None` past the last.
    fn admit(local: u32) -> Option<Self>;

    /// The position of the slot in its jar.
    fn local(self) -> u32;
}

/// A database that has jars: the one place that says which, as a type.
pub trait HasJars {
    /// The jars of this database: the type that holds its ingredients.
    type Jars: Jars;
}

/// The ingredients of one database, as the types they are.
pub trait Jars: Send + Sync + Sized + 'static {
    /// One variant for each ingredient of the database.
    type Slot: Copy + 'static;

    /// How many ingredients the database has.
    const COUNT: u32;

    /// The slot of the ingredient at `index`: the one check of an index that is data, for a number that has not been proved.
    fn admit(index: IngredientIndex) -> Option<Self::Slot>;

    /// The index of the ingredient at `slot`.
    fn index_of(slot: Self::Slot) -> IngredientIndex;

    /// Gives the ingredient at `slot` to `visitor`, by the method of its kind.
    fn visit<Db: Database + HasJars<Jars = Self>, V: Visitor<Db>>(&self, slot: Self::Slot, visitor: V) -> V::Out;

    /// Gives every ingredient, in the order of their indices, to a visitor made for each.
    fn visit_each<Db: Database + HasJars<Jars = Self>, V: Visitor<Db>>(&self, make: impl FnMut() -> V, each: impl FnMut(V::Out));
}

/// Whether the ingredient at `index` has changed after `revision`: the visit that verification makes of an edge.
pub struct MaybeChangedAfter<'db, Db: Database> {
    pub db: &'db Db,
    pub input: Id,
    pub revision: Revision,
}
