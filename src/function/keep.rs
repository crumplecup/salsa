//! Keeping the results of a flip of a query that said what they read.
//!
//! What is kept does not depend on the query's types: the generic side of a query tells [`keep_variants`] what it has through [`KeepSource`] and
//! [`KeptMemo`], and what is decided about each result is compiled once, not once for each query.

use crate::Database;
use crate::Id;
use crate::function::layers::Layers;
use crate::function::memo::MemoHeader;
use crate::function::sync::{ClaimResult, Reentrancy, SyncTable};
#[cfg(feature = "accumulator")]
use crate::function::{accumulator_graph, contribution_snapshot};
use crate::key::DatabaseKeyIndex;
use crate::zalsa::{IngredientIndex, Zalsa};

/// A memo as keeping sees it: its header, whether it holds a value or bytes, and the structs its value names.
pub(super) trait KeptMemo {
    fn header(&self) -> &MemoHeader;
    fn holds_value(&self) -> bool;
    fn holds_bytes(&self) -> bool;
    /// The ids the value holds, decoded from its bytes if it is not in memory; `None` if it cannot be.
    fn written(&self) -> Option<Vec<Id>>;
}

/// A query as keeping sees it.
pub(super) trait KeepSource {
    fn persists(&self) -> bool;
    fn name(&self) -> &'static str;
    #[cfg(feature = "accumulator")]
    fn index(&self) -> IngredientIndex;
    fn layers(&self) -> &Layers;
    fn sync_table(&self) -> &SyncTable;
    /// Whether the database can be asked about this query at all.
    fn has_view(&self, database: &dyn Database) -> bool;
    /// Verify, running nothing, that the result of `id` is the answer to the values in force.
    fn verify(&self, database: &dyn Database, id: Id);
    fn memo<'z>(&'z self, zalsa: &'z Zalsa, id: Id) -> Option<&'z dyn KeptMemo>;
}

pub(super) fn keep_variants(
    source: &dyn KeepSource,
    database: &dyn Database,
    pass: &crate::variants::KeepPass,
) -> (u64, u64) {
    let (persist, name, layers) = (source.persists(), source.name(), source.layers());
    // Only what the accumulators of a query are saved with is asked of the query by its index.
    #[cfg(feature = "accumulator")]
    let index = source.index();
    let zalsa = database.zalsa();
    if !layers.recording.load(std::sync::atomic::Ordering::Acquire) {
        return (0, 0);
    }
    if !persist {
        #[cfg(feature = "accumulator")]
        if !zalsa.has_accumulators() {
            return (0, 0);
        }
        #[cfg(not(feature = "accumulator"))]
        return (0, 0);
    }
    let (mut kept, mut not) = (0_u64, 0_u64);
    let mut keys = layers.recorded_keys();
    keys.sort_unstable();
    keys.dedup();
    // A query nothing has asked for yet has no view to be asked through, and no key.
    if keys.is_empty() {
        return (0, 0);
    }
    if !source.has_view(database) {
        return (0, 0);
    }
    for id in keys {
        // The key first: one that is an interned value an earlier flip of this layer asked for, and nothing has since, is validated for this revision before
        // anything reads it, and one whose slot another value has is no key of anything.
        let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(id));
        if !crate::ingredient::LinkedZalsa::new(zalsa, key_ingredient.ingredient_index())
            .key_is_there(id)
        {
            continue;
        }
        // Verified, running nothing: a memo is kept as the answer to the values in force, and one computed before they were written, and not asked for since,
        // is the answer to the values before them.
        source.verify(database, id);
        // A metadata-only native memo can be current while a scalar
        // reader still needs to reconstruct its value. Hold the creator's
        // claim while capturing fields, rather than assuming verification
        // alone prevents a concurrent reconstruction from writing them.
        let ClaimResult::Claimed(capture_claim) = source.sync_table().try_claim(
            zalsa,
            crate::zalsa::ZalsaDatabase::zalsa_local(database),
            id,
            Reentrancy::Deny,
        ) else {
            continue;
        };
        let Some(memo) = source.memo(zalsa, id) else {
            continue;
        };
        if !memo.header().is_verified_at(zalsa.current_revision()) {
            continue;
        }
        // A live contribution header owns its payloads and argument
        // identity already. Disk codec eligibility must not prevent it
        // from participating in a process-local variant.
        #[cfg(feature = "accumulator")]
        if !persist
            && (memo.header().was_cycle_participant()
                || memo
                    .header()
                    .revisions
                    .out_of_date(std::sync::atomic::Ordering::Acquire)
                || (memo.header().revisions.accumulated().is_none()
                    && zalsa.cutoff_of(index).is_none()
                    && memo.header().tracked_output_ids().next().is_none()))
        {
            continue;
        }
        let replay = memo.header().accumulator_replay_reason(zalsa);
        #[cfg(feature = "accumulator")]
        let (replay, contributors) = {
            let contributors = (!persist
                || replay.is_some()
                || (zalsa.has_accumulators()
                    && memo.header().tracked_output_ids().next().is_some()))
            .then(|| {
                accumulator_graph::AccumulatorGraph::capture_current(database, memo.header(), pass)
            })
            .flatten();
            let contributors = contributors.map(|mut capture| {
                if !persist
                    && !accumulator_graph::AccumulatorGraph::can_save_producer(
                        zalsa,
                        DatabaseKeyIndex::new(index, id),
                        memo.header(),
                    )
                {
                    capture.links = accumulator_graph::ContributorLinks::Native(
                        std::sync::Arc::from(capture.links.edges()),
                    );
                }
                capture
            });
            (
                if contributors.is_some() { None } else { replay },
                contributors,
            )
        };
        if let Some(reason) = replay {
            not += 1;
            crate::tracing::diag!(DEBUG, target: "salsa::variants", query = name, reason = reason.reason(), "a result requires native accumulator replay and is not kept");
            continue;
        }
        #[cfg(feature = "accumulator")]
        let can_keep_outputs = contributors.is_some();
        #[cfg(not(feature = "accumulator"))]
        let can_keep_outputs = false;
        // A creator needs an exact graph and a live output guard; its memo
        // alone cannot restore the fields of the structs it made.
        if (persist && !memo.holds_value() && !memo.holds_bytes())
            || (memo.header().tracked_output_ids().next().is_some() && !can_keep_outputs)
        {
            continue;
        }
        let crate::zalsa_local::QueryOriginRef::Derived(edges) = memo.header().origin() else {
            continue;
        };
        let outputs = if memo.header().tracked_output_ids().next().is_some() {
            let Some(outputs) = crate::variants::TrackedOutputs::capture(&capture_claim) else {
                continue;
            };
            Some(outputs)
        } else {
            None
        };
        // What it read of queries that are not saved is what those read, and so on down to what is.
        // In the order they were read: an interned slot is validated, as verification validates it, before what is keyed by it is asked.
        let mut pending: Vec<crate::zalsa_local::QueryEdge> = edges.iter().collect();
        pending.reverse();
        #[cfg(feature = "accumulator")]
        if let Some(capture) = &contributors {
            // Verify queries in the retained execution order before any
            // fields from an unordered set that their producers may update.
            pending.extend(capture.links.edges().iter().rev().copied());
        }
        let mut seen_sets = rustc_hash::FxHashSet::default();
        let mut seen = rustc_hash::FxHashSet::default();
        let mut values = crate::variants::Read::new();
        values.outputs = outputs;
        if key_ingredient.answers_without_a_revision() && !key_ingredient.is_persistable() {
            // Even a query that never reads its argument must not save a
            // variant keyed by an identity that will not survive restart.
            values
                .native_keys
                .push(DatabaseKeyIndex::new(key_ingredient.ingredient_index(), id));
        }
        #[cfg(feature = "accumulator")]
        let values = {
            let mut values = values;
            values.contributors = contributors.as_ref().map(|capture| capture.links.clone());
            values
        };
        let mut read = Some(values);
        #[cfg(feature = "accumulator")]
        let snapshot = (zalsa.has_accumulators()
            && (!persist || {
                // A scalar result carrying tracked handles still requires the
                // native creators to establish live fields before publication.
                memo.written().is_some_and(|ids| {
                    ids.into_iter().all(|id| {
                        !zalsa
                            .lookup_ingredient(zalsa.ingredient_index(id))
                            .is_tracked_struct()
                    })
                })
            }))
        .then(|| {
            contribution_snapshot::ContributionSnapshot::capture(
                database,
                DatabaseKeyIndex::new(index, id),
                memo.header(),
                pass,
            )
        })
        .flatten();
        #[cfg(feature = "accumulator")]
        if let Some(snapshot) = &snapshot {
            // The snapshot validates historical contributions independently
            // of the scalar dependencies captured below. A child may return
            // the same value while emitting different diagnostics.
            if let Some(values) = &mut read {
                values.contribution_snapshot = Some(snapshot.clone());
            }
        }
        while let Some(edge) = pending.pop() {
            if edge.is_watermark() {
                read = None;
                break;
            }
            if let Some(set) = edge.restored_set() {
                if seen_sets.insert(set.number()) {
                    let set = crate::flatten::shared_set(set);
                    // Without a contributor graph, visit queries before
                    // fields as native restored-set verification does.
                    let is_query = |edge: &crate::zalsa_local::QueryEdge| {
                        !edge.is_summary()
                            && zalsa
                                .lookup_ingredient(edge.key().ingredient_index())
                                .as_function()
                                .is_some()
                    };
                    pending.extend(set.edges().rev().filter(|edge| !is_query(edge)));
                    pending.extend(set.edges().rev().filter(is_query));
                }
                continue;
            }
            let key = edge.key();
            #[cfg(feature = "accumulator")]
            if contributors
                .as_ref()
                .is_some_and(|capture| capture.bypassed_keys.contains(&key))
            {
                continue;
            }
            if !seen.insert(key) {
                continue;
            }
            let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
            if edge.kind() == crate::zalsa_local::QueryEdgeKind::Input
                && ingredient.answers_without_a_revision()
                && !ingredient.is_persistable()
            {
                // Interned fields cannot change without a new generation.
                // Keep the native identity guard instead of requiring a
                // codec for an immutable argument's value.
                if !crate::ingredient::LinkedZalsa::new(zalsa, key.ingredient_index())
                    .key_is_there(key.key_index())
                {
                    read = None;
                    break;
                }
                if let Some(read) = &mut read {
                    read.native_keys.push(key);
                }
            } else if let Some(below) = ingredient
                .as_persist()
                .unsaved_reads(zalsa, key.key_index())
            {
                let below = below.into_iter().rev();
                #[cfg(feature = "accumulator")]
                let below = below.filter(|edge| {
                    // Captured graphs retain native output owners. Their
                    // outputs are refreshed through that producer, rather
                    // than compared or republished as the caller's reads.
                    contributors.is_none()
                        || edge.is_summary()
                        || edge.kind() == crate::zalsa_local::QueryEdgeKind::Input
                });
                pending.extend(below);
            } else if let (Some(read), Some(held)) =
                (read.as_mut(), pass.fingerprint(database, key))
            {
                read.push((key, held));
            } else {
                crate::tracing::diag!(DEBUG, target: "salsa::variants", query = name, read = ingredient.debug_name(), "a result is not kept: it read what has no number for its value");
                read = None;
                break;
            }
        }
        // And every struct the value holds a handle to, however deep: the result is only that while each is the struct it was.
        let read = read.and_then(|mut read| {
            // A native variant is only a contribution header. Its return
            // value has no codec and will not be published during reuse.
            if !persist {
                return Some(read);
            }
            for held in memo.written()? {
                let index = zalsa.ingredient_index(held);
                let ingredient = zalsa.lookup_ingredient(index);
                if ingredient.is_tracked_struct() {
                    read.push((
                        crate::key::DatabaseKeyIndex::new(index, held),
                        pass.fingerprint(database, crate::key::DatabaseKeyIndex::new(index, held))?,
                    ));
                }
            }
            Some(read)
        });
        if let Some(read) = read {
            let mut pending = layers
                .cold
                .pending_variants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.insert(id, read);
            layers
                .has_pending_variants
                .store(true, std::sync::atomic::Ordering::Release);
            kept += 1;
        } else {
            not += 1;
        }
    }
    if kept + not > 0 {
        crate::tracing::diag!(DEBUG, target: "salsa::variants", query = name, variants_kept = kept, variants_not_kept = not, "the results of a flip of one query that said what they read");
    }
    (kept, not)
}

impl<C: super::Configuration> KeptMemo for super::memo::Memo<C> {
    fn header(&self) -> &MemoHeader {
        &self.header
    }

    fn holds_value(&self) -> bool {
        self.value().is_some()
    }

    fn holds_bytes(&self) -> bool {
        self.encoded().is_some()
    }

    fn written(&self) -> Option<Vec<Id>> {
        match self.value() {
            Some(value) => {
                crate::variants::ids_written(|serializer| C::serialize(value, serializer))
            }
            None => {
                let _rows = crate::rows::Scope::reading_attached();
                let decoded = C::deserialize(&mut rmp_serde::Deserializer::from_read_ref(
                    self.encoded()?.as_ref(),
                ))
                .ok()?;
                crate::variants::ids_written(|serializer| C::serialize(&decoded, serializer))
            }
        }
    }
}

impl<C: super::Configuration> KeepSource for super::IngredientImpl<C> {
    fn persists(&self) -> bool {
        C::PERSIST
    }

    fn name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    #[cfg(feature = "accumulator")]
    fn index(&self) -> IngredientIndex {
        self.index
    }

    fn layers(&self) -> &Layers {
        &self.layers
    }

    fn sync_table(&self) -> &SyncTable {
        &self.sync_table
    }

    fn has_view(&self, database: &dyn Database) -> bool {
        crate::views::try_view::<C::DbView>(database).is_some()
    }

    fn verify(&self, database: &dyn Database, id: Id) {
        if let Some(view) = crate::views::try_view::<C::DbView>(database) {
            let zalsa = database.zalsa();
            self.maybe_changed_after(view, id, zalsa.current_revision());
        }
    }

    fn memo<'z>(&'z self, zalsa: &'z Zalsa, id: Id) -> Option<&'z dyn KeptMemo> {
        let memo =
            self.get_memo_from_table_for(zalsa, id, self.memo_ingredient_index(zalsa, id))?;
        Some(memo)
    }
}

/// What a kept result that was saved read, as it is read when it is kept in memory: from what it said, and what its memo says of the structs it made.
/// `None`, and said, if what was saved cannot be what was kept.
#[cold]
pub(super) fn read_of_saved(
    name: &'static str,
    key: DatabaseKeyIndex,
    header: &MemoHeader,
    said: Vec<(u32, u64, u64)>,
    output_fingerprints: Option<Box<[u64]>>,
) -> Option<crate::variants::Read> {
    #[cfg(feature = "accumulator")]
    if let Some(snapshot) = header.revisions.contribution_snapshot()
        && let Err(error) = snapshot.validate_root(key)
    {
        crate::tracing::diag!(WARN, target: "salsa::variants", query = name, %error, "a kept contribution graph has the wrong root");
        return None;
    }
    let keys = said
        .into_iter()
        .map(|(ingredient, id, held)| {
            let ingredient = (ingredient <= IngredientIndex::MAX_INDEX)
                .then(|| IngredientIndex::new(ingredient))?;
            Some((
                DatabaseKeyIndex::new(ingredient, Id::try_from_bits(id)?),
                held,
            ))
        })
        .collect::<Option<Vec<_>>>();
    let Some(keys) = keys else {
        crate::tracing::diag!(WARN, target: "salsa::variants", query = name, "a kept read names an ingredient or an id that cannot be one");
        return None;
    };
    let mut read: crate::variants::Read = keys.into_iter().collect();
    #[cfg(feature = "accumulator")]
    {
        read.contribution_snapshot = header.revisions.contribution_snapshot().cloned();
        read.contributors = header.revisions.contributors().map(|edges| {
            accumulator_graph::ContributorLinks::Persisted(std::sync::Arc::from(edges))
        });
    }
    if let Some(fingerprints) = output_fingerprints {
        let Some(outputs) = crate::variants::TrackedOutputs::from_saved(
            key,
            header.revisions.tracked_struct_ids(),
            fingerprints,
        ) else {
            crate::tracing::diag!(WARN, target: "salsa::variants", query = name, "a kept result has an invalid output guard count");
            return None;
        };
        read.outputs = Some(outputs);
    }
    crate::variants::DECODED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Some(read)
}
