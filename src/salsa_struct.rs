use crate::Database;
use std::any::TypeId;

use crate::memo_ingredient_indices::IngredientIndices;
use crate::table::column::SlotGuard;
use crate::zalsa::Zalsa;
use crate::{Gone, Id};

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
    fn open<S: InDb<Db>, Db: Database>(
        zalsa: &Zalsa<Db>,
        tag: Id<S::Shape>,
    ) -> Result<SlotGuard<'_, S::Shape>, Gone>;
}

/// The fate of a kind whose slots are never deleted or reused while a database is used: inputs.
pub struct Immortal;

/// The fate of a kind whose slots can be deleted and reused: a tracked struct is deleted when the query that made it runs
/// again and does not make it again.
/// An interned value is reused too, unless its configuration never reclaims (`revisions = usize::MAX`), which a type parameter of
/// the struct keeps from being a type here: its `Fate` is `Mortal`, and what says whether an id of it can be stale is the flag
/// `CAN_BE_GONE`, which the configuration decides.
pub struct Mortal;

impl fate_sealed::Sealed for Immortal {}
impl fate_sealed::Sealed for Mortal {}

impl Fate for Immortal {
    const CAN_BE_GONE: bool = false;

    #[inline(always)]
    fn open<S: InDb<Db>, Db: Database>(
        zalsa: &Zalsa<Db>,
        tag: Id<S::Shape>,
    ) -> Result<SlotGuard<'_, S::Shape>, Gone> {
        Ok(S::guard(zalsa, tag))
    }
}

impl Fate for Mortal {
    const CAN_BE_GONE: bool = true;

    #[inline(always)]
    fn open<S: InDb<Db>, Db: Database>(
        zalsa: &Zalsa<Db>,
        tag: Id<S::Shape>,
    ) -> Result<SlotGuard<'_, S::Shape>, Gone> {
        S::try_guard(zalsa, tag)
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

    /// Whether a slot of this kind can be pinned: held by a value that names it (see [`Pinned`](crate::Pinned)), so that it is not
    /// reused while that value is. Only a kind whose slots are reused can be, and a pin on any other would hold nothing, so it is
    /// refused where it is made.
    const PINNABLE: bool = false;

    /// Takes a pin on the slot that was found: it is retained for `'s`, which is what lets the pin be taken, and is not reused after
    /// until the pin is given back (`ResolveIn::unpin`). Nothing for a kind that is not `PINNABLE`.
    #[inline(always)]
    fn pin(resolved: Self::Resolved<'_>) {
        let _ = resolved;
    }
}

/// A slot struct of a database that has its jar: where its slot is found, which is what a database that lacks the jar cannot say.
pub trait ResolveIn<Db: Database>: SlotStruct + InDb<Db> {
    /// Finds the slot that `tag` names: it was made as the slot was, so it is there. A tag is let in by a door (`Branded` is made by
    /// nothing else), and the door's guard is what proved the slot is retained for the revision, so what is read here asks no more.
    fn resolve(zalsa: &Zalsa<Db>, tag: Id<Self::Shape>) -> Self::Resolved<'_>;

    /// Finds the slot of `id`, or nothing if `id` names no slot of this kind in the storage (it is of another database) or the slot is
    /// not there to be read: the way to a slot for an id that nothing has proved.
    fn resolve_if_of(zalsa: &Zalsa<Db>, id: Id) -> Option<Self::Resolved<'_>>;

    /// Gives back a pin on the slot `tag` names, which a [`Pinned`](crate::Pinned) took and the value that holds it is now rid of.
    /// Nothing for a kind that is not `PINNABLE`.
    #[inline(always)]
    fn unpin(zalsa: &Zalsa<Db>, tag: Id<Self::Shape>) {
        let _ = (zalsa, tag);
    }
}

/// A salsa struct of a database that has everything the struct is: for a struct, its jar, and for a supertype, the jars of all of its
/// variants. Written by the macros as an impl that is bounded by the jars it needs, so a query over the struct needs of its database what
/// the struct needs, and a database that lacks a jar fails to compile where the struct is used.
pub trait InDb<Db: Database>: SalsaStructInDb {
    /// The indices of the ingredients of the struct.
    fn indices() -> IngredientIndices;

    /// The guard of the slot `id` names, if `id` is an initialized slot of this kind in this storage, and nothing if it is not (it was
    /// made by another database): the page is looked at once, and the guard is made from what was found.
    fn guard_if_of(zalsa: &Zalsa<Db>, id: Id) -> Option<SlotGuard<'_, Self::Shape>>;

    /// Return the guard of the slot of `id`, which the columns of the queries are read with.
    fn guard(zalsa: &Zalsa<Db>, tag: Id<Self::Shape>) -> SlotGuard<'_, Self::Shape>;

    /// The guard of a slot that something has proved retained (a [`Pinned`](crate::Pinned) read from a value that is): not asked again, a
    /// debug build asserts it. What a kind cannot be proved of is asked, which is the default.
    #[inline(always)]
    fn guard_admitted(zalsa: &Zalsa<Db>, tag: Id<Self::Shape>) -> SlotGuard<'_, Self::Shape> {
        Self::guard(zalsa, tag)
    }

    /// The guard of the slot `id` names, or why it names none now: the way to a slot for a caller that has no proof that `id` is
    /// not stale, which for a kind that is never gone is always the guard.
    #[inline(always)]
    fn open(zalsa: &Zalsa<Db>, tag: Id<Self::Shape>) -> Result<SlotGuard<'_, Self::Shape>, Gone> {
        <Self::Fate as Fate>::open::<Self, _>(zalsa, tag)
    }

    /// What the running query depends on when it opens the slot of a link it holds (`Query::attach`): for a kind whose slot can be reused,
    /// the slot, so that verifying the query retains it again or finds it reused. Nothing for the others, whose slots are read by their
    /// fields, which are the dependencies already.
    #[inline(always)]
    fn retain_for_query<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        zalsa: &Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        tag: Id<Self::Shape>,
    ) {
        let _ = (zalsa, zalsa_local, tag);
    }

    /// Return the memo table associated with `id`, or why `id` no longer names a struct: a tracked struct is deleted when
    /// the query that made it runs again and does not make it again, and its slot waits to be reused. Everything else that
    /// can be a salsa struct is never deleted while a database is used, and always gives its table.
    ///
    /// There is no default: whether the slot of a struct can be gone is for each kind to say.
    fn try_guard(
        zalsa: &Zalsa<Db>,
        tag: Id<Self::Shape>,
    ) -> Result<SlotGuard<'_, Self::Shape>, crate::Gone>;
}

/// A salsa struct that can be named with no session and no borrow, as a [`Detached`](crate::Detached)
/// handle, and be found again in a session of the same storage.
pub trait Detachable: SalsaStructInDb + crate::id::AsId {
    /// The same struct with no lifetime, which is what a detached handle names.
    type Static: 'static + SalsaStructInDb<Shape = Self::Shape>;

    /// The same struct for the borrow `'db` of a database: what a handle gives back, which is not
    /// for longer than the database is borrowed.
    type At<'db>: crate::id::FromTagIn<Kind = Self::Shape>;
}

/// `Self` is one of the variants of the supertype `S`: said by the derive of `S`, and by nothing else, so a key that is exchanged for the
/// key of `S` on this word's say-so has the variant it says.
pub trait VariantOf<S: SalsaStructInDb<Shape = crate::table::column::Many>>:
    SalsaStructInDb
{
    /// The leaf of `S` that the first leaf of this variant is: the arm that a tag of this variant's own has, when it is a tag of `S`. The
    /// variants of `S` are in the order that its enum lists them, each after the leaves of those before it, so it is the number of those.
    const FIRST: crate::id::Arm;
}

/// That a link to a struct of this kind, made by `B` and in a value that a read of `R` gave, is opened with nothing looked at
/// (`Query::open`). A kind that is never made by a query (an input) or whose slot is retained by what interned it is opened from
/// any; a tracked struct is deleted when the query that made it does not make it again, so what a read vouches for is the
/// structs of the function it is a read of: the link says it was made by `F` (`By<F>`), and the read says it is of `F`.
pub trait OpensFrom<B, R> {}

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

    /// Which struct ingredient the slots of this kind are of, as a type: what the columns of its queries are laid out by, and what
    /// says that a guard of one is read with the column of a query of it.
    type Shape: crate::table::column::Shape;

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
    /// Imagine `OuterEnum` got a [`salsa::Id`][Id] and it wants to know which variant it belongs to. It cannot ask each variant "what is
    /// your ingredient index?", because `InnerEnum` has *multiple* possible ingredient indices. It asks each variant "is this slot yours?"
    /// ([`is_slot_type`](Self::is_slot_type), by the type of the slot), which `InnerEnum` answers by asking its own variants, and
    /// builds the variant that says yes from the id with [`FromIdWithDb`](crate::id::FromIdWithDb). The type of a slot is a compile-time
    /// constant, so no ingredient index is looked up.
    ///
    /// Whether a slot of the type `slot` holds a struct of this kind: what a slot is made of is a type of its own (`Value<C>`), which
    /// the kind alone knows. A supertype is of the slots of any of its variants.
    #[inline(always)]
    fn is_slot_type(slot: TypeId) -> bool {
        <Self::Shape as crate::table::column::Shape>::holds_slot_type(slot)
    }

    /// [`Self::is_slot_type`] for a tag that says which leaf it is of: an id that a saved state gave (or a caller made up) is of this kind
    /// only if its arm names a leaf whose slots are of that type. A struct has one leaf, the first; a supertype asks the variant that
    /// the arm is in, with the arm as that variant's own.
    #[inline(always)]
    fn is_slot_type_at(arm: crate::id::Arm, slot: TypeId) -> bool {
        arm == crate::id::Arm::FIRST && Self::is_slot_type(slot)
    }

    /// What can become of the slot of a struct of this kind: only a tracked struct can be deleted or reused, so that an id of it
    /// is stale. For a kind that cannot, a read of its memo table never needs to ask, and does not.
    ///
    /// There is no default: it is for each kind to say.
    type Fate: Fate;

    /// Whether the slot of a struct of this kind can be deleted or reused, so that an id of it is stale.
    const CAN_BE_GONE: bool = <Self::Fate as Fate>::CAN_BE_GONE;

    /// Whether a query that has several arguments may take a struct of this kind, which it keeps in its key and finds again from the
    /// key ([`Query::reopen`](crate::Query)): every kind but a tracked struct, which is deleted by the query that made it. An interned
    /// value that is reclaimed can be gone, and is taken: a key that names a reclaimed value is the key of a query nothing asks again.
    const REOPENABLE: bool = !<Self::Fate as Fate>::CAN_BE_GONE;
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
