//! The ingredients of a database as a type: what the database names, in the order of their indices.
//!
//! A [`Jars`] is a struct of the typed ingredients of the jars a database names. Nothing is erased:
//!
//! - what an ingredient *can do* is a method of [`Ingredient`] (a no-op for the ones that cannot do it), so there is no `Option` of a
//!   capability and no trait object;
//! - an index that is data (an edge of a dependency, a number in a saved state) is admitted once, into a [`Jars::Slot`], an enum with
//!   a variant for each ingredient, and dispatch on a slot is an exhaustive `match`: the only check is the one that makes the slot.

use crate::Database;
use crate::ingredient::Ingredient;
use crate::zalsa::IngredientIndex;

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

/// What is done once to the ingredient a slot is of, taking what it needs with it: the operation is consumed by it.
pub trait Dispatch<Db: Database>: Sized {
    /// What the dispatch gives back: it can borrow from the ingredient it was given.
    type Out<'a>
    where
        Self: 'a;

    /// The operation, given the ingredient as the type it is.
    fn ingredient<'a, I: Ingredient<Db>>(self, ingredient: &'a I) -> Self::Out<'a>
    where
        Self: 'a;

    /// The answer for a slot that holds no ingredient: what an ingredient that cannot do the operation answers.
    fn absent<'a>(self) -> Self::Out<'a>
    where
        Self: 'a;
}

/// [`Dispatch`], for an operation that runs on the state of the thread: it is given with the ingredient, and not held by the operation,
/// so what the operation gives back is bound to the lifetime the state's reads are valid for (`'r`), and not to how long the state is lent.
pub trait DispatchLocal<Db: Database>: Sized {
    /// What the dispatch gives back: it can borrow from the ingredient it was given, and from what the state reads.
    type Out<'r>
    where
        Self: 'r;

    /// The operation, given the ingredient as the type it is, and the state it runs on.
    fn ingredient<'r, I: Ingredient<Db>, T: crate::zalsa_local::Top<Db>>(
        self,
        ingredient: &'r I,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> Self::Out<'r>
    where
        Self: 'r;

    /// The answer for a slot that holds no ingredient.
    fn absent<'r, T: crate::zalsa_local::Top<Db>>(
        self,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> Self::Out<'r>
    where
        Self: 'r;
}

/// [`Dispatch`], for an operation that changes the ingredient.
pub trait DispatchMut<Db: Database>: Sized {
    /// What the dispatch gives back.
    type Out;

    /// The operation, given the ingredient as the type it is.
    fn ingredient<I: Ingredient<Db>>(self, ingredient: &mut I) -> Self::Out;

    /// The answer for a slot that holds no ingredient.
    fn absent(self) -> Self::Out;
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

/// What is done to two layouts of one database at once: each ingredient of one, with the ingredient of the other at the same place.
pub trait ZipVisitor<Db: Database>: Sized {
    /// The operation, given an ingredient and the one that is at its place in the other layout.
    fn pair<I: Ingredient<Db>>(&mut self, source: &I, target: &mut I);
}

/// A database that has jars: the one place that says which, as a type.
pub trait HasJars: Sized {
    /// The jars of this database: the type that holds its ingredients.
    type Jars: Jars<Self>;

    /// The scratch of the kinds that the database names: one [`ScratchCell`](crate::plumbing::ScratchCell) of each, as fields. A handle
    /// has its own, made empty with the handle.
    type Scratches: Default;

    /// What the database does with the events of its storage: a value of it is given when the storage is made.
    type Events: crate::event::EventSink<Self>;

    /// Where the database spills the values of its memos: a value of it is given when the storage is made, and a read of a spilled value is given
    /// it as a token. [`NoSpill`](crate::NoSpill) if the database names none.
    type Spill: crate::SpillStore + Clone;
}

/// What a jar makes: one ingredient, or a pair of those (nested for more). The slots of the set are one for each ingredient, so a dispatch on a
/// slot cannot miss.
pub trait IngredientSet<Db: Database>: Send + Sync + 'static {
    /// One variant for each ingredient of the set.
    type Slot: Copy + Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe + 'static;

    /// How many ingredients the set has.
    const COUNT: u32;

    /// What a layer holds of the fields of the structs of the set: that of each ingredient, in the shape of the set.
    #[cfg(feature = "persistence")]
    type Kept: crate::ingredient::KeptFieldSet<Db> + Default;

    /// What was kept since the layer began, which stops being kept.
    #[cfg(feature = "persistence")]
    fn take_kept(&self) -> Self::Kept;

    /// What a memo holds of the accumulated values of its query: the cell of each ingredient, in the shape of the set.
    type Accumulated: crate::accumulated_cells::AccumulatedCells;

    /// What a round keeps of each ingredient, in the shape of the set.
    type Unfinished: Default + 'static;

    /// What a thread has been dealt of the pools of each ingredient, in the shape of the set: its lane of each.
    type Lane: Default + Send + 'static;

    /// Gives back what a thread was dealt of the pools of the ingredients of the set, for a thread that is done.
    fn release_lanes(&self, lane: &mut Self::Lane);

    /// What a layer holds of the memos of the queries of the set: that of each ingredient, in the shape of the set.
    #[cfg(feature = "persistence")]
    type Slots: crate::zalsa::MemoSlotSet<Db> + Default;

    /// The sets of memos that were made for a layer, which stop being held where they were made.
    #[cfg(feature = "persistence")]
    fn take_slots(&self) -> Self::Slots;

    /// The slot of the `local`th ingredient of the set, or `None` past the last.
    fn admit(local: u32) -> Option<Self::Slot>;

    /// The position of the slot in its set.
    fn local(slot: Self::Slot) -> u32;

    /// Gives the ingredient at `slot` to `visitor`.
    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: Self::Slot, visitor: V) -> V::Out<'a>;

    /// Gives the ingredient at `slot` to `visitor`, with the state it runs on.
    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: Self::Slot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r>;

    /// Gives the ingredient at `slot` to `visitor`, to change.
    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: Self::Slot, visitor: V) -> V::Out;

    /// Gives every ingredient, in the order of their indices, to `visitor`.
    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    );

    /// Gives every ingredient, with the one at its place in `target`, to `visitor`.
    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V);

    /// Gives every ingredient, in the order of their indices, to `visitor`, to change.
    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out));
}

impl<Db: Database, I: Ingredient<Db>> IngredientSet<Db> for I {
    type Slot = ();
    const COUNT: u32 = 1;

    #[cfg(feature = "persistence")]
    type Kept = I::Kept;

    #[cfg(feature = "persistence")]
    fn take_kept(&self) -> Self::Kept {
        self.take_kept_fields()
    }

    type Accumulated = I::Accumulated;

    type Unfinished = I::Unfinished;

    type Lane = I::Lane;

    fn release_lanes(&self, lane: &mut I::Lane) {
        self.release_lane(lane);
    }

    #[cfg(feature = "persistence")]
    type Slots = I::Slots;

    #[cfg(feature = "persistence")]
    fn take_slots(&self) -> Self::Slots {
        Ingredient::take_slots(self)
    }

    fn admit(local: u32) -> Option<()> {
        (local == 0).then_some(())
    }

    fn local((): ()) -> u32 {
        0
    }

    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, (): (), visitor: V) -> V::Out<'a> {
        visitor.ingredient(self)
    }

    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        (): (),
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r> {
        visitor.ingredient(self, local)
    }

    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, (): (), visitor: V) -> V::Out {
        visitor.ingredient(self)
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) {
        each(visitor.ingredient(self));
    }

    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V) {
        visitor.pair(self, target);
    }

    fn visit_each_mut<V: VisitorMut<Db>>(
        &mut self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out),
    ) {
        each(visitor.ingredient(self));
    }
}

/// The slot of an ingredient of the database `Db`: one variant for each.
pub type SlotOf<Db> = <<Db as HasJars>::Jars as Jars<Db>>::Slot;

/// A set that has a first ingredient: the one at the jar's index.
pub trait Headed<Db: Database>: IngredientSet<Db> {
    /// The type of the first ingredient.
    type Head: Ingredient<Db>;

    /// The first ingredient.
    fn head(&self) -> &Self::Head;

    /// The first ingredient, to change.
    fn head_mut(&mut self) -> &mut Self::Head;

    /// The slot of the first ingredient in its set: a constant of the type of the set, so what makes a key of the first ingredient (which
    /// has the type of the set) says where the ingredient is without a number to be checked.
    fn head_slot() -> Self::Slot;
}

impl<Db: Database, I: Ingredient<Db>> Headed<Db> for I {
    type Head = I;

    fn head(&self) -> &I {
        self
    }

    fn head_mut(&mut self) -> &mut I {
        self
    }

    fn head_slot() {}
}

impl<Db: Database, A: Headed<Db>, B: IngredientSet<Db>> Headed<Db> for Pair<A, B> {
    type Head = A::Head;

    fn head(&self) -> &A::Head {
        self.0.head()
    }

    fn head_mut(&mut self) -> &mut A::Head {
        self.0.head_mut()
    }

    fn head_slot() -> Self::Slot {
        Either::First(A::head_slot())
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

    #[cfg(feature = "persistence")]
    type Kept = (A::Kept, B::Kept);

    #[cfg(feature = "persistence")]
    fn take_kept(&self) -> Self::Kept {
        (self.0.take_kept(), self.1.take_kept())
    }

    type Accumulated = (A::Accumulated, B::Accumulated);

    type Unfinished = (A::Unfinished, B::Unfinished);

    type Lane = (A::Lane, B::Lane);

    fn release_lanes(&self, (first, second): &mut Self::Lane) {
        self.0.release_lanes(first);
        self.1.release_lanes(second);
    }

    #[cfg(feature = "persistence")]
    type Slots = (A::Slots, B::Slots);

    #[cfg(feature = "persistence")]
    fn take_slots(&self) -> Self::Slots {
        (self.0.take_slots(), self.1.take_slots())
    }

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

    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: Self::Slot, visitor: V) -> V::Out<'a> {
        match slot {
            Either::First(a) => self.0.dispatch(a, visitor),
            Either::Second(b) => self.1.dispatch(b, visitor),
        }
    }

    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: Self::Slot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r> {
        match slot {
            Either::First(a) => self.0.dispatch_local(a, visitor, local),
            Either::Second(b) => self.1.dispatch_local(b, visitor, local),
        }
    }

    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: Self::Slot, visitor: V) -> V::Out {
        match slot {
            Either::First(a) => self.0.dispatch_mut(a, visitor),
            Either::Second(b) => self.1.dispatch_mut(b, visitor),
        }
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) {
        self.0.visit_each(visitor, each);
        self.1.visit_each(visitor, each);
    }

    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V) {
        self.0.zip_each_mut(&mut target.0, visitor);
        self.1.zip_each_mut(&mut target.1, visitor);
    }

    fn visit_each_mut<V: VisitorMut<Db>>(
        &mut self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out),
    ) {
        self.0.visit_each_mut(visitor, each);
        self.1.visit_each_mut(visitor, each);
    }
}

/// The ingredients of one database, as the types they are.
pub trait Jars<Db>: Send + Sync + Sized + 'static {
    /// One variant for each ingredient of the database.
    type Slot: Copy + Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe + 'static;

    /// How many ingredients the database has.
    const COUNT: u32;

    /// What a layer holds of the fields of the structs of the database: one place for each ingredient that keeps some.
    #[cfg(feature = "persistence")]
    type Kept: crate::ingredient::KeptFieldSet<Db> + Default;

    /// What was kept since the layer began, which stops being kept.
    #[cfg(feature = "persistence")]
    fn take_kept(&self) -> Self::Kept;

    /// What a memo holds of the accumulated values of its query: one cell for each ingredient, in the shape of the jars.
    type Accumulated: crate::accumulated_cells::AccumulatedCells;

    /// What a round keeps of each ingredient, in the shape of the jars.
    type Unfinished: Default + 'static;

    /// What a thread has been dealt of the pools of each ingredient, in the shape of the jars: its lane of each.
    type Lane: Default + Send + 'static;

    /// Gives back what a thread was dealt of the pools of the ingredients, for a thread that is done.
    fn release_lanes(&self, lane: &mut Self::Lane);

    /// What a layer holds of the memos of the queries of the database: one place for each ingredient, in the shape of the jars.
    #[cfg(feature = "persistence")]
    type Slots: crate::zalsa::MemoSlotSet<Db> + Default;

    /// The sets of memos that were made for a layer, which stop being held where they were made.
    #[cfg(feature = "persistence")]
    fn take_slots(&self) -> Self::Slots;

    /// The ingredients every database has.
    fn universal(&self) -> &Universal;

    /// The ingredients of a database that has nothing in them yet: what a storage starts from, and what a restore is made into.
    fn build() -> Self
    where
        Db: Database;

    /// Gives every ingredient, with the one at its place in `target`, to `visitor`.
    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V)
    where
        Db: Database;

    /// The slot of the ingredient at `index`: the one check of an index that is data, for a number that has not been proved.
    fn admit(index: IngredientIndex) -> Option<Self::Slot>;

    /// The index of the ingredient at `slot`.
    fn index_of(slot: Self::Slot) -> IngredientIndex;

    /// Gives the ingredient at `slot` to `visitor`.
    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: Self::Slot, visitor: V) -> V::Out<'a>
    where
        Db: Database;

    /// Gives the ingredient at `slot` to `visitor`, with the state it runs on.
    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: Self::Slot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r>
    where
        Db: Database;

    /// Gives the ingredient at `slot` to `visitor`, to change.
    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: Self::Slot, visitor: V) -> V::Out
    where
        Db: Database;

    /// Gives every ingredient, in the order of their indices, to `visitor`.
    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) where
        Db: Database;

    /// Gives every ingredient, in the order of their indices, to `visitor`, to change.
    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out))
    where
        Db: Database;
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
impl<A: Absent, B: Absent> Absent for (A, B) {
    fn absent() -> Self {
        (A::absent(), B::absent())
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
    pending: std::sync::Mutex<Vec<IngredientIndex<crate::zalsa::Function>>>,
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

    /// Gives the struct a function that is of it, which has a column of memos in its slots.
    pub fn register_column(&self, query: IngredientIndex<crate::zalsa::Function>) {
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(query);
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

/// The wiring of what a jar is of: `D` is a struct jar boxed (`Box<J>`), a tuple of such, or a tuple of tuples, which is how a supertype of
/// structs is. A jar names what it is of as its `Deps`, and is made only from a wiring that has all of it.
pub trait Wires<D> {
    /// Gives each wiring of `D`, in order.
    fn each<'a>(&'a self, each: &mut impl FnMut(&'a Wired));
}

impl<W> Wires<()> for W {
    fn each<'a>(&'a self, _: &mut impl FnMut(&'a Wired)) {}
}

impl<W: Wire<S>, S: ?Sized> Wires<Box<S>> for W {
    fn each<'a>(&'a self, each: &mut impl FnMut(&'a Wired)) {
        each(<W as Wire<S>>::wire(self));
    }
}

macro_rules! wires_tuple {
    ($($s:ident),+) => {
        impl<W, $($s),+> Wires<($($s,)+)> for W
        where
            $(W: Wires<$s>),+
        {
            fn each<'a>(&'a self, each: &mut impl FnMut(&'a Wired)) {
                $(<W as Wires<$s>>::each(self, each);)+
            }
        }
    };
}
wires_tuple!(A);
wires_tuple!(A, B);
wires_tuple!(A, B, C);
wires_tuple!(A, B, C, D);
wires_tuple!(A, B, C, D, E);
wires_tuple!(A, B, C, D, E, F);

/// The layout of a database that names jars: the universal ingredients, then the ingredients of each jar, as nested pairs the database's
/// macro writes. The ingredients of a jar are at a place in the nest that is a type-level fact, so finding them is a field projection.
pub struct Layout<N>(pub N);

/// What makes the nested ingredients of a database: the ingredients of each jar, in order, made from the wiring they share. Written by
/// `#[salsa::db(jars(..))]`, which is the one place that names the jars.
pub trait Construct<Db>: Sized {
    /// The ingredients, with none of them used yet.
    fn construct() -> Self;
}

/// Nested ingredients that start with the universal ones.
pub trait Nested<Db: Database>: IngredientSet<Db> {
    /// The ingredients every database has.
    fn universal(&self) -> &Universal;
}

impl<Db: Database> Nested<Db> for Universal {
    fn universal(&self) -> &Universal {
        self
    }
}

impl<Db: Database, B: IngredientSet<Db>> Nested<Db> for Pair<Universal, B> {
    fn universal(&self) -> &Universal {
        &self.0
    }
}

impl<Db: Database, N: Nested<Db> + Construct<Db>> Jars<Db> for Layout<N> {
    type Slot = <N as IngredientSet<Db>>::Slot;
    const COUNT: u32 = <N as IngredientSet<Db>>::COUNT;

    #[cfg(feature = "persistence")]
    type Kept = <N as IngredientSet<Db>>::Kept;

    #[cfg(feature = "persistence")]
    fn take_kept(&self) -> Self::Kept {
        self.0.take_kept()
    }

    type Accumulated = <N as IngredientSet<Db>>::Accumulated;

    type Unfinished = <N as IngredientSet<Db>>::Unfinished;

    type Lane = <N as IngredientSet<Db>>::Lane;

    fn release_lanes(&self, lane: &mut Self::Lane) {
        IngredientSet::release_lanes(&self.0, lane);
    }

    #[cfg(feature = "persistence")]
    type Slots = <N as IngredientSet<Db>>::Slots;

    #[cfg(feature = "persistence")]
    fn take_slots(&self) -> Self::Slots {
        IngredientSet::take_slots(&self.0)
    }

    fn universal(&self) -> &Universal {
        self.0.universal()
    }

    fn build() -> Self {
        Layout(N::construct())
    }

    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V) {
        self.0.zip_each_mut(&mut target.0, visitor);
    }

    fn admit(index: IngredientIndex) -> Option<Self::Slot> {
        <N as IngredientSet<Db>>::admit(index.as_u32())
    }

    fn index_of(slot: Self::Slot) -> IngredientIndex {
        IngredientIndex::from_stored(<N as IngredientSet<Db>>::local(slot))
    }

    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: Self::Slot, visitor: V) -> V::Out<'a> {
        self.0.dispatch(slot, visitor)
    }

    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: Self::Slot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r> {
        self.0.dispatch_local(slot, visitor, local)
    }

    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: Self::Slot, visitor: V) -> V::Out {
        self.0.dispatch_mut(slot, visitor)
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) {
        self.0.visit_each(visitor, each);
    }

    fn visit_each_mut<V: VisitorMut<Db>>(
        &mut self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out),
    ) {
        self.0.visit_each_mut(visitor, each);
    }
}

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

    #[cfg(feature = "persistence")]
    type Kept = ();

    #[cfg(feature = "persistence")]
    fn take_kept(&self) {}

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    fn release_lanes(&self, (): &mut ()) {}

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

    fn admit(local: u32) -> Option<FieldSlot> {
        (local < I::COUNT).then_some(FieldSlot(local))
    }

    fn local(slot: FieldSlot) -> u32 {
        slot.0
    }

    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: FieldSlot, visitor: V) -> V::Out<'a> {
        match self.0.get(slot.0 as usize) {
            Some(ingredient) => visitor.ingredient(ingredient),
            None => visitor.absent(),
        }
    }

    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: FieldSlot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r> {
        match self.0.get(slot.0 as usize) {
            Some(ingredient) => visitor.ingredient(ingredient, local),
            None => visitor.absent(local),
        }
    }

    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: FieldSlot, visitor: V) -> V::Out {
        match self.0.get_mut(slot.0 as usize) {
            Some(ingredient) => visitor.ingredient(ingredient),
            None => visitor.absent(),
        }
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) {
        for ingredient in &self.0 {
            each(visitor.ingredient(ingredient));
        }
    }

    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V) {
        for (source, target) in self.0.iter().zip(target.0.iter_mut()) {
            visitor.pair(source, target);
        }
    }

    fn visit_each_mut<V: VisitorMut<Db>>(
        &mut self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out),
    ) {
        for ingredient in &mut self.0 {
            each(visitor.ingredient(ingredient));
        }
    }
}

/// The ingredients that every database has, whatever jars it names: the keyed ingredient and the table of rows (which only a database that
/// can be saved needs).
pub struct Universal {
    #[cfg(feature = "persistence")]
    keyed: crate::keyed::KeyedIngredient,
    #[cfg(feature = "persistence")]
    rows: crate::rows::RowsIngredient,
}

impl Universal {
    /// The universal ingredients, with the first at `first_index`.
    pub fn new(first_index: IngredientIndex) -> Self {
        let _ = first_index;
        Self {
            #[cfg(feature = "persistence")]
            keyed: crate::keyed::KeyedIngredient::new(first_index),
            #[cfg(feature = "persistence")]
            rows: crate::rows::RowsIngredient::new(first_index.at_offset(1)),
        }
    }

    /// The keyed ingredient.
    #[cfg(feature = "persistence")]
    pub(crate) fn keyed(&self) -> &crate::keyed::KeyedIngredient {
        &self.keyed
    }

    /// The table of rows.
    #[cfg(feature = "persistence")]
    pub(crate) fn rows(&self) -> &crate::rows::RowsIngredient {
        &self.rows
    }
}

/// A slot of the universal ingredients.
#[derive(Clone, Copy)]
pub enum UniversalSlot {
    /// The keyed ingredient.
    #[cfg(feature = "persistence")]
    Keyed,
    /// The table of rows.
    #[cfg(feature = "persistence")]
    Rows,
}

impl Universal {
    /// How many ingredients every database has.
    #[cfg(feature = "persistence")]
    pub const COUNT: u32 = 2;
    /// How many ingredients every database has.
    #[cfg(not(feature = "persistence"))]
    pub const COUNT: u32 = 0;

    /// The slot of the `local`th universal ingredient.
    pub fn admit(local: u32) -> Option<UniversalSlot> {
        match local {
            #[cfg(feature = "persistence")]
            0 => Some(UniversalSlot::Keyed),
            #[cfg(feature = "persistence")]
            1 => Some(UniversalSlot::Rows),
            _ => None,
        }
    }

    /// The position of the slot.
    pub fn local(slot: UniversalSlot) -> u32 {
        match slot {
            #[cfg(feature = "persistence")]
            UniversalSlot::Keyed => 0,
            #[cfg(feature = "persistence")]
            UniversalSlot::Rows => 1,
        }
    }
}

impl<Db: Database> IngredientSet<Db> for Universal {
    type Slot = UniversalSlot;

    #[cfg(feature = "persistence")]
    type Kept = ();

    #[cfg(feature = "persistence")]
    fn take_kept(&self) {}

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    fn release_lanes(&self, (): &mut ()) {}

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

    #[cfg(feature = "persistence")]
    const COUNT: u32 = 2;
    #[cfg(not(feature = "persistence"))]
    const COUNT: u32 = 0;

    fn admit(local: u32) -> Option<UniversalSlot> {
        Universal::admit(local)
    }

    fn local(slot: UniversalSlot) -> u32 {
        Universal::local(slot)
    }

    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: UniversalSlot, visitor: V) -> V::Out<'a> {
        let _ = &visitor;
        match slot {
            #[cfg(feature = "persistence")]
            UniversalSlot::Keyed => visitor.ingredient(&self.keyed),
            #[cfg(feature = "persistence")]
            UniversalSlot::Rows => visitor.ingredient(&self.rows),
        }
    }

    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: UniversalSlot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r> {
        let _ = (&visitor, &local);
        match slot {
            #[cfg(feature = "persistence")]
            UniversalSlot::Keyed => visitor.ingredient(&self.keyed, local),
            #[cfg(feature = "persistence")]
            UniversalSlot::Rows => visitor.ingredient(&self.rows, local),
        }
    }

    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: UniversalSlot, visitor: V) -> V::Out {
        let _ = &visitor;
        match slot {
            #[cfg(feature = "persistence")]
            UniversalSlot::Keyed => visitor.ingredient(&mut self.keyed),
            #[cfg(feature = "persistence")]
            UniversalSlot::Rows => visitor.ingredient(&mut self.rows),
        }
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) {
        let _ = (&visitor, &each);
        #[cfg(feature = "persistence")]
        {
            each(visitor.ingredient(&self.keyed));
            each(visitor.ingredient(&self.rows));
        }
    }

    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V) {
        let _ = (&target, &visitor);
        #[cfg(feature = "persistence")]
        {
            visitor.pair(&self.keyed, &mut target.keyed);
            visitor.pair(&self.rows, &mut target.rows);
        }
    }

    fn visit_each_mut<V: VisitorMut<Db>>(
        &mut self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out),
    ) {
        let _ = (&visitor, &each);
        #[cfg(feature = "persistence")]
        {
            each(visitor.ingredient(&mut self.keyed));
            each(visitor.ingredient(&mut self.rows));
        }
    }
}

/// The layout of a database that has no jars of its own: what a size is checked against.
pub struct Empty(Universal);

impl<Db> Jars<Db> for Empty {
    type Slot = UniversalSlot;
    const COUNT: u32 = Universal::COUNT;

    #[cfg(feature = "persistence")]
    type Kept = ();

    #[cfg(feature = "persistence")]
    fn take_kept(&self) {}

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    fn release_lanes(&self, (): &mut ()) {}

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

    fn build() -> Self
    where
        Db: Database,
    {
        Empty(Universal::new(IngredientIndex::from_stored(0)))
    }

    fn universal(&self) -> &Universal {
        &self.0
    }

    fn zip_each_mut<V: ZipVisitor<Db>>(&self, target: &mut Self, visitor: &mut V)
    where
        Db: Database,
    {
        <Universal as IngredientSet<Db>>::zip_each_mut(&self.0, &mut target.0, visitor);
    }

    fn admit(index: IngredientIndex) -> Option<Self::Slot> {
        Universal::admit(index.as_u32())
    }

    fn index_of(slot: Self::Slot) -> IngredientIndex {
        IngredientIndex::from_stored(Universal::local(slot))
    }

    fn dispatch<'a, V: Dispatch<Db> + 'a>(&'a self, slot: Self::Slot, visitor: V) -> V::Out<'a>
    where
        Db: Database,
    {
        <Universal as IngredientSet<Db>>::dispatch(&self.0, slot, visitor)
    }

    fn dispatch_local<'r, V: DispatchLocal<Db> + 'r, T: crate::zalsa_local::Top<Db>>(
        &'r self,
        slot: Self::Slot,
        visitor: V,
        local: crate::zalsa_local::Asking<'_, 'r, Db, T>,
    ) -> V::Out<'r>
    where
        Db: Database,
    {
        <Universal as IngredientSet<Db>>::dispatch_local(&self.0, slot, visitor, local)
    }

    fn dispatch_mut<V: DispatchMut<Db>>(&mut self, slot: Self::Slot, visitor: V) -> V::Out
    where
        Db: Database,
    {
        <Universal as IngredientSet<Db>>::dispatch_mut(&mut self.0, slot, visitor)
    }

    fn visit_each<'a, V: Visitor<Db> + 'a>(
        &'a self,
        visitor: &mut V,
        each: &mut impl FnMut(V::Out<'a>),
    ) where
        Db: Database,
    {
        <Universal as IngredientSet<Db>>::visit_each(&self.0, visitor, each);
    }

    fn visit_each_mut<V: VisitorMut<Db>>(&mut self, visitor: &mut V, each: &mut impl FnMut(V::Out))
    where
        Db: Database,
    {
        <Universal as IngredientSet<Db>>::visit_each_mut(&mut self.0, visitor, each);
    }
}

impl Absent for crate::function::VerifyResult {
    fn absent() -> Self {
        crate::function::VerifyResult::changed()
    }
}
impl Absent for crate::Existence {
    fn absent() -> Self {
        crate::Existence::Deleted
    }
}
impl Absent for &'static str {
    fn absent() -> Self {
        "<not an ingredient>"
    }
}
impl<T, E> Absent for Result<T, E>
where
    T: Absent,
{
    fn absent() -> Self {
        Ok(T::absent())
    }
}
impl Absent for crate::Revision {
    fn absent() -> Self {
        crate::Revision::start()
    }
}
#[cfg(feature = "accumulator")]
impl Absent for crate::accumulator::accumulated_map::InputAccumulatedValues {
    fn absent() -> Self {
        crate::accumulator::accumulated_map::InputAccumulatedValues::Empty
    }
}
impl Absent for crate::zalsa::JarKind {
    fn absent() -> Self {
        crate::zalsa::JarKind::Struct
    }
}
impl Absent for &'static crate::ingredient::Location {
    fn absent() -> Self {
        &crate::ingredient::Location { file: "", line: 0 }
    }
}
