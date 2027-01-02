//! Keeping the results of a flip of a query that said what they read.
//!
//! What is kept is said of the query's types through [`KeepSource`] and [`KeptMemo`], which [`keep_variants`] is generic over: it is compiled
//! for each query, with nothing erased.

use crate::Database;
use crate::Id;
use crate::function::layers::Layers;
use crate::function::memo::MemoHeader;
use crate::function::sync::{ClaimResult, Reentrancy};
#[cfg(feature = "accumulator")]
use crate::function::{accumulator_graph, contribution_snapshot};
use crate::ingredient_cache::Bound;
use crate::key::DatabaseKeyIndex;
use crate::zalsa::ZalsaDatabase;
use crate::zalsa::{IngredientIndex, Zalsa};
use crate::zalsa_local::{Reads, Survey};

/// A memo as keeping sees it: its header, whether it holds a value or bytes, and the structs its value names.
pub(super) trait KeptMemo {
    type Db: Database;

    fn header(&self) -> &MemoHeader<Self::Db>;
    fn holds_value(&self) -> bool;
    fn holds_bytes(&self) -> bool;
    /// The ids the value holds, decoded from its bytes if it is not in memory; `None` if it cannot be.
    fn written(&self, zalsa: &Zalsa<Self::Db>) -> Option<Vec<Id<crate::table::column::Many>>>;
}

/// A query as keeping sees it.
pub(super) trait KeepSource<Db: Database> {
    /// The memos of the query.
    type Memo: KeptMemo<Db = Db>;

    fn persists(&self) -> bool;
    fn name(&self) -> &'static str;
    #[cfg(feature = "accumulator")]
    fn index(&self) -> IngredientIndex;
    fn layers(&self) -> &Layers<Db>;
    /// The keys of the memos that a layer being recorded has, or a log of.
    fn recorded_keys(&self) -> Vec<Id>;
    /// The ingredient that owns the page of `key`, a key of this query.
    fn owner_of_key(&self, zalsa: &Zalsa<Db>, key: Id) -> IngredientIndex;
    /// Claims the query at `key` if nothing is computing it, as [`SyncTable::try_claim`] does, or says that it is not to be had: the
    /// struct is gone, or the query is being computed.
    fn try_claim<'s, 'db>(
        &'db self,
        zalsa: &'db Zalsa<Db>,
        zalsa_local: Survey<'s, 'db, Db>,
        key: Id,
        reentrant: Reentrancy,
    ) -> Option<ClaimResult<'s, 'db, Db, Reads, ()>>;
    /// Verify, running nothing, that the result of `id` is the answer to the values in force.
    fn verify(&self, database: &Db, zalsa_local: Survey<'_, '_, Db>, id: Id);
    fn memo<'z>(&'z self, zalsa: &'z Zalsa<Db>, id: Id) -> Option<&'z Self::Memo>;
}

pub(super) fn keep_variants<'db, Db: Database, S: KeepSource<Db>>(
    source: &'db S,
    own: &'db Db,
    mut zalsa_local: Survey<'_, 'db, Db>,
    pass: &crate::variants::KeepPass<Db>,
) -> (u64, u64) {
    let (persist, name, layers) = (source.persists(), source.name(), source.layers());
    // Only what the accumulators of a query are saved with is asked of the query by its index.
    #[cfg(feature = "accumulator")]
    let index = source.index();
    let database = own;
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
    let mut keys = source.recorded_keys();
    keys.sort_unstable();
    keys.dedup();
    // A query nothing has asked for yet has no key.
    if keys.is_empty() {
        return (0, 0);
    }
    for id in keys {
        // The key first: one that is an interned value an earlier flip of this layer asked for, and nothing has since, is validated for this revision before
        // anything reads it, and one whose slot another value has is no key of anything.
        let key_index = source.owner_of_key(zalsa, id);
        let key_ingredient = zalsa.ingredient_at(key_index);
        if !key_ingredient.key_is_there(id) {
            continue;
        }
        // Verified, running nothing: a memo is kept as the answer to the values in force, and one computed before they were written, and not asked for since,
        // is the answer to the values before them.
        source.verify(own, zalsa_local.reborrow(), id);
        // A metadata-only native memo can be current while a scalar
        // reader still needs to reconstruct its value. Hold the creator's
        // claim while capturing fields, rather than assuming verification
        // alone prevents a concurrent reconstruction from writing them.
        let Some(ClaimResult::Claimed(mut capture_claim)) =
            source.try_claim(zalsa, zalsa_local.reborrow(), id, Reentrancy::Deny)
        else {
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
            && (memo.header().was_cycle_participant(zalsa.reading())
                || memo
                    .header()
                    .revisions
                    .out_of_date(std::sync::atomic::Ordering::Acquire)
                || (memo
                    .header()
                    .revisions
                    .accumulated(zalsa.reading())
                    .is_none()
                    && zalsa.cutoff_of(index).is_none()
                    && memo
                        .header()
                        .tracked_output_ids(zalsa.reading())
                        .next()
                        .is_none()))
        {
            continue;
        }
        let replay = memo.header().accumulator_replay_reason(zalsa);
        #[cfg(feature = "accumulator")]
        let (replay, contributors) = {
            let contributors = (!persist
                || replay.is_some()
                || (zalsa.has_accumulators()
                    && memo
                        .header()
                        .tracked_output_ids(zalsa.reading())
                        .next()
                        .is_some()))
            .then(|| {
                accumulator_graph::AccumulatorGraph::capture_current(
                    database,
                    capture_claim.zalsa_local(),
                    memo.header(),
                    pass,
                )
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
            || (memo
                .header()
                .tracked_output_ids(zalsa.reading())
                .next()
                .is_some()
                && !can_keep_outputs)
        {
            continue;
        }
        let crate::zalsa_local::QueryOriginRef::Derived(edges) =
            memo.header().origin(zalsa.reading())
        else {
            continue;
        };
        let outputs = if memo
            .header()
            .tracked_output_ids(zalsa.reading())
            .next()
            .is_some()
        {
            let Some(outputs) = crate::variants::TrackedOutputs::capture(&capture_claim) else {
                continue;
            };
            Some(outputs)
        } else {
            None
        };
        // What it read of queries that are not saved is what those read, and so on down to what is.
        // In the order they were read: an interned slot is validated, as verification validates it, before what is keyed by it is asked.
        let mut in_order: Vec<crate::zalsa_local::QueryEdge> = Vec::new();
        #[cfg(feature = "accumulator")]
        if let Some(capture) = &contributors {
            // Verify queries in the retained execution order before any
            // fields from an unordered set that their producers may update.
            in_order.extend(capture.links.edges().iter().copied());
        }
        in_order.extend(edges.iter());
        let mut values = crate::variants::Read::new();
        values.outputs = outputs;
        if key_ingredient.answers_without_a_revision() && !key_ingredient.is_persistable() {
            // Even a query that never reads its argument must not save a
            // variant keyed by an identity that will not survive restart.
            values.own_native.push(DatabaseKeyIndex::new(key_index, id));
        }
        #[cfg(feature = "accumulator")]
        let values = {
            let mut values = values;
            values.contributors = contributors.as_ref().map(|capture| capture.links.clone());
            values
        };
        #[cfg(feature = "accumulator")]
        let mut read = Some(values);
        #[cfg(not(feature = "accumulator"))]
        let read = Some(values);
        #[cfg(feature = "accumulator")]
        let snapshot = (zalsa.has_accumulators()
            && (!persist || {
                // A scalar result carrying tracked handles still requires the
                // native creators to establish live fields before publication.
                memo.written(zalsa).is_some_and(|ids| {
                    ids.into_iter().all(|id| {
                        !zalsa
                            .ingredient_at(zalsa.ingredient_index(id))
                            .is_tracked_struct()
                    })
                })
            }))
        .then(|| {
            contribution_snapshot::ContributionSnapshot::capture(
                database,
                capture_claim.zalsa_local(),
                DatabaseKeyIndex::new(index, id),
                memo.header(),
                pass,
                zalsa.reading(),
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
        #[cfg(feature = "accumulator")]
        let (through_contributors, bypassed) = (
            contributors.is_some(),
            contributors
                .as_ref()
                .map(|capture| capture.bypassed_keys.clone())
                .unwrap_or_default(),
        );
        #[cfg(not(feature = "accumulator"))]
        let (through_contributors, bypassed) = (false, crate::hash::FxHashSet::default());
        // What it read of queries that are not saved is what those read, and so on down to what is, each worked out once for the pass.
        let read = read.and_then(|mut read| {
            let items = pass
                .reads()
                .items(database, capture_claim.zalsa_local(), pass, through_contributors, in_order)?;
            read.set_items(items, bypassed);
            if read.is_keepable() {
                Some(read)
            } else {
                crate::tracing::diag!(DEBUG, target: "salsa::variants", query = name, "a result is not kept: it read what has no number for its value, or an identity that is gone");
                None
            }
        });
        // And every struct the value holds a handle to, however deep: the result is only that while each is the struct it was.
        let read = read.and_then(|mut read| {
            // A native variant is only a contribution header. Its return
            // value has no codec and will not be published during reuse.
            if !persist {
                return Some(read);
            }
            for held in memo.written(zalsa)? {
                let index = zalsa.ingredient_index(held);
                let ingredient = zalsa.ingredient_at(index);
                if ingredient.is_tracked_struct() {
                    read.push((
                        crate::key::DatabaseKeyIndex::new(index, held.erase()),
                        pass.fingerprint(
                            database,
                            capture_claim.zalsa_local(),
                            crate::key::DatabaseKeyIndex::new(index, held.erase()),
                        )?,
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
    type Db = C::DbView;

    fn header(&self) -> &MemoHeader<C::DbView> {
        &self.header
    }

    fn holds_value(&self) -> bool {
        super::memo::Memo::holds_value(self)
    }

    fn holds_bytes(&self) -> bool {
        self.spilled().is_some()
    }

    fn written(&self, zalsa: &Zalsa<C::DbView>) -> Option<Vec<Id<crate::table::column::Many>>> {
        // A value that is not saved has none to tell of.
        if !C::PERSIST {
            return None;
        }
        let mut written = crate::variants::Written::default();
        match self.value(zalsa) {
            Some(value) => {
                C::held(value, &mut written);
                Some(written.finish())
            }
            None => {
                let table = crate::rows::RowsIngredient::table_of(zalsa);
                let decoded = C::deserialize(
                    &crate::rows::RowReader::new(&table),
                    &mut rmp_serde::Deserializer::from_read_ref(
                        self.encoded(zalsa.spill())?.as_ref(),
                    ),
                )
                .ok()?;
                C::held(&decoded, &mut written);
                Some(written.finish())
            }
        }
    }
}

impl<C: super::Inputs> KeepSource<C::DbView> for super::IngredientImpl<C> {
    type Memo = super::memo::Memo<C>;

    fn persists(&self) -> bool {
        C::PERSIST
    }

    fn name(&self) -> &'static str {
        C::DEBUG_NAME
    }

    #[cfg(feature = "accumulator")]
    fn index(&self) -> IngredientIndex {
        self.index.erase()
    }

    fn owner_of_key(&self, zalsa: &Zalsa<C::DbView>, key: Id) -> IngredientIndex {
        // A key this query recorded of its own: it is of the struct it was made from.
        crate::ingredient::Ingredient::owner_of_key(self, zalsa, key.of_kind())
    }

    fn recorded_keys(&self) -> Vec<Id> {
        let mut keys = self.deleted_entries.recorded_ids();
        keys.extend(self.layers.created_keys());
        keys
    }

    fn layers(&self) -> &Layers<C::DbView> {
        &self.layers
    }

    fn try_claim<'s, 'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        zalsa_local: Survey<'s, 'db, C::DbView>,
        key: Id,
        reentrant: Reentrancy,
    ) -> Option<ClaimResult<'s, 'db, C::DbView, Reads, ()>> {
        let (tag, slot) = self.memo_slot_tagged(zalsa, key).ok()?;
        self.sync_table
            .try_claim(zalsa, zalsa_local, tag.many(), slot.claim_cell(), reentrant)
    }

    fn verify(&self, database: &C::DbView, zalsa_local: Survey<'_, '_, C::DbView>, id: Id) {
        Self::maybe_changed_after(
            Bound::of_own(database, self),
            database,
            zalsa_local,
            id,
            database.zalsa().current_revision(),
        );
    }

    fn memo<'z>(&'z self, zalsa: &'z Zalsa<C::DbView>, id: Id) -> Option<&'z Self::Memo> {
        let memo = self.get_memo_for_erased(zalsa, id)?;
        Some(memo)
    }
}

/// What a kept result that was saved read, as it is read when it is kept in memory: from what it said, and what its memo says of the structs it made.
/// `None`, and said, if what was saved cannot be what was kept.
#[cold]
pub(super) fn read_of_saved<Db: Database>(
    name: &'static str,
    key: DatabaseKeyIndex,
    header: &MemoHeader<Db>,
    said: Vec<(u32, u64, u64)>,
    output_fingerprints: Option<Box<[u64]>>,
    reading: crate::reading::Reading<'_, Db>,
) -> Option<crate::variants::Read<Db>> {
    #[cfg(feature = "accumulator")]
    if let Some(snapshot) = header.revisions.contribution_snapshot(reading)
        && let Err(error) = snapshot.validate_root(key)
    {
        crate::tracing::diag!(WARN, target: "salsa::variants", query = name, %error, "a kept contribution graph has the wrong root");
        return None;
    }
    let keys = said
        .into_iter()
        .map(|(ingredient, id, held)| {
            let ingredient = IngredientIndex::admit(ingredient)?;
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
    let mut read: crate::variants::Read<Db> = keys.into_iter().collect();
    #[cfg(feature = "accumulator")]
    {
        read.contribution_snapshot = header.revisions.contribution_snapshot(reading).cloned();
        read.contributors = header.revisions.contributors(reading).map(|edges| {
            accumulator_graph::ContributorLinks::Persisted(std::sync::Arc::from(edges))
        });
    }
    if let Some(fingerprints) = output_fingerprints {
        let Some(outputs) = crate::variants::TrackedOutputs::from_saved(
            key,
            header.revisions.tracked_struct_ids(reading),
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
