//! Which of the memos that made tracked structs, and were replaced while a layer was recorded, are put back.
//!
//! Nothing of it depends on the types of a query: a memo has its header whatever its type, so that is compiled once.

use crate::Database;
use crate::Id;
use crate::function::layers::Layers;
use crate::function::memo;
use crate::generation::Touched;
use crate::key::DatabaseKeyIndex;
use crate::zalsa::{IngredientIndex, MemoReclamation};

/// The query whose memos these are, as far as this is concerned.
#[derive(Clone, Copy)]
pub(super) struct Of<'a, Db: crate::Database> {
    pub(super) name: &'static str,
    pub(super) index: IngredientIndex,
    pub(super) layers: &'a Layers<Db>,
    pub(super) touched: &'a Touched,
}

/// Whether the memo of `id` that made tracked structs and was replaced while recording is put back, which it is when the run that replaced it
/// made the same structs: those that can be put back, and the keys of those that cannot, are what the layer holds (see
/// `Zalsa::end_memo_layer`). When it is not, what only the flip's memo made is held, for the run that makes the state's own again.
///
/// `kept` is the header of the replaced memo, which does not depend on its type: this is compiled once.
pub(super) fn put_back<Db: Database>(
    access: &MemoReclamation<'_, Db>,
    of: &Of<'_, Db>,
    id: Id,
    kept: &memo::MemoHeader<Db>,
) -> bool {
    let Of {
        name,
        index,
        layers,
        touched,
    } = *of;
    let inspection = access.inspection();
    let zalsa = inspection.storage();
    let restorable = |index| zalsa.ingredient_at(index).keeps_fields();
    let made = |header: &memo::MemoHeader<Db>| -> Vec<(IngredientIndex, Id)> {
        let mut made: Vec<(IngredientIndex, Id)> = header
            .revisions
            .tracked_struct_ids(zalsa.reading())
            .iter()
            .map(|&(identity, id)| (identity.ingredient_index(), id))
            .collect();
        crate::chunks::sort_made(&mut made);
        made
    };
    let same = {
        let before = made(kept);
        let mut now: Vec<_> = inspection
            .get(DatabaseKeyIndex::new(index, id))
            .map(|memo| memo.header().tracked_outputs(zalsa.reading()).collect())
            .unwrap_or_default();
        crate::chunks::sort_made(&mut now);
        // Said, so that why a maker is not put back, and runs again at every swap, is read: by what it made that it did not make before, or by the kind of struct.
        if now != before {
            let of = |made: &[(IngredientIndex, Id)],
                      other: &[(IngredientIndex, Id)]|
             -> Vec<&'static str> {
                made.iter()
                    .filter(|entry| !other.contains(entry))
                    .map(|(index, _)| zalsa.ingredient_at(*index).debug_name())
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
                made = zalsa.ingredient_at(*index).debug_name(),
                key = id.as_bits(),
                "a memo that made the same structs is not put back: the layer does not put back the fields of one of them"
            );
        }
        now == before && before.iter().all(|(index, _)| restorable(*index))
    };
    if same {
        return true;
    }
    // What only the flip's memo made is held: the run that makes the state's own again is seeded from that memo, and does not make it.
    let before = kept.revisions.tracked_struct_ids(zalsa.reading()).to_vec();
    // Inputs were restored before ending the layer, so native
    // arguments can be idle. Inspection keeps the slot alive
    // without validating or executing its maker.
    if let Some(now) = inspection.get(DatabaseKeyIndex::new(index, id)) {
        layers.hold(
            touched,
            id,
            now.header()
                .revisions
                .tracked_struct_ids(zalsa.reading())
                .iter()
                .copied()
                .filter(|made| !before.contains(made)),
        );
    }
    false
}
