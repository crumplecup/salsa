use crate::Database;
use std::any::Any;

use crate::Id;
use crate::ingredient_cache::Bound;
use crate::table::column::{Column, Shape, SlotGuard};
use crate::zalsa::Zalsa;

pub trait Memo: Any + Send + Sync {
    fn has_value(&self) -> bool;

    /// What this memo records of the query that made it, if it is the memo of a query: what removes the outputs that were created when it
    /// ran (tracked structs and specified queries).
    fn header(&self) -> Option<&crate::function::MemoHeader>;

    /// Returns memory usage information about the memoized value.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(&self) -> crate::database::MemoInfo;

    /// Says every handle the memoized value holds, if it holds one.
    #[cfg(feature = "persistence")]
    fn trace_value(&self, _tracer: &mut dyn crate::Tracer) {}
}

/// An ingredient whose memos are in a column of its own: the typed way to them, which a [`TypedSlot`] is made with.
pub(crate) trait HasColumn<M: Memo> {
    /// The shape of the structs the query is of.
    type Shape: Shape;

    /// The database whose storage the ingredient is in.
    type Db: Database;

    /// The column of the memos, as the type they are.
    fn column(&self) -> &Column<M, Self::Shape>;

    /// The guard of the slot of the salsa struct `id` that the query is of, in the storage `zalsa`, for a caller that holds a handle of
    /// the struct: a struct is deleted only when the database is borrowed mutably, so what a handle names is not gone.
    fn guard_of_live<'z>(&self, zalsa: &'z Zalsa<Self::Db>, id: Id) -> SlotGuard<'z, Self::Shape>;

    /// The guard of the slot of the salsa struct `id`, or why it names none now: for a caller whose `id` may be stale (the key of a
    /// dependency, of an output, of a cycle head).
    fn open<'z>(
        &self,
        zalsa: &'z Zalsa<Self::Db>,
        id: Id,
    ) -> Result<SlotGuard<'z, Self::Shape>, crate::Gone>;
}

/// The memo of a query for one struct: the column of the query and the guard of the struct's slot, which is all that reading, publishing
/// or replacing it takes. Nothing is looked up by type, and nothing is checked: the column holds only memos of its query.
pub(crate) struct TypedSlot<'a, M, Sh: Shape> {
    column: &'a Column<M, Sh>,
    guard: SlotGuard<'a, Sh>,
}

impl<M, Sh: Shape> Clone for TypedSlot<'_, M, Sh> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, Sh: Shape> Copy for TypedSlot<'_, M, Sh> {}

impl<'a, M: Memo, Sh: Shape> TypedSlot<'a, M, Sh> {
    /// The slot of `id` for the memo of an ingredient, in the storage it is bound to, for a caller that holds a handle of the struct.
    #[inline(always)]
    pub(crate) fn of_live<I: HasColumn<M, Shape = Sh>>(
        ingredient: Bound<'a, I, I::Db>,
        id: Id,
    ) -> Self {
        let guard = ingredient.guard_of_live(ingredient.zalsa(), id);
        Self::at(ingredient, guard)
    }

    /// The slot of `id` for the memo of an ingredient, or why `id` names none now: for a caller whose `id` may be stale.
    #[inline(always)]
    pub(crate) fn open<I: HasColumn<M, Shape = Sh>>(
        ingredient: Bound<'a, I, I::Db>,
        id: Id,
    ) -> Result<Self, crate::Gone> {
        let guard = ingredient.open(ingredient.zalsa(), id)?;
        Ok(Self::at(ingredient, guard))
    }

    /// [`Self::of_live`] for a caller that has the guard of the slot, which was found in the storage the ingredient is bound to.
    #[inline(always)]
    pub(crate) fn at<I: HasColumn<M, Shape = Sh>>(
        ingredient: Bound<'a, I, I::Db>,
        guard: SlotGuard<'a, Sh>,
    ) -> Self {
        Self {
            column: ingredient.ingredient().column(),
            guard,
        }
    }

    /// The cell of the claim of this query at this slot: the slot is held, so the struct is live, and the cell is the one of this key.
    #[inline(always)]
    pub(crate) fn claim_cell(&self) -> &'a crate::table::column::ClaimCell {
        self.column.claim_cell(&self.guard)
    }

    /// The memo, if one has been published.
    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&'a M> {
        self.column.get(&self.guard)
    }

    /// Publish a memo in this slot, and give the one it displaced, if any.
    #[inline(always)]
    pub(crate) fn publish(
        &self,
        memo: Box<M>,
    ) -> (&'a M, Option<crate::table::column::Displaced<M>>) {
        self.column.publish(&self.guard, memo)
    }

    /// The slot of the memos in `column`, at the slot that `guard` holds.
    #[inline(always)]
    pub(crate) fn from_parts(column: &'a Column<M, Sh>, guard: SlotGuard<'a, Sh>) -> Self {
        Self { column, guard }
    }
}
