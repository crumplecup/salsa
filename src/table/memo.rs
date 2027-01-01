use crate::Database;
use std::any::Any;

use crate::Id;
use crate::ingredient_cache::Bound;
use crate::table::column::{Column, Shape, SlotGuard};
use crate::zalsa::Zalsa;

pub trait Memo: Any + Send + Sync {
    /// The database whose storage the memo's lists are in.
    type Db: crate::Database;

    /// Returns memory usage information about the memoized value.
    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        reading: crate::reading::Reading<'_, Self::Db>,
    ) -> crate::database::MemoInfo;

    /// Gives back the slots the memo holds in `pools`, and holds none after. The memo is not read by anyone (it is owned, or borrowed
    /// exclusively), which is what lets a slot that is overwritten when it is dealt again be dealt.
    fn give_back(&mut self, pools: &crate::reading::Pools<Self::Db>);

    /// A memo that holds nothing, which stands in the place of a memo that is moved out of a [`Slotted`].
    #[cfg(feature = "persistence")]
    fn vacant() -> Box<Self>;
}

/// A memo that has left its column or its queue, which holds slots of the pools of the storage that it was in. The pools borrow is the
/// proof that they can be given back, and dropping the memo is what gives them back, so a memo that is dropped in any place, a panic
/// unwinding through it included, returns its slots. A memo gets this only from the exchanges that take it out of a column or of the
/// queue under the exclusive reclamation of its storage, each of which has the pools to show; it has no constructor beside them.
pub(crate) struct Slotted<'p, M: Memo> {
    memo: Box<M>,
    pools: &'p crate::reading::Pools<M::Db>,
}

impl<'p, M: Memo> Slotted<'p, M> {
    /// The memo that was taken out of a column of the storage whose pools these are, with no reader left.
    pub(crate) fn taken(memo: Box<M>, pools: &'p crate::reading::Pools<M::Db>) -> Self {
        Self { memo, pools }
    }

    /// The memo, which holds its slots from here on in a place that gives them back (the column it is installed in): the exchange that
    /// ends the handle. What is left in it holds nothing.
    #[cfg(feature = "persistence")]
    pub(crate) fn into_box(mut self) -> Box<M> {
        std::mem::replace(&mut self.memo, M::vacant())
    }
}

impl<M: Memo> std::ops::Deref for Slotted<'_, M> {
    type Target = M;

    fn deref(&self) -> &M {
        &self.memo
    }
}

impl<M: Memo> std::ops::DerefMut for Slotted<'_, M> {
    fn deref_mut(&mut self) -> &mut M {
        &mut self.memo
    }
}

impl<M: Memo> Drop for Slotted<'_, M> {
    fn drop(&mut self) {
        self.memo.give_back(self.pools);
    }
}

/// An ingredient whose memos are in a column of its own: the typed way to them, which a [`TypedSlot`] is made with.
pub(crate) trait HasColumn<M: Memo> {
    /// The shape of the structs the query is of.
    type Shape: Shape;

    /// The database whose storage the ingredient is in.
    type Db: Database;

    /// The column of the memos, as the type they are.
    fn column(&self) -> &Column<M, Self::Shape>;

    /// The column of the memos, to change: an ingredient that is held exclusively holds its column so.
    #[cfg(feature = "persistence")]
    fn column_mut(&mut self) -> &mut Column<M, Self::Shape>;

    /// The guard of the slot of the salsa struct `id` that the query is of, in the storage `zalsa`, for a caller that holds a handle of
    /// the struct: a struct is deleted only when the database is borrowed mutably, so what a handle names is not gone.
    fn guard_of_live<'z>(
        &self,
        zalsa: &'z Zalsa<Self::Db>,
        tag: Id<Self::Shape>,
    ) -> SlotGuard<'z, Self::Shape>;

    /// The guard of the slot of the salsa struct `id`, or why it names none now: for a caller whose `id` may be stale (the key of a
    /// dependency, of an output, of a cycle head).
    fn open<'z>(
        &self,
        zalsa: &'z Zalsa<Self::Db>,
        tag: Id<Self::Shape>,
    ) -> Result<SlotGuard<'z, Self::Shape>, crate::Gone>;
}

/// The memo of a query for one struct: the column of the query and the guard of the struct's slot, which is all that reading, publishing
/// or replacing it takes. Nothing is looked up by type, and nothing is checked: the column holds only memos of its query.
pub struct TypedSlot<'a, M: Memo, Sh: Shape> {
    column: &'a Column<M, Sh>,
    guard: SlotGuard<'a, Sh>,
}

impl<M: Memo, Sh: Shape> Clone for TypedSlot<'_, M, Sh> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<M: Memo, Sh: Shape> Copy for TypedSlot<'_, M, Sh> {}

impl<'a, M: Memo, Sh: Shape> TypedSlot<'a, M, Sh> {
    /// The slot of `id` for the memo of an ingredient, in the storage it is bound to, for a caller that holds a handle of the struct.
    #[inline(always)]
    pub(crate) fn of_live<I: HasColumn<M, Shape = Sh>>(
        ingredient: Bound<'a, I, I::Db>,
        tag: Id<Sh>,
    ) -> Self {
        let guard = ingredient.guard_of_live(ingredient.zalsa(), tag);
        Self::at(ingredient, guard)
    }

    /// The slot of `id` for the memo of an ingredient, or why `id` names none now: for a caller whose `id` may be stale.
    #[inline(always)]
    pub(crate) fn open<I: HasColumn<M, Shape = Sh>>(
        ingredient: Bound<'a, I, I::Db>,
        tag: Id<Sh>,
    ) -> Result<Self, crate::Gone> {
        let guard = ingredient.open(ingredient.zalsa(), tag)?;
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

    /// The guard of the slot: the proof that the struct is live in the storage the column is of.
    #[inline(always)]
    pub(crate) fn guard(&self) -> SlotGuard<'a, Sh> {
        self.guard
    }

    /// The cell of the claim of this query at this slot: the slot is held, so the struct is live, and the cell is the one of this key.
    #[inline(always)]
    pub(crate) fn claim_cell(&self) -> &'a crate::table::column::ClaimCell {
        self.column.claim_cell(&self.guard)
    }

    /// The slot in its page, which the memo and what a policy keeps of the slots are in: one lookup for both.
    #[inline(always)]
    pub(crate) fn page(&self) -> crate::table::column::SlotPage<'a, M> {
        self.column.page_of(&self.guard)
    }

    /// [`Self::page`] if the page was made already, as it is when a memo was published at the slot.
    #[inline(always)]
    pub(crate) fn page_if_made(&self) -> Option<crate::table::column::SlotPage<'a, M>> {
        self.column.page_if_made(&self.guard)
    }

    /// What an eviction policy keeps of the page of this slot.
    #[inline(always)]
    pub(crate) fn visits(&self) -> &'a crate::table::column::PageVisits {
        self.page().visits()
    }

    /// The memo, if one has been published.
    #[inline(always)]
    pub(crate) fn get(&self) -> Option<&'a M> {
        self.column.get(&self.guard)
    }

    /// Publish a memo in this slot, and give the one it displaced, if any. The column has no slot for the memo when it is full, and the memo
    /// is given back.
    #[inline(always)]
    pub(crate) fn publish(
        &self,
        memo: Box<M>,
        _right: crate::function::MayPublish,
        lane: &mut crate::table::column::MemoLane<M>,
    ) -> Result<(&'a M, Option<crate::table::column::Displaced<M>>), Box<M>> {
        self.column.publish(&self.guard, memo, lane)
    }

    /// The column the memo is in.
    #[inline(always)]
    pub(crate) fn column(&self) -> &'a Column<M, Sh> {
        self.column
    }

    /// The slot of the memos in `column`, at the slot that `guard` holds.
    #[inline(always)]
    pub(crate) fn from_parts(column: &'a Column<M, Sh>, guard: SlotGuard<'a, Sh>) -> Self {
        Self { column, guard }
    }
}
