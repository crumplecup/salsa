//! Which of the memos that made tracked structs, and were replaced while a layer was recorded, are put back.
//!
//! Nothing of it depends on the types of a query: a memo has its header whatever its type, so that is compiled once.

use crate::Id;
use crate::function::delete::ErasedQueue;
use crate::function::layers::Layers;
use crate::function::memo;
use crate::generation::Touched;
use crate::key::DatabaseKeyIndex;
use crate::zalsa::{IngredientIndex, MemoReclamation};

/// The query whose memos these are, as far as this is concerned.
pub(super) struct Of<'a> {
    pub(super) name: &'static str,
    pub(super) index: IngredientIndex,
    pub(super) layers: &'a Layers,
    pub(super) touched: &'a Touched,
    pub(super) deleted: &'a ErasedQueue,
}

/// The memos that made tracked structs and were replaced while recording, as `take_replaced_memos` gives those that made none: those that can be put back, and the
/// keys of those that cannot.
pub(super) fn take_replaced_struct_makers(
    access: &MemoReclamation<'_>,
    of: Of<'_>,
) -> (crate::zalsa::ReplacedMemos, Vec<Id>) {
    let Of {
        name,
        index,
        layers,
        touched,
        deleted,
    } = of;
    let inspection = access.inspection();
    let zalsa = inspection.storage();
    let restorable = |index| {
        zalsa
            .lookup_ingredient(index)
            .as_layered()
            .is_some_and(|layered| layered.keeps_fields())
    };
    let log = deleted.take_recorded_stale();
    let made = |header: &memo::MemoHeader| -> Vec<(IngredientIndex, Id)> {
        let mut made: Vec<(IngredientIndex, Id)> = header
            .revisions
            .tracked_struct_ids()
            .iter()
            .map(|&(identity, id)| (identity.ingredient_index(), id))
            .collect();
        crate::chunks::sort_made(&mut made);
        made
    };
    let (mut put_back, mut stale) = (Vec::new(), Vec::new());
    let mut seen = rustc_hash::FxHashSet::default();
    for (id, kept) in log {
        // The first memo replaced for a key is the one that was there before.
        if !seen.insert(id) {
            kept.release_exclusive(access);
            continue;
        }
        let same = {
            let before = made(kept.header());
            let mut now: Vec<_> = inspection
                .get(DatabaseKeyIndex::new(index, id))
                .map(|memo| memo.header().tracked_outputs().collect())
                .unwrap_or_default();
            crate::chunks::sort_made(&mut now);
            // Said, so that why a maker is not put back, and runs again at every swap, is read: by what it made that it did not make before, or by the kind of struct.
            if now != before {
                let of = |made: &[(IngredientIndex, Id)],
                          other: &[(IngredientIndex, Id)]|
                 -> Vec<&'static str> {
                    made.iter()
                        .filter(|entry| !other.contains(entry))
                        .map(|(index, _)| zalsa.lookup_ingredient(*index).debug_name())
                        .collect()
                };
                crate::tracing::diag!(INFO, target: "salsa::layers",
                    query = name,
                    only_before = ?of(&before, &now),
                    only_now = ?of(&now, &before),
                    key = id.as_bits(),
                    "a memo is not put back: the flip's run did not make the same structs"
                );
            }
            if now == before
                && let Some((index, _)) = before.iter().find(|(index, _)| !restorable(*index))
            {
                crate::tracing::diag!(INFO, target: "salsa::layers",
                    query = name,
                    made = zalsa.lookup_ingredient(*index).debug_name(),
                    key = id.as_bits(),
                    "a memo that made the same structs is not put back: the layer does not put back the fields of one of them"
                );
            }
            now == before && before.iter().all(|(index, _)| restorable(*index))
        };
        if same {
            let boxed = kept.try_reclaim_exclusive(access).unwrap_or_else(|owner| {
                // Ingredient identity was validated before taking the log. A
                // foreign owner means an internal ownership invariant failed;
                // retain its allocation rather than invalidate foreign readers.
                std::mem::forget(owner);
                panic!("recorded memo belongs to another storage");
            });
            put_back.push((id, boxed));
        } else {
            // What only the flip's memo made is held: the run that makes the state's own again is seeded from that memo, and does not make it.
            let before = kept.header().revisions.tracked_struct_ids().to_vec();
            // Inputs were restored before ending the layer, so native
            // arguments can be idle. Inspection keeps the slot alive
            // without validating or executing its maker.
            if let Some(now) = inspection.get(DatabaseKeyIndex::new(index, id)) {
                layers.hold(
                    touched,
                    id,
                    now.header()
                        .revisions
                        .tracked_struct_ids()
                        .iter()
                        .copied()
                        .filter(|made| !before.contains(made)),
                );
            }
            // Freed with the next revision, as a replaced memo is: a reference to it may be out.
            deleted.retire_logged(kept);
            stale.push(id);
        }
    }
    (put_back, stale)
}
