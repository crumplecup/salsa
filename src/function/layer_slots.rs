//! What a layer holds of the memos of one query.
//!
//! The set is made by the ingredient of the query, which knows the type of its memos, and holds the column of them (an [`Arc`] of the
//! same one the ingredient has), so the set puts its memos back, takes them out and says the handles that they hold with no type to find
//! again: the layer holds sets of every query as `dyn MemoSlotSet`, and what is erased is the type of the set and not a type that has to
//! be recovered. A memo of another query is not an entry of it, as none can be given to it.

use crate::Database;
use crate::storage_layout::Jars;
use std::sync::{Arc, Mutex, PoisonError};

use rustc_hash::FxHashMap;

use super::{Configuration, Memo};
use crate::table::column::Column;
use crate::table::memo::Memo as _;
use crate::variants::Read;
use crate::zalsa::{ExclusiveMemos, MemoSlotSet};
use crate::{DatabaseKeyIndex, Id, IngredientIndex};

/// The results a layer takes out of their slots to keep, which the ingredient of the query that made them takes from here: what the sets
/// it made put in it (see [`MemoSlots::divert_kept`]). It is a field of the ingredient and is held by each set it makes, so what is in it
/// is of the type of the ingredient.
pub(super) type Inbox<C> = Mutex<Vec<(Id, Read, Box<Memo<C>>)>>;

/// The memos of a query that were taken out of their slots, by key.
pub(super) type Taken<C> = Vec<(Id, Box<Memo<C>>)>;

/// An entry of a layer: a key, and the memo that goes in its slot (none empties the slot).
type Entry<C> = (Id, Option<Box<Memo<C>>>);

/// The memos of one query that a layer holds, by key, with the column they are of.
pub(super) struct MemoSlots<C: Configuration> {
    ingredient: IngredientIndex,
    entries: Vec<Entry<C>>,
    inbox: Arc<Inbox<C>>,
    column: Arc<Column<Memo<C>, C::StructShape>>,
}

impl<C: Configuration> MemoSlots<C> {
    pub(super) fn new(
        ingredient: IngredientIndex,
        inbox: Arc<Inbox<C>>,
        column: Arc<Column<Memo<C>, C::StructShape>>,
    ) -> Self {
        Self {
            ingredient,
            entries: Vec::new(),
            inbox,
            column,
        }
    }

    /// Adds the entry for the slot of `id`.
    pub(super) fn put(&mut self, id: Id, memo: Option<Box<Memo<C>>>) {
        self.entries.push((id, memo));
    }
}

impl<C: Configuration> MemoSlotSet<C::DbView> for MemoSlots<C> {
    fn ingredient_index(&self) -> IngredientIndex {
        self.ingredient
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn trace(&self, tracer: &mut dyn crate::Tracer) {
        for (_, memo) in &self.entries {
            if let Some(memo) = memo {
                memo.trace_value(tracer);
            }
        }
    }

    fn swap(&mut self, memos: &mut ExclusiveMemos<'_, C::DbView>) {
        for (id, slot) in std::mem::take(&mut self.entries) {
            let key = DatabaseKeyIndex::new(self.ingredient, id);
            match slot {
                Some(memo) => {
                    // A key that is no longer a live slot has nowhere to put the memo, which is dropped.
                    let Some(access) = memos.mutation(key) else {
                        continue;
                    };
                    let displaced =
                        access.replace(&self.column, memo, |new, old, owner_index, key| {
                            if let Some(ownership) =
                                old.and_then(|memo| memo.header.revisions.ownership())
                            {
                                ownership.supersede();
                            }
                            if new.has_ram_payload()
                                && let Some(ownership) = new.header.revisions.ownership()
                            {
                                ownership.attach(owner_index, key);
                            }
                        });
                    self.entries.push((id, displaced));
                }
                None => {
                    let displaced = memos
                        .mutation(key)
                        .and_then(|access| access.take(&self.column));
                    self.entries.push((id, displaced));
                }
            }
        }
    }

    fn divert_kept(&mut self, reads: &mut FxHashMap<Id, Read>) {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, slot) in &mut self.entries {
            if let Some(read) = reads.remove(id)
                && let Some(memo) = slot.take()
            {
                inbox.push((*id, read, memo));
            }
        }
    }
}
