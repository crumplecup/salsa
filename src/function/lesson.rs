//! What a cycle teaches a read, and what is done with it.
//!
//! Nothing here depends on which query the read is of, only on the database, so it is written for the database: one copy for each
//! database and not one for each query, which the engine's methods on a query's ingredient would make of it.

use crate::cycle::FunctionKey;
use crate::zalsa::Zalsa;
use crate::zalsa_local::DbLocal;
use crate::{Database, Failed, Stopped};

/// A read in a cycle of a query that cannot recover from one: what the reader is given instead of a value.
///
/// Every cycle needs a query that can recover in it, and it makes no difference which of them was asked first: one on the path from here
/// back to the closing key is entered before it, and the read starts over. A path with none stops.
#[cold]
#[inline(never)]
pub(super) fn found<Db: Database>(
    zalsa: &Zalsa<Db>,
    zalsa_local: &DbLocal<Db>,
    closing: FunctionKey,
) -> Stopped {
    let head = zalsa_local
        .path_from(closing)
        .into_iter()
        .skip(1)
        .filter(|key| {
            zalsa
                .ingredient_at(key.ingredient_index().erase())
                .recovers_from_cycles()
        })
        .min_by_key(|key| (key.ingredient_index(), key.key_index()));
    if let Some(head) = head {
        zalsa_local.learn(closing, head);
    }

    let stack = zalsa_local.query_stack_keys();
    zalsa_local.refused(Failed::cycle(format!(
        "dependency graph cycle when querying {closing:#?}, \
        set cycle_fn/cycle_initial to fixpoint iterate.\n\
        Query stack:\n{stack:#?}"
    )))
}

/// Enters what a cycle has said is to be entered before the query for `key`, where it is not running already.
#[cold]
#[inline(never)]
pub(super) fn enter_first<'db, Db: Database>(
    db: &'db Db,
    zalsa: &'db Zalsa<Db>,
    zalsa_local: &DbLocal<Db>,
    key: FunctionKey,
) -> Result<(), Stopped> {
    for head in zalsa_local.enter_before(key) {
        if !zalsa_local.claims().is_on_path(head) {
            zalsa
                .ingredient_at(head.ingredient_index().erase())
                .enter(db, head.key_index())?;
        }
    }
    Ok(())
}
