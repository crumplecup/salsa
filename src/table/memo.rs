use std::any::Any;

use crate::Id;
use crate::ingredient_cache::Bound;
use crate::table::column::{Column, Shape, SlotGuard};
use crate::zalsa::Zalsa;

pub trait Memo: Any + Send + Sync {
    fn has_value(&self) -> bool;

    /// Removes the outputs that were created when this query ran. This includes
    /// tracked structs and specified queries.
    fn remove_outputs(&self, zalsa: &Zalsa, executor: crate::DatabaseKeyIndex);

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

    /// The column of the memos, as the type they are.
    fn column(&self) -> &Column<M, Self::Shape>;

    /// The guard of the slot of the salsa struct `id` that the query is of, in the storage `zalsa`.
    fn guard<'z>(&self, zalsa: &'z Zalsa, id: Id) -> SlotGuard<'z, Self::Shape>;
}

/// The memo of a query for one struct: the column of the query and the guard of the struct's slot, which is all that reading, publishing
/// or replacing it takes. Nothing is looked up by type, and nothing is checked: the column holds only memos of its query.
pub(crate) struct TypedSlot<'a, M, Sh: Shape> {
    column: &'a Column<M, Sh>,
    guard: SlotGuard<'a, Sh>,
}

impl<'a, M: Memo, Sh: Shape> TypedSlot<'a, M, Sh> {
    /// The slot of `id` for the memo of an ingredient, in the storage it is bound to.
    #[inline(always)]
    pub(crate) fn new<I: HasColumn<M, Shape = Sh>>(ingredient: Bound<'a, I>, id: Id) -> Self {
        let guard = ingredient.guard(ingredient.zalsa(), id);
        Self::at(ingredient, guard)
    }

    /// [`Self::new`] for a caller that has the guard of the slot, which was found in the storage the ingredient is bound to.
    #[inline(always)]
    pub(crate) fn at<I: HasColumn<M, Shape = Sh>>(
        ingredient: Bound<'a, I>,
        guard: SlotGuard<'a, Sh>,
    ) -> Self {
        Self {
            column: ingredient.ingredient().column(),
            guard,
        }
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
