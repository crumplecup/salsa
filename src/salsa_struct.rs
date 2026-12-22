use crate::Database;
use crate::storage_layout::Jars;
use std::any::TypeId;

use crate::memo_ingredient_indices::IngredientIndices;
use crate::table::column::SlotGuard;
use crate::zalsa::Zalsa;
use crate::{DatabaseKeyIndex, Gone, Id};

mod fate_sealed {
    pub trait Sealed {}
}

/// What can become of the slot of a salsa struct: whether an id of it can be stale. It is a type, so that what a caller must do
/// before it reads a slot by an id is decided by the kind and not by a flag that a caller may forget to look at.
pub trait Fate: fate_sealed::Sealed + 'static {
    /// Whether an id of this kind can name a struct that is gone.
    const CAN_BE_GONE: bool;

    /// The guard of the slot `id` names, which is the proof that it is not gone: asked for no more than the kind needs (for a
    /// kind that is never gone, the slot is the one `id` names; for a kind that can be, the slot is checked to be).
    fn open<S: SalsaStructInDb, Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> Result<SlotGuard<'_, S::Shape>, Gone>;
}

/// The fate of a kind whose slots are never deleted or reused while a database is used: inputs and interned values.
pub struct Immortal;

/// The fate of a kind whose slots can be deleted and reused: a tracked struct is deleted when the query that made it runs
/// again and does not make it again.
pub struct Mortal;

impl fate_sealed::Sealed for Immortal {}
impl fate_sealed::Sealed for Mortal {}

impl Fate for Immortal {
    const CAN_BE_GONE: bool = false;

    #[inline(always)]
    fn open<S: SalsaStructInDb, Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> Result<SlotGuard<'_, S::Shape>, Gone> {
        Ok(S::guard(zalsa, id))
    }
}

impl Fate for Mortal {
    const CAN_BE_GONE: bool = true;

    #[inline(always)]
    fn open<S: SalsaStructInDb, Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> Result<SlotGuard<'_, S::Shape>, Gone> {
        S::try_guard(zalsa, id)
    }
}

/// `true` or `false` as a type, so that a supertype can say that its fate is the one of its variants joined.
pub struct CanBeGone<const CAN_BE_GONE: bool>;

/// The fate that a flag says.
pub trait FateOf {
    type Fate: Fate;
}

impl FateOf for CanBeGone<false> {
    type Fate = Immortal;
}

impl FateOf for CanBeGone<true> {
    type Fate = Mortal;
}

/// A salsa struct whose slot a session can find once and read from: what that is is the kind's own (an
/// input's slot with its ingredient, an interned value that was validated, a tracked struct that was
/// read-locked), and it is held for as long as the session is, which the revision does not outlast.
pub trait SlotStruct: SalsaStructInDb + crate::id::AsId {
    type Resolved<'s>: Copy;

}

/// A slot struct of a database that has its jar: where its slot is found, which is what a database that lacks the jar cannot say.
pub trait ResolveIn<Db: Database>: SlotStruct {
    /// Finds the slot of `id`, which panics as a read of the struct would if it is not one.
    fn resolve(zalsa: &Zalsa<Db>, id: Id) -> Self::Resolved<'_>;
}

/// A salsa struct of a database that has everything the struct is: for a struct, its jar, and for a supertype, the jars of all of its
/// variants. Written by the macros as an impl that is bounded by the jars it needs, so a query over the struct needs of its database what
/// the struct needs, and a database that lacks a jar fails to compile where the struct is used.
pub trait InDb<Db: Database>: SalsaStructInDb {
    /// The indices of the ingredients of the struct.
    fn indices() -> IngredientIndices;

    /// Returns the IDs of any instances of this struct in the database.
    fn entries(zalsa: &Zalsa<Db>) -> impl Iterator<Item = DatabaseKeyIndex> + '_;
}

/// A salsa struct that can be named with no session and no borrow, as a [`Detached`](crate::Detached)
/// handle, and be found again in a session of the same storage.
pub trait Detachable: SalsaStructInDb + crate::id::AsId {
    /// The same struct with no lifetime, which is what a detached handle names.
    type Static: 'static;

    /// The same struct for the borrow `'db` of a database: what a handle gives back, which is not
    /// for longer than the database is borrowed.
    type At<'db>: crate::id::FromId;
}

pub trait SalsaStructInDb: Sized {
    /// The type IDs of all concrete (leaf) salsa struct types that this type can contain.
    ///
    /// For concrete salsa structs (input/tracked/interned), this is a single-element slice
    /// containing the struct's own type ID.
    ///
    /// For supertype enums, this is the concatenation of all variants' leaf type IDs,
    /// enabling transitive overlap detection.
    const LEAF_TYPE_IDS: &'static [TypeId];

    /// What a jar that is of this struct is wired to: the struct's own jar, boxed, or the wiring of each of the variants of a supertype
    /// (see [`crate::storage_layout::Wires`]).
    type Deps;

    /// Plumbing to support nested salsa supertypes.
    ///
    /// In the example below, there are two supertypes: `InnerEnum` and `OuterEnum`,
    /// where the former is a supertype of `Input` and `Interned1` and the latter
    /// is a supertype of `InnerEnum` and `Interned2`.
    ///
    /// ```ignore
    /// #[salsa::input]
    /// struct Input {}
    ///
    /// #[salsa::interned]
    /// struct Interned1 {}
    ///
    /// #[salsa::interned]
    /// struct Interned2 {}
    ///
    /// #[derive(Debug, salsa::Enum)]
    /// enum InnerEnum {
    ///     Input(Input),
    ///     Interned1(Interned1),
    /// }
    ///
    /// #[derive(Debug, salsa::Enum)]
    /// enum OuterEnum {
    ///     InnerEnum(InnerEnum),
    ///     Interned2(Interned2),
    /// }
    /// ```
    ///
    /// Imagine `OuterEnum` got a [`salsa::Id`][Id] and it wants to know which variant it belongs to.
    ///
    /// `OuterEnum` cannot ask each variant "what is your ingredient index?" and compare because `InnerEnum`
    /// has *multiple*, possible ingredient indices. Alternatively, `OuterEnum` could ask eaach variant
    /// "is this value yours?" and then invoke [`FromId`][crate::id::FromId] with the correct variant,
    /// but this duplicates work: now, `InnerEnum` will have to repeat this check-and-cast for *its*
    /// variants.
    ///
    /// Instead, the implementor keeps track of the [`std::any::TypeId`] of the ID struct, and ask each
    /// variant to "cast" to it. If it succeeds, `cast` returns that value; if not, we
    /// go to the next variant.
    ///
    /// Why `TypeId` and not `IngredientIndex`? Because it's cheaper and easier: the `TypeId` is readily
    /// available at compile time, while the `IngredientIndex` requires a runtime lookup.
    fn cast(id: Id, type_id: TypeId) -> Option<Self>;

    /// Which struct ingredient the slots of this kind are of, as a type: what the columns of its queries are laid out by, and what
    /// says that a guard of one is read with the column of a query of it.
    type Shape: crate::table::column::Shape;

    /// Whether a slot of the type `slot` holds a struct of this kind: what a slot is made of is a type of its own (`Value<C>`), which
    /// the kind alone knows. A supertype is of the slots of any of its variants.
    #[inline(always)]
    fn is_slot_type(slot: TypeId) -> bool {
        <Self::Shape as crate::table::column::Shape>::holds_slot_type(slot)
    }

    /// The guard of the slot `id` names, if `id` is an initialized slot of this kind in this storage, and nothing if it is not (it was
    /// made by another database): the page is looked at once, and the guard is made from what was found.
    fn guard_if_of<Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> Option<SlotGuard<'_, Self::Shape>>;

    /// Return the guard of the slot of `id`, which the columns of the queries are read with.
    fn guard<Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> SlotGuard<'_, Self::Shape>;

    /// What can become of the slot of a struct of this kind: only a tracked struct can be deleted or reused, so that an id of it
    /// is stale. For a kind that cannot, a read of its memo table never needs to ask, and does not.
    ///
    /// There is no default: it is for each kind to say.
    type Fate: Fate;

    /// Whether the slot of a struct of this kind can be deleted or reused, so that an id of it is stale.
    const CAN_BE_GONE: bool = <Self::Fate as Fate>::CAN_BE_GONE;

    /// The guard of the slot `id` names, or why it names none now: the way to a slot for a caller that has no proof that `id` is
    /// not stale, which for a kind that is never gone is always the guard.
    #[inline(always)]
    fn open<Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> Result<SlotGuard<'_, Self::Shape>, Gone> {
        <Self::Fate as Fate>::open::<Self, _>(zalsa, id)
    }

    /// Return the memo table associated with `id`, or why `id` no longer names a struct: a tracked struct is deleted when
    /// the query that made it runs again and does not make it again, and its slot waits to be reused. Everything else that
    /// can be a salsa struct is never deleted while a database is used, and always gives its table.
    ///
    /// There is no default: whether the slot of a struct can be gone is for each kind to say.
    fn try_guard<Db: Database>(zalsa: &Zalsa<Db>, id: Id) -> Result<SlotGuard<'_, Self::Shape>, crate::Gone>;
}

/// Asserts that no two variants of a supertype enum transitively contain the same concrete
/// salsa type. Called once at runtime from the generated `lookup_ingredient_index`.
pub fn assert_supertype_no_overlap(
    enum_name: &str,
    variant_leaves: &[&[TypeId]],
    variant_names: &[&str],
) {
    for i in 0..variant_leaves.len() {
        for j in (i + 1)..variant_leaves.len() {
            for a in variant_leaves[i] {
                for b in variant_leaves[j] {
                    assert!(
                        a != b,
                        "supertype enum `{enum_name}` has overlapping variants: \
                         `{}` and `{}` (transitively) contain the same concrete salsa type",
                        variant_names[i],
                        variant_names[j],
                    );
                }
            }
        }
    }
}
