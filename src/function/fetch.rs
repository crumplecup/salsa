use crate::cycle::CycleRecoveryStrategy;
use crate::cycle::IterationStamp;
use crate::function::claim::{InCycle, Keyed, Tried};
use crate::function::custody::Stop;
use crate::function::eviction::EvictionPolicy;
use crate::function::execute::complete_cycle_query;
use crate::function::memo::{Memo, Previous, Valued};
use crate::function::sync::Denied;
use crate::function::{
    ColumnPages, Current, Fetched, IngredientImpl, Old, Reentrancy, Settled, start_again,
};
use crate::ingredient_cache::Bound;
use crate::round::Unsettled;
use crate::session::run_callback;
use crate::table::memo::TypedSlot;
use crate::zalsa::Zalsa;
use crate::zalsa_local::Local;
#[cfg(any(not(feature = "persistence"), feature = "accumulator"))]
use crate::{Cancelled, Failed, Id, Stopped};

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    /// The value of the query for `id`. The ingredient is one of the storage it is bound to, so what
    /// it registered in that storage is what the storage holds: the memo is read as its type without
    /// looking up what that is.
    #[inline]
    pub fn fetch<
        N: crate::round::Standing<'db, C::DbView>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        db: &'db C::DbView,
        zalsa_local: Local<'_, 'db, C::DbView, N, crate::zalsa_local::Runs, T>,
        id: Id<C::StructShape>,
    ) -> Result<&'db C::Output, Stopped> {
        if let Some(cancelled) = self.zalsa().check_cancellation(&zalsa_local) {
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
    pub fn fetch_in<
        N: crate::round::Standing<'db, C::DbView>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        db: &'db C::DbView,
        zalsa_local: Local<'_, 'db, C::DbView, N, crate::zalsa_local::Runs, T>,
        id: Id<C::StructShape>,
        guard: crate::table::column::SlotGuard<'db, C::StructShape>,
    ) -> Result<&'db C::Output, Stopped> {
        if let Some(cancelled) = self.zalsa().check_cancellation(&zalsa_local) {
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
    fn read_slot<
        N: crate::round::Standing<'db, C::DbView>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        db: &'db C::DbView,
        zalsa_local: Local<'_, 'db, C::DbView, N, crate::zalsa_local::Runs, T>,
        id: Id<C::StructShape>,
        slot: TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> Result<&'db C::Output, Stopped> {
        let this = self.ingredient();
        let zalsa = self.zalsa();

        // A hit, which most fetches are, is one call that is the same for every query. A miss is another function, so none of
        // what it does is in the hit's way.
        #[cfg(feature = "persistence")]
        {
            let mut zalsa_local = zalsa_local;
            let key = this.database_key_index(id);
            let page = slot.page_if_made();
            let hit = page.and_then(|page| page.get()).and_then(|memo| {
                Settled::held(memo).verified_by(|header| {
                    super::memo::verified_and_read(zalsa, &mut zalsa_local, header, key)
                })
            });
            match hit.and_then(|settled| Some((settled, settled.memo().value(zalsa)?))) {
                // The read is recorded.
                Some((memo, memo_value)) => {
                    zalsa_local.note_fetch_hit(this.index.erase());
                    this.eviction.record_use(
                        id.many(),
                        || Some(page.unwrap_or_else(|| slot.page()).visits()),
                        || ColumnPages {
                            table: zalsa.table(),
                            column: &this.column,
                        },
                    );
                    Ok(self.finish_read(
                        zalsa_local,
                        id,
                        super::Told::recorded(memo),
                        memo_value,
                        zalsa.reading(),
                        || None,
                    ))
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
                    let mut zalsa_local = zalsa_local;
                    zalsa_local.note_fetch_hit(this.index.erase());
                    let visits = || Some(page.unwrap_or_else(|| slot.page()).visits());
                    let told = Fetched::from(memo).read(
                        &mut zalsa_local,
                        this.database_key_index(id),
                        zalsa.reading(),
                    );
                    Ok(
                        self.finish_read(
                            zalsa_local,
                            id,
                            told,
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
    fn finish_read<
        N: crate::round::Standing<'db, C::DbView>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        zalsa_local: Local<'_, 'db, C::DbView, N, crate::zalsa_local::Runs, T>,
        id: Id<C::StructShape>,
        told: super::Told<'db, C>,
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
        if let Some(ownership) = told.header().revisions.ownership(reading) {
            ownership.attach(
                &self.zalsa().store.owner_index,
                self.ingredient().database_key_index(id),
            );
        }

        // The read is told already, so that what is read of the memo is read from the proof of it.
        #[cfg(not(feature = "persistence"))]
        self.ingredient()
            .eviction
            .record_use(id.many(), visits, || ColumnPages {
                table: self.zalsa().table(),
                column: &self.ingredient().column,
            });
        let _ = (zalsa_local, told);
        memo_value
    }

    /// A fetch that found no current value: the memo is verified or made, and read.
    #[cold]
    #[inline(never)]
    fn read_missed<
        N: crate::round::Standing<'db, C::DbView>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        db: &'db C::DbView,
        mut zalsa_local: Local<'_, 'db, C::DbView, N, crate::zalsa_local::Runs, T>,
        id: Id<C::StructShape>,
    ) -> Result<&'db C::Output, Stopped> {
        let this = self.ingredient();
        let zalsa = self.zalsa();
        zalsa_local
            .statistics_mut()
            .note_fetch_cold(this.index.erase());
        let visits = || this.memo_slot_at(zalsa, id).ok().map(|slot| slot.visits());
        loop {
            let fetched = match self.refresh::<true, _>(db, zalsa_local.reborrow_beneath(), id) {
                Ok(fetched) => fetched,
                // The query that is reading gets no value, and so publishes none.
                Err(stopped) => {
                    zalsa_local.mark_stopped();
                    return Err(stopped);
                }
            };
            #[cfg(feature = "persistence")]
            this.eviction.record_use(id.many(), visits, || ColumnPages {
                table: zalsa.table(),
                column: &this.column,
            });
            let told = fetched.read(
                &mut zalsa_local,
                this.database_key_index(id),
                zalsa.reading(),
            );
            // The memo that was refreshed holds a value, which it says: one that somehow does not is refreshed again.
            if let Some(value) = told.value(zalsa) {
                return Ok(self.finish_read(zalsa_local, id, told, value, zalsa.reading(), visits));
            }
        }
    }

    #[cold]
    #[inline(never)]
    fn refuse_cancelled<
        'r,
        N: crate::round::Standing<'r, C::DbView>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        mut zalsa_local: Local<'_, 'r, C::DbView, N, crate::zalsa_local::Runs, T>,
        cancelled: Cancelled,
    ) -> Stopped {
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
    #[cfg(feature = "accumulator")]
    #[inline]
    pub(super) fn record_memo_read<'db, T: crate::zalsa_local::Top<C::DbView>>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: &mut crate::zalsa_local::Asking<'_, '_, C::DbView, T>,
        id: Id<C::StructShape>,
        fetched: Fetched<'db, C>,
        reading: crate::reading::Reading<'_, C::DbView>,
        visits: impl FnOnce() -> Option<&'db crate::table::column::PageVisits>,
    ) -> super::Told<'db, C> {
        self.eviction.record_use(id.many(), visits, || ColumnPages {
            table: zalsa.table(),
            column: &self.column,
        });

        fetched.read(zalsa_local, self.database_key_index(id), reading)
    }

    /// Accumulators live in the memo header, independently of an evicted value.
    #[cfg(feature = "accumulator")]
    pub(super) fn refresh_accumulated_memo<'db, T: crate::zalsa_local::Top<C::DbView>>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        id: Id<C::StructShape>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        Self::refresh_memo_for::<false, _>(bound, db, zalsa_local, id)
    }

    #[cfg(feature = "accumulator")]
    #[inline(always)]
    fn refresh_memo_for<'db, const NEEDS_VALUE: bool, T: crate::zalsa_local::Top<C::DbView>>(
        this: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        id: Id<C::StructShape>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        // Resolve the table once, but reload the pointer after acquiring the claim.
        // Keep retries out of the first probe so a hit can return directly.
        let slot = TypedSlot::of_live(this, id);

        if let Some(memo) = this
            .ingredient()
            .fetch_hot::<NEEDS_VALUE>(this.zalsa(), id, &slot)
        {
            return Ok(memo.into());
        }
        this.refresh::<NEEDS_VALUE, _>(db, zalsa_local, id)
    }

    #[cfg(feature = "accumulator")]
    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn fetch_hot<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id<C::StructShape>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> Option<Current<'db, C>> {
        let key = self.database_key_index(id);
        let current = Settled::held(slot.get()?)
            .verified_by(|header| super::memo::verified(zalsa, header, key))?;
        if NEEDS_VALUE && !current.memo().holds_value() {
            return None;
        }
        Some(current)
    }

    #[cfg(feature = "accumulator")]
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn fetch_hot<'db, const NEEDS_VALUE: bool>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id<C::StructShape>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
    ) -> Option<Current<'db, C>> {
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
    ) -> Option<(Current<'db, C>, &'db C::Output)> {
        let memo = memo?;
        let value = memo.value_in_ram()?;
        Settled::held(memo)
            .verified_by(|header| {
                self.shallow_verify_final_memo(
                    zalsa,
                    id.erase(),
                    header,
                    #[cfg(feature = "detailed-trace")]
                    true,
                )
            })
            .map(|current| (current, value))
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
    ) -> Option<Current<'db, C>> {
        let memo = memo?;

        if NEEDS_VALUE && !memo.holds_value() {
            return None;
        }

        Settled::held(memo).verified_by(|header| {
            self.shallow_verify_final_memo(
                zalsa,
                id.erase(),
                header,
                #[cfg(feature = "detailed-trace")]
                memo.holds_value(),
            )
        })
    }
}

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    /// A miss: the memo for `id`, in a new attempt if the read is from outside every query.
    #[inline(always)]
    fn refresh<const NEEDS_VALUE: bool, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        db: &'db C::DbView,
        mut zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        id: Id<C::StructShape>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        let depth = zalsa_local.claims().depth();
        if depth == 0 {
            zalsa_local.begin_attempt();
        }
        self.refresh_memo_cold::<NEEDS_VALUE, _>(db, zalsa_local, id, depth)
    }

    /// The memo for `id`, within the attempt that the handle is on, which claimed `depth` keys down.
    #[cold]
    pub(super) fn refresh_memo_cold<
        const NEEDS_VALUE: bool,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        db: &'db C::DbView,
        mut zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        id: Id<C::StructShape>,
        depth: usize,
    ) -> Result<Fetched<'db, C>, Stopped> {
        // Found again, here: a hit is not given the slot, so it is never kept in memory for a miss that may not come.
        let at = Keyed::live(self, id);
        let zalsa = self.zalsa();
        loop {
            // Only a query that cannot recover is ever said to have another entered before it.
            if matches!(C::CYCLE_STRATEGY, CycleRecoveryStrategy::Panic) && zalsa_local.is_taught()
            {
                super::lesson::enter_first(
                    db,
                    self.zalsa(),
                    zalsa_local.reborrow(),
                    self.ingredient().function_key(id),
                )?;
            }
            match self.fetch_cold::<NEEDS_VALUE, _>(zalsa_local.reborrow(), db, at) {
                Ok(memo) => return Ok(memo),
                Err(stopped) => {
                    // Claims taken for this read were lost, and none below it: it is asked again, of whoever has them now.
                    let lost = zalsa_local.claims_mut().lost_above(depth);
                    if let Some(lost) = lost {
                        if depth == 0 {
                            start_again(zalsa, zalsa_local.reborrow(), lost);
                            zalsa_local.begin_attempt();
                        }
                        continue;
                    }
                    // Only the read from outside every query goes back to the start, for something learnt on the way.
                    if depth != 0 {
                        return Err(stopped);
                    }
                    match zalsa_local.take_learnt() {
                        // What was made on the way is not final, so it is this attempt's, which is over.
                        Some(learnt) => {
                            start_again(zalsa, zalsa_local.reborrow(), learnt);
                            zalsa_local.begin_again(learnt);
                        }
                        None => return Err(stopped),
                    }
                }
            }
        }
    }

    fn fetch_cold<const NEEDS_VALUE: bool, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        db: &'db C::DbView,
        at: Keyed<'db, C>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        // Claim this query, waiting while another task has it: the claim holds the state to run the query on, and a cycle gives it back.
        let mut claim = match at.claim(self, zalsa_local, Reentrancy::Allow) {
            Ok(Tried::Claimed(claim)) => claim,
            Ok(Tried::Cycle(cycle, zalsa_local)) => {
                return self.fetch_cold_cycle(zalsa_local, db, cycle);
            }
            // Claims of this handle were taken while it waited.
            Err(Denied(Stop::Lost, _)) => return Err(Stopped::new()),
            Err(Denied(Stop::OwnerPanicked, mut zalsa_local)) => zalsa_local.propagate_panic(),
        };

        // Now that we've claimed the item, check again to see if there's a "hot" value.
        let opt_old_memo = Previous::under(&claim);

        if let Some(previous) = opt_old_memo
            && (!NEEDS_VALUE || previous.holds_value())
        {
            match previous.old() {
                // What an iteration of a cycle put in this lap read what the head holds now: it is the answer, without a walk of what it
                // read. What an earlier lap put is made again.
                Old::Reusable(reusable) => {
                    return Ok(reusable.into());
                }
                Old::Earlier(_) => {}
                Old::Settled(settled) => {
                    if let Some(current) = settled.verified_by(|header| {
                        header.verify_memo(
                            db,
                            claim.guard_mut(),
                            C::CYCLE_STRATEGY,
                            #[cfg(feature = "detailed-trace")]
                            previous.holds_value(),
                        )
                    }) {
                        return Ok(current.into());
                    }
                    // Verifying may have waited, and an elder may have taken this claim meanwhile: the query is then its to compute.
                    if claim.unlost().is_none() {
                        return Err(Stopped::new());
                    }
                }
            }
        }

        #[cfg(all(feature = "persistence", feature = "accumulator"))]
        if !NEEDS_VALUE
            && let Some(memo) =
                IngredientImpl::matching_variant::<false, _>(self, db, &mut claim, opt_old_memo)
        {
            return Ok(memo.into());
        }

        #[cfg(feature = "persistence")]
        return self.execute(db, claim, opt_old_memo);
        #[cfg(not(feature = "persistence"))]
        self.execute(db, claim, opt_old_memo)
    }

    #[cold]
    #[inline(never)]
    fn fetch_cold_cycle<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        db: &'db C::DbView,
        cycle: InCycle<'db, C>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        <C::Cycle as super::cycle_strategy::sealed::Dispatch<C>>::read_in_cycle(
            self,
            zalsa_local,
            db,
            cycle,
        )
    }

    /// A read in a cycle of a query that recovers from it: no provisional value of its own is there to be had, so it is made, and
    /// inserted, from the initial value.
    pub(super) fn recover_in_cycle<R: super::Recovery<C>, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        mut zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        db: &'db C::DbView,
        cycle: InCycle<'db, C>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        let zalsa = self.zalsa();
        let this = self.ingredient();
        let id = cycle.tag();
        let database_key_index = this.function_key(id);
        let cancellation_count = zalsa.runtime().cancellation_count();
        // check if there's a provisional value for this query
        // An existing provisional memo is reused as it is, whatever lap it is of.
        // The head is iterating below this read: its round is where its provisional memo is, and the only place.
        // The claim says whether the key is computed further down this handle's path, and which claim it is: the round made under it is the
        // one that is looked for, and none was made if the query does not recover, or if what has the key is not on this path.
        let Some(iterating) = cycle.iterating(&zalsa_local) else {
            return Err(crate::function::lesson::found(
                zalsa,
                zalsa_local,
                database_key_index,
            ));
        };
        let round = iterating.round();
        let last_unsettled = super::memo::verified_head::<C>(round, id, zalsa);
        let last_provisional_memo = last_unsettled.map(Unsettled::header);
        // An existing cycle head can reuse its memo directly. Otherwise, call
        // `cycle_initial` below so the callback can introduce a cycle marker or
        // choose to preserve the previous participant value.
        if let Some((unsettled, own)) = last_unsettled
            .and_then(|unsettled| super::memo::adoptable(unsettled, &database_key_index, zalsa))
        {
            crate::tracing::debug!(
                "hit cycle at {database_key_index:#?}, \
                            returning last provisional value: {:#?}",
                unsettled.header().revisions
            );

            return Ok(super::Head::read(unsettled, own, iterating.at()).into());
        }

        crate::tracing::debug!(
            "hit cycle at {database_key_index:#?}, \
                inserting and returning fixpoint initial value"
        );

        let iteration = last_provisional_memo
            .map(|header| header.revisions.iteration(zalsa.reading()))
            .unwrap_or_else(|| IterationStamp::initial(cancellation_count));
        // Record reads on the initial memo so every query using the provisional value
        // inherits them when flattening its dependencies.
        // The callbacks of a cycle are the head's, and run as it does, under the round that is its own.
        let mut head_local = zalsa_local.reborrow().under(round);
        let mut active_query = head_local.push_own_query(database_key_index).start();
        if !R::IMMEDIATE
            && let Some(previous) = last_provisional_memo
        {
            active_query.report_previous_result_read(&previous.revisions);
        }
        let initial_value = run_callback(
            db,
            zalsa,
            active_query.local(),
            database_key_index.erase(),
            |query| {
                R::initial(
                    query,
                    id.erase(),
                    last_unsettled.map(Unsettled::provisional),
                    C::id_to_input(zalsa, id),
                )
            },
        );
        // A read of the callback gave no value, so there is no initial value to iterate from.
        if active_query.local().take_stopped() {
            return Err(Stopped::new());
        }

        let revisions = complete_cycle_query(zalsa, Some(round), active_query, iteration)
            .map_err(|failed| zalsa_local.refused(failed))?
            .into_revisions()
            .into_fixpoint_initial(crate::cycle::HeadKey::of::<C>(id), iteration);
        #[cfg(feature = "persistence")]
        let revisions = {
            let mut revisions = revisions;
            revisions.set_ownership(zalsa_local.copy_query_ownership(database_key_index.erase()));
            revisions
        };
        // The initial memo is replaced without transferring ownership of tracked structs.
        if !revisions.tracked_struct_ids().is_empty() {
            return Err(zalsa_local.refused(crate::Failed::unsupported(
                crate::Unmet::TrackedInInitial,
                "cycle initializers cannot directly create tracked structs; call another tracked query instead"
                    .to_owned(),
            )));
        }
        let initial = Valued::new(
            initial_value,
            zalsa.current_revision(),
            revisions,
            zalsa_local.publishing(zalsa),
        )
        .map_err(|full| zalsa_local.exhausted(full))?;
        let unsettled = cycle.put_initial(iterating, initial);
        Ok(unsettled.into())
    }
}
