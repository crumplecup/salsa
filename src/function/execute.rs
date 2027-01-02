use crate::Database;
use crate::zalsa_local::Local;

use crate::active_query::CompletedQuery;
use crate::cycle::{CycleHeads, IterationStamp};
#[cfg(feature = "persistence")]
use crate::function::ClaimGuard;
#[cfg(feature = "persistence")]
use crate::function::Current;
use crate::function::anchored::Anchored;
use crate::function::claim::{Alone, Claim, Ended, Ending, Outer, Placed, Unfinished, Unlost};
#[cfg(feature = "persistence")]
use crate::function::claim::{Keyed, Tried};
use crate::function::memo::{Memo, MemoHeader, Previous, Valued};
use crate::function::{Fetched, IngredientImpl, Inputs, Old, Run};
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient_cache::Bound;
use crate::round::{Last, Start, Unsettled};
use crate::session::run_callback;
use crate::table::memo::TypedSlot;
use crate::tracked_struct::Identity;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{
    ActiveQueryGuard, Children, Fresh, QueryEdge, QueryEdgeKind, QueryRevisions, Running,
};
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
) -> Result<(), crate::wishing_tree::Full> {
    // The memo was taken out of its kept entry by value, so nothing reads its revisions: they are made again, and published after.
    let pools = &zalsa.store.pools;
    let empty = pools
        .publishing_once(|publishing| crate::zalsa_local::Building::empty().publish(publishing))?;
    let mut revisions = std::mem::replace(&mut header.revisions, empty).reopen(pools.reading());
    adopt_read_into(&mut revisions, read, zalsa, searched, saved)?;
    header.revisions = pools.publishing_once(|publishing| revisions.publish(publishing))?;
    Ok(())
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
) -> Result<(), crate::wishing_tree::Full> {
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
                let scalar_keys_are_live =
                    read.keys().all(|key| !zalsa.key_is_of_tracked_struct(key));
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
                revisions.set_reads_preserving_extra(reads.into_iter(), zalsa.reading())?;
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
                    revisions.set_reads_preserving_extra(reads.into_iter(), zalsa.reading())?;
                    revisions.set_contributors(Some(std::sync::Arc::from(edges)));
                } else {
                    // Live output owners still belong in native validation:
                    // their creator must refresh before any output is read.
                    revisions.set_reads_preserving_extra(
                        edges.into_iter().map(|edge| edge.key()),
                        zalsa.reading(),
                    )?;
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
        revisions.set_reads(reads.into_iter(), zalsa.reading())?;
    }
    Ok(())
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
struct Search<'a, 's, 'db, Db: crate::Database, T: crate::zalsa_local::Top<Db>> {
    zalsa: &'a Zalsa<Db>,
    db: &'a Db,
    claim: &'a mut ClaimGuard<'s, 'db, Db, crate::zalsa_local::Runs, T>,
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
fn search_kept<Db: Database, T: crate::zalsa_local::Top<Db>>(
    search: Search<'_, '_, '_, Db, T>,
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
    } = search;
    #[cfg(feature = "accumulator")]
    let mut accumulated_inputs = crate::accumulator::accumulated_map::InputAccumulatedValues::Empty;
    #[cfg(feature = "accumulator")]
    let mut matched_snapshot = None;
    let value_matches = |claim: &mut ClaimGuard<'_, '_, Db, crate::zalsa_local::Runs, T>,
                         &(key, held): &(DatabaseKeyIndex, u64)| {
        let ingredient = zalsa.ingredient_at(key.ingredient_index());
        let current = db
            .zalsa()
            .ingredient_at(key.ingredient_index())
            .fingerprint(db, claim.zalsa_local(), key.key_index());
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
                let outputs_match = |claim: &ClaimGuard<'_, '_, Db, crate::zalsa_local::Runs, T>| read.outputs.as_ref().is_none_or(|outputs| {
                    let matched = outputs.matches(claim);
                    if !matched {
                        crate::tracing::diag!(DEBUG, target: "salsa::variants", query = query_name, "a kept creator requires replay: its output guards no longer match");
                    }
                    matched
                });
                // Reject changed outputs before any child can read-lock their
                // fields in this revision and prevent the creator's fallback update.
                if !outputs_match(claim) {
                    return false;
                }
                #[cfg(feature = "accumulator")]
                if let Some(snapshot) = read
                    .contribution_snapshot
                    .as_ref()
                    .filter(|snapshot| snapshot.matches(db, claim.zalsa_local()))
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
                }).all(|dependency| value_matches(claim, dependency)) {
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
                        if owner
                            .accumulated_in(db, claim.zalsa_local(), key.key_index())
                            .is_err()
                        {
                            return false;
                        }
                    }
                }
                if !read.values().iter().all(|dependency| value_matches(claim, dependency)) {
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
                outputs_match(claim)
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
    pub(super) fn give_back_into_empty_slot<
        'db,
        W: crate::zalsa_local::Walks,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Walking<'_, '_, C::DbView, W, T>,
        id: Id<crate::table::column::Many>,
    ) {
        let this = bound.ingredient();
        if !this
            .layers
            .has_variants
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return;
        }
        // A walk that runs nothing gives nothing back: what it is given back from runs the query that the result is of.
        let Some(zalsa_local) = W::running(zalsa_local) else {
            return;
        };
        let Ok(at) = Keyed::find(bound, id.erase()) else {
            return;
        };
        if at.slot().get().is_some() {
            return;
        }
        let Some(Tried::Claimed(mut claim)) =
            at.try_claim(bound, zalsa_local, crate::function::sync::Reentrancy::Deny)
        else {
            return;
        };
        if claim.slot().get().is_none() {
            Self::matching_variant::<true, _>(bound, db, &mut claim, None);
        }
    }

    /// The kept result of `id` whose dependencies each hold what they held, put in the slot as current: its value is dated as the one before it when it is equal to it, as a
    /// result that was computed is.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(super) fn matching_variant<
        'db,
        const NEEDS_VALUE: bool,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        opt_old_memo: Option<Previous<'db, C>>,
    ) -> Option<Current<'db, C>> {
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
    fn find_matching_variant<'db, T: crate::zalsa_local::Top<C::DbView>>(
        bound: Bound<'db, Self, C::DbView>,
        db: &'db C::DbView,
        claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        opt_old_memo: Option<Previous<'db, C>>,
        needs_value: bool,
    ) -> Option<Current<'db, C>> {
        let (this, zalsa) = (bound.ingredient(), bound.zalsa());
        let id = claim.guard().database_key_index().slot();
        // Taken out while it is looked at: fetching what it read runs queries, which look at their own.
        let Some(mut kept) = VariantSearch::new(&this.variants, id.erase()) else {
            crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, key = id.as_bits(), "nothing is kept for this key, which is computed");
            return None;
        };
        this.decode_kept(id.erase(), &mut kept.entries, zalsa.reading());
        let pool = this.column.pool();
        let views: Vec<Option<KeptView<'_, C::DbView>>> = kept
            .entries
            .iter()
            .map(|result| {
                result.held.as_ref().and_then(|(read, memo)| {
                    let kept = memo.get(pool)?;
                    Some(KeptView {
                        read,
                        header: &kept.header,
                        holds_value: kept.holds_value(),
                        reclaimable: memo.is_owned(),
                        has_saved: result.saved.is_some(),
                    })
                })
            })
            .collect();
        let searched = search_kept(
            Search {
                zalsa,
                db,
                claim: claim.guard_mut(),
                query_name: C::DEBUG_NAME,
                id,
                persist: C::PERSIST,
                needs_value,
                old_has_outputs: opt_old_memo.is_some_and(|old| {
                    old.header()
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
        let boxed = match boxed.owned() {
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
            memo.residence = super::memo::Residence::Unkept;
        }
        // A pool with no slot for the revisions it is given again (`Full`) reuses nothing: the query runs.
        adopt_read(&mut memo.header, &read, zalsa, searched, &mut saved).ok()?;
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
            && memo.header.revisions.durability >= old.header().revisions.durability
        {
            memo.header.revisions.changed_at = old.header().revisions.changed_at;
        }
        crate::tracing::diag!(DEBUG, target: "salsa::variants", query = C::DEBUG_NAME, key = id.as_bits(), "a kept result is given back: everything it read holds what it held");
        let unlost = claim.unlost()?;
        // A pool with no slot for the memo (`Full`) reuses nothing: the query runs.
        claim.publish_and_keep(unlost, bound, memo).ok()
    }
}

/// What running the function of a query comes to: its value, or that it was stopped, and the frame it ran in, which is its to end.
type Executed<'r, C> = (
    Result<<C as super::Configuration>::Output, Stopped>,
    ActiveQueryGuard<
        'r,
        <C as super::Configuration>::DbView,
        Running,
        crate::function::StandingOf<'r, C>,
    >,
);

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
    pub(super) fn execute<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        db: &'db C::DbView,
        mut claim: Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        opt_old_memo: Option<Previous<'db, C>>,
    ) -> Result<Fetched<'db, C>, Stopped> {
        let this = self.ingredient();
        let function_key = claim.guard().database_key_index();
        let database_key_index = function_key.erase();
        let zalsa = self.zalsa();

        // A query that was cancelled is not started. Its claim is dropped, and whoever waits for it claims it.
        if let Some(cancelled) = zalsa.cancellation(claim.guard().state()) {
            return Err(claim
                .guard_mut()
                .zalsa_local()
                .refused(Failed::cancelled(cancelled)));
        }

        // A kept result whose dependencies all hold what they held is the answer, and is not computed again.
        #[cfg(feature = "persistence")]
        {
            if let Some(memo) =
                IngredientImpl::matching_variant::<true, _>(self, db, &mut claim, opt_old_memo)
            {
                return Ok(memo.into());
            }
            // Looking for one verifies what it read, which may have waited: the run below speaks only for itself.
            if claim.unlost().is_none() {
                return Err(Stopped::new());
            }
        }

        crate::tracing::info!(
            "{:?}: executing query (depth {})",
            database_key_index.named(zalsa),
            claim.guard().state().query_depth()
        );
        if C::PERSIST {
            claim
                .guard_mut()
                .zalsa_local()
                .statistics_mut()
                .note_persisted_execution();
        }
        claim
            .guard_mut()
            .zalsa_local()
            .statistics_mut()
            .note_execution(database_key_index.ingredient_index());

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
                claim.guard_mut().zalsa_local(),
                previous,
                database_key_index,
                &mut completed_query.revisions,
                &new_value,
            );

            // Diff the new outputs with the old, to discard any no-longer-emitted
            // outputs and update the tracked struct IDs for seeding the next revision.
            previous
                .header()
                .diff_outputs(zalsa, database_key_index, &completed_query);
        }

        #[cfg(not(feature = "persistence"))]
        completed_query
            .revisions
            .discard_edges_if_never_change(zalsa.reading());

        let new_memo = Valued::new(
            new_value,
            zalsa.current_revision(),
            completed_query.into_revisions(),
            claim.guard_mut().zalsa_local().publishing(zalsa),
        )
        .map_err(|full| claim.guard_mut().zalsa_local().exhausted(full))?;
        ending.publish(claim, unlost, self, new_memo)
    }

    /// Runs a query that cannot recover from a cycle: once, on the stack of the queries.
    pub(super) fn execute_once<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        db: &'db C::DbView,
        opt_old_memo: Option<Previous<'db, C>>,
        claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
    ) -> RunResult<'db, C, Alone<'db, C::DbView>>
    where
        C: super::Configuration<Role = crate::session::Member>,
    {
        let function_key = claim.guard().database_key_index();
        let zalsa = self.zalsa();
        // Where it is placed is established as it starts: its reads look for what is unsettled in the round it runs under.
        let placed = Placed::of(claim.guard().round());
        let (guard, at) = claim.split();
        let mut zalsa_local = guard.zalsa_local();
        let active_query = zalsa_local.push_query(function_key);
        #[cfg(feature = "persistence")]
        let active_query = {
            let mut active_query = active_query;
            self.ingredient()
                .seed_held(zalsa, function_key.slot().erase(), &mut active_query);
            active_query
        };
        let (new_value, mut active_query) = IngredientImpl::<C>::execute_query(
            db,
            zalsa,
            at.slot(),
            active_query,
            opt_old_memo.map(Previous::old),
        );

        // A read gave no value: what was computed without it is nobody's, and the frame is dropped unpublished. The mark is for a
        // body that went on all the same.
        let (new_value, unlost) = Unlost::after_run(new_value, active_query.local().beneath())?;

        // What it read says whether what it made is final or a cycle's.
        let ended = placed.alone(active_query.caught());

        // Ordinary queries don't need a cycle iteration stamp. Keeping the default avoids
        // allocating `QueryRevisionsExtra` after a revision-preserving cancellation.
        Ok((
            new_value,
            active_query.pop(IterationStamp::default(), zalsa.reading().pools())?,
            unlost,
            ended,
        ))
    }

    pub(super) fn execute_maybe_iterate<
        R: super::Recovery<C>,
        T: crate::zalsa_local::Top<C::DbView>,
    >(
        self,
        db: &'db C::DbView,
        opt_old_memo: Option<Previous<'db, C>>,
        claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
    ) -> RunResult<'db, C, Ended<'db, C::DbView>>
    where
        C: super::Configuration<Role = crate::session::Owns>,
    {
        let function_key = claim.guard().database_key_index();
        let database_key_index = function_key.erase();
        let zalsa = self.zalsa();

        let id = function_key.slot();
        // The struct the query is of is live while it runs: the slot it holds is the proof that makes the key a tag.
        let tag = claim.tag();
        let (guard, at) = claim.split();
        // Which claim of the handle this run is under: the round it makes says so, and a reader that finds the key claimed is told which.
        let taking = guard.taking();
        let outer = guard.round();
        // Where it is placed is established as it starts: a member of an outer cycle, or a head that one drives, hands what it made to
        // the round it runs under.
        let placed = Placed::of(outer);
        let mut cancelled = DisableLocalCancellationGuard::new(guard.zalsa_local());

        // Our provisional value from before the first iteration, which an iteration of a cycle left in a round that this one runs under.
        // This is different from `opt_old_memo` which might be from a different revision.
        let mut first_provisional: Option<Unsettled<'_, C>> = None;
        // What the iteration before made, which is ours: it is kept here between two laps, when nothing of the round is borrowed.
        let mut carried: Option<crate::function::Carried<C>> = None;

        let mut last_stale_tracked_ids: Vec<(Identity, Id)> = Vec::new();
        let current_revision = zalsa.current_revision();
        let cancellation_count = zalsa.runtime().cancellation_count();
        let mut opt_old_memo = opt_old_memo;
        let mut iteration = IterationStamp::initial(cancellation_count);

        // An ordinary query doesn't memoize a cancelled execution. Match that behavior for
        // fixpoint queries: a memo from an abandoned cancellation epoch in this revision doesn't
        // seed the retry, while a memo from an older revision remains useful for backdating and
        // output bookkeeping. Cancellation counts are only comparable within a revision.
        if let Some(previous) = opt_old_memo
            && let old_header = previous.header()
            && old_header.verified_at.load() == current_revision
        {
            match old_header.previous_iteration(
                function_key,
                cancellation_count,
                previous.holds_value(),
                zalsa,
            ) {
                Some(previous_iteration) => {
                    // Only what an iteration of a cycle left is reused as the last of one.
                    if previous_iteration.reuse_as_provisional
                        && let Some(unsettled) = previous.old().unsettled()
                    {
                        first_provisional = Some(unsettled);
                    }

                    iteration = previous_iteration.iteration;
                }
                None => opt_old_memo = None,
            }
        }

        // A head that the round it runs under drove in the lap before runs at the iteration that round is at, whatever it was at when it
        // ran last: the round says so, and nothing is written into the memos of what it drove.
        if let Some(driver) = outer.and_then(|round| round.driver_of(function_key))
            && driver.iteration().cancellation_count() == cancellation_count
        {
            iteration = driver.iteration();
        }

        // What this iteration makes and does not settle is its own, in no slot: it is lent to what runs under it.
        let mut round = crate::round::Round::of(
            crate::cycle::HeadKey::of::<C>(tag),
            taking,
            outer,
            iteration,
        );

        let outcome = loop {
            // The last of what the cycle was at, if it went round before: it is put in the round for the lap that reads it, and is the
            // round's for as long as the lap runs.
            let carried_entry = carried
                .take()
                .map(|carried| carried.put_in(&round).unsettled());
            // How the lap starts says what the body runs from and what the reads of it are given of the head as it is: the memo that the
            // lap carried in, which the head holds, or in the first lap what a round above left, and one of a lap of a round above that
            // names the head, by the rule that the reads ask.
            let start = match carried_entry {
                Some(held) => Start::Carried(held),
                None => Start::First {
                    reused: first_provisional.take(),
                    above: crate::function::memo::verified_head::<C>(&round, tag, zalsa)
                        .and_then(|unsettled| {
                            crate::function::memo::adoptable(unsettled, &function_key, zalsa)
                        })
                        .map(|(unsettled, _)| unsettled),
                },
            };
            let mut zalsa_local = cancelled.local().under(&round);
            let mut active_query = zalsa_local.push_own_query(function_key);

            // Tracked struct ids that existed in the previous revision
            // but weren't recreated in the last iteration. It's important that we seed the next
            // query with these ids because the query might re-create them as part of the next iteration.
            // This is not only important to ensure that the re-created tracked structs have the same ids,
            // it's also important to ensure that these tracked structs get removed
            // if they aren't recreated when reaching the final iteration.
            active_query.seed_tracked_struct_ids(&last_stale_tracked_ids);

            let (new_value, mut active_query) = IngredientImpl::<C>::execute_query(
                db,
                zalsa,
                at.slot(),
                active_query,
                start
                    .runs_from()
                    .map(Old::Earlier)
                    .or(opt_old_memo.map(Previous::old)),
            );

            // A read of the body gave no value.
            let (mut new_value, unlost) =
                match Unlost::after_run(new_value, active_query.local().beneath()) {
                    Ok(handed_in) => handed_in,
                    Err(stopped) => break Err(stopped.into()),
                };

            // Even queries that support cycle recovery usually finish their first iteration
            // without any cycle heads. Pop directly in this common case to avoid copying
            // `CompletedQuery` into and out of the enum returned by `try_complete_query`.
            // Later iterations must advance the stamp even if no cycle heads remain.
            if iteration.is_initial_iteration() && !active_query.has_cycle_heads() {
                match active_query.pop(IterationStamp::default(), zalsa.reading().pools()) {
                    Ok(completed_query) => {
                        break Ok((new_value, completed_query, unlost, Finish::Final));
                    }
                    Err(stopped) => break Err(stopped.into()),
                }
            }

            let (mut active_query, cycle_heads, anchored, outer, cycle_iteration, seed) =
                match try_complete_query::<C>(
                    zalsa,
                    &round,
                    tag,
                    placed,
                    start.last(),
                    active_query,
                    iteration,
                ) {
                    QueryExecutionOutcome::Stopped(stopped) => break Err(stopped.into()),
                    QueryExecutionOutcome::Completed(completed_query) => {
                        break Ok((new_value, completed_query, unlost, Finish::Final));
                    }
                    QueryExecutionOutcome::Participant {
                        active_query,
                        cycle_heads,
                        outer,
                    } => {
                        // For FallbackImmediate, use the fallback value instead of the computed value
                        // for all cycle participants. This ensures that the results don't depend on the query call order, see
                        // https://github.com/salsa-rs/salsa/pull/798#issuecomment-2812855285.
                        let mut active_query = active_query;
                        if R::IMMEDIATE {
                            new_value = run_callback(
                                db,
                                zalsa,
                                active_query.local(),
                                function_key.erase(),
                                |query| {
                                    R::initial(query, id.erase(), None, C::id_to_input(zalsa, tag))
                                },
                            );
                            if active_query.local().take_stopped() {
                                break Err(Stopped::new().into());
                            }
                        }

                        let completed_query = match complete_cycle_participant(
                            &round,
                            active_query,
                            zalsa,
                            cycle_heads,
                            iteration,
                        ) {
                            Ok(completed_query) => completed_query,
                            Err(failed) => break Err(Halt::Refused(failed)),
                        };

                        break Ok((
                            new_value,
                            completed_query,
                            unlost,
                            Finish::Unfinished(outer.into_unfinished()),
                        ));
                    }
                    QueryExecutionOutcome::CycleHead {
                        active_query,
                        cycle_heads,
                        anchored,
                        outer,
                        cycle_iteration,
                        seed,
                    } => (
                        active_query,
                        cycle_heads,
                        anchored,
                        outer,
                        cycle_iteration,
                        seed,
                    ),
                };

            // Get the last provisional value for this query so that we can compare it with the new value
            // to test if the cycle converged.
            // The last of what the cycle was at, or, the first time round, the memo that the body read of the head.
            let last_unsettled = seed;
            let last_provisional_memo = last_unsettled.header();

            let last_provisional_value = last_unsettled.provisional();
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
                    active_query.local(),
                    function_key.erase(),
                    |query| R::initial(query, id.erase(), None, C::id_to_input(zalsa, tag)),
                );
                true
            } else {
                let head_ids = cycle_heads.ids();
                let cycle = Cycle {
                    head_ids: &head_ids,
                    id: id.erase(),
                    iteration: cycle_iteration.iteration_as_u32(),
                };

                // Passing the previous result to recovery is an implicit read. Record it
                // here to preserve dependency order relative to body and recovery reads.
                active_query.report_previous_result_read(&last_provisional_memo.revisions);

                // We are in a cycle that hasn't converged; ask the user's
                // cycle-recovery function what to do (it may return the same value or a different one):
                new_value = run_callback(
                    db,
                    zalsa,
                    active_query.local(),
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

                C::values_equal(&new_value, last_provisional_value.value())
            };

            // A read of the callback gave no value.
            if active_query.local().take_stopped() {
                break Err(Stopped::new().into());
            }

            let new_cycle_heads = active_query.take_reach().into_heads();
            if let Err(failed) = no_new_cycle_heads(&cycle_heads, new_cycle_heads, function_key) {
                break Err(active_query.local().refused(failed).into());
            }

            let completed = try_complete_cycle_head(
                &round,
                active_query,
                zalsa,
                cycle_heads,
                crate::cycle::HeadKey::of::<C>(tag),
                &anchored,
                &last_provisional_memo.revisions,
                outer,
                iteration,
                cycle_iteration,
                value_converged,
            );
            let (mut completed_query, turn) = match completed {
                Ok(completed) => completed,
                Err(failed) => break Err(Halt::Refused(failed)),
            };
            // It iterates again, from the stamp it says, or it is done.
            let driving = match turn {
                Turn::Again(new_iteration) => {
                    iteration = new_iteration;
                    anchored.keys()
                }
                Turn::Converged(agreed) => {
                    break Ok((new_value, completed_query, unlost, Finish::Agreed(agreed)));
                }
                Turn::Nested(unfinished) => {
                    break Ok((
                        new_value,
                        completed_query,
                        unlost,
                        Finish::Unfinished(unfinished),
                    ));
                }
            };

            last_stale_tracked_ids = std::mem::take(&mut completed_query.stale_tracked_structs);
            let memo = match Valued::new(
                new_value,
                current_revision,
                completed_query.into_revisions(),
                zalsa_local.publishing(zalsa),
            ) {
                Ok(memo) => memo,
                Err(full) => break Err(zalsa_local.exhausted(full).into()),
            };
            carried = Some(at.carry(unlost, memo));
            // What the next iteration puts is of the lap that follows: what it does not put again was not reached by it.
            round.next_lap(iteration, driving);

            continue;
        };

        let (new_value, completed_query, unlost, finish) = match outcome {
            Ok(done) => done,
            Err(Halt::Stopped(stopped)) => return Err(stopped),
            // The frame it was refused in is gone: it is given as refused by the state that ran it.
            Err(Halt::Refused(failed)) => return Err(cancelled.local().refused(failed)),
        };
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
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        mut active_query: ActiveQueryGuard<
            'r,
            C::DbView,
            Fresh,
            crate::function::StandingOf<'r, C>,
        >,
        opt_old: Option<Old<'_, C>>,
    ) -> Executed<'r, C> {
        if let Some(old) = opt_old {
            let old_header = old.header();
            // If we already executed this query once, then use the tracked-struct ids from the
            // previous execution as the starting point for the new one.
            active_query
                .seed_tracked_struct_ids(old_header.revisions.tracked_struct_ids(zalsa.reading()));
            // Carry over outputs and revision metadata from a previous iteration so that
            // tracked structs owned by the query remain alive even if this iteration no
            // longer creates them. Inputs are recorded when the previous result is read.
            if old.unsettled().is_some()
                && old_header.verified_at.load() == zalsa.current_revision()
            {
                active_query.seed_iteration(&old_header.revisions, zalsa.reading());
            }
        }

        // Seeded: the query runs on what the guard is spent into, which reads and is not seeded.
        #[cfg(feature = "persistence")]
        let mut active_query = active_query.start();
        #[cfg(not(feature = "persistence"))]
        let active_query = active_query.start();

        // Which owners the payload belongs to, resolved inside the query frame.
        #[cfg(feature = "persistence")]
        {
            let running = active_query.database_key_index.erase();
            if let Some(ownership) = crate::ownership::resolve_ownership(
                db,
                active_query.local().beneath(),
                zalsa,
                running,
            ) {
                active_query.set_ownership(ownership);
            }
        }

        // Query was not previously executed, or value is potentially
        // stale, or value is absent. Let's execute!
        Self::execute_timed(db, zalsa, slot, active_query, opt_old.is_some())
    }

    #[inline]
    fn execute_timed<'db, 'r>(
        db: &'db C::DbView,
        zalsa: &'db Zalsa<C::DbView>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        mut active_query: ActiveQueryGuard<
            'r,
            C::DbView,
            Running,
            crate::function::StandingOf<'r, C>,
        >,
        again: bool,
    ) -> Executed<'r, C> {
        if crate::tracing::diag_enabled!(INFO, target: "salsa::execution") {
            return Self::execute_and_say_time(db, zalsa, slot, active_query, again);
        }
        let running = active_query.database_key_index.erase();
        let new_value = C::execute(Run::new(
            db,
            zalsa,
            <C::Role as crate::session::Role>::shorten_local(
                <C::Role as crate::session::Running>::hold(active_query.local()),
            ),
            running,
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
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        mut active_query: ActiveQueryGuard<
            'r,
            C::DbView,
            Running,
            crate::function::StandingOf<'r, C>,
        >,
        again: bool,
    ) -> Executed<'r, C> {
        let run = TimedRun::begin(active_query.local().children_mut());
        let running = active_query.database_key_index.erase();
        let new_value = C::execute(Run::new(
            db,
            zalsa,
            <C::Role as crate::session::Role>::shorten_local(
                <C::Role as crate::session::Running>::hold(active_query.local()),
            ),
            running,
            slot.guard(),
        ));
        run.say(
            zalsa,
            &mut active_query.local().beneath(),
            C::DEBUG_NAME,
            running,
            again,
        );

        (new_value, active_query)
    }
}

/// A query that is being timed: what the running totals of its parent were when it started, which it sets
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
    fn begin(children: &mut crate::zalsa_local::Children) -> Self {
        // What this query took on its own: the time it ran less the time of the queries it
        // started, which are told to it through the running total of the state it runs on.
        let outer = std::mem::take(children);
        Self {
            outer: outer.nanos,
            outer_run: outer.run,
            outer_cpu: outer.cpu_nanos,
            cpu_started: thread_cpu_nanos(),
            started: std::time::Instant::now(),
        }
    }

    /// Says how long the query took, and what it did.
    #[cold]
    #[inline(never)]
    fn say<Db: Database, T: crate::zalsa_local::Top<Db>>(
        self,
        zalsa: &Zalsa<Db>,
        zalsa_local: &mut crate::zalsa_local::Asking<'_, '_, Db, T>,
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
        // The same in the time the thread was running: not what it waited for (another thread's query, a lock) or was
        // kept from running for, which is in the time above and is not what running the query again would cost.
        let cpu_total = thread_cpu_nanos().saturating_sub(cpu_started);
        // What the queries this one started added up to is given to it, and its parent is given what it had and this one's total. How many of them
        // ran is counted too, and this one ran as well, for the one that started it.
        let Children {
            nanos: children,
            cpu_nanos: cpu_children,
            run,
        } = std::mem::replace(
            zalsa_local.children_mut(),
            Children {
                nanos: outer.saturating_add(total),
                cpu_nanos: outer_cpu.saturating_add(cpu_total),
                run: outer_run.saturating_add(1),
            },
        );
        // How many distinct dependencies and outputs it has, as far as it got: what it will be saved with.
        let edges = zalsa_local
            .with_active_query(|query| query.edge_count())
            .unwrap_or(0);
        // Which query asked for this one: the one below it on the stack, or none, when what asked is not a query (the host, or a verification running it again).
        let asked_by = zalsa_local
            .running()
            .nth(1)
            .map(|frame| {
                zalsa
                    .ingredient_at(frame.query.database_key_index.ingredient_index().erase())
                    .debug_name()
            })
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
enum Finish<'db, Db: Database> {
    Final,
    Unfinished(Unfinished<'db, Db>),
    Agreed(Agreed),
}

/// What a turn of a cycle head's iteration comes to.
enum Turn<'db, Db: Database> {
    /// It goes round again, from this stamp.
    Again(IterationStamp),
    /// It is done, and the cycle with it.
    Converged(Agreed),
    /// It is done for now: an outer head drives its cycle, and what it made is that cycle's.
    Nested(Unfinished<'db, Db>),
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

/// Why a lap of the iteration did not come to a result.
enum Halt {
    /// It was already refused, where the state was in hand.
    Stopped(Stopped),
    /// It was refused after its frame had gone with the state that ran it, so whoever has the state again says so.
    Refused(Failed),
}

impl From<Stopped> for Halt {
    fn from(stopped: Stopped) -> Self {
        Self::Stopped(stopped)
    }
}

enum QueryExecutionOutcome<'db, 'r, 'f, C: Inputs> {
    Completed(CompletedQuery<'db, C::DbView>),
    /// The query gave no value: it was refused, and what it computed is nobody's.
    Stopped(Stopped),
    Participant {
        active_query: ActiveQueryGuard<'f, C::DbView, Running, crate::function::StandingOf<'f, C>>,
        cycle_heads: CycleHeads<C::DbView>,
        outer: Outer<'db, C::DbView>,
    },
    CycleHead {
        active_query: ActiveQueryGuard<'f, C::DbView, Running, crate::function::StandingOf<'f, C>>,
        cycle_heads: CycleHeads<C::DbView>,
        /// The memos of the heads that it depends on, but itself.
        anchored: Anchored<C::DbView>,
        outer: Option<Outer<'db, C::DbView>>,
        cycle_iteration: IterationStamp,
        /// The memo that the lap started from, which this lap's value is compared with.
        seed: Unsettled<'r, C>,
    },
}

impl<Db: crate::Database> MemoHeader<Db> {
    fn previous_iteration(
        &self,
        database_key_index: crate::cycle::FunctionKey,
        cancellation_count: u8,
        has_value: bool,
        zalsa: &Zalsa<Db>,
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
        Some(PreviousIteration {
            iteration: self.revisions.iteration(reading),
            // Only use the last provisional memo if it was a cycle head in the last iteration. This is to
            // force at least two executions.
            reuse_as_provisional: self
                .revisions
                .cycle_heads(reading)
                .contains(&database_key_index),
        })
    }
}

/// The stamp of the iteration after `stamp`, or the refusal of a cycle that has gone round as many times as it is let.
fn next_iteration<Db: Database>(
    zalsa: &Zalsa<Db>,
    key: crate::cycle::FunctionKey,
    stamp: IterationStamp,
) -> Result<IterationStamp, crate::Failed> {
    stamp.increment_iteration().ok_or_else(|| {
        tracing::warn!(
            "{key:?}: execute: too many cycle iterations",
            key = key.named(zalsa)
        );
        Failed::unsupported(
            crate::Unmet::NoConvergence,
            format!(
                "{key:?}: the cycle did not converge in {} iterations",
                crate::cycle::MAX_ITERATIONS
            ),
        )
    })
}

fn try_complete_query<'db: 'r, 'r, 'f, C: Inputs>(
    zalsa: &'db Zalsa<C::DbView>,
    round: &'r crate::round::Round<'r, C::DbView>,
    tag: Id<C::StructShape>,
    placed: Placed<'db, C::DbView>,
    last: Last<'r, C>,
    mut active_query: ActiveQueryGuard<'f, C::DbView, Running, crate::function::StandingOf<'f, C>>,
    iteration: IterationStamp,
) -> QueryExecutionOutcome<'db, 'r, 'f, C> {
    let database_key_index = active_query.database_key_index;

    // Take the cycle heads to not-fight-rust's-borrow-checker.
    let reach = active_query.take_reach();

    // If it read nothing that a round holds, it has no cycle heads: break out of the loop.
    let Some((caught, mut cycle_heads)) = reach.into_caught() else {
        return complete_without_cycle(zalsa, active_query, iteration);
    };

    let (anchored, max_iteration) = Anchored::resolve(
        &active_query.local().beneath(),
        &mut cycle_heads,
        database_key_index,
        iteration,
    );

    // What drives it, from what it read and where it runs: under a round, the head that a read said drives it, which finishes what it
    // made later. Under none, nothing drives it: what it read of rounds is its own, by the rows of its standing.
    let outer = match (placed, caught.driven()) {
        (Placed::Under(parent), Some(driven)) => Some(Outer::of(parent, driven)),
        (Placed::Under(_), None) | (Placed::Outside, _) => None,
    };

    // Whether it is the head of a cycle of its own, which is said by what the lap started from: a head that holds the memo of the lap
    // before says it by what the body read of it, and one that holds none says it by whether a reader put the value to start from in its
    // round. Nothing is asked of both, so the two cannot disagree.
    let read = caught.is_head() || cycle_heads.head_of(&database_key_index).is_some();
    let seed = last.seed(read, round, tag);
    let Some(seed) = seed else {
        return match outer {
            // Not the head of a cycle, and driven: a member of the cycle of the head that drives it, which finishes it later.
            Some(outer) => QueryExecutionOutcome::Participant {
                active_query,
                cycle_heads,
                outer,
            },
            // Not the head of a cycle and driven by none: there is no cycle of it to iterate.
            None => complete_without_cycle(zalsa, active_query, iteration),
        };
    };

    // If this is the outermost cycle, use the maximum iteration count of all cycles.
    // This is important for when later iterations introduce new cycle heads (that then
    // become the outermost cycle). We want to ensure that the iteration count keeps increasing
    // for all queries or they won't be re-executed because `validate_same_iteration` would
    // pass when we go from 1 -> 0 and then increment by 1 to 1).
    let cycle_iteration = if outer.is_none() {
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
        anchored,
        outer,
        cycle_iteration,
        seed,
    }
}

/// The query completes with no cycle of its own to iterate, and none that drives it: it is final.
fn complete_without_cycle<'db, 'r, 'f, C: Inputs>(
    zalsa: &'db Zalsa<C::DbView>,
    mut active_query: ActiveQueryGuard<'f, C::DbView, Running, crate::function::StandingOf<'f, C>>,
    iteration: IterationStamp,
) -> QueryExecutionOutcome<'db, 'r, 'f, C> {
    let database_key_index = active_query.database_key_index;
    // There's no cycle iteration state to preserve.
    let iteration = if iteration.is_initial_iteration() {
        IterationStamp::default()
    } else {
        match next_iteration(zalsa, database_key_index, iteration) {
            Ok(next) => next,
            Err(failed) => {
                return QueryExecutionOutcome::Stopped(active_query.local().refused(failed));
            }
        }
    };

    match active_query.pop(iteration, zalsa.reading().pools()) {
        Ok(completed_query) => QueryExecutionOutcome::Completed(completed_query),
        Err(stopped) => QueryExecutionOutcome::Stopped(stopped),
    }
}

/// For as long as it lives, a cancellation raised on this thread is not acted on: it holds the state that what runs under it is lent, and
/// gives back what it was when it ends, however it ends.
#[must_use]
struct DisableLocalCancellationGuard<'s, 'r, Db: Database, T: crate::zalsa_local::Top<Db>> {
    zalsa_local: crate::zalsa_local::Asking<'s, 'r, Db, T>,
    was_disabled: bool,
}

impl<'s, 'r, Db: Database, T: crate::zalsa_local::Top<Db>>
    DisableLocalCancellationGuard<'s, 'r, Db, T>
{
    #[inline]
    fn new(zalsa_local: crate::zalsa_local::Asking<'s, 'r, Db, T>) -> Self {
        let was_disabled = zalsa_local.set_cancellation_disabled(true);
        Self {
            zalsa_local,
            was_disabled,
        }
    }

    /// The state, lent for as long as this is borrowed.
    #[inline(always)]
    fn local(
        &mut self,
    ) -> Local<
        '_,
        'r,
        Db,
        crate::round::Beneath<'r, Db>,
        crate::zalsa_local::Runs,
        <T as crate::zalsa_local::Top<Db>>::Lent<'_>,
    > {
        self.zalsa_local.reborrow()
    }
}

impl<Db: Database, T: crate::zalsa_local::Top<Db>> Drop
    for DisableLocalCancellationGuard<'_, '_, Db, T>
{
    #[inline]
    fn drop(&mut self) {
        self.zalsa_local
            .set_cancellation_disabled(self.was_disabled);
    }
}

// Called when completing the query of a cycle head participating
// in an outer cycle head (which doesn't depend on itself).
fn complete_cycle_participant<'db, 'r, 'g, Db: Database, N: crate::round::Standing<'g, Db>>(
    round: &'r crate::round::Round<'r, Db>,
    active_query: ActiveQueryGuard<'g, Db, Running, N>,
    zalsa: &'db Zalsa<Db>,
    cycle_heads: CycleHeads<Db>,
    iteration: IterationStamp,
) -> Result<CompletedQuery<'db, Db>, crate::Failed> {
    let database_key_index = active_query.database_key_index;
    let iteration = next_iteration(zalsa, database_key_index, iteration)?;

    let mut completed_query = complete_cycle_query(zalsa, Some(round), active_query, iteration)?;
    completed_query
        .revisions
        .set_cycle_heads(cycle_heads, iteration);

    Ok(completed_query)
}

/// Tries to complete the cycle head if it has converged.
///
#[allow(clippy::too_many_arguments)]
/// The completed query, and what the round came to.
fn try_complete_cycle_head<'db, 'r, 'g, Db: Database, N: crate::round::Standing<'g, Db>>(
    round: &'r crate::round::Round<'r, Db>,
    active_query: ActiveQueryGuard<'g, Db, Running, N>,
    zalsa: &'db Zalsa<Db>,
    mut cycle_heads: CycleHeads<Db>,
    head: crate::cycle::HeadKey<Db>,
    anchored: &Anchored<Db>,
    last_provisional_revisions: &QueryRevisions<Db>,
    outer: Option<Outer<'db, Db>>,
    iteration: IterationStamp,
    max_iteration: IterationStamp,
    value_converged: bool,
) -> Result<(CompletedQuery<'db, Db>, Turn<'db, Db>), crate::Failed> {
    let me = active_query.database_key_index;

    let mut completed_query = complete_cycle_query(zalsa, Some(round), active_query, iteration)?;

    // It's important to force a re-execution of the cycle if `changed_at` or `durability` has changed
    // to ensure the reduced durability and changed propagates to all queries depending on this head.
    let metadata_converged = last_provisional_revisions.durability
        == completed_query.revisions.durability()
        && last_provisional_revisions.changed_at == completed_query.revisions.changed_at()
        && last_provisional_revisions.is_derived_untracked()
            == completed_query.revisions.is_derived_untracked();

    let this_converged = value_converged && metadata_converged;

    if let Some(outer) = outer {
        tracing::info!(
            "Detected nested cycle {me:?}, iterate it as part of the outer cycle {outer_cycle:?}",
            outer_cycle = outer.head()
        );

        // It completed, and whether it converged goes up with what it made: what reads it collects the fact, for the cycle that drives it.
        cycle_heads.complete(head, this_converged, max_iteration);
        completed_query
            .revisions
            .set_cycle_heads(cycle_heads, max_iteration);

        return Ok((completed_query, Turn::Nested(outer.into_unfinished())));
    }

    // This is the outermost cycle, drive the cycle forward:
    // ..test if all inner cycles have converged as well.
    let converged = this_converged && anchored.all_converged(zalsa);

    if converged {
        tracing::debug!(
            "{me:?}: execute: fixpoint iteration has a final value after {max_iteration:?} iterations",
            max_iteration = max_iteration.iteration()
        );

        let converged = Agreed(());

        zalsa.event(|| {
            Event::new(EventKind::DidFinalizeCycle {
                database_key: me.erase(),
                iteration: max_iteration.iteration(),
            })
        });

        return Ok((completed_query, Turn::Converged(converged)));
    }

    // The fixpoint iteration hasn't converged. Iterate again...
    let iteration = next_iteration(zalsa, me, max_iteration)?;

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

    debug_assert!(completed_query.revisions.cycle_heads().is_empty());

    completed_query
        .revisions
        .set_cycle_heads(cycle_heads, iteration);

    Ok((completed_query, Turn::Again(iteration)))
}

/// The function that recovers from a cycle reads no query that the cycle was not already waiting on: one that does is refused.
fn no_new_cycle_heads<Db: Database>(
    cycle_heads: &CycleHeads<Db>,
    new_cycle_heads: CycleHeads<Db>,
    me: crate::cycle::FunctionKey,
) -> Result<(), crate::Failed> {
    match new_cycle_heads.difference(cycle_heads).next() {
        Some(head) => Err(crate::Failed::unsupported(
            crate::Unmet::RecoveryCycled,
            format!(
                "Cycle recovery function for {me:?} introduced a cycle, depending on {:?}. This is not allowed.",
                head.key()
            ),
        )),
        None => Ok(()),
    }
}

pub(super) fn complete_cycle_query<'db, 'r, 'g, Db: Database, N: crate::round::Standing<'g, Db>>(
    zalsa: &'db Zalsa<Db>,
    round: Option<&'r crate::round::Round<'r, Db>>,
    mut active_query: ActiveQueryGuard<'g, Db, Running, N>,
    iteration: IterationStamp,
) -> Result<CompletedQuery<'db, Db>, crate::Failed> {
    let mut scratch = active_query.take_flatten_scratch();

    debug_assert!(scratch.flattened.is_empty());
    debug_assert!(scratch.seen.is_empty());

    let detached_query = active_query.detach();
    scratch
        .flattened
        .reserve(detached_query.input_outputs().len());
    flatten_cycle_dependencies(
        zalsa,
        round,
        detached_query.input_outputs(),
        &mut scratch.flattened,
        &mut scratch.seen,
    );

    let completed_query = detached_query.complete(iteration, true, scratch, &zalsa.store.pools);
    let completed_query = completed_query.map_err(crate::Failed::from)?;
    #[cfg(feature = "accumulator")]
    if !completed_query
        .revisions
        .accumulated_inputs()
        .load()
        .is_empty()
    {
        return Err(crate::Failed::unsupported(
            crate::Unmet::Accumulated,
            "Fixpoint iteration doesn't support accumulated values because it doesn't preserve the original query dependency tree."
                .to_owned(),
        ));
    }
    Ok(completed_query)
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Counts how many times it is dropped.
    struct Held(Arc<AtomicUsize>);

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn validation_unwinding_returns_the_kept_results_without_dropping_them() {
        let drops = Arc::new(AtomicUsize::new(0));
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
                            Held(drops.clone()),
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
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(variants.lock().unwrap()[&id].len(), 1);
        drop(variants);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }
}
