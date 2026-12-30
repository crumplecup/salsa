use crate::Database;
use crate::zalsa_local::Local;
use indexmap::map::Entry;

use crate::active_query::CompletedQuery;
use crate::cycle::{CycleHeads, IterationStamp, ProvisionalStatus};
use crate::function::claim::{Alone, Claim, Ended, Ending, Unfinished, Unlost};
#[cfg(feature = "persistence")]
use crate::function::claim::{Keyed, Tried};
use crate::function::memo::{Memo, MemoHeader, Previous};
use crate::function::{ClaimGuard, IngredientImpl, Run};
use crate::hash::{FxHashSet, FxIndexMap, FxIndexSet};
use crate::ingredient_cache::Bound;
use crate::plumbing::ZalsaLocal;
use crate::session::run_callback;
use crate::table::memo::TypedSlot;
use crate::tracked_struct::Identity;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{ActiveQueryGuard, QueryEdge, QueryEdgeKind, QueryRevisions};
use crate::{Cycle, Failed, Stopped, tracing};
use crate::{DatabaseKeyIndex, Event, EventKind, Id};

/// A kept result is given back as current: what it read is what its header says it read, and the
/// summary of what it accumulated is as the search found it. Only its header is changed, so this is
/// not compiled for each query.
#[cfg(feature = "persistence")]
#[cold]
#[inline(never)]
fn adopt_read<Db: Database>(
    header: &mut MemoHeader<Db>,
    read: &crate::variants::Read<Db>,
    zalsa: &Zalsa<Db>,
    searched: Searched<Db>,
    saved: &mut Option<std::sync::Arc<[u8]>>,
) {
    // The memo was taken out of its kept entry by value, so nothing reads its revisions: they are made again, and published after.
    let pools = &zalsa.store.pools;
    let empty = pools
        .publishing_once(|publishing| crate::zalsa_local::Building::empty().publish(publishing));
    let mut revisions = std::mem::replace(&mut header.revisions, empty).reopen(pools.reading());
    adopt_read_into(&mut revisions, read, zalsa, searched, saved);
    header.revisions = pools.publishing_once(|publishing| revisions.publish(publishing));
}

#[cfg(feature = "persistence")]
#[cold]
#[inline(never)]
fn adopt_read_into<Db: Database>(
    revisions: &mut crate::zalsa_local::Building<Db>,
    read: &crate::variants::Read<Db>,
    zalsa: &Zalsa<Db>,
    searched: Searched<Db>,
    saved: &mut Option<std::sync::Arc<[u8]>>,
) {
    #[cfg(feature = "accumulator")]
    let Searched {
        mut accumulated_inputs,
        matched_snapshot,
        ..
    } = searched;
    #[cfg(not(feature = "accumulator"))]
    let _ = (searched, &saved);
    if zalsa.has_accumulators() {
        #[cfg(feature = "accumulator")]
        {
            let had_snapshot = revisions.contribution_snapshot().is_some();
            // A scalar match can refresh diagnostics through its original
            // contributors even when the historical snapshot no longer matches.
            revisions.set_contribution_snapshot(None);
            if let Some(snapshot) = matched_snapshot {
                // Ordinary scalar boundaries must remain boundaries: changes
                // below an equal-valued child need not execute this parent.
                // Historical tracked keys, however, cannot be dereferenced
                // until their creators have reconstructed their live slots.
                let scalar_keys_are_live = read
                    .keys()
                    .all(|key| !zalsa.is_field_of_tracked_struct(key));
                let contributors = scalar_keys_are_live
                    .then(|| {
                        read.contributor_edges(zalsa)
                            .or_else(|| revisions.contributors().map(Box::from))
                    })
                    .flatten();
                let reads: Vec<_> = if scalar_keys_are_live {
                    read.keys().collect()
                } else {
                    snapshot
                        .native_keys()
                        .into_iter()
                        .chain(snapshot.reads(zalsa).into_iter().map(|(key, _)| key))
                        .collect()
                };
                revisions.set_reads_preserving_extra(reads.into_iter(), zalsa.reading());
                revisions.set_contributors(if scalar_keys_are_live {
                    contributors.map(std::sync::Arc::from)
                } else {
                    Some(std::sync::Arc::from([]))
                });
                revisions.set_contribution_snapshot(Some(snapshot));
                *saved = None;
                accumulated_inputs =
                    crate::accumulator::accumulated_map::InputAccumulatedValues::Any;
            } else if let Some(edges) = read.contributor_edges(zalsa) {
                // The comparisons above validate the value lane; publish
                // the captured order without consulting live forwarding
                // memos that may describe another branch by now.
                if read.is_persistable() {
                    let reads: Vec<_> = read
                        .keys()
                        .filter(|key| {
                            !zalsa
                                .ingredient_at(key.ingredient_index())
                                .is_tracked_struct()
                        })
                        .collect();
                    revisions.set_reads_preserving_extra(reads.into_iter(), zalsa.reading());
                    revisions.set_contributors(Some(std::sync::Arc::from(edges)));
                } else {
                    // Live output owners still belong in native validation:
                    // their creator must refresh before any output is read.
                    revisions.set_reads_preserving_extra(
                        edges.into_iter().map(|edge| edge.key()),
                        zalsa.reading(),
                    );
                    revisions.set_contributors(None);
                }
            }
            if had_snapshot && revisions.contribution_snapshot().is_none() {
                *saved = None;
            }
            let accumulated_inputs = if revisions
                .contributors()
                .is_some_and(|edges| !edges.is_empty())
            {
                crate::accumulator::accumulated_map::InputAccumulatedValues::Any
            } else {
                accumulated_inputs
            };
            if revisions.accumulated_inputs().load() != accumulated_inputs {
                // Cached bytes describe the previous summary. If kept
                // again, this memo must encode its refreshed summary.
                *saved = None;
            }
            revisions.accumulated_inputs().store(accumulated_inputs);
        }
        // A kept memo's previous publication was superseded. Its canonical
        // ownership declaration still applies, but needs fresh reverse links.
        let ownership = revisions.ownership().map(|owner| owner.copy_declaration());
        revisions.set_ownership(ownership);
    } else {
        // Without accumulator graphs, depend on the compared keys: unsaved
        // queries in the original graph may no longer have memos.
        let reads: Vec<_> = read
            .keys()
            .filter(|key| {
                !zalsa
                    .ingredient_at(key.ingredient_index())
                    .is_tracked_struct()
            })
            .collect();
        revisions.set_reads(reads.into_iter(), zalsa.reading());
    }
}

/// What the search for a kept result looks at of each: not its type, which nothing the search does
/// depends on, so the search is not compiled for each query.
#[cfg(feature = "persistence")]
struct KeptView<'a, Db: crate::Database> {
    read: &'a crate::variants::Read<Db>,
    header: &'a MemoHeader<Db>,
    holds_value: bool,
    reclaimable: bool,
    has_saved: bool,
}

/// What the search is for, and what it is told of the query that asks.
#[cfg(feature = "persistence")]
struct Search<'a, 'db, Db: crate::Database> {
    zalsa: &'a Zalsa<Db>,
    db: &'a Db,
    claim: &'a ClaimGuard<'db, Db>,
    query_name: &'static str,
    id: Id<crate::table::column::Many>,
    persist: bool,
    needs_value: bool,
    old_has_outputs: bool,
}

/// What the search found: which kept result is to be used, and what it found out on the way.
#[cfg(feature = "persistence")]
struct Searched<Db: crate::Database> {
    index: Option<usize>,
    #[cfg(feature = "accumulator")]
    accumulated_inputs: crate::accumulator::accumulated_map::InputAccumulatedValues,
    #[cfg(feature = "accumulator")]
    matched_snapshot:
        Option<std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot<Db>>>,
    #[cfg(not(feature = "accumulator"))]
    db: std::marker::PhantomData<fn() -> Db>,
}

/// The index of the first kept result whose dependencies each hold what they held.
#[cfg(feature = "persistence")]
#[cold]
#[inline(never)]
fn search_kept<Db: Database>(
    search: &Search<'_, '_, Db>,
    kept: &[Option<KeptView<'_, Db>>],
) -> Searched<Db> {
    let Search {
        zalsa,
        db,
        claim,
        query_name,
        id,
        persist,
        needs_value,
        old_has_outputs,
    } = *search;
    #[cfg(feature = "accumulator")]
    let mut accumulated_inputs = crate::accumulator::accumulated_map::InputAccumulatedValues::Empty;
    #[cfg(feature = "accumulator")]
    let mut matched_snapshot = None;
    let value_matches = |&(key, held): &(DatabaseKeyIndex, u64)| {
        let ingredient = zalsa.ingredient_at(key.ingredient_index());
        let current = db
            .zalsa()
            .ingredient_at(key.ingredient_index())
            .fingerprint(db, key.key_index());
        if current != Some(held) {
            crate::tracing::diag!(DEBUG, target: "salsa::variants",
                query = query_name,
                key = id.as_bits(),
                differs = ingredient.debug_name(),
                differs_key = key.key_index().as_bits(),
                told = current.is_some(),
                "a kept result's dependency does not hold what it held"
            );
            return false;
        }
        true
    };
    let found = kept.iter().position(|result| {
            result.as_ref().is_some_and(|view| {
                let read = view.read;
                // What it read is keyed by ingredient indices, which a state written by another run or build can
                // have wrong. Looking one up that this database does not have would panic: the result is not used.
                if let Some(key) = read
                    .values()
                    .iter()
                    .map(|(key, _)| key)
                    .chain(read.native_keys().iter())
                    .find(|key| !zalsa.has_ingredient(key.ingredient_index()))
                {
                    crate::tracing::diag!(WARN, target: "salsa::variants",
                        query = query_name,
                        key = id.as_bits(),
                        ingredient = key.ingredient_index().as_u32(),
                        dependency = key.key_index().as_bits(),
                        saved = view.has_saved,
                        "a kept result reads an ingredient this database does not have: it is not used"
                    );
                    return false;
                }
                // A displaced memo can still have readers in this revision.
                // Do not move its payload or header until those borrows expire.
                if !view.reclaimable {
                    return false;
                }
                // Native variants retain contribution headers without guarding
                // arbitrary return values. Only metadata readers may use them.
                if needs_value && (!persist || !view.holds_value) {
                    return false;
                }
                if view.header.revisions.out_of_date(std::sync::atomic::Ordering::Acquire)
                    || view.header.accumulator_replay_for_variant(zalsa, read).is_some()
                {
                    crate::tracing::diag!(DEBUG, target: "salsa::variants", query = query_name, "a kept result requires reexecution to reconstruct side outputs");
                    return false;
                }
                if read.outputs.is_none()
                    && (view.header.tracked_output_ids(zalsa.reading()).next().is_some()
                        || old_has_outputs)
                {
                    return false;
                }
                let outputs_match = || read.outputs.as_ref().is_none_or(|outputs| {
                    let matched = outputs.matches(claim);
                    if !matched {
                        crate::tracing::diag!(DEBUG, target: "salsa::variants", query = query_name, "a kept creator requires replay: its output guards no longer match");
                    }
                    matched
                });
                // Reject changed outputs before any child can read-lock their
                // fields in this revision and prevent the creator's fallback update.
                if !outputs_match() {
                    return false;
                }
                #[cfg(feature = "accumulator")]
                if let Some(snapshot) = read
                    .contribution_snapshot
                    .as_ref()
                    .filter(|snapshot| snapshot.matches(db))
                {
                    matched_snapshot = Some(snapshot.clone());
                    return true;
                }
                // Native interned dependencies have no value codec. Validate
                // their generations before any query can access their slots.
                if !read.native_keys().iter().all(|key| {
                    zalsa.ingredient_at(key.ingredient_index()).key_is_there(key.key_index())
                }) {
                    return false;
                }
                // Reject changed external inputs before refreshing creators or
                // letting a query fingerprint lock any of their old fields.
                // What is read by a key that is not a slot (a keyed dependency) is of no struct: it is checked as an external
                // input is. A slot-keyed dependency whose key is no slot of any struct is a state that is wrong: the result is not used.
                let mut not_a_slot = None;
                if !read.values().iter().filter(|(key, _)| {
                    let ingredient = zalsa.ingredient_at(key.ingredient_index());
                    if ingredient.is_function() {
                        return false;
                    }
                    if !ingredient.keys_are_slots() {
                        return true;
                    }
                    match zalsa.table().initialized_ingredient_index(key.key_index()) {
                        Some(of_struct) => !zalsa.ingredient_at(of_struct).is_tracked_struct(),
                        None => {
                            not_a_slot.get_or_insert(*key);
                            false
                        }
                    }
                }).all(&value_matches) {
                    return false;
                }
                if let Some(key) = not_a_slot {
                    crate::tracing::diag!(WARN, target: "salsa::variants",
                        query = query_name,
                        key = id.as_bits(),
                        ingredient = zalsa.ingredient_at(key.ingredient_index()).debug_name(),
                        dependency = key.key_index().as_bits(),
                        saved = view.has_saved,
                        "a kept result reads a key that is not a slot of any struct: it is not used"
                    );
                    return false;
                }
                #[cfg(feature = "accumulator")]
                if zalsa.has_accumulators() {
                    let captured = read.contributor_edges(zalsa);
                    let origin = match captured.as_deref() {
                        Some(edges) => crate::zalsa_local::QueryOriginRef::Derived(
                            crate::zalsa_local::QueryEdges::plain(edges),
                        ),
                        None => view.header.revisions.accumulator_origin(zalsa.reading()),
                    };
                    for key in origin.inputs() {
                        let ingredient = zalsa.ingredient_at(key.ingredient_index());
                        if ingredient.is_persistable() || !ingredient.is_function() {
                            continue;
                        }
                        if !crate::function::accumulator_graph::AccumulatorGraph::validate_key(db, key) {
                            return false;
                        }
                        // Refresh native output owners before any scalar child
                        // can read-lock their fields. Header variants may supply
                        // contributions without reconstructing return values.
                        let owner = db.zalsa().ingredient_at(key.ingredient_index());
                        if owner.accumulated_in(db, key.key_index()).is_err() {
                            return false;
                        }
                    }
                }
                if !read.values().iter().all(&value_matches) {
                    return false;
                }
                // Fingerprinting refreshes the values of child queries. Their
                // side outputs may have changed even when those values match.
                // Rebuild the summary from current children before publishing
                // the retained contributor graph as verified.
                #[cfg(feature = "accumulator")]
                if zalsa.has_accumulators() {
                    use crate::accumulator::accumulated_map::InputAccumulatedValues;
                    let mut inputs = InputAccumulatedValues::Empty;
                    let captured = read.contributor_edges(zalsa);
                    let origin = match captured.as_deref() {
                        Some(edges) => crate::zalsa_local::QueryOriginRef::Derived(
                            crate::zalsa_local::QueryEdges::plain(edges),
                        ),
                        None => view.header.revisions.accumulator_origin(zalsa.reading()),
                    };
                    for key in origin.inputs() {
                        let ingredient = zalsa.ingredient_at(key.ingredient_index());
                        let function = ingredient;
                        if !function.is_function() {
                            continue;
                        }
                        if !crate::function::accumulator_graph::AccumulatorGraph::validate_key(db, key) {
                            return false;
                        }
                        let Some(child) = function.memo( key.key_index()) else {
                            return false;
                        };
                        let header = child.header();
                        if !header.is_verified_at(zalsa.current_revision()) {
                            return false;
                        }
                        inputs |= if header.revisions.accumulated(zalsa.reading()).is_some() {
                            InputAccumulatedValues::Any
                        } else {
                            header.revisions.accumulated_inputs.load()
                        };
                    }
                    accumulated_inputs = inputs;
                }
                // Child refreshes can affect outputs, so check the creator's
                // ownership and field guards last. Layer restoration
                // can rewind revisions: an older stamp is not an equal stamp.
                outputs_match()
            })
        });
    Searched {
        index: found,
        #[cfg(feature = "accumulator")]
        accumulated_inputs,
        #[cfg(feature = "accumulator")]
        matched_snapshot,
        #[cfg(not(feature = "accumulator"))]
        db: std::marker::PhantomData,
    }
}

/// Restore retained entries even if dependency validation or a user codec
/// unwinds. Dropping them here could free still-borrowed published memos.
#[cfg(feature = "persistence")]
struct VariantSearch<'a, Db: Database, M> {
    variants: &'a std::sync::Mutex<
        crate::hash::FxHashMap<crate::function::layers::Slot, Vec<crate::variants::Kept<Db, M>>>,
    >,
    id: crate::function::layers::Slot,
    entries: Vec<crate::variants::Kept<Db, M>>,
}

#[cfg(feature = "persistence")]
impl<'a, Db: Database, M> VariantSearch<'a, Db, M> {
    fn new(
        variants: &'a std::sync::Mutex<
            crate::hash::FxHashMap<
                crate::function::layers::Slot,
                Vec<crate::variants::Kept<Db, M>>,
            >,
        >,
        id: crate::function::layers::Slot,
    ) -> Option<Self> {
        let entries = variants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id)?;
        Some(Self {
            variants,
            id,
            entries,
        })
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database, M> Drop for VariantSearch<'_, Db, M> {
    fn drop(&mut self) {
        if !self.entries.is_empty() {
            self.variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entry(self.id)
                .or_default()
                .append(&mut self.entries);
        }
    }
}

impl<C> IngredientImpl<C>
where
    C: super::Inputs,
{
    /// Give the slot of `id` a kept result that matches, if it holds nothing: for one that compares what read it, which computes nothing. Nothing is done for a slot
    /// that is being computed or looked at, which is what a result whose reads lead back to it comes to.
    #[cfg(feature = "persistence")]
    pub(super) fn give_back_into_empty_slot<'db>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        id: Id<crate::table::column::Many>,
    ) {
        let this = bound.ingredient();
        if !this
            .layers
            .has_variants
            .load(std::sync::atomic::Ordering::Acquire)
            || crate::function::maybe_changed_after::runs_nothing()
        {
            return;
        }
        let Ok(at) = Keyed::find(bound, id.erase()) else {
            return;
        };
        if at.slot().get().is_some() {
            return;
        }
        let zalsa_local = Local::of(crate::plumbing::ZalsaDatabase::zalsa_local(db));
        let Some(Tried::Claimed(claim)) =
            at.try_claim(bound, zalsa_local, crate::function::sync::Reentrancy::Deny)
        else {
            return;
        };
        if claim.slot().get().is_none() {
            Self::matching_variant::<true>(bound, db, &claim, None);
        }
    }

    /// The kept result of `id` whose dependencies each hold what they held, put in the slot as current: its value is dated as the one before it when it is equal to it, as a
    /// result that was computed is.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(super) fn matching_variant<'db, const NEEDS_VALUE: bool>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        claim: &Claim<'db, C>,
        opt_old_memo: Option<Previous<'db, C>>,
    ) -> Option<&'db Memo<C>> {
        if !bound
            .layers
            .has_variants
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return None;
        }
        Self::find_matching_variant(bound, db, claim, opt_old_memo, NEEDS_VALUE)
    }

    /// [`Self::matching_variant`] once a result is kept: out of line, so that executing a query
    /// that keeps none carries only the check.
    #[cfg(feature = "persistence")]
    #[cold]
    #[inline(never)]
    fn find_matching_variant<'db>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        claim: &Claim<'db, C>,
        opt_old_memo: Option<Previous<'db, C>>,
        needs_value: bool,
    ) -> Option<&'db Memo<C>> {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        let id = claim.guard().database_key_index().slot();
        // Taken out while it is looked at: fetching what it read runs queries, which look at their own.
        let Some(mut kept) = VariantSearch::new(&this.variants, id.erase()) else {
            crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, key = id.as_bits(), "nothing is kept for this key, which is computed");
            return None;
        };
        this.decode_kept(id.erase(), &mut kept.entries, zalsa.reading());
        let views: Vec<Option<KeptView<'_, C::DbView>>> = kept
            .entries
            .iter()
            .map(|result| {
                result.held.as_ref().map(|(read, memo)| KeptView {
                    read,
                    header: &memo.as_ref().header,
                    holds_value: memo.as_ref().holds_value(),
                    reclaimable: memo.can_reclaim(zalsa),
                    has_saved: result.saved.is_some(),
                })
            })
            .collect();
        let searched = search_kept(
            &Search {
                zalsa,
                db,
                claim: claim.guard(),
                query_name: C::DEBUG_NAME,
                id,
                persist: C::PERSIST,
                needs_value,
                old_has_outputs: opt_old_memo.is_some_and(|old| {
                    old.memo()
                        .header
                        .tracked_output_ids(zalsa.reading())
                        .next()
                        .is_some()
                }),
            },
            &views,
        );
        drop(views);
        let found = searched.index;
        if found.is_none() {
            // Validation logs mismatches as it encounters them. Probing
            // rejected variants again for debugging could execute a child on
            // stale output fields and lock them before the creator updates them.
            crate::tracing::diag!(DEBUG, target: "salsa::variants",
                query = C::DEBUG_NAME,
                key = id.as_bits(),
                variants = kept.entries.len() as u64,
                "no kept result is reusable"
            );
        }
        let mut taken = kept.entries.swap_remove(found?);
        let (read, boxed) = taken.held.take()?;
        let boxed = match boxed.try_into_box(zalsa) {
            Ok(boxed) => boxed,
            Err(boxed) => {
                taken.held = Some((read, boxed));
                kept.entries.push(taken);
                return None;
            }
        };
        drop(kept);
        let mut saved = taken.saved;
        this.touched.touch();
        let mut memo = *boxed;
        if !C::PERSIST {
            // This value was never fingerprinted for held tracked IDs. Do not
            // let a subsequent scalar fetch observe it through the hot path.
            memo.value = None;
        }
        adopt_read(&mut memo.header, &read, zalsa, searched, &mut saved);
        {
            let mut given_back = this
                .layers
                .cold
                .given_back
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(saved) = saved {
                given_back.insert(id.erase(), (read, saved));
            } else {
                given_back.remove(&id.erase());
            }
        }
        let current = zalsa.current_revision();
        memo.header.revisions.changed_at = current;
        memo.header.stamp_owned(current);
        // Dated as the value before it when it is that value, as a computed result is.
        if let Some(old) = opt_old_memo
            // Decoded to be compared, as a run's value is compared with them: a restored memo nothing has read is still bytes.
            && let (Some(before), Some(value)) = (old.value(zalsa), memo.value(zalsa))
            && C::values_equal(before, value)
            && memo.header.revisions.durability >= old.memo().header.revisions.durability
        {
            memo.header.revisions.changed_at = old.memo().header.revisions.changed_at;
        }
        crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, key = id.as_bits(), "a kept result is given back: everything it read holds what it held");
        let unlost = claim.unlost()?;
        Some(claim.publish_and_keep(unlost, bound, memo))
    }
}

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    /// Executes the query function for the given `active_query`. Creates and stores
    /// a new memo with the result, backdated if possible. Once this completes,
    /// the query will have been popped off the active query stack.
    ///
    /// # Parameters
    ///
    /// * `db`, the database.
    /// * `active_query`, the active stack frame for the query to execute.
    /// * `opt_old_memo`, the older memo, if any existed. Used for backdating.
    ///
    /// # Returns
    /// The newly computed memo or `None` if this query is part of a larger cycle
    /// and `execute` blocked on a cycle head running on another thread. In this case,
    /// the memo is potentially outdated and needs to be refetched.
    #[inline(never)]
    pub(super) fn execute(
        self,
        db: &'db C::DbView,
        mut claim: Claim<'db, C>,
        opt_old_memo: Option<Previous<'db, C>>,
    ) -> Result<&'db Memo<C>, Stopped> {
        let this = self.ingredient();
        let function_key = claim.guard().database_key_index();
        let database_key_index = function_key.erase();
        let zalsa = self.zalsa();
        #[cfg(feature = "persistence")]
        crate::keyed::said_if_describing(C::DEBUG_NAME);

        // A query that was cancelled is not started. Its claim is dropped, and whoever waits for it claims it.
        if let Some(cancelled) = zalsa.cancellation(&claim.guard().zalsa_local()) {
            return Err(claim
                .guard()
                .zalsa_local()
                .refused(Failed::cancelled(cancelled)));
        }

        // A kept result whose dependencies all hold what they held is the answer, and is not computed again.
        #[cfg(feature = "persistence")]
        {
            if let Some(memo) =
                IngredientImpl::matching_variant::<true>(self, db, &claim, opt_old_memo)
            {
                return Ok(memo);
            }
            // Looking for one verifies what it read, which may have waited: the run below speaks only for itself.
            if claim.unlost().is_none() {
                return Err(Stopped::new());
            }
        }

        crate::tracing::info!(
            "{:?}: executing query (depth {})",
            database_key_index.named(zalsa),
            claim.guard().zalsa_local().query_depth()
        );
        if C::PERSIST {
            crate::statistics::note_persisted_execution();
        }
        crate::statistics::note_execution(database_key_index.ingredient_index());

        zalsa.event(|| {
            Event::new(EventKind::WillExecute {
                database_key: database_key_index,
            })
        });

        let (new_value, mut completed_query, unlost, ending) =
            <C::Cycle as super::cycle_strategy::sealed::Dispatch<C>>::run(
                self,
                db,
                opt_old_memo,
                &mut claim,
            )?;

        // A struct a flip is why this run did not make is held and not deleted.
        #[cfg(feature = "persistence")]
        this.delete_of_stale(
            zalsa,
            function_key.slot().erase(),
            &mut completed_query.stale_tracked_structs,
        );

        if let Some(previous) = opt_old_memo {
            // If the new value is equal to the old one, then it didn't
            // really change, even if some of its inputs have. So we can
            // "backdate" its `changed_at` revision to be the same as the
            // old value.
            this.backdate_if_appropriate(
                zalsa,
                previous,
                database_key_index,
                &mut completed_query.revisions,
                &new_value,
            );

            // Diff the new outputs with the old, to discard any no-longer-emitted
            // outputs and update the tracked struct IDs for seeding the next revision.
            previous
                .memo()
                .header
                .diff_outputs(zalsa, database_key_index, &completed_query);
        }

        #[cfg(not(feature = "persistence"))]
        completed_query
            .revisions
            .discard_edges_if_never_change(zalsa.reading());

        let new_memo = Memo::new(
            Some(new_value),
            zalsa.current_revision(),
            completed_query.into_revisions(),
            claim.guard().zalsa_local().publishing(zalsa),
        );
        Ok(ending.publish(claim, unlost, self, new_memo))
    }

    /// Runs a query that cannot recover from a cycle: once, on the stack of the queries.
    pub(super) fn execute_once(
        self,
        db: &'db C::DbView,
        opt_old_memo: Option<Previous<'db, C>>,
        claim: &mut Claim<'db, C>,
    ) -> RunResult<'db, C, Alone> {
        let function_key = claim.guard().database_key_index();
        let zalsa = self.zalsa();
        let zalsa_local = claim.guard().zalsa_local();
        let active_query = zalsa_local.push_query(function_key);
        #[cfg(feature = "persistence")]
        self.ingredient()
            .seed_held(zalsa, function_key.slot().erase(), &active_query);
        let (new_value, active_query) = IngredientImpl::<C>::execute_query(
            db,
            zalsa,
            zalsa_local,
            claim.slot(),
            active_query,
            opt_old_memo.map(|previous| &previous.memo().header),
        );

        // A read gave no value: what was computed without it is nobody's, and the frame is dropped unpublished. The mark is for a
        // body that went on all the same.
        let (new_value, unlost) = Unlost::after_run(new_value, zalsa_local)?;

        // What it read says whether what it made is final or a cycle's.
        let ended = if active_query.has_cycle_heads() {
            Alone::Unfinished(Unfinished::of_cycle())
        } else {
            Alone::Final
        };

        // Ordinary queries don't need a cycle iteration stamp. Keeping the default avoids
        // allocating `QueryRevisionsExtra` after a revision-preserving cancellation.
        Ok((
            new_value,
            active_query.pop(IterationStamp::default(), zalsa.reading().pools()),
            unlost,
            ended,
        ))
    }

    pub(super) fn execute_maybe_iterate<R: super::Recovery<C>>(
        self,
        db: &'db C::DbView,
        opt_old_memo: Option<Previous<'db, C>>,
        claim: &mut Claim<'db, C>,
    ) -> RunResult<'db, C, Ended<'db, C::DbView>> {
        let _cancellation_guard =
            DisableLocalCancellationGuard::new(claim.guard().zalsa_local().local());
        claim.guard_mut().give_up_when_done();

        let function_key = claim.guard().database_key_index();
        let database_key_index = function_key.erase();
        let zalsa = self.zalsa();

        let id = function_key.slot();
        // The struct the query is of is live while it runs: the slot it holds is the proof that makes the key a tag.
        let tag = claim.tag();
        let zalsa_local = claim.guard().zalsa_local();
        // What this iteration makes and does not settle is its own, in no slot: it is lent to what runs under it.
        let round = crate::round::Round::of(function_key, zalsa_local.round());

        // Our provisional value from the previous iteration, when doing fixpoint iteration.
        // This is different from `opt_old_memo` which might be from a different revision.
        let mut last_provisional_memo_opt: Option<&Memo<C>> = None;

        let mut last_stale_tracked_ids: Vec<(Identity, Id)> = Vec::new();
        let current_revision = zalsa.current_revision();
        let cancellation_count = zalsa.runtime().cancellation_count();
        let mut opt_old_memo = opt_old_memo;
        let mut iteration = IterationStamp::initial(cancellation_count);

        // An ordinary query doesn't memoize a cancelled execution. Match that behavior for
        // fixpoint queries: a memo from an abandoned cancellation epoch in this revision doesn't
        // seed the retry, while a memo from an older revision remains useful for backdating and
        // output bookkeeping. Cancellation counts are only comparable within a revision.
        if let Some(old_memo) = opt_old_memo.map(Previous::memo)
            && old_memo.header.verified_at.load() == current_revision
        {
            match old_memo.header.previous_iteration(
                function_key,
                cancellation_count,
                old_memo.holds_value(),
                claim.guard().zalsa_local().attempt(),
                zalsa,
                zalsa_local.round(),
            ) {
                Some(previous_iteration) => {
                    if previous_iteration.reuse_as_provisional {
                        last_provisional_memo_opt = Some(old_memo);
                    }

                    iteration = previous_iteration.iteration;
                }
                None => opt_old_memo = None,
            }
        }

        let outcome = loop {
            let active_query = claim.guard().zalsa_local().push_query(function_key);

            // Tracked struct ids that existed in the previous revision
            // but weren't recreated in the last iteration. It's important that we seed the next
            // query with these ids because the query might re-create them as part of the next iteration.
            // This is not only important to ensure that the re-created tracked structs have the same ids,
            // it's also important to ensure that these tracked structs get removed
            // if they aren't recreated when reaching the final iteration.
            active_query.seed_tracked_struct_ids(&last_stale_tracked_ids);

            let (new_value, active_query) = IngredientImpl::<C>::execute_query(
                db,
                zalsa,
                zalsa_local.under(&round),
                claim.slot(),
                active_query,
                last_provisional_memo_opt
                    .or(opt_old_memo.map(Previous::memo))
                    .map(|memo| &memo.header),
            );

            // A read of the body gave no value.
            let (mut new_value, unlost) =
                match Unlost::after_run(new_value, claim.guard().zalsa_local()) {
                    Ok(handed_in) => handed_in,
                    Err(stopped) => break Err(stopped),
                };

            // Even queries that support cycle recovery usually finish their first iteration
            // without any cycle heads. Pop directly in this common case to avoid copying
            // `CompletedQuery` into and out of the enum returned by `try_complete_query`.
            // Later iterations must advance the stamp even if no cycle heads remain.
            if iteration.is_initial_iteration() && !active_query.has_cycle_heads() {
                break Ok((
                    new_value,
                    active_query.pop(IterationStamp::default(), zalsa.reading().pools()),
                    unlost,
                    Finish::Final,
                ));
            }

            let (mut active_query, cycle_heads, outer_cycle, cycle_iteration) =
                match try_complete_query(zalsa, &round, active_query, claim.guard_mut(), iteration)
                {
                    QueryExecutionOutcome::Completed(completed_query) => {
                        break Ok((new_value, completed_query, unlost, Finish::Final));
                    }
                    QueryExecutionOutcome::Participant {
                        active_query,
                        cycle_heads,
                    } => {
                        // For FallbackImmediate, use the fallback value instead of the computed value
                        // for all cycle participants. This ensures that the results don't depend on the query call order, see
                        // https://github.com/salsa-rs/salsa/pull/798#issuecomment-2812855285.
                        if R::IMMEDIATE {
                            new_value = run_callback(
                                db,
                                zalsa,
                                zalsa_local.under(&round),
                                function_key.erase(),
                                |query| {
                                    R::initial(query, id.erase(), None, C::id_to_input(zalsa, tag))
                                },
                            );
                            if claim.guard().zalsa_local().take_stopped() {
                                break Err(Stopped::new());
                            }
                        }

                        let completed_query = complete_cycle_participant(
                            &round,
                            active_query,
                            claim.guard_mut(),
                            cycle_heads,
                            iteration,
                        );

                        break Ok((
                            new_value,
                            completed_query,
                            unlost,
                            Finish::Unfinished(Unfinished::of_cycle()),
                        ));
                    }
                    QueryExecutionOutcome::CycleHead {
                        active_query,
                        cycle_heads,
                        outer_cycle,
                        cycle_iteration,
                    } => (active_query, cycle_heads, outer_cycle, cycle_iteration),
                };

            // Get the last provisional value for this query so that we can compare it with the new value
            // to test if the cycle converged.
            let last_provisional_memo = last_provisional_memo_opt.unwrap_or_else(|| {
                // This is our first time around the loop; a provisional value must have been
                // inserted into the memo table when the cycle was hit, so let's pull our
                // initial provisional value from there.
                let memo = round.newest::<C>(tag).unwrap_or_else(|| {
                    unreachable!(
                        "{database_key_index:#?} is a cycle head, \
                                        but no provisional memo found"
                    )
                });

                debug_assert!(memo.header.may_be_provisional());
                memo
            });

            let last_provisional_value = last_provisional_memo.value(zalsa);

            let last_provisional_value = last_provisional_value.expect(
                "`fetch_cold_cycle` should have inserted a provisional memo with Cycle::initial",
            );
            tracing::debug!(
                "{database_key_index:?}: execute: \
                I am a cycle head, comparing last provisional value with new value",
                database_key_index = database_key_index.named(zalsa)
            );

            // For FallbackImmediate, the value always converges immediately (we use the
            // fallback directly). We still iterate if metadata hasn't converged.
            // For Fixpoint, ask the recovery function what value to use and check convergence.
            let value_converged = if R::IMMEDIATE {
                // Use the fallback value instead of the computed value.
                new_value = run_callback(
                    db,
                    zalsa,
                    zalsa_local.under(&round),
                    function_key.erase(),
                    |query| R::initial(query, id.erase(), None, C::id_to_input(zalsa, tag)),
                );
                true
            } else {
                let cycle = Cycle {
                    head_ids: cycle_heads.ids(),
                    id: id.erase(),
                    iteration: cycle_iteration.iteration_as_u32(),
                };

                // Passing the previous result to recovery is an implicit read. Record it
                // here to preserve dependency order relative to body and recovery reads.
                active_query.report_previous_result_read(&last_provisional_memo.header.revisions);

                // We are in a cycle that hasn't converged; ask the user's
                // cycle-recovery function what to do (it may return the same value or a different one):
                new_value = run_callback(
                    db,
                    zalsa,
                    zalsa_local.under(&round),
                    function_key.erase(),
                    |query| {
                        R::recover(
                            query,
                            &cycle,
                            last_provisional_value,
                            new_value,
                            C::id_to_input(zalsa, tag),
                        )
                    },
                );

                C::values_equal(&new_value, last_provisional_value)
            };

            // A read of the callback gave no value.
            if claim.guard().zalsa_local().take_stopped() {
                break Err(Stopped::new());
            }

            let new_cycle_heads = active_query.take_cycle_heads();
            assert_no_new_cycle_heads(&cycle_heads, new_cycle_heads, function_key);

            let (mut completed_query, turn) = try_complete_cycle_head(
                &round,
                active_query,
                claim.guard_mut(),
                cycle_heads,
                &last_provisional_memo.header.revisions,
                outer_cycle,
                iteration,
                cycle_iteration,
                value_converged,
            );
            // It iterates again, from the stamp it says, or it is done.
            match turn {
                Turn::Again(new_iteration) => iteration = new_iteration,
                Turn::Converged(agreed) => {
                    break Ok((new_value, completed_query, unlost, Finish::Agreed(agreed)));
                }
                Turn::Nested => {
                    break Ok((
                        new_value,
                        completed_query,
                        unlost,
                        Finish::Unfinished(Unfinished::of_cycle()),
                    ));
                }
            }

            last_stale_tracked_ids = std::mem::take(&mut completed_query.stale_tracked_structs);
            let new_memo = claim.put(
                unlost,
                &round,
                Memo::new(
                    Some(new_value),
                    current_revision,
                    completed_query.into_revisions(),
                    claim.guard().zalsa_local().publishing(zalsa),
                ),
            );

            last_provisional_memo_opt = Some(new_memo);

            continue;
        };

        let (new_value, completed_query, unlost, finish) = outcome?;
        let converged = match finish {
            Finish::Final => Ended::Final,
            // What it made is the cycle's still: the round it ran under settles it.
            Finish::Unfinished(unfinished) => {
                round.hand_to_parent(zalsa);
                Ended::Unfinished(unfinished)
            }
            // The round goes with the proof: what the members are in is what settles them.
            Finish::Agreed(agreed) => Ended::Converged(Converged::of(round, agreed)),
        };

        tracing::debug!(
            "{database_key_index:?}: execute_maybe_iterate: result.revisions = {revisions:#?}",
            revisions = &*completed_query.revisions,
            database_key_index = database_key_index.named(zalsa)
        );

        Ok((new_value, completed_query, unlost, converged))
    }
}

impl<C> IngredientImpl<C>
where
    C: super::Inputs,
{
    #[inline]
    fn execute_query<'db, 'r>(
        db: &'db C::DbView,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: Local<'r, C::DbView>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        active_query: ActiveQueryGuard<'db, C::DbView>,
        opt_old_header: Option<&MemoHeader<C::DbView>>,
    ) -> (Result<C::Output, Stopped>, ActiveQueryGuard<'db, C::DbView>) {
        if let Some(old_header) = opt_old_header {
            old_header.seed_active_query(zalsa, &active_query);
        }

        // Which owners the payload belongs to, resolved inside the query frame.
        #[cfg(feature = "persistence")]
        if let Some(ownership) =
            crate::ownership::resolve_ownership(db, zalsa, active_query.database_key_index.erase())
        {
            active_query.set_ownership(ownership);
        }

        // Query was not previously executed, or value is potentially
        // stale, or value is absent. Let's execute!
        Self::execute_timed(
            db,
            zalsa,
            zalsa_local,
            slot,
            active_query,
            opt_old_header.is_some(),
        )
    }

    #[inline]
    fn execute_timed<'db, 'r>(
        db: &'db C::DbView,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: Local<'r, C::DbView>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        active_query: ActiveQueryGuard<'db, C::DbView>,
        again: bool,
    ) -> (Result<C::Output, Stopped>, ActiveQueryGuard<'db, C::DbView>) {
        if crate::tracing::diag_enabled!(INFO, target: "salsa::execution") {
            return Self::execute_and_say_time(db, zalsa, zalsa_local, slot, active_query, again);
        }
        let new_value = C::execute(Run::new(
            db,
            zalsa,
            zalsa_local,
            active_query.database_key_index.erase(),
            slot.guard(),
        ));
        (new_value, active_query)
    }

    /// Runs the query and says how long it took, out of line: a subscriber that wants the
    /// timings is rare, and the timing and the saying would otherwise grow every `execute`.
    #[cold]
    #[inline(never)]
    fn execute_and_say_time<'db, 'r>(
        db: &'db C::DbView,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: Local<'r, C::DbView>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        active_query: ActiveQueryGuard<'db, C::DbView>,
        again: bool,
    ) -> (Result<C::Output, Stopped>, ActiveQueryGuard<'db, C::DbView>) {
        let run = TimedRun::begin();
        let new_value = C::execute(Run::new(
            db,
            zalsa,
            zalsa_local,
            active_query.database_key_index.erase(),
            slot.guard(),
        ));
        run.say(
            zalsa,
            &zalsa_local,
            C::DEBUG_NAME,
            active_query.database_key_index.erase(),
            again,
        );

        (new_value, active_query)
    }
}

/// A query that is being timed: what the thread's running totals were when it started, which it sets
/// to its own so that the queries it starts add to them, and the times at which it started.
///
/// Taking the time and saying it do not depend on the query, so they are not compiled for each
/// one: the query is run between [`TimedRun::begin`] and [`TimedRun::say`], and only that is its own.
struct TimedRun {
    outer: u64,
    outer_run: u64,
    outer_cpu: u64,
    cpu_started: u64,
    started: std::time::Instant,
}

impl TimedRun {
    #[cold]
    #[inline(never)]
    fn begin() -> Self {
        // What this query took on its own: the time it ran less the time of the queries it
        // started, which are told to it through the thread's running total.
        let outer = CHILDREN_NANOS.with(|children| children.replace(0));
        let outer_run = CHILDREN_RUN.with(|run| run.replace(0));
        let outer_cpu = CHILDREN_CPU_NANOS.with(|children| children.replace(0));
        Self {
            outer,
            outer_run,
            outer_cpu,
            cpu_started: thread_cpu_nanos(),
            started: std::time::Instant::now(),
        }
    }

    /// Says how long the query took, and what it did.
    #[cold]
    #[inline(never)]
    fn say<Db: Database>(
        self,
        zalsa: &Zalsa<Db>,
        zalsa_local: &crate::zalsa_local::ZalsaLocal,
        ingredient: &'static str,
        key: DatabaseKeyIndex,
        again: bool,
    ) {
        let Self {
            outer,
            outer_run,
            outer_cpu,
            cpu_started,
            started,
        } = self;
        let total = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let children =
            CHILDREN_NANOS.with(|children| children.replace(outer.saturating_add(total)));
        // The same in the time the thread was running: not what it waited for (another thread's query, a lock) or was
        // kept from running for, which is in the time above and is not what running the query again would cost.
        let cpu_total = thread_cpu_nanos().saturating_sub(cpu_started);
        let cpu_children = CHILDREN_CPU_NANOS
            .with(|children| children.replace(outer_cpu.saturating_add(cpu_total)));
        // How many queries this one started that ran, and (for the one that started it) that this one ran too.
        let run = CHILDREN_RUN.with(|run| run.replace(outer_run.saturating_add(1)));
        // How many distinct dependencies and outputs it has, as far as it got: what it will be saved with.
        let edges = zalsa_local
            .try_with_query_stack(|stack| stack.last().map_or(0, |query| query.edge_count()))
            .unwrap_or(0);
        // Which query asked for this one: the one below it on the stack, or none, when what asked is not a query (the host, or a verification running it again).
        let asked_by = zalsa_local
            .try_with_query_stack(|stack| {
                stack.iter().rev().nth(1).map(|query| {
                    zalsa
                        .ingredient_at(query.database_key_index.ingredient_index().erase())
                        .debug_name()
                })
            })
            .flatten()
            .unwrap_or("none");
        crate::tracing::diag!(INFO, target: "salsa::execution",
            asked_by,
            ingredient,
            nanos = total.saturating_sub(children),
            cpu_nanos = cpu_total.saturating_sub(cpu_children),
            children_nanos = children,
            children_run = run,
            edges = edges as u64,
            again = u64::from(again),
            key = key.key_index().as_bits(),
            revision = ?zalsa.current_revision(),
            "a query executed"
        );
    }
}

crate::sync::thread_local! {
    /// The time the queries started by the one now running have taken, in nanoseconds.
    static CHILDREN_NANOS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The time the thread was running for the queries started by the one now running, in nanoseconds.
    static CHILDREN_CPU_NANOS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How many queries started by the one now running have run.
    static CHILDREN_RUN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The time this thread has been running, in nanoseconds: 0 where it cannot be read.
#[cfg(all(unix, feature = "persistence"))]
fn thread_cpu_nanos() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a `timespec` that `clock_gettime` writes.
    let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    if read != 0 {
        return 0;
    }
    u64::try_from(time.tv_sec)
        .unwrap_or(0)
        .saturating_mul(1_000_000_000)
        .saturating_add(u64::try_from(time.tv_nsec).unwrap_or(0))
}

#[cfg(not(all(unix, feature = "persistence")))]
fn thread_cpu_nanos() -> u64 {
    0
}

/// That a cycle's iteration changed nothing in its last round: its values may be published as final, the head's and with it
/// every member's. Only the outermost head's completion says so, and it holds the round, which is what the members are in.
pub struct Converged<'db, Db: Database> {
    round: crate::round::Round<'db, Db>,
}

impl<'db, Db: Database> Converged<'db, Db> {
    /// The round of the head that agreed that its cycle converged.
    pub(super) fn of(round: crate::round::Round<'db, Db>, _agreed: Agreed) -> Self {
        Self { round }
    }

    pub(super) fn into_round(self) -> crate::round::Round<'db, Db> {
        self.round
    }
}

/// What the completion of the outermost head says when its cycle did not change in the last round: made there alone, and exchanged for
/// a [`Converged`] with the round that it iterated.
pub(crate) struct Agreed(());

/// What a run that may head a cycle came to, before it is said as what publishing takes: the head that converged still has its round.
enum Finish {
    Final,
    Unfinished(Unfinished),
    Agreed(Agreed),
}

/// What a turn of a cycle head's iteration comes to.
enum Turn {
    /// It goes round again, from this stamp.
    Again(IterationStamp),
    /// It is done, and the cycle with it.
    Converged(Agreed),
    /// It is done for now: an outer head drives its cycle.
    Nested,
}

/// What a run of a query comes to: its value and what it read, with the proof that publishing takes; or nothing to publish.
pub(crate) type RunResult<'db, C, E> = Result<
    (
        <C as crate::function::Configuration>::Output,
        CompletedQuery<'db, <C as crate::function::Configuration>::DbView>,
        Unlost,
        E,
    ),
    Stopped,
>;

struct PreviousIteration {
    iteration: IterationStamp,
    reuse_as_provisional: bool,
}

enum QueryExecutionOutcome<'db, Db: crate::Database> {
    Completed(CompletedQuery<'db, Db>),
    Participant {
        active_query: ActiveQueryGuard<'db, Db>,
        cycle_heads: CycleHeads,
    },
    CycleHead {
        active_query: ActiveQueryGuard<'db, Db>,
        cycle_heads: CycleHeads,
        outer_cycle: Option<crate::cycle::FunctionKey>,
        cycle_iteration: IterationStamp,
    },
}

impl<Db: crate::Database> MemoHeader<Db> {
    /// Whether a memo of a cycle that is not final may still be gone on from: this attempt made it, or the attempt that made it
    /// came to an end, which the final head it left says. A run that did not reach a member of its cycle in the last round leaves
    /// such a memo, and what starts the cycle anew is offered its value. What a failed attempt left has no such head.
    pub(super) fn counts_for<'r>(
        &self,
        zalsa: &Zalsa<Db>,
        round: Option<&'r crate::round::Round<'r, Db>>,
        attempt: crate::cycle::Attempt,
    ) -> bool {
        let reading = zalsa.reading();
        let made_by = self.revisions.attempt(reading);
        made_by == attempt
            || self.cycle_heads(reading).iter().any(|head| {
                let key = head.database_key_index;
                matches!(
                    zalsa
                        .ingredient_at(key.ingredient_index().erase())
                        .provisional_status(key.key_index(), round),
                    Some(ProvisionalStatus::Final { attempt, .. }) if attempt == made_by
                )
            })
    }

    fn previous_iteration<'r>(
        &self,
        database_key_index: crate::cycle::FunctionKey,
        cancellation_count: u8,
        has_value: bool,
        attempt: crate::cycle::Attempt,
        zalsa: &Zalsa<Db>,
        round: Option<&'r crate::round::Round<'r, Db>>,
    ) -> Option<PreviousIteration> {
        let reading = zalsa.reading();
        if self.revisions.iteration(reading).cancellation_count() != cancellation_count {
            return None;
        }

        // A thread that waits for a claim of a query that panics is told. That does not reach a thread that fetches the result of a
        // panicking cycle head **after** its claims were released. That is what is done here.
        // We could consider re-executing the entire cycle but:
        // a) It's tricky to ensure that all queries participating in the cycle will re-execute
        //    (we can't rely on `iteration` being updated for nested cycles because the nested cycles may have completed successfully).
        // b) It's guaranteed that this query will panic again anyway.
        // That's why we simply propagate the panic here. It simplifies our lives and it also avoids duplicate panic messages.
        // A memo that is final and holds no value had its value dropped (see `drop_regenerable_values`): it is
        // computed again, as a query with no memo is. Only a provisional one with no value is a poisoned memo.
        if !has_value {
            return None;
        }
        // What a failed attempt left unfinished is nobody's.
        if self.may_be_provisional() && !self.counts_for(zalsa, round, attempt) {
            return None;
        }

        Some(PreviousIteration {
            iteration: self.revisions.iteration(reading),
            // Only use the last provisional memo if it was a cycle head in the last iteration. This is to
            // force at least two executions.
            reuse_as_provisional: self.cycle_heads(reading).contains(&database_key_index),
        })
    }

    fn seed_active_query(&self, zalsa: &Zalsa<Db>, active_query: &ActiveQueryGuard<'_, Db>) {
        // If we already executed this query once, then use the tracked-struct ids from the
        // previous execution as the starting point for the new one.
        active_query.seed_tracked_struct_ids(self.revisions.tracked_struct_ids(zalsa.reading()));

        // Carry over outputs and revision metadata from a previous iteration so that
        // tracked structs owned by the query remain alive even if this iteration no
        // longer creates them. Inputs are recorded when the previous result is read.
        if self.may_be_provisional() && self.verified_at.load() == zalsa.current_revision() {
            active_query.seed_iteration(&self.revisions, zalsa.reading());
        }
    }
}

fn try_complete_query<'db, 'r, Db: Database>(
    zalsa: &'db Zalsa<Db>,
    round: &'r crate::round::Round<'r, Db>,
    mut active_query: ActiveQueryGuard<'db, Db>,
    claim_guard: &mut ClaimGuard<'db, Db>,
    iteration: IterationStamp,
) -> QueryExecutionOutcome<'db, Db> {
    let database_key_index = active_query.database_key_index;

    // Take the cycle heads to not-fight-rust's-borrow-checker.
    let mut cycle_heads = active_query.take_cycle_heads();

    // If there are no cycle heads, break out of the loop.
    if cycle_heads.is_empty() {
        // There's no cycle iteration state to preserve.
        let iteration = if iteration.is_initial_iteration() {
            IterationStamp::default()
        } else {
            iteration.increment_iteration().unwrap_or_else(|| {
                tracing::warn!(
                    "{database_key_index:?}: execute: too many cycle iterations",
                    database_key_index = database_key_index.named(zalsa)
                );
                panic!("{database_key_index:?}: execute: too many cycle iterations")
            })
        };

        return QueryExecutionOutcome::Completed(
            active_query.pop(iteration, zalsa.reading().pools()),
        );
    }

    let (max_iteration, depends_on_self) = collect_all_cycle_heads(
        zalsa,
        Some(round),
        &mut cycle_heads,
        database_key_index,
        iteration,
    );

    let outer_cycle = outer_cycle(&claim_guard.zalsa_local(), &cycle_heads, database_key_index);

    // Did the new result we got depend on our own provisional value, in a cycle?
    // If not, return because this query is not a cycle head.
    if !depends_on_self {
        let Some(_) = outer_cycle else {
            panic!(
                "cycle participant with non-empty cycle heads and that doesn't depend on itself must have an outer cycle responsible to finalize the query later (query: {database_key_index:?}, cycle heads: {cycle_heads:?})."
            );
        };

        return QueryExecutionOutcome::Participant {
            active_query,
            cycle_heads,
        };
    }

    // If this is the outermost cycle, use the maximum iteration count of all cycles.
    // This is important for when later iterations introduce new cycle heads (that then
    // become the outermost cycle). We want to ensure that the iteration count keeps increasing
    // for all queries or they won't be re-executed because `validate_same_iteration` would
    // pass when we go from 1 -> 0 and then increment by 1 to 1).
    let cycle_iteration = if outer_cycle.is_none() {
        max_iteration
    } else {
        // Otherwise keep the iteration count because outer cycles
        // already have a cycle head with this exact iteration count (and we don't allow
        // heads from different iterations).
        iteration
    };

    QueryExecutionOutcome::CycleHead {
        active_query,
        cycle_heads,
        outer_cycle,
        cycle_iteration,
    }
}

#[must_use]
struct DisableLocalCancellationGuard<'a> {
    zalsa_local: &'a ZalsaLocal,
    was_disabled: bool,
}

impl<'a> DisableLocalCancellationGuard<'a> {
    #[inline]
    fn new(zalsa_local: &'a ZalsaLocal) -> Self {
        Self {
            zalsa_local,
            was_disabled: zalsa_local.set_cancellation_disabled(true),
        }
    }
}

impl Drop for DisableLocalCancellationGuard<'_> {
    #[inline]
    fn drop(&mut self) {
        self.zalsa_local
            .set_cancellation_disabled(self.was_disabled);
    }
}

/// Returns the key of any potential outer cycle head or `None` if there is no outer cycle.
///
/// That is, any query that's currently blocked on the result computed by this query (claiming it results in a cycle).
fn outer_cycle(
    zalsa_local: &ZalsaLocal,
    cycle_heads: &CycleHeads,
    current_key: crate::cycle::FunctionKey,
) -> Option<crate::cycle::FunctionKey> {
    // First, look for the outer most cycle head on the same thread.
    // Using the outer most over the inner most should reduce the need
    // for transitive transfers.
    if let Some(same_thread) = zalsa_local.with_query_stack(|stack| {
        stack
            .iter()
            .find(|active_query| {
                active_query.database_key_index != current_key
                    && cycle_heads.contains(&active_query.database_key_index)
            })
            .map(|active_query| active_query.database_key_index)
    }) {
        return Some(same_thread);
    }

    // A head that is not on the stack of queries is one that a walk verifying memos is at.
    let claims = zalsa_local.claims();
    cycle_heads
        .iter_not_eq(current_key)
        .find(|head| claims.is_on_path(head.database_key_index))
        .map(|head| head.database_key_index)
}

/// Ensure that we resolve the latest cycle heads from any provisional value this query depended on during execution.
///
/// ```txt
/// E -> C -> D -> B -> A -> B (cycle)
///                     -- A completes, heads = [B]
/// E -> C -> D -> B -> C (cycle)
///                  -> D (cycle)
///                -- B completes, heads = [B, C, D]
/// E -> C -> D -> E (cycle)
///           -- D completes, heads = [E, B, C, D]
/// E -> C
///      -- C completes, heads = [E, B, C, D]
/// E -> X -> A
///      -- X completes, heads = [B]
/// ```
///
/// Note how `X` only depends on `A`. It doesn't know that it's part of the outer cycle `X`.
/// An old implementation resolved the cycle heads 1-level deep but that's not enough, because
/// `X` then completes with `[B, C, D]` as it's heads. But `B`, `C`, and `D` are no longer on the stack
/// when `X` completes (which is the real outermost cycle). That's why we need to resolve all cycle heads
/// recursively, so that `X` completes with `[B, C, D, E]
fn collect_all_cycle_heads<'r, Db: Database>(
    zalsa: &Zalsa<Db>,
    round: Option<&'r crate::round::Round<'r, Db>>,
    cycle_heads: &mut CycleHeads,
    database_key_index: crate::cycle::FunctionKey,
    iteration: IterationStamp,
) -> (IterationStamp, bool) {
    fn collect_recursive<'r, Db: Database>(
        zalsa: &Zalsa<Db>,
        round: Option<&'r crate::round::Round<'r, Db>>,
        current_head: crate::cycle::FunctionKey,
        me: crate::cycle::FunctionKey,
        query_heads: &CycleHeads,
        missing_heads: &mut FxIndexMap<crate::cycle::FunctionKey, IterationStamp>,
    ) -> (IterationStamp, bool) {
        if current_head == me {
            return (IterationStamp::default(), true);
        }

        let mut max_iteration = IterationStamp::default();
        let mut depends_on_self = false;

        let function = zalsa.ingredient_at_function(current_head.ingredient_index());

        let provisional_status = function
            .provisional_status(current_head.key_index(), round)
            .expect("cycle head memo must have been created during the execution");

        // A query should only ever depend on other heads that are provisional.
        // If this invariant is violated, it means that this query participates in a cycle,
        // but it wasn't executed in the last iteration of said cycle.
        assert!(provisional_status.is_provisional());

        for (head, known_head) in provisional_status.cycle_heads().left_join(query_heads) {
            let iteration = head.iteration.load();
            max_iteration = max_iteration.max(iteration);

            if known_head.is_some() {
                continue;
            }

            let key = head.database_key_index;
            match missing_heads.entry(key) {
                Entry::Occupied(entry) => {
                    assert_eq!(
                        *entry.get(),
                        iteration,
                        "different iterations for cycle head {key:?}"
                    );
                    continue;
                }
                Entry::Vacant(entry) => {
                    entry.insert(iteration);
                }
            }

            let (nested_max_iteration, nested_depends_on_self) =
                collect_recursive(zalsa, round, key, me, query_heads, missing_heads);

            max_iteration = max_iteration.max(nested_max_iteration);
            depends_on_self |= nested_depends_on_self;
        }

        (max_iteration, depends_on_self)
    }

    let mut missing_heads = FxIndexMap::default();
    let mut max_iteration = iteration;
    let mut depends_on_self = false;
    for head in &*cycle_heads {
        let (recursive_max_iteration, recursive_depends_on_self) = collect_recursive(
            zalsa,
            round,
            head.database_key_index,
            database_key_index,
            cycle_heads,
            &mut missing_heads,
        );

        max_iteration = max_iteration.max(recursive_max_iteration);
        depends_on_self |= recursive_depends_on_self;
    }

    cycle_heads.extend_missing(missing_heads);

    (max_iteration, depends_on_self)
}

// Called when completing the query of a cycle head participating
// in an outer cycle head (which doesn't depend on itself).
fn complete_cycle_participant<'db, 'r, Db: Database>(
    round: &'r crate::round::Round<'r, Db>,
    active_query: ActiveQueryGuard<'db, Db>,
    claim_guard: &mut ClaimGuard<'db, Db>,
    cycle_heads: CycleHeads,
    iteration: IterationStamp,
) -> CompletedQuery<'db, Db> {
    // For as long as this query participates in any cycle, its claim is kept for the head to give up. No other task claims it
    // meanwhile, so a cycle's claims stay with one task.
    claim_guard.keep_for_head();
    let zalsa = claim_guard.zalsa();

    let database_key_index = active_query.database_key_index;
    let iteration = iteration.increment_iteration().unwrap_or_else(|| {
        tracing::warn!(
            "{database_key_index:?}: execute: too many cycle iterations",
            database_key_index = database_key_index.named(zalsa)
        );
        panic!("{database_key_index:?}: execute: too many cycle iterations")
    });

    let mut completed_query = complete_cycle_query(zalsa, Some(round), active_query, iteration);

    completed_query
        .revisions
        .set_verified_final(false, std::sync::atomic::Ordering::Relaxed);
    completed_query
        .revisions
        .set_cycle_heads(cycle_heads, iteration);

    completed_query
}

/// Tries to complete the cycle head if it has converged.
///
#[allow(clippy::too_many_arguments)]
/// The completed query, and what the round came to.
fn try_complete_cycle_head<'db, 'r, Db: Database>(
    round: &'r crate::round::Round<'r, Db>,
    active_query: ActiveQueryGuard<'db, Db>,
    claim_guard: &mut ClaimGuard<'db, Db>,
    mut cycle_heads: CycleHeads,
    last_provisional_revisions: &QueryRevisions<Db>,
    outer_cycle: Option<crate::cycle::FunctionKey>,
    iteration: IterationStamp,
    max_iteration: IterationStamp,
    value_converged: bool,
) -> (CompletedQuery<'db, Db>, Turn) {
    let me = active_query.database_key_index;
    let zalsa = claim_guard.zalsa();

    let mut completed_query = complete_cycle_query(zalsa, Some(round), active_query, iteration);

    // It's important to force a re-execution of the cycle if `changed_at` or `durability` has changed
    // to ensure the reduced durability and changed propagates to all queries depending on this head.
    let metadata_converged = last_provisional_revisions.durability
        == completed_query.revisions.durability()
        && last_provisional_revisions.changed_at == completed_query.revisions.changed_at()
        && last_provisional_revisions.is_derived_untracked()
            == completed_query.revisions.is_derived_untracked();

    let this_converged = value_converged && metadata_converged;

    if let Some(outer_cycle) = outer_cycle {
        tracing::info!(
            "Detected nested cycle {me:?}, iterate it as part of the outer cycle {outer_cycle:?}"
        );

        completed_query
            .revisions
            .set_cycle_heads(cycle_heads, max_iteration);
        // Store whether this cycle has converged, so that the outer cycle can check it.
        completed_query
            .revisions
            .set_cycle_converged(this_converged);
        completed_query
            .revisions
            .set_verified_final(false, std::sync::atomic::Ordering::Relaxed);

        // Its claim is the outer head's to give up.
        claim_guard.keep_for_head();

        return (completed_query, Turn::Nested);
    }

    // This is the outermost cycle, drive the cycle forward:
    // ..test if all inner cycles have converged as well.
    let converged = this_converged
        && cycle_heads.iter_not_eq(me).all(|head| {
            let database_key_index = head.database_key_index;
            let function = zalsa.ingredient_at_function(database_key_index.ingredient_index());

            let converged = function
                .memo_in(database_key_index.key_index(), Some(round))
                .is_none_or(|memo| memo.header().cycle_converged(zalsa.reading()));

            if !converged {
                tracing::debug!(
                    "inner cycle {database_key_index:?} has not converged",
                    database_key_index = database_key_index.named(zalsa)
                );
            }

            converged
        });

    if converged {
        tracing::debug!(
            "{me:?}: execute: fixpoint iteration has a final value after {max_iteration:?} iterations",
            max_iteration = max_iteration.iteration()
        );

        let converged = Agreed(());

        // Set the nested cycles as verified. This is necessary because
        // `validate_provisional` doesn't follow cycle heads recursively (and the memos now depend on all cycle heads).
        for head in cycle_heads.iter_not_eq(me) {
            let function = zalsa.ingredient_at_function(head.database_key_index.ingredient_index());
            if let Some(memo) = function.memo_in(head.database_key_index.key_index(), Some(round)) {
                memo.header().finalize_cycle_head(&converged);
            }
        }

        completed_query
            .revisions
            .set_verified_final(true, std::sync::atomic::Ordering::Relaxed);

        zalsa.event(|| {
            Event::new(EventKind::DidFinalizeCycle {
                database_key: me.erase(),
                iteration: max_iteration.iteration(),
            })
        });

        return (completed_query, Turn::Converged(converged));
    }

    // The fixpoint iteration hasn't converged. Iterate again...
    let iteration = max_iteration.increment_iteration().unwrap_or_else(|| {
        tracing::warn!("{me:?}: execute: too many cycle iterations");
        panic!("{me:?}: execute: too many cycle iterations")
    });

    zalsa.event(|| {
        Event::new(EventKind::WillIterateCycle {
            database_key: me.erase(),
            iteration: iteration.iteration(),
        })
    });

    tracing::info!(
        "{me:?}: execute: iterate again ({iteration:?})...",
        me = me.named(zalsa),
        iteration = iteration.iteration()
    );

    // Update the iteration count of nested cycles.
    for head in cycle_heads.iter_not_eq(me) {
        let function = zalsa.ingredient_at_function(head.database_key_index.ingredient_index());
        if let Some(memo) = function.memo_in(head.database_key_index.key_index(), Some(round)) {
            memo.header().set_cycle_iteration_count(
                head.database_key_index,
                iteration,
                zalsa.reading(),
            );
        }
    }

    debug_assert!(completed_query.revisions.cycle_heads().is_empty());

    cycle_heads.update_iteration_count_mut(me, iteration);
    completed_query
        .revisions
        .set_cycle_heads(cycle_heads, iteration);
    completed_query
        .revisions
        .set_verified_final(false, std::sync::atomic::Ordering::Relaxed);

    (completed_query, Turn::Again(iteration))
}

fn assert_no_new_cycle_heads(
    cycle_heads: &CycleHeads,
    new_cycle_heads: CycleHeads,
    me: crate::cycle::FunctionKey,
) {
    if let Some(head) = new_cycle_heads.difference(cycle_heads).next() {
        panic!(
            "Cycle recovery function for {me:?} introduced a cycle, depending on {:?}. This is not allowed.",
            head.database_key_index
        );
    }
}

thread_local! {
    /// Pool the `seen` and `flattened` sets for reuse on the same thread.
    ///
    /// Benchmarks showed that repeatedly allocating and regrowing those sets is expensive.
    static FLATTEN_MAPS: std::cell::Cell<Option<(FxIndexSet<QueryEdge>, FxHashSet<DatabaseKeyIndex>)>> = const { std::cell::Cell::new(None) };
}

pub(super) fn complete_cycle_query<'db, 'r, Db: Database>(
    zalsa: &'db Zalsa<Db>,
    round: Option<&'r crate::round::Round<'r, Db>>,
    active_query: ActiveQueryGuard<'db, Db>,
    iteration: IterationStamp,
) -> CompletedQuery<'db, Db> {
    let (mut flattened, mut seen) = FLATTEN_MAPS.take().unwrap_or_default();

    debug_assert!(flattened.is_empty());
    debug_assert!(seen.is_empty());

    let detached_query = active_query.detach();
    flattened.reserve(detached_query.input_outputs().len());
    flatten_cycle_dependencies(
        zalsa,
        round,
        detached_query.input_outputs(),
        &mut flattened,
        &mut seen,
    );

    seen.clear();
    let lanes = detached_query.lanes();
    let completion = detached_query.pop_completion(iteration, true);
    let completed_query = completion.finish(
        &mut flattened,
        (&zalsa.store.pools, &mut lanes.borrow_mut()),
    );
    #[cfg(feature = "accumulator")]
    assert!(
        completed_query
            .revisions
            .accumulated_inputs()
            .load()
            .is_empty(),
        "Fixpoint iteration doesn't support accumulated values because it doesn't preserve the original query dependency tree."
    );
    FLATTEN_MAPS.set(Some((flattened, seen)));
    completed_query
}

/// Flattens the dependencies of `head` so that `head`'s origin only depends on finalized queries,
/// or salsa structs (input, tracked, interned).
fn flatten_cycle_dependencies<'r, Db: Database>(
    zalsa: &Zalsa<Db>,
    round: Option<&'r crate::round::Round<'r, Db>>,
    direct_input_outputs: &[QueryEdge],
    flattened: &mut FxIndexSet<QueryEdge>,
    seen: &mut FxHashSet<DatabaseKeyIndex>,
) {
    // Don't insert the key of `head` here. This is important to ensure that we copy over the
    // dependencies from this memo in the previous iteration.
    // e.g. if we have `a2 -> b2 -> a1`, we need to copy over `a`'s dependencies from iteration 1.
    for edge in direct_input_outputs.iter().copied() {
        match edge.kind() {
            QueryEdgeKind::Input => {
                let input = edge.key();
                let ingredient = zalsa.ingredient_at(input.ingredient_index());
                let flattened = ingredient.flatten_cycle_head_dependencies(
                    round,
                    input.key_index(),
                    flattened,
                    seen,
                );
                debug_assert!(
                    flattened,
                    "an edge to {ingredient:?} that nothing can depend on"
                );
            }

            QueryEdgeKind::Output => {
                // Unlike `ingredient.collect_flattened_cycle_inputs`, carry over outputs
                // created by the query head because those are owned by this query.
                flattened.insert(edge);
            }
        }
    }
}

#[cfg(all(test, feature = "persistence", not(shuttle)))]
mod variant_search_tests {
    use super::VariantSearch;
    use crate::function::delete::SharedBox;

    /// What a queue of strings gives back as it frees them: nothing.
    impl crate::function::delete::Retire for String {
        type Pools = ();
    }

    #[test]
    fn validation_unwinding_returns_published_memos_without_freeing_them() {
        let zalsa = crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
            crate::event::TraceEvents,
            crate::NoSpill,
        );
        let owner = SharedBox::published(Box::new(String::from("published value")), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The retained map keeps this allocation alive until after the last read below.
        let reader = unsafe { pointer.as_ref() };
        let id = crate::Id::clamped(0);
        let variants = std::sync::Mutex::new(crate::hash::FxHashMap::default());
        variants.lock().unwrap().insert(
            id,
            vec![crate::variants::Kept {
                held:
                    Some(
                        (
                            crate::variants::Read::<
                                crate::DatabaseImpl<crate::storage_layout::Empty>,
                            >::default(),
                            owner,
                        ),
                    ),
                saved: None,
                idle_since: None,
                used: true,
            }],
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let search = VariantSearch::new(&variants, id).unwrap();
            assert_eq!(search.entries.len(), 1);
            assert!(!variants.lock().unwrap().contains_key(&id));
            panic!("dependency validation panicked");
        }));
        assert!(result.is_err());
        assert_eq!(reader, "published value");
        assert_eq!(variants.lock().unwrap()[&id].len(), 1);
        // Published memos free only through retirement, as an ingredient's drop retires them.
        let mut queue = crate::function::delete::DeletedEntries::default();
        for kept in variants.into_inner().unwrap().into_values().flatten() {
            if let Some((_, memo)) = kept.held {
                queue.push_owned(memo);
            }
        }
        assert_eq!(queue.clear(&mut ()), 1);
    }
}
