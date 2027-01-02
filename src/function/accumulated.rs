use crate::accumulator::accumulated_map::ReadAccumulated;
use crate::accumulator::{self};
use crate::function::IngredientImpl;
use crate::hash::FxHashSet;
use crate::ingredient_cache::Bound;
#[cfg(feature = "persistence")]
use crate::zalsa::ZalsaDatabase;
use crate::zalsa_local::QueryOriginRef;
use crate::{AccumulatorReadError, DatabaseKeyIndex, Id};

impl<'db, C> Bound<'db, IngredientImpl<C>, C::DbView>
where
    C: super::Inputs,
{
    /// The values of `A` accumulated by the query for `key` and by what it read. A read of that query which gives no value, or a
    /// saved contribution which cannot be read, is returned: nothing is thrown.
    #[track_caller]
    pub fn accumulated_by<A, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        db: &'db C::DbView,
        mut zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key: Id<C::StructShape>,
    ) -> Result<Vec<&'db A>, AccumulatorReadError>
    where
        A: accumulator::Accumulator,
        C::DbView: crate::zalsa::StoresJar<accumulator::JarImpl<A>>,
    {
        let zalsa = self.zalsa();
        if let Some(cancelled) = zalsa.check_cancellation(&zalsa_local) {
            zalsa_local.mark_stopped();
            let stopped = zalsa_local.refused(crate::Failed::cancelled(cancelled));
            return Err(AccumulatorReadError::stopped(stopped));
        }

        // NOTE: We don't have a precise way to track accumulated values at present,
        // so we report any read of them as an untracked read.
        //
        // Like tracked struct fields, accumulated values are essentially a "side channel output"
        // from a tracked function, hence we can't report this as a read of the tracked function(s)
        // whose accumulated values we are probing, since the accumulated values may have changed
        // even when the main return value of the function has not changed.
        //
        // Unlike tracked struct fields, we don't have a distinct id or ingredient to represent
        // "the values of type A accumulated by tracked function X". Typically accumulated values
        // are read from outside of salsa anyway so this is not a big deal.
        zalsa_local.report_untracked_read(zalsa.current_revision());

        let mut output = vec![];

        #[cfg(feature = "persistence")]
        if let Some(snapshot) = self.retained_contributions(db, zalsa_local.reborrow(), key) {
            // This read proves contributions only, not the current scalar memo
            // or any tracked fields it owns. Enclosing queries remain untracked.
            zalsa_local.report_retained_contributions_read(
                self.database_key_index(key),
                zalsa.current_revision(),
            );
            snapshot.extend(&mut FxHashSet::default(), &mut output)?;
            return Ok(output);
        }

        // Refresh the contributor graph without materializing the return value.
        // Diagnostics remain available even when an unrelated spilled value
        // cannot be read or decoded. Keep the native query edge as well as the
        // untracked read above: enclosing queries inherit this contributor graph.
        let memo =
            match IngredientImpl::refresh_accumulated_memo(self, db, zalsa_local.reborrow(), key) {
                Ok(memo) => memo,
                Err(stopped) => {
                    zalsa_local.mark_stopped();
                    return Err(AccumulatorReadError::stopped(stopped));
                }
            };
        self.record_memo_read(zalsa, &mut zalsa_local, key, memo, zalsa.reading(), || {
            self.memo_slot_at(zalsa, key).ok().map(|slot| slot.visits())
        });

        let db_key = self.database_key_index(key);
        let mut visited: FxHashSet<DatabaseKeyIndex> = FxHashSet::default();
        let mut stack: Vec<DatabaseKeyIndex> = vec![db_key];

        // Do a depth-first search across the dependencies of `key`, reading the values accumulated by
        // each dependency.
        while let Some(k) = stack.pop() {
            let ingredient = zalsa.ingredient_at(k.ingredient_index());

            // Only function ingredients can accumulate values or have inputs that do.
            // Filtering them out before the `visited` lookup keeps all the other ingredients
            // (interned, input and tracked structs) out of the set, which is the hottest
            // part of this traversal.
            if !ingredient.is_function() {
                continue;
            }

            if visited.contains(&k) {
                continue;
            }

            // Refresh first: verification itself may adopt a retained graph.
            // With persistence the one refresh returns the revisions, and everything this step reads of the
            // memo is read from them: the memo is not looked up again for the snapshot and the origin.
            #[cfg(feature = "persistence")]
            let revisions = match zalsa
                .ingredient_at(k.ingredient_index())
                .accumulated_revisions(db, zalsa_local.reborrow(), k.key_index())
            {
                Ok(revisions) => revisions,
                Err(stopped) => {
                    zalsa_local.mark_stopped();
                    return Err(AccumulatorReadError::stopped(stopped));
                }
            };
            #[cfg(feature = "persistence")]
            let Some(revisions) = revisions else {
                // A key that is not a query's has no memo to accumulate in.
                debug_assert!(false, "{k:?} is not a query's key");
                continue;
            };
            #[cfg(feature = "persistence")]
            let (accumulated_map, input) = (
                revisions.accumulated(zalsa.reading()),
                revisions.accumulated_inputs.load(),
            );
            #[cfg(not(feature = "persistence"))]
            let (accumulated_map, input) =
                match ingredient.accumulated(db, zalsa_local.reborrow(), k.key_index()) {
                    Ok(accumulated) => accumulated,
                    Err(stopped) => {
                        zalsa_local.mark_stopped();
                        return Err(AccumulatorReadError::stopped(stopped));
                    }
                };
            #[cfg(feature = "persistence")]
            if let Some(snapshot) = revisions.contribution_snapshot(zalsa.reading()) {
                snapshot.extend(&mut visited, &mut output)?;
                continue;
            }
            visited.insert(k);

            if let Some(accumulated_map) = accumulated_map {
                accumulated_map.extend_with_accumulated(&mut output)?;
            }
            // Skip over the inputs because we know that the entire sub-graph has no accumulated values
            if input.is_empty() {
                continue;
            }

            // Find the inputs of `k` and push them onto the stack.
            //
            // Careful: to ensure the user gets a consistent ordering in their
            // output vector, we want to push in execution order, so reverse order to
            // ensure the first child that was executed will be the first child popped
            // from the stack.
            #[cfg(feature = "persistence")]
            let origin = revisions.accumulator_origin(zalsa.reading());
            #[cfg(not(feature = "persistence"))]
            let Some(origin) = ingredient
                .memo(k.key_index())
                .map(|memo| memo.header().revisions.accumulator_origin(zalsa.reading()))
            else {
                continue;
            };

            if let QueryOriginRef::Derived(edges) | QueryOriginRef::DerivedUntracked(edges) = origin
            {
                stack.reserve(edges.len());
            }

            // Only push the inputs that can contribute accumulated values (see above), so that
            // the stack stays small and non-function ingredients are never popped and looked up.
            stack.extend(
                origin
                    .inputs()
                    .rev()
                    .filter(|input| zalsa.ingredient_at(input.ingredient_index()).is_function()),
            );

            visited.reserve(stack.len());
        }

        Ok(output)
    }

    pub(super) fn accumulated_map<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        db: &'db C::DbView,
        zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
        key: Id<C::StructShape>,
        reading: crate::reading::Reading<'db, C::DbView>,
    ) -> ReadAccumulated<'db, C::DbView> {
        let mut zalsa_local = zalsa_local;
        // What is looked at of the memo is what the frame is told of it, whether the query depends on it or not.
        let header =
            IngredientImpl::refresh_accumulated_memo(self, db, zalsa_local.reborrow(), key)?
                .learn(&mut zalsa_local, reading)
                .header();
        Ok((
            header.revisions.accumulated(reading),
            header.revisions.accumulated_inputs.load(),
        ))
    }

    #[cfg(feature = "persistence")]
    fn retained_contributions<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        db: &'db C::DbView,
        mut zalsa_local: crate::zalsa_local::Asking<'_, '_, C::DbView, T>,
        key: Id<C::StructShape>,
    ) -> Option<&'db super::contribution_snapshot::ContributionSnapshot<C::DbView>> {
        if !self
            .layers
            .has_variants
            .load(std::sync::atomic::Ordering::Acquire)
            || !super::accumulator_graph::AccumulatorGraph::validate_key(
                db,
                self.database_key_index(key),
            )
        {
            return None;
        }
        let this = self.ingredient();
        let candidates: Vec<_> = {
            let mut variants = this
                .variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let variants = variants.get_mut(&key.erase())?;
            this.decode_kept(key.erase(), variants, db.zalsa().reading());
            variants
                .iter()
                .filter_map(|variant| variant.held.as_ref()?.0.contribution_snapshot.clone())
                .collect()
        };
        let snapshot = candidates
            .into_iter()
            .find(|snapshot| snapshot.matches(db, zalsa_local.reborrow()))?;
        {
            let mut variants = this
                .variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(variants) = variants.get_mut(&key.erase()) {
                for variant in variants {
                    if variant
                        .held
                        .as_ref()
                        .and_then(|held| held.0.contribution_snapshot.as_ref())
                        .is_some_and(|held| std::sync::Arc::ptr_eq(held, &snapshot))
                    {
                        variant.used = true;
                    }
                }
            }
        }
        // Repeated diagnostic reads share one anchor until the next revision.
        let reads = this.contribution_reads.get_or_init(Default::default);
        if let Some((_, held)) = reads
            .iter()
            .find(|(_, held)| std::sync::Arc::ptr_eq(held, &snapshot))
        {
            return Some(held);
        }
        let index = reads.push(snapshot);
        Some(&reads[index])
    }
}
