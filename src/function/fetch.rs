use crate::cycle::CycleRecoveryStrategy;
use crate::cycle::IterationStamp;
use crate::function::claim::{InCycle, Keyed, Tried};
use crate::function::custody::Stop;
use crate::function::eviction::EvictionPolicy;
use crate::function::execute::complete_cycle_query;
use crate::function::memo::{Memo, Previous};
use crate::function::{ColumnPages, IngredientImpl, Reentrancy, start_again};
use crate::ingredient_cache::Bound;
use crate::session::run_callback;
use crate::table::memo::TypedSlot;
use crate::zalsa::Zalsa;
use crate::zalsa_local::DbLocal;
#[cfg(any(not(feature = "persistence"), feature = "accumulator"))]
use crate::zalsa_local::ZalsaLocal;
use crate::{Cancelled, Failed, Id, Stopped};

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
    ) -> Result<&'db C::Output, Stopped> {
        if let Some(cancelled) = self.zalsa().check_cancellation(zalsa_local) {
            return Err(self.refuse_cancelled(zalsa_local, cancelled));
        }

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
    ) -> Result<&'db C::Output, Stopped> {
        if let Some(cancelled) = self.zalsa().check_cancellation(zalsa_local) {
            return Err(self.refuse_cancelled(zalsa_local, cancelled));
        }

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
    ) -> Result<&'db C::Output, Stopped> {
        let this = self.ingredient();
        let zalsa = self.zalsa();

        // A hit, which most fetches are, is one call that is the same for every query. A miss is another function, so none of
        // what it does is in the hit's way.
        #[cfg(feature = "persistence")]
        {
            let key = this.database_key_index(id);
            let page = slot.page_if_made();
            let hit = page.and_then(|page| page.get()).filter(|memo| {
                super::memo::verified_and_read(zalsa, zalsa_local, &memo.header, key)
            });
            match hit.and_then(|memo| Some((memo, memo.value(zalsa)?))) {
                // The read is recorded.
                Some((memo, memo_value)) => {
                    crate::statistics::note_fetch_hit(this.index.erase(), zalsa_local);
                    this.eviction.record_use(
                        id.many(),
                        || Some(page.unwrap_or_else(|| slot.page()).visits()),
                        || ColumnPages {
                            table: zalsa.table(),
                            column: &this.column,
                        },
                    );
                    Ok(self
                        .finish_read(zalsa_local, id, memo, memo_value, zalsa.reading(), || None))
                }
                None => self.read_missed(db, zalsa_local, id),
            }
        }
        #[cfg(not(feature = "persistence"))]
        {
            let page = slot.page_if_made();
            // A hit is a memo that holds a value and is current: the value is taken from it once, by the check that it holds one,
            // and not asked for again after the version check.
            match this.verify_valued_hit(zalsa, id, page.and_then(|page| page.get())) {
                Some((memo, memo_value)) => {
                    crate::statistics::note_fetch_hit(this.index.erase(), zalsa_local);
                    let visits = || Some(page.unwrap_or_else(|| slot.page()).visits());
                    Ok(
                        self.finish_read(
                            zalsa_local,
                            id,
                            memo,
                            memo_value,
                            zalsa.reading(),
                            visits,
                        ),
                    )
                }
                None => self.read_missed(db, zalsa_local, id),
            }
        }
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

    /// A fetch that found no current value: the memo is verified or made, and read.
    #[cold]
    #[inline(never)]
    fn read_missed(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db C::Output, Stopped> {
        let this = self.ingredient();
        let zalsa = self.zalsa();
        crate::statistics::note_fetch_cold(this.index.erase());
        let visits = || this.memo_slot_at(zalsa, id).ok().map(|slot| slot.visits());
        loop {
            let memo = match self.refresh::<true>(db, zalsa_local, id) {
                Ok(memo) => memo,
                // The query that is reading gets no value, and so publishes none.
                Err(stopped) => {
                    zalsa_local.mark_stopped();
                    return Err(stopped);
                }
            };
            #[cfg(feature = "persistence")]
            {
                this.eviction.record_use(id.many(), visits, || ColumnPages {
                    table: zalsa.table(),
                    column: &this.column,
                });
                memo.header
                    .record_read(zalsa_local, this.database_key_index(id), zalsa.reading());
            }
            // The memo that was refreshed holds a value, which it says: one that somehow does not is refreshed again.
            if let Some(value) = memo.value(zalsa) {
                return Ok(self.finish_read(zalsa_local, id, memo, value, zalsa.reading(), visits));
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn refuse_cancelled(self, zalsa_local: &DbLocal<C::DbView>, cancelled: Cancelled) -> Stopped {
        zalsa_local.mark_stopped();
        zalsa_local.refused(Failed::cancelled(cancelled))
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
    ) -> Result<&'db Memo<C>, Stopped> {
        Self::refresh_memo_for::<false>(bound, db, zalsa_local, id)
    }

    #[cfg(feature = "accumulator")]
    #[inline(always)]
    fn refresh_memo_for<'db, const NEEDS_VALUE: bool>(
        this: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db Memo<C>, Stopped> {
        // Resolve the table once, but reload the pointer after acquiring the claim.
        // Keep retries out of the first probe so a hit can return directly.
        let slot = TypedSlot::of_live(this, id);

        if let Some(memo) = this
            .ingredient()
            .fetch_hot::<NEEDS_VALUE>(this.zalsa(), id, &slot)
        {
            return Ok(memo);
        }
        this.refresh::<NEEDS_VALUE>(db, zalsa_local, id)
    }

    #[cfg(feature = "accumulator")]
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

    #[cfg(feature = "accumulator")]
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

    #[cfg(feature = "accumulator")]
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
    /// A miss: the memo for `id`, in a new attempt if the read is from outside every query.
    #[inline(always)]
    fn refresh<const NEEDS_VALUE: bool>(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<&'db Memo<C>, Stopped> {
        let depth = zalsa_local.claims().depth();
        if depth == 0 {
            zalsa_local.begin_attempt(self.zalsa().runtime());
        }
        self.refresh_memo_cold::<NEEDS_VALUE>(db, zalsa_local, id, depth)
    }

    /// The memo for `id`, within the attempt that the handle is on, which claimed `depth` keys down.
    #[cold]
    pub(super) fn refresh_memo_cold<const NEEDS_VALUE: bool>(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
        depth: usize,
    ) -> Result<&'db Memo<C>, Stopped> {
        // Found again, here: a hit is not given the slot, so it is never kept in memory for a miss that may not come.
        let at = Keyed::live(self, id);
        let zalsa = self.zalsa();
        loop {
            // Only a query that cannot recover is ever said to have another entered before it.
            if matches!(C::CYCLE_STRATEGY, CycleRecoveryStrategy::Panic) && zalsa_local.is_taught()
            {
                self.enter_heads_of(db, zalsa_local, id)?;
            }
            match self.fetch_cold::<NEEDS_VALUE>(zalsa_local, db, at) {
                Ok(memo) => return Ok(memo),
                // Claims taken for this read were lost, and none below it: it is asked again, of whoever has them now.
                Err(_) if zalsa_local.claims().lost_above(depth) => {
                    if depth == 0 {
                        start_again(zalsa, zalsa_local);
                        zalsa_local.begin_attempt(zalsa.runtime());
                    }
                    continue;
                }
                // Only the read from outside every query goes back to the start, for something learnt on the way.
                Err(stopped) if depth == 0 => match zalsa_local.take_learnt() {
                    // What was made on the way is not final, so it is this attempt's, which is over.
                    Some(learnt) => {
                        start_again(zalsa, zalsa_local);
                        zalsa_local.begin_again(zalsa.runtime(), learnt);
                    }
                    None => return Err(stopped),
                },
                Err(stopped) => return Err(stopped),
            }
        }
    }

    fn fetch_cold<const NEEDS_VALUE: bool>(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        db: &'db C::DbView,
        at: Keyed<'db, C>,
    ) -> Result<&'db Memo<C>, Stopped> {
        // Claim this query, waiting while another task has it.
        let claim = match at.claim(self, zalsa_local, Reentrancy::Allow) {
            Ok(Tried::Claimed(claim)) => claim,
            Ok(Tried::Cycle(cycle)) => {
                return self.fetch_cold_cycle(zalsa_local, db, cycle);
            }
            // Claims of this handle were taken while it waited.
            Err(Stop::Lost) => return Err(Stopped::new()),
            Err(Stop::OwnerPanicked) => Cancelled::propagate_panic(),
        };

        // Now that we've claimed the item, check again to see if there's a "hot" value.
        let opt_old_memo = Previous::under(&claim);

        if let Some(old_memo) = opt_old_memo.map(Previous::memo)
            && (!NEEDS_VALUE || old_memo.holds_value())
        {
            if old_memo.header.verify_memo(
                db,
                claim.guard(),
                C::CYCLE_STRATEGY,
                #[cfg(feature = "detailed-trace")]
                old_memo.holds_value(),
            ) {
                return Ok(old_memo);
            }
            // Verifying may have waited, and an elder may have taken this claim meanwhile: the query is then its to compute.
            if claim.unlost().is_none() {
                return Err(Stopped::new());
            }
        }

        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        if !NEEDS_VALUE
            && let Some(memo) =
                IngredientImpl::matching_variant::<false>(self, db, &claim, opt_old_memo)
        {
            return Ok(memo);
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
    ) -> Result<&'db Memo<C>, Stopped> {
        <C::Cycle as super::cycle_strategy::sealed::Dispatch<C>>::read_in_cycle(
            self,
            zalsa_local,
            db,
            cycle,
        )
    }

    /// Enters what a cycle has said is to be entered before the query for `id`, where it is not running already.
    #[cold]
    #[inline(never)]
    fn enter_heads_of(
        self,
        db: &'db C::DbView,
        zalsa_local: &'db DbLocal<C::DbView>,
        id: Id<C::StructShape>,
    ) -> Result<(), Stopped> {
        for head in zalsa_local.enter_before(self.ingredient().function_key(id)) {
            if !zalsa_local.claims().is_on_path(head) {
                self.zalsa()
                    .ingredient_at(head.ingredient_index().erase())
                    .enter(db, head.key_index())?;
            }
        }
        Ok(())
    }

    /// A read in a cycle of a query that cannot recover from one: what the reader is given instead of a value.
    #[cold]
    pub(super) fn cycle_found(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        database_key_index: crate::cycle::FunctionKey,
    ) -> Stopped {
        // Every cycle needs a query that can recover in it, and it makes no difference which of them was asked first: one on
        // the path from here back to the closing key is entered before it, and the read starts over. A path with none stops.
        let zalsa = self.zalsa();
        let head = zalsa_local
            .path_from(database_key_index)
            .into_iter()
            .skip(1)
            .filter(|key| {
                zalsa
                    .ingredient_at(key.ingredient_index().erase())
                    .recovers_from_cycles()
            })
            .min_by_key(|key| (key.ingredient_index(), key.key_index()));
        if let Some(head) = head {
            zalsa_local.learn(database_key_index, head);
        }

        let stack = zalsa_local.query_stack_keys();
        zalsa_local.refused(Failed::cycle(format!(
            "dependency graph cycle when querying {database_key_index:#?}, \
        set cycle_fn/cycle_initial to fixpoint iterate.\n\
        Query stack:\n{stack:#?}"
        )))
    }

    /// A read in a cycle of a query that recovers from it: no provisional value of its own is there to be had, so it is made, and
    /// inserted, from the initial value.
    pub(super) fn recover_in_cycle<R: super::Recovery<C>>(
        self,
        zalsa_local: &'db DbLocal<C::DbView>,
        db: &'db C::DbView,
        cycle: InCycle<'db, C>,
    ) -> Result<&'db Memo<C>, Stopped> {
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
                && memo.header.counts_for(zalsa, zalsa_local.attempt())
        });
        if let Some(memo) = last_provisional_memo {
            let revisions = &memo.header.revisions;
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
        let initial_value = run_callback(
            db,
            zalsa,
            zalsa_local,
            database_key_index.erase(),
            |query| {
                R::initial(
                    query,
                    id.erase(),
                    last_provisional_memo.and_then(|memo| memo.value(zalsa)),
                    C::id_to_input(zalsa, id),
                )
            },
        );
        // A read of the callback gave no value, so there is no initial value to iterate from.
        if zalsa_local.take_stopped() {
            return Err(Stopped::new());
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
            zalsa_local,
        ))
    }
}
