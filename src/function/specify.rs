use crate::Database;
#[cfg(feature = "accumulator")]
use crate::accumulator::accumulated_map::InputAccumulatedValues;
use crate::storage_layout::Jars;
use crate::active_query::CompletedQuery;
use crate::cycle::CycleHeads;
use crate::function::memo::{ErasedMemo, Memo};
use crate::function::sync::{ClaimResult, Reentrancy};
use crate::function::{Configuration, IngredientImpl};
use crate::ingredient_cache::Bound;
use crate::runtime::Stamp;
use crate::table::memo::TypedSlot;
use crate::tracked_struct::TrackedStructInDb;
use crate::zalsa::{Zalsa, ZalsaDatabase};
use crate::zalsa_local::{OriginAndExtra, QueryOriginRef, QueryRevisions};
use crate::{DatabaseKeyIndex, Id};

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: Configuration,
{
    /// Specify the value for `key` *and* record that we did so.
    /// Used for explicit calls to `specify`, but not needed for pre-declared tracked struct fields.
    pub fn specify_and_record(self, db: &'db C::DbView, key: Id, value: C::Output<'db>)
    where
        C::Input<'db>: TrackedStructInDb<C::DbView>,
    {
        let zalsa = self.zalsa();
        let (_, zalsa_local) = db.zalsas();

        // Classification reads belong to the assigning frame's normal dependencies, so they are made before what the query has
        // seen is read.
        #[cfg(feature = "persistence")]
        let ownership =
            crate::ownership::resolve_ownership(db, zalsa, self.database_key_index(key));

        // `specify` only works if the key is a tracked struct created in the current query: which is looked for, here, because
        // nothing says it.
        let input_key = <C::Input<'db>>::database_key_index(zalsa, key);
        let (active_query_key, current_deps, cycle_heads) = zalsa_local.specify_context(input_key);
        self.specify_with(
            zalsa_local,
            key,
            value,
            (active_query_key, current_deps, cycle_heads),
            #[cfg(feature = "persistence")]
            ownership,
        );
    }

    /// As [`Self::specify_and_record`], for a struct that the running query made, and which `query` is the proof of: that a query
    /// is running, and that it made the struct, is said by the types of `query` and `made`, and the stack of queries is not
    /// asked whether either is so. The running query is read for what it has seen so far, which is not known before.
    pub fn specify_made(
        self,
        query: &crate::session::Query<'db, '_, C::DbView>,
        key: Id,
        value: C::Output<'db>,
    ) where
        C::Input<'db>: TrackedStructInDb<C::DbView>,
    {
        let zalsa = query.zalsa();
        let zalsa_local = query.zalsa_local();
        #[cfg(feature = "persistence")]
        let ownership =
            crate::ownership::resolve_ownership(query.db(), zalsa, self.database_key_index(key));
        let context = zalsa_local.running_context(query.running(), zalsa.current_revision());
        self.specify_with(
            zalsa_local,
            key,
            value,
            context,
            #[cfg(feature = "persistence")]
            ownership,
        );
    }

    /// What `specify` does, once it has the key of the struct and what the running query is: the key of it, what it has seen so
    /// far, and the cycles it is in.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn specify_with(
        self,
        zalsa_local: &'db crate::zalsa_local::ZalsaLocal,
        key: Id,
        value: C::Output<'db>,
        (active_query_key, current_deps, cycle_heads): (DatabaseKeyIndex, Stamp, CycleHeads),
        #[cfg(feature = "persistence")] ownership: Option<Box<crate::ownership::MemoOwnership>>,
    ) {
        // `specify` only works if the key is a tracked struct created in the current query.
        //
        // The reason is this. We want to ensure that the same result is reached regardless of
        // the "path" that the user takes through the execution graph.
        // If you permit values to be specified from other queries, you can have a situation like this:
        // * Q0 creates the tracked struct T0
        // * Q1 specifies the value for F(T0)
        // * Q2 invokes F(T0)
        // * Q3 invokes Q1 and then Q2
        // * Q4 invokes Q2 and then Q1
        //
        // Now, if We invoke Q3 first, We get one result for Q2, but if We invoke Q4 first, We get a different value. That's no good.

        // Subtle: we treat the "input" to a set query as if it were
        // volatile.
        //
        // The idea is this. You have the current query C that
        // created the entity E, and it is setting the value F(E) of the function F.
        // When some other query R reads the field F(E), in order to have obtained
        // the entity E, it has to have executed the query C.
        //
        // This will have forced C to either:
        //
        // - not create E this time, in which case R shouldn't have it (some kind of leak has occurred)
        // - assign a value to F(E), in which case `verified_at` will be the current revision and `changed_at` will be updated appropriately
        // - NOT assign a value to F(E), in which case we need to re-execute the function (which typically panics).
        //
        // So, ruling out the case of a leak having occurred, that means that the reader R will either see:
        //
        // - a result that is verified in the current revision, because it was set, which will use the set value
        // - a result that is NOT verified and has untracked inputs, which will re-execute (and likely panic)

        let zalsa = self.zalsa();
        let ingredient = self.ingredient();
        let revision = zalsa.current_revision();
        let database_key_index = self.database_key_index(key);

        zalsa.unwind_if_revision_cancelled(zalsa_local);
        // The key is of a struct that the running query made, which `specify_context` checked above: its slot is there to be had.
        let this = self;
        let slot = TypedSlot::open(this, key).unwrap_or_else(|gone| {
            panic!("cannot specify a value for a struct that is gone: {gone:?}")
        });
        let _claim_guard = match ingredient.sync_table.try_claim(
            zalsa,
            zalsa_local,
            key,
            slot.claim_cell(),
            Reentrancy::Deny,
        ) {
            ClaimResult::Claimed(guard) => guard,
            ClaimResult::Running(_) | ClaimResult::Cycle { .. } => {
                // The one-shot query is already running and therefore wins this revision.
                return;
            }
        };

        // Re-read the memo after claiming the query so that no concurrent execution or
        // specification can replace it while we decide whether to keep or overwrite it.
        let old_memo = ingredient.get_memo_from_table_for(zalsa, key);

        if let Some(old_memo) = old_memo
            && old_memo.header.verified_at.load() == revision
            && old_memo.holds_value()
        {
            // A value produced by another query wins this revision.
            let QueryOriginRef::Assigned(owner) = old_memo.header.origin() else {
                return;
            };
            debug_assert_eq!(owner, active_query_key);

            let first_assignment_in_execution = zalsa_local.add_output(database_key_index);
            // Outputs from a prior provisional iteration are seeded into the active query,
            // so they don't count as duplicate calls in this execution.
            if cycle_heads.is_empty()
                && !old_memo.header.was_cycle_participant()
                && !first_assignment_in_execution
            {
                panic!("cannot call `specify` twice for the same key in one query execution");
            }
        }

        let is_provisional = !cycle_heads.is_empty();
        let mut completed_query = CompletedQuery {
            revisions: QueryRevisions {
                changed_at: current_deps.changed_at,
                durability: current_deps.durability,
                origin_and_extra: OriginAndExtra::assigned(active_query_key),
                #[cfg(feature = "accumulator")]
                accumulated_inputs: Default::default(),
                flags: crate::sync::atomic::AtomicU8::new(u8::from(!is_provisional)),
            },
            stale_tracked_structs: Vec::new(),
        };
        #[cfg(feature = "persistence")]
        completed_query.revisions.set_ownership(ownership);
        if is_provisional {
            // Assigned memos aren't cycle heads, so only their inherited head stamps matter.
            completed_query
                .revisions
                .set_cycle_heads(cycle_heads, Default::default());
        }

        if let Some(old_memo) = old_memo {
            completed_query
                .stale_tracked_structs
                .extend_from_slice(old_memo.header.revisions.tracked_struct_ids());
            ingredient.backdate_if_appropriate(
                zalsa,
                old_memo,
                database_key_index,
                &mut completed_query.revisions,
                &value,
            );
            old_memo
                .header
                .diff_outputs(zalsa, database_key_index, &completed_query);
        }

        let memo = Memo::new(Some(value), revision, completed_query.revisions);

        crate::tracing::debug!(
            "specify: about to add memo {:#?} for key {:?}",
            memo.tracing_debug(),
            key
        );
        this.insert_memo(key, memo, &slot);

        // Record that the current query *specified* a value for this cell.
        zalsa_local.add_output(database_key_index);
    }
}

/// Marks the value at `database_key_index` as valid after its assigning `executor` is found green.
/// Re-executing a green executor would specify the same value again.
pub(super) fn validate_specified_value<Db: Database>(
    zalsa: &Zalsa<Db>,
    executor: DatabaseKeyIndex,
    database_key_index: DatabaseKeyIndex,
    memo: Option<ErasedMemo<'_>>,
) {
    let Some(memo) = memo else {
        return;
    };
    let header = memo.header();

    // If we are marking this as validated, it must be a value that was
    // assigned by `executor`.
    match header.origin() {
        QueryOriginRef::Assigned(by_query) => assert_eq!(by_query, executor),
        _ => panic!(
            "expected a query assigned by `{:?}`, not `{:?}`",
            executor,
            header.origin(),
        ),
    }

    header.mark_as_verified(zalsa, database_key_index);
    #[cfg(feature = "accumulator")]
    header
        .revisions
        .accumulated_inputs
        .store(InputAccumulatedValues::Empty);
}
