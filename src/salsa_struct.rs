use std::any::TypeId;

use crate::memo_ingredient_indices::IngredientIndices;
use crate::table::column::SlotGuard;
use crate::zalsa::Zalsa;
use crate::{DatabaseKeyIndex, Id};

/// A salsa struct whose slot a session can find once and read from: what that is is the kind's own (an
/// input's slot with its ingredient, an interned value that was validated, a tracked struct that was
/// read-locked), and it is held for as long as the session is, which the revision does not outlast.
pub trait SlotStruct: SalsaStructInDb + crate::id::AsId {
    type Resolved<'s>: Copy;

    /// Finds the slot of `id`, which panics as a read of the struct would if it is not one.
    fn resolve(zalsa: &Zalsa, id: Id) -> Self::Resolved<'_>;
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

    /// Lookup or create ingredient indices.
    ///
    /// Note that this method does *not* create the ingredients themselves, this is handled by
    /// [`Zalsa::lookup_jar_by_type`]. This method only creates
    /// or looks up the indices corresponding to the ingredients.
    ///
    /// While implementors of this trait may call [`Zalsa::lookup_jar_by_type`]
    /// to create the ingredient, they aren't required to. For example, supertypes recursively
    /// call [`Zalsa::lookup_jar_by_type`] for their variants and combine them.
    fn lookup_ingredient_index(zalsa: &Zalsa) -> IngredientIndices;

    /// Returns the IDs of any instances of this struct in the database.
    fn entries(zalsa: &Zalsa) -> impl Iterator<Item = DatabaseKeyIndex> + '_;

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

    /// Return the guard of the slot of `id`, which the columns of the queries are read with.
    fn guard(zalsa: &Zalsa, id: Id) -> SlotGuard<'_, Self::Shape>;

    /// Whether the slot of a struct of this kind can be deleted or reused, so that an id of it is stale: only a tracked
    /// struct can. For a kind that cannot, a read of its memo table never needs to ask, and does not.
    ///
    /// There is no default: it is for each kind to say.
    const CAN_BE_GONE: bool;

    /// Return the memo table associated with `id`, or why `id` no longer names a struct: a tracked struct is deleted when
    /// the query that made it runs again and does not make it again, and its slot waits to be reused. Everything else that
    /// can be a salsa struct is never deleted while a database is used, and always gives its table.
    ///
    /// There is no default: whether the slot of a struct can be gone is for each kind to say.
    fn try_guard(zalsa: &Zalsa, id: Id) -> Result<SlotGuard<'_, Self::Shape>, crate::Gone>;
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
