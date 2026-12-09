use crate::cycle::{CycleRecoveryStrategy, IterationStamp};
use crate::function::eviction::EvictionPolicy;
use crate::function::execute::complete_cycle_query;
use crate::function::memo::Memo;
use crate::function::sync::ClaimResult;
use crate::function::{Configuration, IngredientImpl, Reentrancy};
use crate::table::memo::MemoSlot;
use crate::zalsa::{MemoIngredientIndex, Zalsa};
use crate::zalsa_local::ZalsaLocal;
use crate::{Cancelled, DatabaseKeyIndex, Id};

impl<C> IngredientImpl<C>
where
    C: Configuration,
{
    #[inline]
    pub fn fetch<'db>(
        &'db self,
        db: &'db C::DbView,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        id: Id,
    ) -> &'db C::Output<'db> {
        zalsa.unwind_if_revision_cancelled(zalsa_local);

        #[cfg(feature = "detailed-trace")]
        let _span =
            crate::tracing::debug_span!("fetch", query = ?self.database_key_index(id)).entered();

        // A hit, which most fetches are, is one call that is the same for every query: the rest of
        // the fetch is only what depends on the query's type.
        #[cfg(feature = "persistence")]
        let memo = {
            let slot = self.memo_slot(zalsa, id, self.memo_ingredient_index(zalsa, id));
            let hit = super::memo::verified_memo_and_read(
                zalsa,
                zalsa_local,
                &slot,
                std::any::TypeId::of::<Memo<C>>(),
                self.database_key_index(id),
            )
            // SAFETY: It checked the memo against the type id of `Memo<C>`, and the slot's memo
            // allocations are valid for `'db`.
            .map(|memo| unsafe { super::memo::verified_memo_as::<C>(memo) })
            .filter(|memo| memo.holds_value());
            match hit {
                // The read is recorded.
                Some(memo) => {
                    self.eviction.record_use(id);
                    memo
                }
                // That the memo is not current is known, and so is its slot: go on from there, and
                // not by looking again.
                None => {
                    let memo = self.refresh_memo_cold::<true>(db, zalsa, zalsa_local, id, &slot);
                    self.record_memo_read(zalsa_local, id, memo);
                    memo
                }
            }
        };
        #[cfg(not(feature = "persistence"))]
        let memo = self.refresh_memo(db, zalsa, zalsa_local, id);

        // SAFETY: We just refreshed the memo so it is guaranteed to contain a value now.
        let memo_value = unsafe { memo.value().unwrap_unchecked() };
        // Attach after successful decoding, before exposing a borrowed value. Exclusive
        // retirement cannot overlap fetch, and an unwinding decoder must not leave a link.
        #[cfg(feature = "persistence")]
        if let Some(ownership) = memo.header.revisions.ownership() {
            ownership.attach(&zalsa.owner_index, self.database_key_index(id));
        }

        #[cfg(not(feature = "persistence"))]
        self.record_memo_read(zalsa_local, id, memo);

        memo_value
    }

    /// Record the native query edge even when the caller only reads side outputs.
    /// This must not require decoding the memo's return value.
    #[inline]
    pub(super) fn record_memo_read(&self, zalsa_local: &ZalsaLocal, id: Id, memo: &Memo<C>) {
        self.eviction.record_use(id);

        #[cfg(feature = "persistence")]
        memo.header
            .record_read(zalsa_local, self.database_key_index(id));
        #[cfg(not(feature = "persistence"))]
        {
            let revisions = &memo.header.revisions;
            zalsa_local.report_tracked_read(
                self.database_key_index(id),
                revisions.durability,
                revisions.changed_at,
                memo.header.cycle_heads(),
                #[cfg(feature = "accumulator")]
                revisions.accumulated().is_some(),
                #[cfg(feature = "accumulator")]
                &revisions.accumulated_inputs,
            );
        }
    }

    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    pub(super) fn refresh_memo<'db>(
        &'db self,
        db: &'db C::DbView,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        id: Id,
    ) -> &'db Memo<C> {
        self.refresh_memo_for::<true>(db, zalsa, zalsa_local, id)
    }

    /// Accumulators live in the memo header, independently of an evicted value.
    #[cfg(feature = "accumulator")]
    pub(super) fn refresh_accumulated_memo<'db>(
        &'db self,
        db: &'db C::DbView,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        id: Id,
    ) -> &'db Memo<C> {
        self.refresh_memo_for::<false>(db, zalsa, zalsa_local, id)
    }

    #[inline(always)]
    fn refresh_memo_for<'db, const NEEDS_VALUE: bool>(
        &'db self,
        db: &'db C::DbView,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        id: Id,
    ) -> &'db Memo<C> {
        // Resolve the table once, but reload the pointer after acquiring the claim.
        // Keep retries out of the first probe so a hit can return directly.
        let slot = self.memo_slot(zalsa, id, self.memo_ingredient_index(zalsa, id));

        if let Some(memo) = self.fetch_hot::<NEEDS_VALUE>(zalsa, id, &slot) {
            return memo;
        }
        self.refresh_memo_cold::<NEEDS_VALUE>(db, zalsa, zalsa_local, id, &slot)
    }

    fn refresh_memo_cold<'db, const NEEDS_VALUE: bool>(
        &'db self,
        db: &'db C::DbView,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        id: Id,
        slot: &MemoSlot<'db>,
    ) -> &'db Memo<C> {
        loop {
            if let Some(memo) = self.fetch_cold::<NEEDS_VALUE>(zalsa, zalsa_local, db, id, slot) {
                return memo;
            }

            // A different thread may have finished the query while we waited.
            if let Some(memo) = self.fetch_hot::<NEEDS_VALUE>(zalsa, id, slot) {
                return memo;
            }
        }
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn fetch_hot<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa,
        id: Id,
        slot: &MemoSlot<'db>,
    ) -> Option<&'db Memo<C>> {
        let memo = super::memo::verified_memo(
            zalsa,
            slot,
            std::any::TypeId::of::<Memo<C>>(),
            self.database_key_index(id),
        )?;
        // SAFETY: It checked the memo against the type id of `Memo<C>`, and the slot's memo
        // allocations are valid for `'db`.
        let memo = unsafe { super::memo::verified_memo_as::<C>(memo) };
        if NEEDS_VALUE && !memo.holds_value() {
            return None;
        }
        Some(memo)
    }

    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn fetch_hot<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa,
        id: Id,
        slot: &MemoSlot<'db>,
    ) -> Option<&'db Memo<C>> {
        let memo = slot.get::<Memo<C>>()?;

        if NEEDS_VALUE && !memo.holds_value() {
            return None;
        }

        let database_key_index = self.database_key_index(id);

        let can_shallow_update = memo.header.shallow_verify_memo(
            zalsa,
            database_key_index,
            #[cfg(feature = "detailed-trace")]
            memo.holds_value(),
        );

        if can_shallow_update.yes() && !memo.header.may_be_provisional() {
            memo.header
                .update_shallow(zalsa, database_key_index, can_shallow_update);

            Some(memo)
        } else {
            None
        }
    }

    fn fetch_cold<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        db: &'db C::DbView,
        id: Id,
        slot: &MemoSlot<'db>,
    ) -> Option<&'db Memo<C>> {
        let database_key_index = self.database_key_index(id);
        // Try to claim this query: if someone else has claimed it already, go back and start again.
        let claim_guard = match self
            .sync_table
            .try_claim(zalsa, zalsa_local, id, Reentrancy::Allow)
        {
            ClaimResult::Claimed(guard) => guard,
            ClaimResult::Running(blocked_on) => {
                let _ = blocked_on.block_on(zalsa);
                return None;
            }
            ClaimResult::Cycle { .. } => {
                return Some(self.fetch_cold_cycle(
                    zalsa,
                    zalsa_local,
                    db,
                    id,
                    database_key_index,
                    slot.index(),
                ));
            }
        };

        // Now that we've claimed the item, check again to see if there's a "hot" value.
        let opt_old_memo = slot.get::<Memo<C>>();

        if let Some(old_memo) = opt_old_memo
            && (!NEEDS_VALUE || old_memo.holds_value())
            && old_memo.header.verify_memo(
                crate::database::AsDynDatabase::as_dyn_database(db),
                &claim_guard,
                C::CYCLE_STRATEGY,
                #[cfg(feature = "detailed-trace")]
                old_memo.holds_value(),
            )
        {
            return Some(old_memo);
        }

        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        if !NEEDS_VALUE
            && let Some(memo) = self.matching_variant::<false>(db, &claim_guard, opt_old_memo)
        {
            return Some(memo);
        }

        self.execute(db, claim_guard, opt_old_memo)
    }

    #[cold]
    #[inline(never)]
    fn fetch_cold_cycle<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        zalsa_local: &'db ZalsaLocal,
        db: &'db C::DbView,
        id: Id,
        database_key_index: DatabaseKeyIndex,
        memo_ingredient_index: MemoIngredientIndex,
    ) -> &'db Memo<C> {
        // no provisional value; create/insert/return initial provisional value
        match C::CYCLE_STRATEGY {
            CycleRecoveryStrategy::Panic => {
                let stack = zalsa_local.query_stack_keys();
                panic!(
                    "dependency graph cycle when querying {database_key_index:#?}, \
                set cycle_fn/cycle_initial to fixpoint iterate.\n\
                Query stack:\n{stack:#?}",
                );
            }
            CycleRecoveryStrategy::Fixpoint | CycleRecoveryStrategy::FallbackImmediate => {
                let cancellation_count = zalsa.runtime().cancellation_count();
                // check if there's a provisional value for this query
                // Note we don't `validate_may_be_provisional` the memo here as we want to reuse an
                // existing provisional memo if it exists
                let last_provisional_memo = self
                    .get_memo_from_table_for(zalsa, id, memo_ingredient_index)
                    .filter(|memo| {
                        memo.header.verified_at.load() == zalsa.current_revision()
                            && memo.header.may_be_provisional()
                            && memo.header.revisions.iteration().cancellation_count()
                                == cancellation_count
                    });
                if let Some(memo) = last_provisional_memo {
                    let revisions = &memo.header.revisions;
                    // Don't replace a poisoned memo from this execution with a new initial value.
                    if !memo.holds_value() {
                        Cancelled::PropagatedPanic.throw();
                    }

                    // An existing cycle head can reuse its memo directly. Otherwise, call
                    // `cycle_initial` below so the callback can introduce a cycle marker or
                    // choose to preserve the previous participant value.
                    if revisions.cycle_heads().contains(&database_key_index) {
                        revisions
                            .cycle_heads()
                            .remove_all_except(database_key_index);

                        crate::tracing::debug!(
                            "hit cycle at {database_key_index:#?}, \
                                returning last provisional value: {:#?}",
                            revisions
                        );

                        return memo;
                    }
                }

                crate::tracing::debug!(
                    "hit cycle at {database_key_index:#?}, \
                    inserting and returning fixpoint initial value"
                );

                let iteration = last_provisional_memo
                    .map(|memo| memo.header.revisions.iteration())
                    .unwrap_or_else(|| IterationStamp::initial(cancellation_count));
                // Record reads on the initial memo so every query using the provisional value
                // inherits them when flattening its dependencies.
                let active_query = zalsa_local.push_query(database_key_index);
                if C::CYCLE_STRATEGY == CycleRecoveryStrategy::Fixpoint
                    && let Some(previous) = last_provisional_memo
                {
                    active_query.report_previous_result_read(&previous.header.revisions);
                }
                let initial_value = C::cycle_initial(
                    db,
                    id,
                    last_provisional_memo.and_then(Memo::value),
                    C::id_to_input(zalsa, id),
                );

                let revisions = complete_cycle_query(zalsa, active_query, iteration)
                    .revisions
                    .into_fixpoint_initial(database_key_index, iteration);
                #[cfg(feature = "persistence")]
                let revisions = {
                    let mut revisions = revisions;
                    revisions.set_ownership(zalsa_local.copy_query_ownership(database_key_index));
                    revisions
                };
                // The initial memo is replaced without transferring ownership of tracked structs.
                assert!(
                    revisions.tracked_struct_ids().is_empty(),
                    "cycle initializers cannot directly create tracked structs; call another tracked query instead"
                );
                self.insert_memo(
                    zalsa,
                    id,
                    Memo::new(Some(initial_value), zalsa.current_revision(), revisions),
                    memo_ingredient_index,
                )
            }
        }
    }
}
