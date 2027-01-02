use crate::Database;
#[cfg(feature = "accumulator")]
use crate::accumulator::accumulated_map::InputAccumulatedValues;
use crate::cycle::CycleRecoveryStrategy;
use crate::function::claim::{Keyed, Published, Tried};
use crate::function::custody::Stop;
use crate::function::memo::{MemoHeader, MemoRef, Previous, Shown, Verified};
use crate::function::sync::{ClaimGuard, Denied};
use crate::function::{IngredientImpl, Reentrancy, start_again};
use crate::ingredient_cache::Bound;
use crate::zalsa_local::{Walking, Walks};

use crate::key::DatabaseKeyIndex;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdgeKind, QueryEdges, QueryOriginRef, QueryRevisions};
use crate::{Id, Revision};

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

impl<C> IngredientImpl<C>
where
    C: super::Inputs,
{
    pub(super) fn maybe_changed_after<'db, W: Walks, T: crate::zalsa_local::Top<C::DbView>>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        mut zalsa_local: Walking<'_, 'db, C::DbView, W, T>,
        id: Id,
        revision: Revision,
    ) -> VerifyResult {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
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
            let Some(memo) = at.slot().get().map(MemoRef::of) else {
                // No memo? Assume has changed.
                return VerifyResult::changed();
            };

            let header = memo.header();
            if let Some(verified) = this.shallow_verify_final_memo(
                zalsa,
                id,
                header,
                #[cfg(feature = "detailed-trace")]
                memo.has_value(),
            ) {
                let header = verified.header();
                return if header.revisions.changed_at > revision {
                    VerifyResult::changed()
                } else {
                    VerifyResult::unchanged_for_memo(&header.revisions, zalsa.reading())
                };
            }

            if let Some(result) =
                Self::maybe_changed_after_cold(bound, zalsa_local.reborrow(), db, at, revision)
            {
                return result;
            }
        }
    }

    fn maybe_changed_after_cold<'db, W: Walks, T: crate::zalsa_local::Top<C::DbView>>(
        bound: Bound<'db, Self, C::DbView>,
        mut zalsa_local: Walking<'_, 'db, C::DbView, W, T>,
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
        fn verify<'db, Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
            db: &'db Db,
            claim_guard: &mut ClaimGuard<'_, 'db, Db, W, T>,
            old_memo: Option<MemoRef<'db, Db>>,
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

            if let Some(verified) = old_header.verify_memo(
                db,
                claim_guard,
                cycle_recovery_strategy,
                #[cfg(feature = "detailed-trace")]
                old_memo.has_value(),
            ) {
                let old_header = verified.header();
                return ColdResult::Verified(if old_header.revisions.changed_at > revision {
                    VerifyResult::changed()
                } else {
                    VerifyResult::unchanged_for_memo(&old_header.revisions, zalsa.reading())
                });
            }

            // The generic continuation can check whether it has an old value and re-execute. The result may equal the old value
            // and be backdated, in which case the new memo has not logically changed.
            ColdResult::Reexecute
        }

        let depth = zalsa_local.claims().depth();
        if depth == 0 {
            zalsa_local.begin_attempt();
        }
        let mut claim = match at.claim(bound, zalsa_local.reborrow(), Reentrancy::Deny) {
            Ok(Tried::Claimed(claim)) => claim,
            // A cycle in what was read is not one in what runs: take it as changed, and let the run meet it if it is. A query that
            // recovers from cycles reads no query of its own cycle once it has finished, so a cycle met here is a new one, and
            // running it is what makes its initial value.
            Ok(Tried::Cycle(..)) => return Some(VerifyResult::changed()),
            // Claims taken for this walk were lost: it is made again if none below it was, and otherwise what asked is told it
            // changed, and finds its own claim gone when it comes to run.
            Err(Denied(Stop::Lost, mut zalsa_local)) => {
                let Some(lost) = zalsa_local.claims_mut().lost_above(depth) else {
                    return Some(VerifyResult::changed());
                };
                if depth == 0 {
                    start_again(zalsa, zalsa_local, lost);
                }
                return None;
            }
            Err(Denied(Stop::OwnerPanicked, mut zalsa_local)) => zalsa_local.propagate_panic(),
        };
        match verify(
            db,
            claim.guard_mut(),
            at.slot().get().map(MemoRef::of),
            database_key_index.erase(),
            zalsa,
            revision,
            C::CYCLE_STRATEGY,
        ) {
            ColdResult::Verified(result) => Some(result),
            ColdResult::Reexecute => {
                // A walk that runs nothing takes what it would have to run as changed: the memo that asked stays unverified. One that runs
                // exchanges its claim for the claim of a walk that runs, which is what running the query asks for.
                let Some(claim) = W::running_claim(claim) else {
                    return Some(VerifyResult::changed());
                };

                // The claim is held, so the memo that was verified is the one in the slot, and it is the query's own.
                let Some(previous) = Previous::under(&claim) else {
                    return Some(VerifyResult::changed());
                };

                if !previous.holds_value() {
                    return Some(VerifyResult::changed());
                }

                // Verifying may have waited, and an elder may have taken this claim meanwhile.
                if claim.unlost().is_none() {
                    return Some(VerifyResult::changed());
                }

                let fetched = match bound.execute(db, claim, Some(previous)) {
                    Ok(fetched) => fetched,
                    // What runs it cannot be given a value, so it is taken as changed: whoever asked for it runs, and is told.
                    Err(_) => return Some(VerifyResult::changed()),
                };
                // What the run came to is not a read of the query that asked, and the facts that it made are the frame's: how each head
                // it depends on completed is what the frame is told by the run that it started.
                let fetched = fetched.learn(&mut zalsa_local, zalsa.reading());
                let header = fetched.header();
                let changed_at = header.revisions.changed_at;

                // Always assume that a provisional value has changed.
                //
                // We don't know if a provisional value has actually changed. To determine whether
                // a provisional value has changed, we need to iterate the outer cycle, which cannot
                // be done here.
                Some(if changed_at > revision || fetched.is_unsettled() {
                    VerifyResult::changed()
                } else {
                    VerifyResult::unchanged_for_memo(&header.revisions, zalsa.reading())
                })
            }
        }
    }

    /// Try to reuse a final memo without claiming the query. Only advancing
    /// `verified_at` needs the key for the validation event and tracked outputs.
    #[inline]
    pub(super) fn shallow_verify_final_memo<'h>(
        &self,
        zalsa: &Zalsa<C::DbView>,
        id: Id,
        header: &'h MemoHeader<C::DbView>,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> Option<Verified<'h, C::DbView>> {
        header
            .shallow_verify_memo(
                zalsa,
                #[cfg(feature = "detailed-trace")]
                self.database_key_index(id),
                #[cfg(feature = "detailed-trace")]
                has_value,
            )
            .into_verified(zalsa, self.database_key_index(id))
    }
}

impl<Db: crate::Database> MemoHeader<Db> {
    /// This memo as verified, if it is still valid in the current revision.
    pub(super) fn verify_memo<W: Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        claim_guard: &mut ClaimGuard<'_, '_, Db, W, T>,
        cycle_recovery_strategy: CycleRecoveryStrategy,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> Option<Verified<'_, Db>> {
        let zalsa = claim_guard.zalsa();
        let function_key = claim_guard.database_key_index();
        let database_key_index = function_key.erase();

        let can_shallow_update = self.shallow_verify_memo(
            zalsa,
            #[cfg(feature = "detailed-trace")]
            database_key_index,
            #[cfg(feature = "detailed-trace")]
            has_value,
        );
        match can_shallow_update.into_verified(zalsa, database_key_index) {
            Some(verified) => Some(verified),
            None => self.deep_verify_memo(
                db,
                claim_guard,
                cycle_recovery_strategy,
                #[cfg(feature = "detailed-trace")]
                has_value,
            ),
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

        if let Some(verified) = self.verified_now(revision_now) {
            // Already verified.
            return ShallowUpdate::Verified(verified);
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

    /// The memo as verified if its value and `changed_at` time are up-to-date in the current revision: the walk of what it read
    /// stamped it, and the stamp is the proof. When this returns it with no cycle heads, it also updated the memo's `verified_at`
    /// field, which is what the proof is of.
    ///
    /// Takes a [`ClaimGuard`] argument because this function recursively
    /// walks dependencies of `old_memo` and may even execute them to see if their
    /// outputs have changed.
    fn deep_verify_memo<W: Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        claim_guard: &mut ClaimGuard<'_, '_, Db, W, T>,
        cycle_recovery_strategy: CycleRecoveryStrategy,
        #[cfg(feature = "detailed-trace")] has_value: bool,
    ) -> Option<Verified<'_, Db>> {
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
            return None;
        }

        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        if self.revisions.has_accumulator_state()
            && self
                .revisions
                .contribution_snapshot(zalsa.reading())
                .is_some_and(|snapshot| !snapshot.matches(db, claim_guard.zalsa_local()))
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
                    return None;
                }

                let verified_at = self.verified_at.load();
                claim_guard
                    .zalsa_local()
                    .statistics_mut()
                    .note_deep_verification(
                        database_key_index.ingredient_index(),
                        self.revisions.durability,
                        edges.len(),
                    );

                let result = deep_verify_edges(
                    db,
                    claim_guard.zalsa_local(),
                    &self.revisions,
                    verified_at,
                    edges,
                    database_key_index,
                );

                claim_guard
                    .zalsa_local()
                    .statistics_mut()
                    .note_deep_outcome(
                        database_key_index.ingredient_index(),
                        result.is_unchanged(),
                    );
                result
                    .is_unchanged()
                    .then(|| MemoHeader::stamp(Walked(self), zalsa, database_key_index))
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
                None
            }
            QueryOriginRef::DerivedUntracked(_) => {
                // Untracked inputs? Have to assume that it changed.
                crate::flatten::own_state_event(
                    zalsa,
                    database_key_index,
                    "read something untracked",
                    self.verified_at.load(),
                );
                None
            }
        }
    }
}

fn deep_verify_edges<Db: Database, W: Walks, T: crate::zalsa_local::Top<Db>>(
    db: &Db,
    mut zalsa_local: Walking<'_, '_, Db, W, T>,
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
        #[cfg(feature = "persistence")]
        let edge = match edge.dependency() {
            // A persisted memo's dependencies on inputs that rarely change are one edge: it is out of date if any input of that
            // durability changed since the memo was verified.
            crate::flatten::Dependency::Watermark => {
                if zalsa.last_changed_revision(crate::flatten::WATERMARK_DURABILITY)
                    > old_verified_at
                {
                    crate::flatten::stale_event(
                        zalsa,
                        zalsa_local.statistics_mut(),
                        edge,
                        database_key_index,
                        old_verified_at,
                    );
                    return VerifyResult::changed();
                }
                continue;
            }
            // A restored memo's dependencies that other memos share are one edge, checked once for all of them: it is out of date if
            // any edge of the set has changed since the memo was verified.
            crate::flatten::Dependency::Set(id) => {
                if let Some(changed) = crate::flatten::set_changed_after(
                    db,
                    zalsa_local.reborrow(),
                    id,
                    old_verified_at,
                ) {
                    crate::flatten::stale_event(
                        zalsa,
                        zalsa_local.statistics_mut(),
                        changed,
                        database_key_index,
                        old_verified_at,
                    );
                    return VerifyResult::changed();
                }
                continue;
            }
            crate::flatten::Dependency::Read(edge) => edge,
        };

        match edge.kind() {
            QueryEdgeKind::Input => {
                let dependency_index = edge.key();
                let input_result = dependency_index.maybe_changed_after(
                    db,
                    zalsa_local.reborrow(),
                    old_verified_at,
                );

                match input_result {
                    VerifyResult::Changed => {
                        crate::flatten::stale_event(
                            zalsa,
                            zalsa_local.statistics_mut(),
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
pub(super) fn settle_members<Db: Database, T: crate::zalsa_local::Top<Db>>(
    published: &mut Published<'_, '_, Db, T>,
) {
    let zalsa = published.zalsa();
    let slots: Vec<_> = published.round().slots().collect();
    for slot in slots {
        crate::at_slot::settle(zalsa, slot, published);
    }
}

/// [`settle_members`], of the members that are of one query: those that the last round reached are published, the newest of each key.
pub(super) fn settle_unfinished<
    'z,
    C: crate::function::Inputs,
    T: crate::zalsa_local::Top<C::DbView>,
>(
    this: Bound<'z, IngredientImpl<C>, C::DbView>,
    published: &mut Published<'_, '_, C::DbView, T>,
) {
    let ingredient = this.ingredient();
    let round = published.round_mut();
    let last = round.lap();
    let Some(cells) = round.cells_mut() else {
        return;
    };
    // What the last lap reached: the newest memo of each key, if it was put in the lap that the cycle converged in.
    let reached = crate::round::reached::<C>(cells, last);
    let mut rights: Vec<_> = reached.iter().map(|_| published.right()).collect();
    for entry in reached {
        let (tag, memo) = (entry.tag(), entry.into_memo());
        let Some(right) = rights.pop() else {
            return;
        };
        // A struct that is gone has no slot to settle into.
        let Ok(keyed) = Keyed::open(this, tag) else {
            continue;
        };
        let key = ingredient.function_key(tag);
        let lane = C::lane_mut(&mut published.local_mut().ingredient_lanes);
        #[cfg(feature = "persistence")]
        let settled = this.insert_memo_at(key, memo.into_memo(), keyed.slot(), right, lane);
        #[cfg(not(feature = "persistence"))]
        let settled = this.insert_memo(key.slot(), memo.into_memo(), keyed.slot(), right, lane);
        // A pool that has no slot for the member (`Full`) settles nothing of it: it is read again when something asks for it.
        drop(settled);
    }
}

pub(super) enum ShallowUpdate<'h, Db: crate::Database> {
    /// The memo is from this revision and has already been verified
    Verified(Verified<'h, Db>),

    /// The revision for the memo's durability hasn't changed. It can be marked as verified
    /// in this revision.
    HigherDurability(Unchanged<'h, Db>),

    /// The memo requires a deep verification.
    No,
}

impl<'h, Db: crate::Database> ShallowUpdate<'h, Db> {
    /// The memo as verified, if the shallow check showed it so: stamped in this revision, or stamped now because nothing of its durability
    /// has changed since it was. Otherwise it needs a deep verification, which is not given.
    #[inline(always)]
    pub(super) fn into_verified(
        self,
        zalsa: &Zalsa<Db>,
        database_key_index: DatabaseKeyIndex,
    ) -> Option<Verified<'h, Db>> {
        match self {
            ShallowUpdate::Verified(verified) => Some(verified),
            ShallowUpdate::HigherDurability(unchanged) => {
                Some(unchanged.stamp(zalsa, database_key_index))
            }
            ShallowUpdate::No => None,
        }
    }
}

/// The proof that nothing of the durability of a memo has changed since it was verified, which is
/// what lets it be stamped without a walk of what it read and without its claim. Only the
/// durability check makes one, and it holds the header the check was made of: no other can be
/// stamped with it.
pub(super) struct Unchanged<'h, Db: crate::Database>(&'h MemoHeader<Db>);

impl<'h, Db: crate::Database> Unchanged<'h, Db> {
    /// Says that the memo is valid in this revision, and what it output with it.
    pub(super) fn stamp(
        self,
        zalsa: &Zalsa<Db>,
        database_key_index: DatabaseKeyIndex,
    ) -> Verified<'h, Db> {
        let verified = MemoHeader::stamp(self, zalsa, database_key_index);
        verified
            .header()
            .mark_outputs_as_verified(zalsa, database_key_index);
        verified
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
