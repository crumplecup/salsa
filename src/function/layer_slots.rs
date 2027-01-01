//! What a layer holds of the memos of one query.
//!
//! The set is made by the ingredient of the query, which knows the type of its memos, and holds the column of them (an [`Arc`] of the
//! same one the ingredient has), so the set puts its memos back, takes them out and says the handles that they hold with no type to find
//! again. The layer holds the sets of every query as a nest that has the shape of the jars (see [`MemoSlotSet`]), so none is erased. A memo
//! of another query is not an entry of it, as none can be given to it.

use std::sync::{Arc, Mutex, PoisonError};

use rustc_hash::FxHashMap;

use super::memo::DetachedMemo;
use super::{Configuration, Memo};
use crate::table::column::Column;
use crate::variants::Read;
use crate::zalsa::{ExclusiveMemos, MemoSlotSet};
use crate::{DatabaseKeyIndex, Id, IngredientIndex};

/// The results a layer takes out of their slots to keep, which the ingredient of the query that made them takes from here: what the sets
/// it made put in it (see [`MemoSlots::divert_kept`]). It is a field of the ingredient and is held by each set it makes, so what is in it
/// is of the type of the ingredient.
pub(super) type Inbox<C> = Mutex<
    Vec<(
        Id,
        Read<<C as super::Configuration>::DbView>,
        DetachedMemo<C>,
    )>,
>;

/// The memos of a query that were taken out of their slots, by key.
pub(super) type Taken<'a, C> = Vec<(Id, crate::table::memo::Slotted<'a, Memo<C>>)>;

/// An entry of a layer: a key, and the memo that goes in its slot (none empties the slot).
type Entry<C> = (Id, Option<DetachedMemo<C>>);

/// The memos of one query that a layer holds, by key, with the column they are of.
#[doc(hidden)]
pub struct MemoSlots<C: Configuration> {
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
    pub(super) fn put(&mut self, id: Id, memo: Option<DetachedMemo<C>>) {
        self.entries.push((id, memo));
    }
}

impl<C: Configuration> MemoSlotSet<C::DbView> for MemoSlots<C> {
    fn len(&self) -> usize {
        self.entries.len()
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
                    let reading = access.reading();
                    // A memo that the pools have no room for (`Full`) is dropped, and the slot is left with none, as for a key that the
                    // layer has no memo for: what the layer it replaces held is not left to be read as this one's.
                    let Ok(memo) = memo.attach(reading.pools()) else {
                        let displaced = detach(access.take(&self.column), reading);
                        self.entries.push((id, displaced));
                        continue;
                    };
                    let displaced = access.replace(
                        &self.column,
                        memo.into_box(),
                        |new, old, owner_index, key, reading| {
                            if let Some(ownership) =
                                old.and_then(|memo| memo.header.revisions.ownership(reading))
                            {
                                ownership.supersede();
                            }
                            if new.has_ram_payload()
                                && let Some(ownership) = new.header.revisions.ownership(reading)
                            {
                                ownership.attach(owner_index, key);
                            }
                        },
                    );
                    let displaced = detach(displaced, reading);
                    self.entries.push((id, displaced));
                }
                None => {
                    let displaced = memos.mutation(key).and_then(|access| {
                        let reading = access.reading();
                        detach(access.take(&self.column), reading)
                    });
                    self.entries.push((id, displaced));
                }
            }
        }
    }

    fn divert_kept(&mut self, index: IngredientIndex, reads: &mut FxHashMap<Id, Read<C::DbView>>) {
        if self.ingredient != index {
            return;
        }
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

/// A memo that goes into a layer owns what it holds: the layer can outlive the storage, and is put back into slots later.
fn detach<C: Configuration>(
    memo: Option<crate::table::memo::Slotted<'_, Memo<C>>>,
    reading: crate::reading::Reading<'_, C::DbView>,
) -> Option<DetachedMemo<C>> {
    memo.map(|mut memo| memo.detach(reading.pools()))
}
