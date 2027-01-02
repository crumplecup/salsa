use crate::Database;
#[cfg(feature = "accumulator")]
use crate::accumulator::accumulated_map::InputAccumulatedValues;
use crate::active_query::CompletedQuery;
use crate::function::IngredientImpl;
use crate::function::claim::{Ending, Keyed, Placed, Tried};
use crate::function::memo::{MemoHeader, MemoRef, Previous, Shown, Valued};
use crate::function::sync::Reentrancy;
use crate::ingredient_cache::Bound;
use crate::runtime::Stamp;
use crate::tracked_struct::TrackedStructInDb;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{OriginAndExtra, QueryOriginRef, QueryRevisions};
use crate::{DatabaseKeyIndex, Id};

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    /// Specify the value for a struct that the running query made, and which `query` is the proof of: that a query
    /// is running, and that it made the struct, is said by the types of `query` and `made`, and the stack of queries is not
    /// asked whether either is so. The running query is read for what it has seen so far, which is not known before.
    pub fn specify_made<'b, M, P: crate::session::Running, S>(
        self,
        query: &mut crate::session::Query<'db, 'b, '_, C::DbView, M, P>,
        made: crate::session::Made<'db, 'b, S>,
        value: C::Output,
    ) where
        C::Input<'db>: TrackedStructInDb<C::DbView>,
        S: crate::salsa_struct::SlotStruct<Shape = C::StructShape>,
    {
        let key = made.tag();
        let guard = made.guard();
        let running = query.running();
        #[cfg(feature = "persistence")]
        let ownership = {
            let zalsa = query.zalsa();
            let db = query.db();
            crate::ownership::resolve_ownership(
                db,
                query.running_state(),
                zalsa,
                self.database_key_index(key),
            )
        };
        let zalsa_local = query.running_state();
        let context = zalsa_local.running_context(running);
        self.specify_with(
            zalsa_local,
            key,
            guard,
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
    fn specify_with<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        mut zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key: Id<C::StructShape>,
        guard: crate::table::column::SlotGuard<'db, C::StructShape>,
        value: C::Output,
        (active_query_key, current_deps, reach): (
            DatabaseKeyIndex,
            Stamp,
            crate::round::Reach<C::DbView>,
        ),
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

        // The key is of a struct that the running query made, which `specify_in` takes the proof of, and the proof is the guard of its slot.
        let this = self;
        let at = Keyed::made(this, key, guard);
        let placed = Placed::of(zalsa_local.round());
        let mut claim = match at.try_claim(this, zalsa_local.reborrow(), Reentrancy::Deny) {
            Some(Tried::Claimed(claim)) => claim,
            None | Some(Tried::Cycle(..)) => {
                // The one-shot query is already running and therefore wins this revision.
                return;
            }
        };

        // Re-read the memo after claiming the query so that no concurrent execution or
        // specification can replace it while we decide whether to keep or overwrite it.
        let previous = Previous::under(&claim);

        if let Some(old) = previous
            && let old_header = old.header()
            && old_header.verified_at.load() == revision
            && old.holds_value()
        {
            // A value produced by another query wins this revision.
            let QueryOriginRef::Assigned(owner) = old_header.origin(zalsa.reading()) else {
                return;
            };
            debug_assert_eq!(owner, active_query_key);

            // The struct was specified by the query that made it, once: the right to is spent in specifying.
            claim
                .guard_mut()
                .zalsa_local()
                .add_output(database_key_index);
        }

        let caught = reach.caught();
        let mut completed_query = CompletedQuery::new(
            zalsa.reading().pools(),
            crate::zalsa_local::Building::begin(
                QueryRevisions {
                    changed_at: current_deps.changed_at,
                    durability: current_deps.durability,
                    origin_and_extra: OriginAndExtra::assigned(active_query_key),
                    #[cfg(feature = "accumulator")]
                    accumulated_inputs: Default::default(),
                    #[cfg(feature = "persistence")]
                    flags: crate::sync::atomic::AtomicU8::new(0),
                },
                crate::zalsa_local::QueryRevisionsExtra::default(),
            ),
        );
        #[cfg(feature = "persistence")]
        completed_query.revisions.set_ownership(ownership);
        if let Some((_, cycle_heads)) = reach.into_caught() {
            // Assigned memos aren't cycle heads, so only their inherited head stamps matter.
            completed_query
                .revisions
                .set_cycle_heads(cycle_heads, Default::default());
        }

        if let Some(previous) = previous {
            completed_query.stale_tracked_structs.extend_from_slice(
                previous
                    .header()
                    .revisions
                    .tracked_struct_ids(zalsa.reading()),
            );
            ingredient.backdate_if_appropriate(
                zalsa,
                claim.guard_mut().zalsa_local(),
                previous,
                database_key_index,
                &mut completed_query.revisions,
                &value,
            );
            previous
                .header()
                .diff_outputs(zalsa, database_key_index, &completed_query);
        }

        let memo = match Valued::new(
            value,
            revision,
            completed_query.into_revisions(),
            claim.guard_mut().zalsa_local().publishing(zalsa),
        ) {
            Ok(memo) => memo,
            Err(full) => {
                // Nowhere to keep the value: the claim is let go, and the query that specified it is given no value, as one that a read
                // refused is (its run checks the mark after the body).
                drop(claim);
                zalsa_local.exhausted(full);
                zalsa_local.mark_stopped();
                return;
            }
        };

        crate::tracing::debug!(
            "specify: about to add memo {:#?} for key {:?}",
            memo.header().tracing_debug(true),
            key
        );
        // Nothing was waited for since the claim was made, so it is still held. What it made that read what a cycle has not
        // settled is the cycle's, as what any run makes is, and goes where the run's result goes.
        match claim.unlost() {
            Some(unlost) => {
                // Made of the heads of this query's own frame, and read by no query: there is nothing the frame does not know of it.
                match placed.alone(caught).publish(claim, unlost, this, memo) {
                    Ok(published) => published.unread(),
                    // A pool with no slot for the memo refuses it: nothing was specified, and the query is stopped.
                    Err(_stopped) => {
                        zalsa_local.mark_stopped();
                        return;
                    }
                }
            }
            None => drop(claim),
        }

        // Record that the current query *specified* a value for this cell.
        zalsa_local.add_output(database_key_index);
    }
}

/// The proof that the value of a memo was assigned by the query that vouches for it, which its origin said.
struct Vouched<'h, Db: Database>(&'h MemoHeader<Db>);

impl<'h, Db: Database> Shown<'h, Db> for Vouched<'h, Db> {
    #[inline(always)]
    fn header(self) -> &'h MemoHeader<Db> {
        self.0
    }
}

/// Marks the value at `database_key_index` as valid after its assigning `executor` is found green.
/// Re-executing a green executor would specify the same value again.
pub(super) fn validate_specified_value<Db: Database>(
    zalsa: &Zalsa<Db>,
    executor: DatabaseKeyIndex,
    database_key_index: DatabaseKeyIndex,
    memo: Option<MemoRef<'_, Db>>,
) {
    let Some(memo) = memo else {
        return;
    };
    let header = memo.header();

    // Only a value that `executor` assigned is vouched for by it. A memo with any other origin (the slot was filled by another
    // query since) is left as it is: it is not verified here, and whoever reads it verifies it by its own origin.
    if !matches!(header.origin(zalsa.reading()), QueryOriginRef::Assigned(by_query) if by_query == executor)
    {
        return;
    }

    MemoHeader::stamp(Vouched(header), zalsa, database_key_index);
    #[cfg(feature = "accumulator")]
    header
        .revisions
        .accumulated_inputs
        .store(InputAccumulatedValues::Empty);
}
