use crate::cycle::IterationStamp;
use crate::function::claim::{InCycle, Keyed, Tried};
use crate::function::eviction::EvictionPolicy;
use crate::function::execute::complete_cycle_query;
use crate::function::memo::{Memo, Previous};
use crate::function::{ColumnPages, IngredientImpl, Reentrancy};
use crate::ingredient_cache::Bound;
use crate::table::memo::TypedSlot;
use crate::zalsa::Zalsa;
use crate::zalsa_local::DbLocal;
#[cfg(any(not(feature = "persistence"), feature = "accumulator"))]
use crate::zalsa_local::ZalsaLocal;
use crate::{Cancelled, Failed, Id};

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    /// The value of the query for `id`. The ingredient is one of the storage it is bound to, so what
    /// it registered in that storage is what the storage holds: the memo is read as its type without
    /// looking up what that is.
    #[inline]
    pub fn fetch(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db C::Output, Failed> {
        self.zalsa().unwind_if_revision_cancelled(zalsa_local);

        #[cfg(feature = "detailed-trace")]
        let _span = crate::tracing::debug_span!(
            "fetch",
            query = ?self.ingredient().database_key_index(id)
        )
        .entered();

        let slot = TypedSlot::of_live(self, id);
        self.read_slot(db, zalsa_local, id, slot)
    }

    /// [`Self::fetch`] for a key that was found in this storage by a session, whose table is then
    /// not looked for again.
    #[inline]
    pub fn fetch_in(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
        guard: crate::table::column::SlotGuard<'db, C::StructShape>,
    ) -> Result<&'db C::Output, Failed> {
        self.zalsa().unwind_if_revision_cancelled(zalsa_local);

        #[cfg(feature = "detailed-trace")]
        let _span = crate::tracing::debug_span!(
            "fetch",
            query = ?self.ingredient().database_key_index(id)
        )
        .entered();

        let slot = TypedSlot::at(self, guard);
        self.read_slot(db, zalsa_local, id, slot)
    }

    /// What a fetch does once it knows the slot.
    #[inline(always)]
    fn read_slot(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
        slot: TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> Result<&'db C::Output, Failed> {
        let this = self.ingredient();
        let zalsa = self.zalsa();

        // A hit, which most fetches are, is one call that is the same for every query: the rest of
        // the fetch is only what depends on the query's type.
        #[cfg(feature = "persistence")]
        let key = this.database_key_index(id);
        #[cfg(feature = "persistence")]
        let memo = {
            let page = slot.page_if_made();
            let hit = page
                .and_then(|page| page.get())
                .filter(|memo| {
                    super::memo::verified_and_read(zalsa, zalsa_local, &memo.header, key)
                })
                .filter(|memo| memo.holds_value());
            match hit {
                // The read is recorded.
                Some(memo) => {
                    crate::statistics::note_fetch_hit(this.index.erase(), zalsa_local);
                    this.eviction.record_use(
                        id.many(),
                        || Some(page.unwrap_or_else(|| slot.page()).visits()),
                        || ColumnPages {
                            table: zalsa.table(),
                            column: &this.column,
                        },
                    );
                    memo
                }
                // That the memo is not current is known, and so is its slot: go on from there, and
                // not by looking again.
                None => {
                    crate::statistics::note_fetch_cold(this.index.erase());
                    let memo = self
                        .refresh_memo_cold::<true>(db, zalsa_local, id)
                        .map_err(|failed| zalsa_local.stop(failed))?;
                    this.eviction.record_use(
                        id.many(),
                        || Some(page.unwrap_or_else(|| slot.page()).visits()),
                        || ColumnPages {
                            table: zalsa.table(),
                            column: &this.column,
                        },
                    );
                    memo.header.record_read(zalsa_local, key, zalsa.reading());
                    memo
                }
            }
        };
        #[cfg(not(feature = "persistence"))]
        let page = slot.page_if_made();
        // A hit is a memo that holds a value and is current: the value is taken from it once, by the check that it holds one, and not
        // asked for again after the version check.
        #[cfg(not(feature = "persistence"))]
        let (memo, memo_value) =
            match this.verify_valued_hit(zalsa, id, page.and_then(|page| page.get())) {
                Some(hit) => {
                    crate::statistics::note_fetch_hit(this.index.erase(), zalsa_local);
                    hit
                }
                None => {
                    crate::statistics::note_fetch_cold(this.index.erase());
                    let memo = self
                        .refresh_memo_cold::<true>(db, zalsa_local, id)
                        .map_err(|failed| zalsa_local.stop(failed))?;
                    // The memo that was refreshed holds a value, which it says: one that somehow does not is refreshed again.
                    let Some(memo_value) = memo.value(zalsa) else {
                        return self.read_slot_again(db, zalsa_local, id);
                    };
                    (memo, memo_value)
                }
            };
        #[cfg(feature = "persistence")]
        // The memo that was found or refreshed holds a value, which it says: one that somehow does not is refreshed again.
        let Some(memo_value) = memo.value(zalsa) else {
            return self.read_slot_again(db, zalsa_local, id);
        };
        #[cfg(not(feature = "persistence"))]
        let visits = || Some(page.unwrap_or_else(|| slot.page()).visits());
        #[cfg(feature = "persistence")]
        let visits = || None;
        Ok(self.finish_read(zalsa_local, id, memo, memo_value, zalsa.reading(), visits))
    }

    /// What a fetch does once it has the memo and its value. `visits` finds what a policy keeps of the slot, if that is wanted.
    #[inline(always)]
    fn finish_read(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
        memo: &'db Memo<C>,
        memo_value: &'db C::Output,
        reading: crate::reading::Reading<'_, C::DbView>,
        visits: impl FnOnce() -> Option<&'db crate::table::column::PageVisits>,
    ) -> &'db C::Output {
        #[cfg(feature = "persistence")]
        let _ = visits;
        // Attach after successful decoding, before exposing a borrowed value. Exclusive
        // retirement cannot overlap fetch, and an unwinding decoder must not leave a link.
        #[cfg(not(feature = "persistence"))]
        let _ = reading;
        #[cfg(feature = "persistence")]
        if let Some(ownership) = memo.header.revisions.ownership(reading) {
            ownership.attach(
                &self.zalsa().store.owner_index,
                self.ingredient().database_key_index(id),
            );
        }

        #[cfg(not(feature = "persistence"))]
        self.ingredient().record_memo_read(
            self.zalsa(),
            zalsa_local,
            id,
            memo,
            self.zalsa().reading(),
            visits,
        );

        #[cfg(feature = "persistence")]
        let _ = zalsa_local;
        memo_value
    }

    /// A refreshed memo has a value; if one were found that has none, the query is fetched from the start.
    #[cold]
    #[inline(never)]
    fn read_slot_again(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db C::Output, Failed> {
        let zalsa = self.zalsa();
        #[cfg(feature = "persistence")]
        let key = self.ingredient().database_key_index(id);
        loop {
            let memo = self
                .refresh_memo_cold::<true>(db, zalsa_local, id)
                .map_err(|failed| zalsa_local.stop(failed))?;
            #[cfg(feature = "persistence")]
            memo.header.record_read(zalsa_local, key, zalsa.reading());
            if let Some(value) = memo.value(zalsa) {
                return Ok(
                    self.finish_read(zalsa_local, id, memo, value, zalsa.reading(), || {
                        self.ingredient()
                            .memo_slot_at(zalsa, id)
                            .ok()
                            .map(|slot| slot.visits())
                    }),
                );
            }
        }
    }
}

impl<C> IngredientImpl<C>
where
    C: super::Inputs,
{
    /// Record the native query edge even when the caller only reads side outputs.
    /// This must not require decoding the memo's return value.
    #[cfg(any(not(feature = "persistence"), feature = "accumulator"))]
    #[inline]
    pub(super) fn record_memo_read<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: &ZalsaLocal,
        id: Id<C::StructShape>,
        memo: &Memo<C>,
        reading: crate::reading::Reading<'_, C::DbView>,
        visits: impl FnOnce() -> Option<&'db crate::table::column::PageVisits>,
    ) {
        self.eviction.record_use(id.many(), visits, || ColumnPages {
            table: zalsa.table(),
            column: &self.column,
        });

        #[cfg(feature = "persistence")]
        memo.header
            .record_read(zalsa_local, self.database_key_index(id), reading);
        #[cfg(not(feature = "persistence"))]
        {
            zalsa_local.report_tracked_read(
                self.database_key_index(id),
                &memo.header.revisions,
                reading,
            );
        }
    }

    /// Accumulators live in the memo header, independently of an evicted value.
    #[cfg(feature = "accumulator")]
    pub(super) fn refresh_accumulated_memo<'db>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db Memo<C>, Failed> {
        Self::refresh_memo_for::<false>(bound, db, zalsa_local, id)
    }

    #[cfg(feature = "accumulator")]
    #[inline(always)]
    fn refresh_memo_for<'db, const NEEDS_VALUE: bool>(
        this: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db Memo<C>, Failed> {
        // Resolve the table once, but reload the pointer after acquiring the claim.
        // Keep retries out of the first probe so a hit can return directly.
        let slot = TypedSlot::of_live(this, id);

        if let Some(memo) = this
            .ingredient()
            .fetch_hot::<NEEDS_VALUE>(this.zalsa(), id, &slot)
        {
            return Ok(memo);
        }
        this.refresh_memo_cold::<NEEDS_VALUE>(db, zalsa_local, id)
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn fetch_hot<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id<C::StructShape>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> Option<&'db Memo<C>> {
        let memo = slot.get()?;
        if !super::memo::verified(zalsa, &memo.header, self.database_key_index(id)) {
            return None;
        }
        if NEEDS_VALUE && !memo.holds_value() {
            return None;
        }
        Some(memo)
    }

    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn fetch_hot<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id<C::StructShape>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> Option<&'db Memo<C>> {
        self.verify_hit::<NEEDS_VALUE>(zalsa, id, slot.get())
    }

    /// `memo`, the one a slot holds, and the value it holds, if it holds one and is a current answer.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn verify_valued_hit<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id<C::StructShape>,
        memo: Option<&'db Memo<C>>,
    ) -> Option<(&'db Memo<C>, &'db C::Output)> {
        let memo = memo?;
        let value = memo.value_in_ram()?;
        self.shallow_verify_final_memo(
            zalsa,
            id.erase(),
            &memo.header,
            #[cfg(feature = "detailed-trace")]
            true,
        )
        .then_some((memo, value))
    }

    /// `memo`, the one a slot holds, if it is a current answer.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn verify_hit<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id<C::StructShape>,
        memo: Option<&'db Memo<C>>,
    ) -> Option<&'db Memo<C>> {
        let memo = memo?;

        if NEEDS_VALUE && !memo.holds_value() {
            return None;
        }

        self.shallow_verify_final_memo(
            zalsa,
            id.erase(),
            &memo.header,
            #[cfg(feature = "detailed-trace")]
            memo.holds_value(),
        )
        .then_some(memo)
    }
}

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    #[cold]
    fn refresh_memo_cold<const NEEDS_VALUE: bool>(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db Memo<C>, Failed> {
        // Found again, here: a hit is not given the slot, so it is never kept in memory for a miss that may not come.
        let at = Keyed::live(self, id);
        let this = self.ingredient();
        let zalsa = self.zalsa();
        loop {
            if let Some(memo) = self.fetch_cold::<NEEDS_VALUE>(zalsa_local, db, at)? {
                return Ok(memo);
            }

            // A different thread may have finished the query while we waited.
            if let Some(memo) = this.fetch_hot::<NEEDS_VALUE>(zalsa, id, at.slot()) {
                return Ok(memo);
            }
        }
    }

    fn fetch_cold<const NEEDS_VALUE: bool>(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        db: &'db C::DbView,
        at: Keyed<'db, C>,
    ) -> Result<Option<&'db Memo<C>>, Failed> {
        let zalsa = self.zalsa();
        // Try to claim this query: if someone else has claimed it already, go back and start again.
        let claim = match at.try_claim(self, zalsa_local, Reentrancy::Allow) {
            Tried::Claimed(claim) => claim,
            Tried::Running(blocked_on) => {
                let _ = blocked_on.block_on(zalsa);
                return Ok(None);
            }
            Tried::Cycle(cycle) => {
                return self.fetch_cold_cycle(zalsa_local, db, cycle).map(Some);
            }
        };

        // Now that we've claimed the item, check again to see if there's a "hot" value.
        let opt_old_memo = Previous::under(&claim);

        if let Some(old_memo) = opt_old_memo.map(Previous::memo)
            && (!NEEDS_VALUE || old_memo.holds_value())
            && old_memo.header.verify_memo(
                db,
                claim.guard(),
                C::CYCLE_STRATEGY,
                #[cfg(feature = "detailed-trace")]
                old_memo.holds_value(),
            )
        {
            return Ok(Some(old_memo));
        }

        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        if !NEEDS_VALUE
            && let Some(memo) =
                IngredientImpl::matching_variant::<false>(self, db, &claim, opt_old_memo)
        {
            return Ok(Some(memo));
        }

        #[cfg(feature = "persistence")]
        return self.execute(db, claim, opt_old_memo);
        #[cfg(not(feature = "persistence"))]
        self.execute(db, claim, opt_old_memo)
    }

    #[cold]
    #[inline(never)]
    fn fetch_cold_cycle(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        db: &'db C::DbView,
        cycle: InCycle<'db, C>,
    ) -> Result<&'db Memo<C>, Failed> {
        <C::Cycle as super::cycle_strategy::sealed::Dispatch<C>>::read_in_cycle(
            self,
            zalsa_local,
            db,
            cycle,
        )
    }

    /// A read in a cycle of a query that cannot recover from one: what the reader is given instead of a value.
    #[cold]
    pub(super) fn cycle_found(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        database_key_index: crate::cycle::FunctionKey,
    ) -> Failed {
        let stack = zalsa_local.query_stack_keys();
        Failed::cycle(format!(
            "dependency graph cycle when querying {database_key_index:#?}, \
        set cycle_fn/cycle_initial to fixpoint iterate.\n\
        Query stack:\n{stack:#?}"
        ))
    }

    /// A read in a cycle of a query that recovers from it: no provisional value of its own is there to be had, so it is made, and
    /// inserted, from the initial value.
    pub(super) fn recover_in_cycle<R: super::Recovery<C>>(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        db: &'db C::DbView,
        cycle: InCycle<'db, C>,
    ) -> Result<&'db Memo<C>, Failed> {
        let zalsa = self.zalsa();
        let this = self.ingredient();
        let id = cycle.tag();
        let database_key_index = this.function_key(id);
        let cancellation_count = zalsa.runtime().cancellation_count();
        // check if there's a provisional value for this query
        // Note we don't `validate_may_be_provisional` the memo here as we want to reuse an
        // existing provisional memo if it exists
        let last_provisional_memo = this.get_memo_from_table_for(zalsa, id).filter(|memo| {
            memo.header.verified_at.load() == zalsa.current_revision()
                && memo.header.may_be_provisional()
                && memo
                    .header
                    .revisions
                    .iteration(zalsa.reading())
                    .cancellation_count()
                    == cancellation_count
                && !memo.header.revisions.abandoned(zalsa.reading())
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
            if revisions
                .cycle_heads(zalsa.reading())
                .contains(&database_key_index)
            {
                revisions
                    .cycle_heads(zalsa.reading())
                    .remove_all_except(database_key_index);

                crate::tracing::debug!(
                    "hit cycle at {database_key_index:#?}, \
                            returning last provisional value: {:#?}",
                    revisions
                );

                return Ok(memo);
            }
        }

        crate::tracing::debug!(
            "hit cycle at {database_key_index:#?}, \
                inserting and returning fixpoint initial value"
        );

        let iteration = last_provisional_memo
            .map(|memo| memo.header.revisions.iteration(zalsa.reading()))
            .unwrap_or_else(|| IterationStamp::initial(cancellation_count));
        // Record reads on the initial memo so every query using the provisional value
        // inherits them when flattening its dependencies.
        let active_query = zalsa_local.push_query(database_key_index);
        if !R::IMMEDIATE
            && let Some(previous) = last_provisional_memo
        {
            active_query.report_previous_result_read(&previous.header.revisions);
        }
        let initial_value = R::initial(
            db,
            id.erase(),
            last_provisional_memo.and_then(|memo| memo.value(zalsa)),
            C::id_to_input(zalsa, id),
        );
        // A read of the callback gave no value, so there is no initial value to iterate from.
        if let Some(failed) = zalsa_local.take_stopped() {
            return Err(failed);
        }

        let revisions = complete_cycle_query(zalsa, active_query, iteration)
            .into_revisions()
            .into_fixpoint_initial(database_key_index, iteration);
        #[cfg(feature = "persistence")]
        let revisions = {
            let mut revisions = revisions;
            revisions.set_ownership(zalsa_local.copy_query_ownership(database_key_index.erase()));
            revisions
        };
        // The initial memo is replaced without transferring ownership of tracked structs.
        assert!(
            revisions.tracked_struct_ids().is_empty(),
            "cycle initializers cannot directly create tracked structs; call another tracked query instead"
        );
        Ok(cycle.publish_initial(
            self,
            Memo::new(
                Some(initial_value),
                zalsa.current_revision(),
                revisions,
                zalsa_local.publishing(zalsa),
            ),
        ))
    }
}
