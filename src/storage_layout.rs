//! The ingredients of a database as a type: what the database names, in the order of their indices.
//!
//! A [`Jars`] is a struct of the typed ingredients of the jars a database names. Nothing is erased:
//!
//! - what an ingredient *can do* is a method of [`Ingredient`] (a no-op for the ones that cannot do it), so there is no `Option` of a
//!   capability and no trait object;
//! - an index that is data (an edge of a dependency, a number in a saved state) is admitted once, into a [`Jars::Slot`], an enum with
//!   a variant for each ingredient, and dispatch on a slot is an exhaustive `match`: the only check is the one that makes the slot.

use crate::ingredient::Ingredient;
use crate::zalsa::IngredientIndex;
use crate::Database;

/// What is done to an ingredient found by a slot. Rust has no closure that is generic over the type of what it is given, so each operation
/// the engine runs on an ingredient it found by an index is a type that implements this.
pub trait Visitor<Db: Database>: Sized {
    /// What the visit gives back: it can borrow from the ingredient it was given.
    type Out<'a>
    where
        Self: 'a;

    /// The operation, given the ingredient as the type it is.
    fn ingredient<'a, I: Ingredient<Db>>(&mut self, ingredient: &'a I) -> Self::Out<'a>
    where
        Self: 'a;

    /// The answer for a slot that holds no ingredient: what an ingredient that cannot do the operation answers.
    fn absent<'a>(&mut self) -> Self::Out<'a>
    where
        Self: 'a;
}

/// [`Visitor`], for an operation that changes the ingredient.
pub trait VisitorMut<Db: Database>: Sized {
    /// What the visit gives back.
    type Out;

    /// The operation, given the ingredient as the type it is.
    fn ingredient<I: Ingredient<Db>>(&mut self, ingredient: &mut I) -> Self::Out;

    /// The answer for a slot that holds no ingredient.
    fn absent(&mut self) -> Self::Out;
}

/// A database that has jars: the one place that says which, as a type.
pub trait HasJars {
    /// The jars of this database: the type that holds its ingredients.
    type Jars: Jars;
}

/// What a jar makes: one ingredient, or a pair of those (nested for more). The slots of the set are one for each ingredient, so a dispatch on a
/// slot cannot miss.
pub trait IngredientSet<Db: Database>: Send + Sync + 'static {
    /// One variant for each ingredient of the set.
    type Slot: Copy + 'static;

    /// How many ingredients the set has.
    const COUNT: u32;

    /// The slot of the `local`th ingredient of the set, or `None` past the last.
    fn admit(local: u32) -> Option<Self::Slot>;

    /// The position of the slot in its set.
    fn local(slot: Self::Slot) -> u32;

    /// Gives the ingredient at `slot` to `visitor`.
    fn visit<'a, V: Visitor<Db> + 'a>(&'a self, slot: Self::Slot, visitor: &mut V) -> V::Out<'a>;

    /// Gives the ingredient at `slot` to `visitor`, to change.
    fn visit_mut<V: VisitorMut<Db>>(&mut self, slot: Self::Slot, visitor: &mut V) -> V::Out;

    /// Gives every ingredient, in the order of their indices, to `visitor`.
    fn visit_each<'a, V: Visitor<Db> + 'a>(&'a self, visitor: &mut V, each: &mut impl FnMut(V::Out<'a>));

    /// Gives every ingredient, in the order of their indices, to `visitor`, to change.
    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out));
}

impl<Db: Database, I: Ingredient<Db>> IngredientSet<Db> for I {
    type Slot = ();
    const COUNT: u32 = 1;

    fn admit(local: u32) -> Option<()> {
        (local == 0).then_some(())
    }

    fn local((): ()) -> u32 {
        0
    }

    fn visit<'a, V: Visitor<Db> + 'a>(&'a self, (): (), visitor: &mut V) -> V::Out<'a> {
        visitor.ingredient(self)
    }

    fn visit_mut<V: VisitorMut<Db>>(&mut self, (): (), visitor: &mut V) -> V::Out {
        visitor.ingredient(self)
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(&'a self, visitor: &mut V, each: &mut impl FnMut(V::Out<'a>)) {
        each(visitor.ingredient(self));
    }

    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out)) {
        each(visitor.ingredient(self));
    }
}

/// A set that has a first ingredient: the one at the jar's index.
pub trait Headed<Db: Database>: IngredientSet<Db> {
    /// The type of the first ingredient.
    type Head: Ingredient<Db>;

    /// The first ingredient.
    fn head(&self) -> &Self::Head;
}

impl<Db: Database, I: Ingredient<Db>> Headed<Db> for I {
    type Head = I;

    fn head(&self) -> &I {
        self
    }
}

impl<Db: Database, A: Headed<Db>, B: IngredientSet<Db>> Headed<Db> for Pair<A, B> {
    type Head = A::Head;

    fn head(&self) -> &A::Head {
        self.0.head()
    }
}

/// The slot of one of two sets.
#[derive(Clone, Copy)]
pub enum Either<A, B> {
    /// A slot of the first set.
    First(A),
    /// A slot of the second set.
    Second(B),
}

/// Two sets in one, the ingredients of the first before those of the second.
pub struct Pair<A, B>(pub A, pub B);

impl<Db: Database, A: IngredientSet<Db>, B: IngredientSet<Db>> IngredientSet<Db> for Pair<A, B> {
    type Slot = Either<A::Slot, B::Slot>;
    const COUNT: u32 = A::COUNT + B::COUNT;

    fn admit(local: u32) -> Option<Self::Slot> {
        if local < A::COUNT {
            A::admit(local).map(Either::First)
        } else {
            B::admit(local - A::COUNT).map(Either::Second)
        }
    }

    fn local(slot: Self::Slot) -> u32 {
        match slot {
            Either::First(a) => A::local(a),
            Either::Second(b) => A::COUNT + B::local(b),
        }
    }

    fn visit<'a, V: Visitor<Db> + 'a>(&'a self, slot: Self::Slot, visitor: &mut V) -> V::Out<'a> {
        match slot {
            Either::First(a) => self.0.visit(a, visitor),
            Either::Second(b) => self.1.visit(b, visitor),
        }
    }

    fn visit_mut<V: VisitorMut<Db>>(&mut self, slot: Self::Slot, visitor: &mut V) -> V::Out {
        match slot {
            Either::First(a) => self.0.visit_mut(a, visitor),
            Either::Second(b) => self.1.visit_mut(b, visitor),
        }
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(&'a self, visitor: &mut V, each: &mut impl FnMut(V::Out<'a>)) {
        self.0.visit_each(visitor, each);
        self.1.visit_each(visitor, each);
    }

    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out)) {
        self.0.visit_each_mut(visitor, each);
        self.1.visit_each_mut(visitor, each);
    }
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

    /// Gives the ingredient at `slot` to `visitor`.
    fn visit<'a, Db: Database + HasJars<Jars = Self>, V: Visitor<Db> + 'a>(&'a self, slot: Self::Slot, visitor: &mut V) -> V::Out<'a>;

    /// Gives the ingredient at `slot` to `visitor`, to change.
    fn visit_mut<Db: Database + HasJars<Jars = Self>, V: VisitorMut<Db>>(&mut self, slot: Self::Slot, visitor: &mut V) -> V::Out;

    /// Gives every ingredient, in the order of their indices, to `visitor`.
    fn visit_each<'a, Db: Database + HasJars<Jars = Self>, V: Visitor<Db> + 'a>(&'a self, visitor: &mut V, each: &mut impl FnMut(V::Out<'a>));

    /// Gives every ingredient, in the order of their indices, to `visitor`, to change.
    fn visit_each_mut<Db: Database + HasJars<Jars = Self>, V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out));
}

/// What an operation answers for an index that is not of the database: the answer of an ingredient that cannot do it.
pub trait Absent {
    /// The answer.
    fn absent() -> Self;
}

impl Absent for () {
    fn absent() {}
}
impl Absent for bool {
    fn absent() -> bool {
        false
    }
}
impl Absent for u64 {
    fn absent() -> u64 {
        0
    }
}
impl Absent for (u64, u64) {
    fn absent() -> Self {
        (0, 0)
    }
}
impl Absent for usize {
    fn absent() -> usize {
        0
    }
}
impl<T> Absent for Option<T> {
    fn absent() -> Self {
        None
    }
}
impl<T> Absent for Vec<T> {
    fn absent() -> Self {
        Vec::new()
    }
}

/// What a struct of a database has to say to the jars that are of it: where its ingredients start, and the cell its ingredient reads the
/// columns of its queries from. The cell is the same whichever of the struct and a function is made first, so there is no order, and a
/// jar cannot be made for a struct that the database does not have, because the database would not have a [`Wire`] of it.
pub struct Wired {
    index: IngredientIndex,
    columns: crate::table::column::StructColumns,
    pending: std::sync::Mutex<Vec<crate::sync::Arc<dyn crate::table::column::ErasedColumn>>>,
}

impl Wired {
    /// The wiring of the struct whose first ingredient is at `index`.
    pub fn new(index: IngredientIndex) -> Self {
        Self {
            index,
            columns: Default::default(),
            pending: Default::default(),
        }
    }

    /// The index of the struct's ingredient.
    pub fn index(&self) -> IngredientIndex {
        self.index
    }

    /// The cell the struct's ingredient is made with.
    pub fn columns(&self) -> crate::table::column::StructColumns {
        self.columns.shared()
    }

    /// Gives the struct a column of a function that is of it.
    pub fn register_column(&self, column: crate::sync::Arc<dyn crate::table::column::ErasedColumn>) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(column);
    }

    /// Ends the wiring: the columns of the struct are given to it once, and shared with every page of it.
    pub fn freeze(self) {
        let pending = self
            .pending
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.columns.freeze(pending);
    }
}

/// A database that has the struct jar `S`, and so has its wiring.
pub trait Wire<S: ?Sized> {
    /// The wiring of `S`.
    fn wire(&self) -> &Wired;
}

/// The wiring of every jar in `D`, a tuple of struct jars: a jar names the struct jars it is of as its `Deps`, and is made only from
/// a wiring that has all of them.
pub trait Wires<D> {
    /// Gives each wiring of `D`, in order.
    fn each<'a>(&'a self, each: &mut impl FnMut(&'a Wired));
}

impl<W> Wires<()> for W {
    fn each<'a>(&'a self, _: &mut impl FnMut(&'a Wired)) {}
}

macro_rules! wires_tuple {
    ($($s:ident),+) => {
        impl<W, $($s: ?Sized),+> Wires<($(Box<$s>,)+)> for W
        where
            $(W: Wire<$s>),+
        {
            fn each<'a>(&'a self, each: &mut impl FnMut(&'a Wired)) {
                $(each(<W as Wire<$s>>::wire(self));)+
            }
        }
    };
}
wires_tuple!(A);
wires_tuple!(A, B);
wires_tuple!(A, B, C);
wires_tuple!(A, B, C, D);

use crate::zalsa::IngredientIndex;

/// How many ingredients a field ingredient's struct has of it.
pub trait Counted {
    /// The count.
    const COUNT: u32;
}

/// The ingredients of the fields of a struct: as many as [`Counted::COUNT`], all of one type.
pub struct Fields<I>(Box<[I]>);

impl<I: Counted> Fields<I> {
    /// The field ingredients, made by `make` for each of their positions.
    pub fn new(make: impl FnMut(u32) -> I) -> Self {
        Self((0..I::COUNT).map(make).collect())
    }
}

/// A position among the field ingredients of a struct: one that there is one at.
#[derive(Clone, Copy)]
pub struct FieldSlot(u32);

impl<Db: Database, I: Ingredient<Db> + Counted> IngredientSet<Db> for Fields<I> {
    type Slot = FieldSlot;
    const COUNT: u32 = I::COUNT;

    fn admit(local: u32) -> Option<FieldSlot> {
        (local < I::COUNT).then_some(FieldSlot(local))
    }

    fn local(slot: FieldSlot) -> u32 {
        slot.0
    }

    fn visit<'a, V: Visitor<Db> + 'a>(&'a self, slot: FieldSlot, visitor: &mut V) -> V::Out<'a> {
        match self.0.get(slot.0 as usize) {
            Some(ingredient) => visitor.ingredient(ingredient),
            None => visitor.absent(),
        }
    }

    fn visit_mut<V: VisitorMut<Db>>(&mut self, slot: FieldSlot, visitor: &mut V) -> V::Out {
        match self.0.get_mut(slot.0 as usize) {
            Some(ingredient) => visitor.ingredient(ingredient),
            None => visitor.absent(),
        }
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(&'a self, visitor: &mut V, each: &mut impl FnMut(V::Out<'a>)) {
        for ingredient in &self.0 {
            each(visitor.ingredient(ingredient));
        }
    }

    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out)) {
        for ingredient in &mut self.0 {
            each(visitor.ingredient(ingredient));
        }
    }
}
