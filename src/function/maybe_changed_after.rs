use crate::Database;
#[cfg(feature = "accumulator")]
use crate::accumulator::accumulated_map::InputAccumulatedValues;
use crate::cycle::{CycleHeads, CycleRecoveryStrategy, ProvisionalStatus};
use crate::function::claim::{Keyed, Published, Tried};
use crate::function::custody::Stop;
use crate::function::memo::{ErasedMemo, MemoHeader, Previous, Shown};
use crate::function::sync::ClaimGuard;
use crate::function::{IngredientImpl, Reentrancy, start_again};
use crate::ingredient_cache::Bound;
use crate::zalsa_local::Local;
use std::sync::atomic::Ordering;

use crate::key::DatabaseKeyIndex;
use crate::zalsa::{Zalsa, ZalsaDatabase};
use crate::zalsa_local::{QueryEdgeKind, QueryEdges, QueryOriginRef, QueryRevisions};
use crate::{Cancelled, Id, Revision};

/// Result of memo validation.
#[derive(Debug, Copy, Clone)]
pub enum VerifyResult {
    /// Memo has changed and needs to be recomputed.
    Changed,

    /// Memo remains valid.
    ///
    /// The inner value tracks whether the memo or any of its dependencies have an
    /// accumulated value.
    Unchanged {
        #[cfg(feature = "accumulator")]
        accumulated: InputAccumulatedValues,
    },
}

impl VerifyResult {
    pub(crate) const fn changed_if(changed: bool) -> Self {
        if changed {
            Self::changed()
        } else {
            Self::unchanged()
        }
    }

    pub(crate) const fn changed() -> Self {
        Self::Changed
    }

    pub(crate) const fn unchanged() -> Self {
        Self::Unchanged {
            #[cfg(feature = "accumulator")]
            accumulated: InputAccumulatedValues::Empty,
        }
    }

    #[inline]
    #[cfg(feature = "accumulator")]
    pub(crate) fn unchanged_with_accumulated(accumulated: InputAccumulatedValues) -> Self {
        Self::Unchanged { accumulated }
    }

    #[inline]
    #[cfg(not(feature = "accumulator"))]
    pub(crate) fn unchanged_with_accumulated() -> Self {
        Self::unchanged()
    }

    /// Returns an unchanged result that propagates accumulated values from both
    /// the memo itself and its inputs.
    #[inline]
    fn unchanged_for_memo<Db: Database>(
        revisions: &QueryRevisions<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Self {
        #[cfg(not(feature = "accumulator"))]
        let _ = (revisions, reading);

        Self::unchanged_with_accumulated(
            #[cfg(feature = "accumulator")]
            revisions.accumulated_including_inputs(reading),
        )
    }

    pub(crate) const fn is_unchanged(&self) -> bool {
        matches!(self, Self::Unchanged { .. })
    }
}

#[cfg(feature = "persistence")]
thread_local! {
    static RUNS_NOTHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether the thread is verifying without running queries (see [`running_nothing`]).
#[cfg(feature = "persistence")]
pub(crate) fn runs_nothing() -> bool {
    RUNS_NOTHING.with(std::cell::Cell::get)
}

/// Only a walk of restored memos verifies without running queries.
#[cfg(not(feature = "persistence"))]
#[inline(always)]
pub(crate) fn runs_nothing() -> bool {
    false
}

/// Do `walk` with verification on this thread running no query: what could only be told by running one is changed.
#[cfg(feature = "persistence")]
pub(crate) fn running_nothing<R>(walk: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            RUNS_NOTHING.with(|flag| flag.set(self.0));
        }
    }
    let _restore = Restore(RUNS_NOTHING.with(|flag| flag.replace(true)));
    walk()
}

impl<C> IngredientImpl<C>
where
    C: super::Inputs,
{
    pub(super) fn maybe_changed_after<'db>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        id: Id,
        revision: Revision,
    ) -> VerifyResult {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        let (_, zalsa_local) = db.zalsas();
        // A walk that was cancelled verifies nothing: what asked is taken as changed, and is told when it asks to run.
        if zalsa.check_cancellation(&zalsa_local).is_some() {
            return VerifyResult::changed();
        }

        // The slot is stable across retries, but its contents can change while
        // we wait for another thread to release the claim.
        //
        // The key may be stale: a memo that depends on a query of a tracked struct is verified through the key of that
        // struct after the query that made it ran again and did not make it again. What is gone has changed.
        //
        // A kind of struct that is never deleted has no stale key: for it, the answer is always the slot.
        let Ok(at) = Keyed::find(bound, id) else {
            return VerifyResult::changed();
        };
        // From here the key is the tag, which is the same number told to be a slot of the struct.
        let id = at.tag().erase();
        loop {
            crate::tracing::debug!(
                "{database_key_index:?}: maybe_changed_after(revision = {revision:?})",
                database_key_index = this.database_key_index(id).named(zalsa)
            );

            // Check if we have a verified version: this is the hot path.
            let Some(memo) = at.slot().get().map(ErasedMemo::of) else {
                // No memo? Assume has changed.
                return VerifyResult::changed();
            };

            let header = memo.header();
            if this.shallow_verify_final_memo(
                zalsa,
                id,
                header,
                #[cfg(feature = "detailed-trace")]
                memo.has_value(),
            ) {
                return if header.revisions.changed_at > revision {
                    VerifyResult::changed()
                } else {
                    VerifyResult::unchanged_for_memo(&header.revisions, zalsa.reading())
                };
            }

            if let Some(result) =
                Self::maybe_changed_after_cold(bound, zalsa_local, db, at, revision)
            {
                return result;
            }
        }
    }

    fn maybe_changed_after_cold<'db>(
        bound: Bound<'db, Self, C::DbView>,
        zalsa_local: Local<'db, C::DbView>,
        db: &'db C::DbView,
        at: Keyed<'db, C>,
        revision: Revision,
    ) -> Option<VerifyResult> {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        let database_key_index = this.function_key(at.tag());
        enum ColdResult {
            Verified(VerifyResult),
            Reexecute,
        }

        /// What is done with the memo that is in the slot once the claim is held, which is one copy for every query: it is given
        /// the memo as the header it is, not as the memo of its query.
        fn verify<'db, Db: Database>(
            db: &'db Db,
            claim_guard: &ClaimGuard<'db, Db>,
            old_memo: Option<ErasedMemo<'db, Db>>,
            database_key_index: DatabaseKeyIndex,
            zalsa: &'db Zalsa<Db>,
            revision: Revision,
            cycle_recovery_strategy: CycleRecoveryStrategy,
        ) -> ColdResult {
            // The memo is loaded after claiming the query because it may have changed while
            // this query was blocked on another thread.
            let Some(old_memo) = old_memo else {
                return ColdResult::Verified(VerifyResult::changed());
            };
            let old_header = old_memo.header();

            crate::tracing::debug!(
                "{database_key_index:?}: maybe_changed_after_cold, successful claim, \
                    revision = {revision:?}, old_memo = {old_memo:#?}",
                old_memo = old_header.tracing_debug(old_memo.has_value()),
                database_key_index = database_key_index.named(zalsa)
            );

            if old_header.verify_memo(
                db,
                claim_guard,
                cycle_recovery_strategy,
                #[cfg(feature = "detailed-trace")]
                old_memo.has_value(),
            ) {
                return ColdResult::Verified(if old_header.revisions.changed_at > revision {
                    VerifyResult::changed()
                } else {
                    VerifyResult::unchanged_for_memo(&old_header.revisions, zalsa.reading())
                });
            }

            // If the memo is not provisional, the generic continuation can check whether it has
            // an old value and re-execute. The result may equal the old value and be backdated, in
            // which case the new memo has not logically changed.
            if !old_header.may_be_provisional() {
                ColdResult::Reexecute
            } else {
                ColdResult::Verified(VerifyResult::changed())
            }
        }

        let depth = zalsa_local.claims().depth();
        if depth == 0 {
            zalsa_local.begin_attempt(zalsa.runtime());
        }
        let claim = match at.claim(bound, zalsa_local, Reentrancy::Deny) {
            Ok(Tried::Claimed(claim)) => claim,
            // A cycle in what was read is not one in what runs: take it as changed, and let the run meet it if it is. A query that
            // recovers from cycles reads no query of its own cycle once it has finished, so a cycle met here is a new one, and
            // running it is what makes its initial value.
            Ok(Tried::Cycle(_)) => return Some(VerifyResult::changed()),
            // Claims taken for this walk were lost: it is made again if none below it was, and otherwise what asked is told it
            // changed, and finds its own claim gone when it comes to run.
            Err(Stop::Lost) => {
                if !zalsa_local.claims().lost_above(depth) {
                    return Some(VerifyResult::changed());
                }
                if depth == 0 {
                    start_again(zalsa, zalsa_local);
                }
                return None;
            }
            Err(Stop::OwnerPanicked) => Cancelled::propagate_panic(),
        };
        match verify(
            db,
            claim.guard(),
            at.slot().get().map(ErasedMemo::of),
            database_key_index.erase(),
            zalsa,
            revision,
            C::CYCLE_STRATEGY,
        ) {
            ColdResult::Verified(result) => Some(result),
            ColdResult::Reexecute => {
                // The claim is held, so the memo that was verified is the one in the slot, and it is the query's own.
                let Some(previous) = Previous::under(&claim) else {
                    return Some(VerifyResult::changed());
                };

                // A walk that runs nothing takes what it would have to run as changed: the memo that asked stays unverified.
                if runs_nothing() {
                    return Some(VerifyResult::changed());
                }

                if !previous.memo().holds_value() {
                    return Some(VerifyResult::changed());
                }

                // Verifying may have waited, and an elder may have taken this claim meanwhile.
                if claim.unlost().is_none() {
                    return Some(VerifyResult::changed());
                }

                let memo = match bound.execute(db, claim, Some(previous)) {
                    Ok(memo) => memo,
                    // What runs it cannot be given a value, so it is taken as changed: whoever asked for it runs, and is told.
                    Err(_) => return Some(VerifyResult::changed()),
                };
                let changed_at = memo.header.revisions.changed_at;

                // Always assume that a provisional value has changed.
                //
                // We don't know if a provisional value has actually changed. To determine whether
                // a provisional value has changed, we need to iterate the outer cycle, which cannot
                // be done here.
                Some(
                    if changed_at > revision || memo.header.may_be_provisional() {
                        VerifyResult::changed()
                    } else {
                        VerifyResult::unchanged_for_memo(&memo.header.revisions, zalsa.reading())
                    },
                )
            }
        }
    }

    /// Try to reuse a final memo without claiming the query. Only advancing
    /// `verified_at` needs the key for the validation event and tracked outputs.
    #[inline]
    pub(super) fn shallow_verify_final_memo(
        &self,
        zalsa: &Zalsa<C::DbView>,
        id: Id,
        header: &MemoHeader<C::DbView>,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> bool {
        let update = header.shallow_verify_memo(
            zalsa,
            #[cfg(feature = "detailed-trace")]
            self.database_key_index(id),
            #[cfg(feature = "detailed-trace")]
            has_value,
        );

        if !update.yes() || header.may_be_provisional() {
            return false;
        }

        if let ShallowUpdate::HigherDurability(unchanged) = update {
            unchanged.stamp(zalsa, self.database_key_index(id));
        }
        true
    }
}

impl<Db: crate::Database> MemoHeader<Db> {
    /// Returns whether this memo is still valid in the current revision.
    pub(super) fn verify_memo(
        &self,
        db: &Db,
        claim_guard: &ClaimGuard<'_, Db>,
        cycle_recovery_strategy: CycleRecoveryStrategy,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> bool {
        let zalsa = claim_guard.zalsa();
        let zalsa_local = claim_guard.zalsa_local();
        let function_key = claim_guard.database_key_index();
        let database_key_index = function_key.erase();

        let can_shallow_update = self.shallow_verify_memo(
            zalsa,
            #[cfg(feature = "detailed-trace")]
            database_key_index,
            #[cfg(feature = "detailed-trace")]
            has_value,
        );
        if can_shallow_update.yes()
            && self.validate_may_be_provisional(
                zalsa,
                zalsa_local,
                function_key,
                #[cfg(feature = "detailed-trace")]
                has_value,
            )
        {
            if let ShallowUpdate::HigherDurability(unchanged) = can_shallow_update {
                unchanged.stamp(zalsa, database_key_index);
            }
            true
        } else {
            self.deep_verify_memo(
                db,
                claim_guard,
                cycle_recovery_strategy,
                #[cfg(feature = "detailed-trace")]
                has_value,
            )
            .is_unchanged()
        }
    }

    /// Checks whether the memo is current or can be verified by durability alone.
    /// Does only a shallow O(1) check, doesn't walk the dependencies.
    ///
    /// In general, a provisional memo (from cycle iteration) does not verify. Since we don't
    /// eagerly finalize all provisional memos in cycle iteration, the caller with a claim
    /// checks whether the memo's cycle heads are all now final before applying the update.
    #[inline]
    pub(super) fn shallow_verify_memo(
        &self,
        zalsa: &Zalsa<Db>,
        #[cfg(feature = "detailed-trace")] database_key_index: DatabaseKeyIndex,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> ShallowUpdate<'_, Db> {
        #[cfg(feature = "detailed-trace")]
        crate::tracing::debug!(
            "{database_key_index:?}: shallow_verify_memo(memo = {memo:#?})",
            memo = self.tracing_debug(has_value),
            database_key_index = database_key_index.named(zalsa)
        );
        let revision_now = zalsa.current_revision();

        if self
            .revisions
            .out_of_date(std::sync::atomic::Ordering::Acquire)
        {
            return ShallowUpdate::No;
        }

        if self.verified_at.is(revision_now) {
            // Already verified.
            return ShallowUpdate::Verified;
        }

        // The token is made here, where what it holds is seen to be `self`, and costs nothing.
        if self.unchanged_at_durability(
            zalsa,
            #[cfg(feature = "detailed-trace")]
            database_key_index,
            self.verified_at.load(),
        ) {
            ShallowUpdate::HigherDurability(Unchanged(self))
        } else {
            ShallowUpdate::No
        }
    }

    #[cold]
    #[inline(never)]
    fn unchanged_at_durability(
        &self,
        zalsa: &Zalsa<Db>,
        #[cfg(feature = "detailed-trace")] database_key_index: DatabaseKeyIndex,
        verified_at: Revision,
    ) -> bool {
        let last_changed = zalsa.last_changed_revision(self.revisions.durability);
        #[cfg(feature = "detailed-trace")]
        crate::tracing::trace!(
            "{database_key_index:?}: check_durability({database_key_index:#?}, last_changed={:?} <= verified_at={:?}) = {:?}",
            last_changed,
            verified_at,
            last_changed <= verified_at,
            database_key_index = database_key_index.named(zalsa)
        );
        // No input of the suitable durability has changed since last verified.
        last_changed <= verified_at
    }

    /// Validates this memo if it is a provisional memo. Returns true for:
    /// * non provisional memos
    /// * provisional memos that have been successfully marked as verified final, that is, its
    ///   cycle heads have all been finalized.
    /// * provisional memos that have been created in the same revision and iteration and are part of the same cycle.
    #[inline]
    fn validate_may_be_provisional(
        &self,
        zalsa: &Zalsa<Db>,
        zalsa_local: Local<'_, Db>,
        database_key_index: crate::cycle::FunctionKey,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> bool {
        if !self.may_be_provisional() {
            return true;
        }

        let cycle_heads = self.cycle_heads(zalsa.reading());

        if cycle_heads.is_empty() {
            return true;
        }

        // A pending write can cancel a fixpoint iteration without advancing the revision.
        // Provisional results from the abandoned execution must not be reused.
        #[cfg(feature = "detailed-trace")]
        crate::tracing::trace!(
            "{database_key_index:?}: validate_may_be_provisional(memo = {memo:#?})",
            memo = self.tracing_debug(has_value),
            database_key_index = database_key_index.named(zalsa)
        );

        let verified_at = self.verified_at.load();
        validate_provisional(
            zalsa,
            zalsa_local.round(),
            database_key_index,
            &self.revisions,
            verified_at,
            cycle_heads,
        ) || (self.revisions.attempt(zalsa.reading()) == zalsa_local.attempt()
            && validate_same_iteration(
                zalsa,
                zalsa_local,
                database_key_index,
                verified_at,
                cycle_heads,
            ))
    }

    /// VerifyResult::Unchanged if the memo's value and `changed_at` time is up-to-date in the
    /// current revision. When this returns Unchanged with no cycle heads, it also updates the
    /// memo's `verified_at` field if needed to make future calls cheaper.
    ///
    /// Takes a [`ClaimGuard`] argument because this function recursively
    /// walks dependencies of `old_memo` and may even execute them to see if their
    /// outputs have changed.
    fn deep_verify_memo(
        &self,
        db: &Db,
        claim_guard: &ClaimGuard<'_, Db>,
        cycle_recovery_strategy: CycleRecoveryStrategy,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> VerifyResult {
        let zalsa = claim_guard.zalsa();
        let function_key = claim_guard.database_key_index();
        let database_key_index = function_key.erase();

        if self
            .revisions
            .out_of_date(std::sync::atomic::Ordering::Acquire)
        {
            crate::flatten::own_state_event(
                zalsa,
                database_key_index,
                "flagged to run again",
                self.verified_at.load(),
            );
            return VerifyResult::changed();
        }

        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        if self.revisions.has_accumulator_state()
            && self
                .revisions
                .contribution_snapshot(zalsa.reading())
                .is_some_and(|snapshot| !snapshot.matches(db))
        {
            self.revisions
                .invalidate_contribution_snapshot(zalsa, database_key_index);
        }

        match self.origin(zalsa.reading()) {
            QueryOriginRef::Derived(edges) => {
                #[cfg(feature = "detailed-trace")]
                crate::tracing::debug!(
                    "{database_key_index:?}: deep_verify_memo(old_memo = {old_memo:#?})",
                    old_memo = self.tracing_debug(has_value),
                    database_key_index = database_key_index.named(zalsa)
                );

                let is_provisional = self.may_be_provisional();

                // If the value is from the same revision but is still provisional, consider it changed
                // because we're now in a new iteration.
                if is_provisional {
                    crate::flatten::own_state_event(
                        zalsa,
                        database_key_index,
                        "provisional",
                        self.verified_at.load(),
                    );
                    return VerifyResult::changed();
                }

                // If the old memo participate in a cycle, but the query doesn't have cycle handling,
                // always return changed. The reasoning here is:
                //
                // * cycle heads flatten their dependecies. Therefore, no query with cycle handling
                //   participating in the same cycle should ever call `maybe_changed_after` on any other query.
                //   (we don't get here).
                // * the query can't be reached from any other query without cycle handling because,
                //   executing it would immediately panic because of the cycle.
                // * The only other place where we can reach this code is from `fetch`, this is when
                //   the outer cycle is being re-executed. Given that the cycle re-executes, this
                //   query must always be considered changed.
                //
                // For queries with cycle handling, verify the flattened
                // dependencies of the cycle head instead.
                if cycle_recovery_strategy == CycleRecoveryStrategy::Panic
                    && self.was_cycle_participant(zalsa.reading())
                {
                    crate::flatten::own_state_event(
                        zalsa,
                        database_key_index,
                        "took part in a cycle",
                        self.verified_at.load(),
                    );
                    return VerifyResult::changed();
                }

                let verified_at = self.verified_at.load();
                crate::statistics::note_deep_verification(
                    database_key_index.ingredient_index(),
                    self.revisions.durability,
                    edges.len(),
                );

                let result =
                    deep_verify_edges(db, &self.revisions, verified_at, edges, database_key_index);

                crate::statistics::note_deep_outcome(
                    database_key_index.ingredient_index(),
                    result.is_unchanged(),
                );
                if result.is_unchanged() {
                    MemoHeader::stamp(Walked(self), zalsa, database_key_index);
                }

                result
            }

            QueryOriginRef::Assigned(_) => {
                // If the value was assigned by another query,
                // and that query were up-to-date,
                // then we would have updated the `verified_at` field already.
                // So the fact that we are here means that it was not specified
                // during this revision or is otherwise stale.
                //
                // Example of how this can happen:
                //
                // Conditionally specified queries
                // where the value is specified
                // in rev 1 but not in rev 2.
                crate::flatten::own_state_event(
                    zalsa,
                    database_key_index,
                    "assigned by another query",
                    self.verified_at.load(),
                );
                VerifyResult::changed()
            }
            QueryOriginRef::DerivedUntracked(_) => {
                // Untracked inputs? Have to assume that it changed.
                crate::flatten::own_state_event(
                    zalsa,
                    database_key_index,
                    "read something untracked",
                    self.verified_at.load(),
                );
                VerifyResult::changed()
            }
        }
    }
}

fn deep_verify_edges<Db: Database>(
    db: &Db,
    #[allow(unused)] old_revisions: &QueryRevisions<Db>,
    old_verified_at: Revision,
    edges: QueryEdges<'_>,
    database_key_index: DatabaseKeyIndex,
) -> VerifyResult {
    // Resolved once for every edge.
    let zalsa = db.zalsa();
    #[cfg(feature = "accumulator")]
    let mut inputs = InputAccumulatedValues::Empty;

    // Fully tracked inputs? Iterate over the inputs and check them, one by one.
    //
    // NB: It's important here that we are iterating the inputs in the order that
    // they executed. It's possible that if the value of some input I0 is no longer
    // valid, then some later input I1 might never have executed at all, so verifying
    // it is still up to date is meaningless.
    for edge in edges {
        // A persisted memo's dependencies on inputs that rarely change are one edge: it is out of
        // date if any input of that durability changed since the memo was verified.
        #[cfg(feature = "persistence")]
        if edge.is_watermark() {
            if zalsa.last_changed_revision(crate::flatten::WATERMARK_DURABILITY) > old_verified_at {
                crate::flatten::stale_event(zalsa, edge, database_key_index, old_verified_at);
                return VerifyResult::changed();
            }
            continue;
        }

        // A restored memo's dependencies that other memos share are one edge, checked once for all
        // of them: it is out of date if any edge of the set has changed since the memo was verified.
        #[cfg(feature = "persistence")]
        if let Some(id) = edge.restored_set() {
            if let Some(changed) = crate::flatten::set_changed_after(db, id, old_verified_at) {
                crate::flatten::stale_event(zalsa, changed, database_key_index, old_verified_at);
                return VerifyResult::changed();
            }
            continue;
        }

        match edge.kind() {
            QueryEdgeKind::Input => {
                let dependency_index = edge.key();
                let input_result = dependency_index.maybe_changed_after(db, old_verified_at);

                match input_result {
                    VerifyResult::Changed => {
                        crate::flatten::stale_event(
                            zalsa,
                            edge,
                            database_key_index,
                            old_verified_at,
                        );
                        return VerifyResult::changed();
                    }
                    #[cfg(feature = "accumulator")]
                    VerifyResult::Unchanged { accumulated } => {
                        inputs |= accumulated;
                    }
                    #[cfg(not(feature = "accumulator"))]
                    VerifyResult::Unchanged { .. } => {}
                }
            }
            QueryEdgeKind::Output => {
                let dependency_index = edge.key();
                // Subtle: Mark outputs as validated now, even though we may
                // later find an input that requires us to re-execute the function.
                // Even if it re-execute, the function will wind up writing the same value,
                // since all prior inputs were green. It's important to do this during
                // this loop, because it's possible that one of our input queries will
                // re-execute and may read one of our earlier outputs
                // (e.g., in a scenario where we do something like
                // `e = Entity::new(..); query(e);` and `query` reads a field of `e`).
                //
                // NB. Accumulators are also outputs, but the above logic doesn't
                // quite apply to them. Since multiple values are pushed, the first value
                // may be unchanged, but later values could be different.
                // In that case, however, the data accumulated
                // by this function cannot be read until this function is marked green,
                // so even if we mark them as valid here, the function will re-execute
                // and overwrite the contents.
                dependency_index.mark_validated_output(zalsa, database_key_index);
            }
        }
    }
    let result = VerifyResult::unchanged_with_accumulated(
        #[cfg(feature = "accumulator")]
        inputs,
    );

    // This value is only read once the memo is verified. It's therefore safe
    // to write a non-final value here.
    #[cfg(feature = "accumulator")]
    old_revisions.update_accumulated_inputs(zalsa, database_key_index, inputs);

    result
}

/// Makes final every member of the cycle that has just converged, and puts it in its slot: those that the last round reached, which is
/// what [`validate_provisional`] says of each. What the round holds of the rest is dropped with it.
#[cold]
pub(super) fn settle_members<Db: Database>(published: &mut Published<'_, '_, Db>) {
    let zalsa = published.zalsa();
    let mut done = Vec::new();
    let keys: Vec<_> = published.round().keys().collect();
    for key in keys {
        let ingredient = key.ingredient_index();
        if done.contains(&ingredient) {
            continue;
        }
        done.push(ingredient);
        zalsa.ingredient_at_function(ingredient).settle(published);
    }
}

/// [`settle_members`], of the members that are of one query: those that the last round reached are published, the newest of each key.
pub(super) fn settle_unfinished<'z, C: crate::function::Inputs>(
    this: Bound<'z, IngredientImpl<C>, C::DbView>,
    published: &mut Published<'_, '_, C::DbView>,
) {
    let zalsa = this.zalsa();
    let ingredient = this.ingredient();
    // Which of the keys the last round reached: judged with the round as it was iterated, which the heads of each are in.
    let mut passing: Vec<Id<C::StructShape>> = Vec::new();
    {
        let round = published.round();
        let Some(cells) = round.cells() else {
            return;
        };
        let mut newest: crate::hash::FxIndexMap<Id<C::StructShape>, &crate::function::Memo<C>> =
            Default::default();
        for (tag, memo) in C::unfinished(cells).iter() {
            newest.insert(*tag, memo);
        }
        for (tag, memo) in newest {
            let header = &memo.header;
            if !header.may_be_provisional()
                || validate_provisional(
                    zalsa,
                    Some(round),
                    ingredient.function_key(tag),
                    &header.revisions,
                    header.verified_at.load(),
                    header.cycle_heads(zalsa.reading()),
                )
            {
                passing.push(tag);
            }
        }
    }
    let mut rights: Vec<_> = passing.iter().map(|_| published.right()).collect();
    let Some(cells) = published.round_mut().cells_mut() else {
        return;
    };
    let entries: Vec<_> = C::unfinished_mut(cells).drain().collect();
    let mut seen = crate::hash::FxHashSet::default();
    // The latest of a key is the one that counts.
    for (tag, memo) in entries.into_iter().rev() {
        if !seen.insert(tag) || !passing.contains(&tag) {
            continue;
        }
        let Some(right) = rights.pop() else {
            return;
        };
        // A struct that is gone has no slot to settle into.
        let Ok(keyed) = Keyed::open(this, tag) else {
            continue;
        };
        let key = ingredient.function_key(tag);
        #[cfg(feature = "persistence")]
        this.insert_memo_at(key, memo, keyed.slot(), right);
        #[cfg(not(feature = "persistence"))]
        this.insert_memo(key.slot(), memo, keyed.slot(), right);
    }
}

/// Check if this memo's cycle heads have all been finalized. If so, mark it verified final and
/// return true, if not return false.
fn validate_provisional<'r, Db: Database>(
    zalsa: &Zalsa<Db>,
    round: Option<&'r crate::round::Round<'r, Db>>,
    database_key_index: crate::cycle::FunctionKey,
    memo_revisions: &QueryRevisions<Db>,
    memo_verified_at: Revision,
    cycle_heads: &CycleHeads,
) -> bool {
    crate::tracing::trace!(
        "{database_key_index:?}: validate_provisional({database_key_index:?})",
        database_key_index = database_key_index.named(zalsa)
    );

    // Test if our cycle heads (with the same revision) are now finalized.
    for cycle_head in cycle_heads {
        let Some(provisional_status) = zalsa
            .ingredient_at(cycle_head.database_key_index.ingredient_index().erase())
            .provisional_status(cycle_head.database_key_index.key_index(), round)
        else {
            return false;
        };

        match provisional_status {
            ProvisionalStatus::Provisional { .. } => {
                return false;
            }
            ProvisionalStatus::Final {
                iteration,
                verified_at,
                attempt,
            } => {
                // The head must be the one that this memo's value was made under, not one that a later attempt came to.
                if attempt != memo_revisions.attempt(zalsa.reading()) {
                    return false;
                }

                // Only consider the cycle head if it is from the same revision as the memo
                if verified_at != memo_verified_at {
                    return false;
                }

                // It's important to also account for the iteration for the case where:
                // thread 1: `b` -> `a` (but only in the first iteration)
                //               -> `c` -> `b`
                // thread 2: `a` -> `b`
                //
                // If we don't account for the iteration, then `a` (from iteration 0) will be finalized
                // because its cycle head `b` is now finalized, but `b` never pulled `a` in the last iteration.
                if iteration != cycle_head.iteration.load() {
                    return false;
                }
            }
        }
    }
    // Relaxed is sufficient here because there are no other writes we need to ensure have
    // happened before marking this memo as verified-final.
    memo_revisions.set_verified_final(true, Ordering::Relaxed);
    true
}

/// If this is a provisional memo, validate that it was cached in the same iteration of the
/// same cycle(s) that we are still executing. If so, it is valid for reuse. This avoids
/// runaway re-execution of the same queries within a fixpoint iteration.
fn validate_same_iteration<Db: Database>(
    zalsa: &Zalsa<Db>,
    zalsa_local: Local<'_, Db>,
    memo_database_key_index: crate::cycle::FunctionKey,
    memo_verified_at: Revision,
    cycle_heads: &CycleHeads,
) -> bool {
    crate::tracing::trace!("validate_same_iteration({memo_database_key_index:?})",);

    // This is an optimization to avoid unnecessary re-execution within the same revision.
    // Don't apply it when verifying memos from past revisions. We want them to re-execute
    // to verify their cycle heads and all participating queries.
    if memo_verified_at != zalsa.current_revision() {
        return false;
    }

    // Always return `false` for cycle initial values "unless" they are running in the same thread.
    if cycle_heads
        .iter_not_eq(memo_database_key_index)
        .next()
        .is_none()
    {
        let on_stack = zalsa_local.with_query_stack(|stack| {
            stack
                .iter()
                .rev()
                .any(|query| query.database_key_index == memo_database_key_index)
        });

        return on_stack;
    }

    cycle_heads.iter().all(|head| {
        let head_database_key = head.database_key_index;
        let head_key_index = head_database_key.key_index();
        let function = zalsa.ingredient_at_function(head_database_key.ingredient_index());

        // A cycle is one task's: a head that this one has not claimed, or whose struct is gone, is not iterating here.
        if function
            .claim_word(head_key_index)
            .and_then(crate::function::custody::owner)
            != Some(crate::function::sync::this_task())
        {
            return false;
        }

        match function
            .provisional_status(head_key_index, zalsa_local.round())
            .expect("cycle head memo to exist")
        {
            ProvisionalStatus::Provisional {
                iteration,
                verified_at,
                attempt,
                ..
            }
            | ProvisionalStatus::Final {
                iteration,
                verified_at,
                attempt,
            } => {
                attempt == zalsa_local.attempt()
                    && verified_at == memo_verified_at
                    && iteration == head.iteration.load()
            }
        }
    })
}

pub(super) enum ShallowUpdate<'h, Db: crate::Database> {
    /// The memo is from this revision and has already been verified
    Verified,

    /// The revision for the memo's durability hasn't changed. It can be marked as verified
    /// in this revision.
    HigherDurability(Unchanged<'h, Db>),

    /// The memo requires a deep verification.
    No,
}

impl<Db: crate::Database> ShallowUpdate<'_, Db> {
    pub(super) fn yes(&self) -> bool {
        !matches!(self, ShallowUpdate::No)
    }
}

/// The proof that nothing of the durability of a memo has changed since it was verified, which is
/// what lets it be stamped without a walk of what it read and without its claim. Only the
/// durability check makes one, and it holds the header the check was made of: no other can be
/// stamped with it.
pub(super) struct Unchanged<'h, Db: crate::Database>(&'h MemoHeader<Db>);

impl<Db: crate::Database> Unchanged<'_, Db> {
    /// Says that the memo is valid in this revision, and what it output with it.
    pub(super) fn stamp(self, zalsa: &Zalsa<Db>, database_key_index: DatabaseKeyIndex) {
        MemoHeader::stamp(self, zalsa, database_key_index)
            .mark_outputs_as_verified(zalsa, database_key_index);
    }
}

impl<'h, Db: crate::Database> Shown<'h, Db> for Unchanged<'h, Db> {
    #[inline(always)]
    fn header(self) -> &'h MemoHeader<Db> {
        self.0
    }
}

/// The proof that everything a memo read was walked and none of it had changed: only the walk makes one.
struct Walked<'h, Db: crate::Database>(&'h MemoHeader<Db>);

impl<'h, Db: crate::Database> Shown<'h, Db> for Walked<'h, Db> {
    #[inline(always)]
    fn header(self) -> &'h MemoHeader<Db> {
        self.0
    }
}
