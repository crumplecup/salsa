use std::borrow::Cow;
use std::ptr::NonNull;

use crate::views::DatabaseDownCaster;
use crate::zalsa::{IngredientIndex, ZalsaDatabase};
use crate::zalsa_local::CancellationToken;
use crate::{Durability, Revision};

#[derive(Copy, Clone)]
#[repr(transparent)]
pub struct RawDatabase<'db> {
    pub(crate) ptr: NonNull<()>,
    _marker: std::marker::PhantomData<&'db dyn Database>,
}

impl<'db, Db: Database + ?Sized> From<&'db Db> for RawDatabase<'db> {
    #[inline]
    fn from(db: &'db Db) -> Self {
        RawDatabase {
            ptr: NonNull::from(db).cast(),
            _marker: std::marker::PhantomData,
        }
    }
}

impl<'db, Db: Database + ?Sized> From<&'db mut Db> for RawDatabase<'db> {
    #[inline]
    fn from(db: &'db mut Db) -> Self {
        RawDatabase {
            ptr: NonNull::from(db).cast(),
            _marker: std::marker::PhantomData,
        }
    }
}

/// The trait implemented by all Salsa databases.
/// You can create your own subtraits of this trait using the `#[salsa::db]`(`crate::db`) procedural macro.
pub trait Database: Send + ZalsaDatabase + AsDynDatabase {
    /// Enforces the configured eviction policies for all tracked functions.
    ///
    /// Like [`Self::trigger_lru_eviction`], this cancels running queries and
    /// waits for outstanding snapshots to be dropped.
    #[cfg(feature = "salsa_unstable")]
    fn trigger_eviction(&mut self) {
        self.trigger_lru_eviction();
    }

    /// Enforces current eviction limits, evicting entries if necessary.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers
    /// cancellation. If you invoke it while a snapshot exists, it
    /// will block until that snapshot is dropped -- if that snapshot
    /// is owned by the current thread, this could trigger deadlock.
    fn trigger_lru_eviction(&mut self) {
        let zalsa_mut = self.zalsa_mut();
        zalsa_mut.evict_lru();
    }

    /// For each query, how many memos hold a value in memory; and, if `drop`, drop them, one
    /// query at a time, calling `after` with the query's name and the count when each is done. The
    /// queries run again when something reads what was dropped.
    ///
    /// **WARNING:** Dropping values triggers cancellation, just like an ordinary
    /// write. Read-only inspection cancels other handles if any exist; with a sole
    /// handle it does not advance cancellation state or the database revision.
    #[cfg(feature = "persistence")]
    fn values_in_memory(
        &mut self,
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        after: &mut dyn FnMut(&'static str, u64),
    ) {
        let zalsa_mut = if drop {
            self.zalsa_mut()
        } else {
            self.zalsa_mut_for_inspection()
        };
        zalsa_mut.values_in_memory(drop, include_persisted, only, |query, held| {
            after(query, held)
        });
    }

    /// Says to `tracer` every handle that this database keeps, in the memos of its queries and in the fields of
    /// its tracked and interned structs, so that a collection of what the handles name can keep exactly those.
    /// Nothing is run, decoded or changed.
    ///
    /// That is every place a handle tied to the database lifetime can be held: an input's fields and an
    /// accumulator's contributions are `'static`, and the arguments of a query are `SalsaValue`s.
    ///
    /// **WARNING:** Cancels other database handles if any exist. With a sole handle,
    /// inspection does not advance cancellation state or the database revision.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn trace_handles(&mut self, tracer: &mut dyn crate::Tracer) {
        self.zalsa_mut_for_inspection().trace_handles(tracer);
    }

    /// Collect these keys and the tracked identities created by queries keyed by them,
    /// transitively. Uses existing memo producer records without executing queries or
    /// decoding values. Does not follow reads, interned fields or composite arguments.
    /// Missing producer memos (including non-persisted ones after restore) add no keys.
    /// All keys must belong to this database. An empty list selects nothing.
    ///
    /// **WARNING:** Cancels other database handles if any exist. With a sole handle,
    /// inspection does not advance cancellation state or the database revision.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn tracked_output_keys(&mut self, inputs: &[crate::Id]) -> Vec<crate::Id> {
        self.zalsa_mut_for_inspection().tracked_output_keys(inputs)
    }

    /// Forget every memo keyed directly by these ids: the memo is removed, with the tracked structs it made, and
    /// whatever read it finds "no memo, so changed" and does not run it. For ids of things that no longer
    /// exist, such as the items of a module a cfg flipped away: a memo keyed by one runs against a module that is
    /// gone, which is a panic. Returns how many memos were forgotten.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn forget_memos_for_inputs(&mut self, inputs: &[crate::Id]) -> u64 {
        self.zalsa_mut().forget_memos_for_inputs(inputs)
    }

    /// Keep the memos that queries replace when they run again, from now until `end_memo_layer`.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn record_memo_layer(&mut self) {
        self.zalsa_mut().record_memo_layer();
    }

    /// Put back the memos that were replaced since `record_memo_layer`, as they were, and give back the ones they replaced.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn end_memo_layer(&mut self) -> crate::zalsa::MemoLayer {
        self.zalsa_mut().end_memo_layer()
    }

    /// Say that what the ingredients hold is what a save wrote: the next save finds unchanged the ingredients nothing is done in after this, as one after a restore does, and a
    /// caller that keeps the encoding of the save it made can keep it of those.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn mark_saved(&mut self) {
        for ingredient in self.zalsa_mut().ingredients() {
            ingredient.as_persist().mark_restored();
        }
    }

    /// Swap a layer's memos with the ones in their slots.
    /// Panics with [`crate::MemoLayerSwapError`] if the layer belongs to another storage.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[track_caller]
    fn swap_memo_layer(&mut self, layer: crate::zalsa::MemoLayer) -> crate::zalsa::MemoLayer {
        self.zalsa_mut().swap_memo_layer(layer)
    }

    /// Swap a layer owned by this storage, returning a foreign layer in a typed error.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[track_caller]
    fn try_swap_memo_layer(
        &mut self,
        layer: crate::MemoLayer,
    ) -> Result<crate::MemoLayer, crate::MemoLayerSwapError> {
        self.zalsa_mut().try_swap_memo_layer(layer)
    }

    /// Forget every query result whose value changed after `revision`: what a cfg that was flipped and flipped
    /// back made of the crate while it was flipped. A value that did not change is kept, and is valid when the
    /// cfg is back; one that did is a flipped state's, and is not verified or saved. Memos that are inputs'
    /// fields, or hold a value another query assigned, are not touched. Returns how many were forgotten.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn forget_memos_changed_after(&mut self, revision: crate::Revision) -> u64 {
        self.zalsa_mut().forget_memos_changed_after(revision)
    }

    /// Every key the named queries hold a memo for (see `Zalsa::memo_keys`). For finding what a persisted
    /// query holds that no longer exists, without asking the query.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn memo_keys(&mut self, only: &[&str]) -> Vec<crate::Id> {
        self.zalsa_mut_for_inspection().memo_keys(only)
    }

    /// Show, without running a query, which memos cannot be out of date in the current revision, and mark them verified, as a shallow
    /// verification does. A memo is shown so when every input it read last changed no later than it was verified, and every query it
    /// read is shown so in turn: the rule of verification, applied to every memo at once from the bottom. A memo that cannot be shown
    /// so is left for verification to walk as it would have, so what this does is only what verification would have done, and what
    /// it costs a memo that is certified is nothing. See [`crate::certify`].
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn certify_unchanged_memos(&mut self) -> crate::CertifyReport {
        crate::certify::certify(self.zalsa_mut_for_inspection())
    }

    /// How many slots each named struct (interned or tracked) holds, for saying what grows. Reads nothing.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn struct_slots(&self, only: &[&str]) -> Vec<(&'static str, u64)> {
        self.zalsa().struct_slots(only)
    }

    /// What became of `id`: a tracked struct that a query stopped making is deleted, and its slot is reused for
    /// another with the next generation. Nothing of the struct is read, so this is for asking about an id that
    /// may name something that is gone, as an item's id does of its module. Every other id exists.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn existence(&self, id: crate::Id) -> crate::Existence {
        let zalsa = self.zalsa();
        zalsa
            .lookup_ingredient(zalsa.ingredient_index(id))
            .existence(zalsa, id)
    }

    /// Return exact input keys with a value in one of the named queries, verified
    /// and final in the current revision. Encoded values count; empty `only` matches
    /// all queries. Does not execute, validate or decode queries, or follow edges.
    /// Missing, stale and provisional memos are excluded. Keys must belong to this
    /// database; each matching key is returned once, in input order.
    ///
    /// **WARNING:** Cancels other database handles if any exist. With a sole handle,
    /// inspection does not advance cancellation state or the database revision.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn cached_query_keys(&mut self, inputs: &[crate::Id], only: &[&str]) -> Vec<crate::Id> {
        self.zalsa_mut_for_inspection()
            .cached_query_keys(inputs, only)
    }

    /// Like [`Self::values_in_memory`], restricted to query memos keyed directly by `inputs`.
    /// Pass input IDs from this database. An empty list selects nothing; dependency edges,
    /// tracked identities and composite query keys are not followed.
    ///
    /// **WARNING:** Dropping values triggers cancellation, just like an ordinary
    /// write. Read-only inspection cancels other handles if any exist; with a sole
    /// handle it does not advance cancellation state or the database revision.
    #[cfg(feature = "persistence")]
    fn values_in_memory_for_inputs(
        &mut self,
        inputs: &[crate::Id],
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        after: &mut dyn FnMut(&'static str, u64),
    ) {
        let zalsa_mut = if drop {
            self.zalsa_mut()
        } else {
            self.zalsa_mut_for_inspection()
        };
        zalsa_mut.values_in_memory_for_inputs(inputs, drop, include_persisted, only, after);
    }

    /// Drop the values of every query that is not persisted: what a query computes again when
    /// something reads it, and that a saved state does not hold. Returns how many were dropped.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[cfg(feature = "persistence")]
    fn drop_regenerable_values(&mut self) -> u64 {
        let mut dropped = 0;
        self.values_in_memory(true, false, &[], &mut |_, held| dropped += held);
        dropped
    }

    /// Write the values of persisted memos to the spill store (see [`crate::set_spill_store`]) and
    /// drop them from memory: the next query that reads one finds it valid and reads its value back.
    /// Use [`crate::SpillError::catch`] around subsequent top-level query calls
    /// to receive failures to read or decode the spilled values.
    /// Encoding failures leave those values resident. Storage errors panic with
    /// a [`crate::SpillWriteError`] payload; use [`Self::try_spill_persisted`]
    /// to receive encoding and storage failures as typed errors.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[track_caller]
    #[cfg(feature = "persistence")]
    fn spill_persisted(&mut self) -> crate::SpillReport {
        let zalsa_mut = self.zalsa_mut();
        zalsa_mut.spill_persisted()
    }

    /// Like [`Self::spill_persisted`], restricted to query memos keyed directly by `inputs`.
    /// Pass input IDs from this database. An empty list selects nothing; dependency edges,
    /// tracked identities and composite query keys are not followed. Without a spill store,
    /// persisted values remain resident.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[track_caller]
    #[cfg(feature = "persistence")]
    fn spill_persisted_for_inputs(&mut self, inputs: &[crate::Id]) -> crate::SpillReport {
        self.zalsa_mut().spill_persisted_for_inputs(inputs)
    }

    /// Write and flush persisted payloads before releasing them from memory.
    ///
    /// Encoding, write and flush failures preserve all selected payloads and their
    /// owner links for retry. Foreign errors retain their source chains and the
    /// error records this caller, forwarded through `#[track_caller]` helpers.
    /// Without a store, this succeeds with an empty report and retains all values.
    /// Store writes may be partial after a failure; they are overwritten on retry.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[track_caller]
    #[cfg(feature = "persistence")]
    fn try_spill_persisted(&mut self) -> Result<crate::SpillReport, crate::SpillWriteError> {
        self.zalsa_mut().try_spill_persisted()
    }

    /// Like [`Self::try_spill_persisted`], restricted to memos keyed directly by
    /// these input IDs. An empty list selects nothing and does not flush the store.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[track_caller]
    #[cfg(feature = "persistence")]
    fn try_spill_persisted_for_inputs(
        &mut self,
        inputs: &[crate::Id],
    ) -> Result<crate::SpillReport, crate::SpillWriteError> {
        self.zalsa_mut().try_spill_persisted_for_inputs(inputs)
    }

    /// A "synthetic write" causes the system to act *as though* some
    /// input of durability `durability` has changed, triggering a new revision.
    /// This is mostly useful for profiling scenarios.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers
    /// cancellation. If you invoke it while a snapshot exists, it
    /// will block until that snapshot is dropped -- if that snapshot
    /// is owned by the current thread, this could trigger deadlock.
    ///
    /// # Panics
    ///
    /// Panics if `durability` is [`Durability::NEVER_CHANGE`].
    fn synthetic_write(&mut self, durability: Durability) {
        let zalsa_mut = self.zalsa_mut();
        zalsa_mut.new_revision();
        zalsa_mut.runtime_mut().report_tracked_write(durability);
    }

    /// This method cancels all outstanding computations.
    /// If you invoke it while a snapshot exists, it
    /// will block until that snapshot is dropped -- if that snapshot
    /// is owned by the current thread, this could trigger deadlock.
    fn trigger_cancellation(&mut self) {
        let _ = self.zalsa_mut();
    }

    /// The proof that nothing else is using this database: no other handle, no running query, and no
    /// borrow of it, so nothing that borrowed from it is alive.
    ///
    /// It cancels the other handles, and waits for them, as [`Self::trigger_cancellation`] does, and
    /// then holds the exclusive borrow of the database for as long as the proof is held. What needs
    /// that to be so, as freeing what was interned outside the database does, takes the proof and not
    /// a promise.
    ///
    /// # Panics
    ///
    /// As [`Self::trigger_cancellation`] can deadlock, so can this, if a snapshot of this database is
    /// owned by the current thread.
    fn exclusive(&mut self) -> Exclusive<'_> {
        let zalsa = self.zalsa_mut();
        zalsa.end_scratch_epoch();
        Exclusive {
            #[cfg(feature = "persistence")]
            zalsa,
            #[cfg(not(feature = "persistence"))]
            _borrow: std::marker::PhantomData,
        }
    }

    /// Retrieves a [`CancellationToken`] for the current database handle.
    fn cancellation_token(&self) -> CancellationToken {
        self.zalsa_local().cancellation_token()
    }

    /// Reports that the query depends on some state unknown to salsa.
    ///
    /// Queries which report untracked reads will be re-executed in the next
    /// revision.
    fn report_untracked_read(&self) {
        let (zalsa, zalsa_local) = self.zalsas();
        zalsa_local.report_untracked_read(zalsa.current_revision())
    }

    /// Return the "debug name" (i.e., the struct name, etc) for an "ingredient",
    /// which are the fine-grained components we use to track data. This is intended
    /// for debugging and the contents of the returned string are not semver-guaranteed.
    ///
    /// Ingredient indices can be extracted from [`DatabaseKeyIndex`](`crate::DatabaseKeyIndex`) values.
    fn ingredient_debug_name(&self, ingredient_index: IngredientIndex) -> Cow<'_, str> {
        Cow::Borrowed(
            self.zalsa()
                .lookup_ingredient(ingredient_index)
                .debug_name(),
        )
    }

    /// Starts unwinding the stack if the current revision is cancelled.
    ///
    /// This method can be called by query implementations that perform
    /// potentially expensive computations, in order to speed up propagation of
    /// cancellation.
    ///
    /// Cancellation will automatically be triggered by salsa on any query
    /// invocation.
    ///
    /// This method should not be overridden by `Database` implementors. A
    /// `salsa_event` is emitted when this method is called, so that should be
    /// used instead.
    fn unwind_if_revision_cancelled(&self) {
        let (zalsa, zalsa_local) = self.zalsas();
        zalsa.unwind_if_revision_cancelled(zalsa_local);
    }

    /// Execute `op` with the database in thread-local storage for debug print-outs.
    #[inline(always)]
    fn attach<R>(&self, op: impl FnOnce(&Self) -> R) -> R
    where
        Self: Sized,
    {
        crate::attach::attach(self, || op(self))
    }

    #[cold]
    #[inline(never)]
    #[doc(hidden)]
    fn zalsa_register_downcaster(&self) -> DatabaseDownCaster<dyn Database> {
        *self.zalsa().views().downcaster_for::<dyn Database>()
        // The no-op downcaster is special cased in view caster construction.
    }

    #[doc(hidden)]
    #[inline(always)]
    fn downcast(&self) -> &dyn Database
    where
        Self: Sized,
    {
        // No-op
        self
    }
}

/// Upcast to a `dyn Database`.
///
/// Only required because upcasting does not work for unsized generic parameters.
pub trait AsDynDatabase {
    fn as_dyn_database(&self) -> &dyn Database;
}

impl<T: Database> AsDynDatabase for T {
    #[inline(always)]
    fn as_dyn_database(&self) -> &dyn Database {
        self
    }
}

/// The ids of the tracked structs of the ingredient named `name` that exist, without reading any of them: what a state that
/// was restored holds of a struct before the query that makes it again has.
#[cfg(feature = "persistence")]
pub fn live_struct_ids<Db: ?Sized + Database>(db: &Db, name: &str) -> Vec<crate::Id> {
    db.zalsa().live_struct_ids(name)
}

pub fn current_revision<Db: ?Sized + Database>(db: &Db) -> Revision {
    db.zalsa().current_revision()
}

/// The value of type `T` that belongs to this database: made with `T::default()` the first time it is asked for,
/// shared by the database's handles, and dropped with it.
#[cfg(feature = "persistence")]
pub fn extension<T: std::any::Any + Send + Sync + Default, Db: ?Sized + Database>(
    db: &Db,
) -> std::sync::Arc<T> {
    db.zalsa().extension::<T>()
}

#[cfg(feature = "persistence")]
mod persistence {
    use crate::plumbing::Ingredient;
    use crate::save::SaveContext;
    use crate::zalsa::Zalsa;
    use crate::{Database, IngredientIndex, Runtime};

    use std::fmt;

    use serde::de::{self, DeserializeSeed, SeqAccess};
    use serde::ser::SerializeMap;

    impl dyn Database {
        /// Say how to tell what a key of a kind holds now (see `salsa::keyed::read_of`): `describe` gives a number for what the key, read under a scope, holds in the
        /// values in force, the same for the same, and a number for a key nothing holds too; `None` for what it cannot tell. A result that read keys no one describes
        /// is not kept (see [`Self::keep_variants`](crate::Database#method.keep_variants)). It reads what it reads without being depended on.
        pub fn describe_keys<View: ?Sized + std::any::Any>(
            &mut self,
            kind: u32,
            describe: fn(&View, crate::Id, crate::Id) -> Option<u64>,
        ) {
            let describer: std::sync::Arc<crate::keyed::Describer> =
                std::sync::Arc::new(move |db: &dyn Database, scope, key| {
                    let view = crate::views::try_view::<View>(db)?;
                    describe(view, scope, key)
                });
            crate::keyed::KeyedIngredient::describe(self.zalsa(), kind, describer);
        }

        /// Say which kept results the pass that just ended had no use for: one that was neither computed nor given back since the last call, and is not marked, is idle
        /// since the current revision. A host calls it when a pass that asks what it asks has completed, so that what a cleanup drops first is what has gone longest
        /// unused. Returns how many were marked now.
        pub fn age_kept_results(&self) -> u64 {
            let zalsa = self.zalsa();
            let now = zalsa.current_revision().as_usize() as u64;
            let marked = zalsa
                .ingredients()
                .filter_map(|ingredient| ingredient.as_layered())
                .map(|layered| layered.age_kept(now))
                .sum();
            crate::variants::MARKED.fetch_add(marked, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(INFO, target: "salsa::variants", marked, now, "kept results the pass had no use for are marked idle");
            marked
        }

        /// Since which revision each kept result has been idle, `None` for one in use.
        pub fn kept_idle_since(&self) -> Vec<Option<u64>> {
            let mut found = Vec::new();
            for layered in self
                .zalsa()
                .ingredients()
                .filter_map(|ingredient| ingredient.as_layered())
            {
                layered.kept_idle_since(&mut found);
            }
            found
        }

        /// Keep, by what each read, the results the layer being recorded has computed, while the values they read are in force: called before what a flip wrote is
        /// written back. A kept result is given back in place of running its query when everything it read holds what it held.
        ///
        /// Runs nothing: a result that read something not current is not kept. Serializing a value may need the database attached, which is the caller's to do.
        pub fn keep_variants(&self) {
            self.keep_variants_in(&crate::variants::KeepPass::begin());
        }

        /// As [`Self::keep_variants`], in a pass that the caller keeps, to say afterwards what the pass did.
        #[doc(hidden)]
        pub fn keep_variants_in(&self, pass: &crate::variants::KeepPass) {
            let started = std::time::Instant::now();
            let (mut kept, mut not_kept) = (0_u64, 0_u64);
            crate::function::maybe_changed_after::running_nothing(|| {
                for (said, not) in crate::ingredient::Linked::all(self)
                    .filter_map(|linked| linked.keep_variants(pass))
                {
                    kept += said;
                    not_kept += not;
                }
            });
            crate::tracing::diag!(INFO, target: "salsa::variants", variants_kept = kept, variants_not_kept = not_kept, micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX), "the results of a flip are kept by what they read");
        }

        /// Have a layer put back the fields of the tracked struct `S`, whose fields are of the types of `F` in order, as it puts back memos: what a recorded layer writes
        /// in them is kept in the layer, and what they held before, with when each was last written, is put back. A struct whose fields a layer does not put back is
        /// written back by running again the query that made it, which dates a field with a value it may never have changed from. Returns whether `F` is the fields of
        /// `S`.
        pub fn keep_fields_over_layers<
            S: crate::salsa_struct::SalsaStructInDb,
            F: Clone + 'static,
        >(
            &mut self,
        ) -> bool {
            let zalsa = self.zalsa_mut();
            let indices: Vec<_> = S::lookup_ingredient_index(zalsa).iter().collect();
            indices.into_iter().all(|index| {
                zalsa
                    .lookup_ingredient(index)
                    .as_layered()
                    .is_some_and(|layered| {
                        layered.keep_fields_with(Box::new(<F as Clone>::clone as fn(&F) -> F))
                    })
            })
        }

        /// Verify every persisted memo at the current revision, running again the queries whose
        /// dependencies changed. Call it before [`Self::as_serialize`](crate::Database#method.as_serialize): a memo is saved with the
        /// dependencies of the queries it reads as they are now, and so must be valid as of now.
        pub fn verify_persisted_memos(&self) {
            self.verify_persisted_memos_part(0, 1);
        }

        /// Verify the persisted memos that flattening what they read is enough to verify, for the
        /// ingredients of one part of `parts`: part `part` takes every `parts`th ingredient. It runs
        /// no query, so the parts may run at once; call it for every part before
        /// [`Self::verify_persisted_memos_part`](crate::Database#method.verify_persisted_memos_part), which verifies the rest.
        ///
        /// If the database registers native accumulators, this uses ordinary
        /// verification without executing queries instead of flattening. This
        /// preserves diagnostic changes that are independent of return values.
        /// Queries keyed by tracked structs are left to the ordinary query walk,
        /// which reaches these keys after their creators have been validated.
        pub fn verify_persisted_memos_by_closure_part(&self, part: usize, parts: usize) {
            for (index, linked) in crate::ingredient::Linked::all(self)
                .filter(|linked| linked.ingredient().is_persistable())
                .enumerate()
            {
                if index % parts.max(1) != part {
                    continue;
                }
                linked.verify_persisted_by_closure();
            }
        }

        /// The memos of one part of `parts` of every persisted ingredient: part `part` takes the memos whose
        /// key, as a number, is `part` modulo `parts`: a part does not depend on which memos exist when it looks. Calling it for each part, each from a handle of its own on its own
        /// thread, verifies every memo as [`Self::verify_persisted_memos`](crate::Database#method.verify_persisted_memos) does, with the walks
        /// through what the memos read shared between the threads as queries are.
        pub fn verify_persisted_memos_part(&self, part: usize, parts: usize) {
            for linked in crate::ingredient::Linked::all(self)
                .filter(|linked| linked.ingredient().is_persistable())
            {
                linked.verify_persisted(part, parts);
            }
        }

        /// [`Self::verify_persisted_memos_part`](crate::Database#method.verify_persisted_memos_part) running no query: what each memo read is walked and compared by revision, and a memo that could only be shown
        /// current by running something is left as it is, unverified. A save stores what the run has and calculates nothing.
        pub fn verify_persisted_memos_without_running_part(&self, part: usize, parts: usize) {
            crate::function::maybe_changed_after::running_nothing(|| {
                self.verify_persisted_memos_part(part, parts)
            });
        }

        /// The persisted memos that are not verified in the current revision, found by looking at each once: what a save has to walk. A save that walked every memo
        /// in each of its parts looked at all of them as many times as it had parts, to walk the few that were not current.
        pub fn unverified_persisted_memos(&self) -> Vec<crate::DatabaseKeyIndex> {
            let zalsa = self.zalsa();
            let mut found = Vec::new();
            for ingredient in zalsa
                .ingredients()
                .filter(|ingredient| ingredient.is_persistable())
            {
                ingredient
                    .as_persist()
                    .unverified_persisted(zalsa, &mut found);
            }
            found
        }

        /// [`Self::verify_persisted_memos_without_running_part`](crate::Database#method.verify_persisted_memos_without_running_part) for the memos given, which any share of [`Self::unverified_persisted_memos`](crate::Database#method.unverified_persisted_memos) is.
        pub fn verify_memos_without_running(&self, memos: &[crate::DatabaseKeyIndex]) {
            crate::function::maybe_changed_after::running_nothing(|| {
                for memo in memos {
                    crate::ingredient::Linked::new(self, memo.ingredient_index())
                        .verify_persisted_key(memo.key_index());
                }
            });
        }

        /// Set up every tracked function whose database view has been registered, without calling
        /// any. A tracked function otherwise sets itself up the first time it is called, or when a
        /// restored memo or accumulated value that depends on it is first reached, from the views
        /// registered by then, so calling this is optional. A view that no query taking it has
        /// registered yet must still be registered, with `zalsa_register_downcaster` of its
        /// trait, before a restored memo reaches a function that takes it.
        pub fn init_view_casters(&self) {
            for ingredient in crate::ingredient::LinkedZalsa::all(self.zalsa()) {
                ingredient.init_view_caster();
            }
        }

        /// Say that the persisted tracked function `fingerprint` stands for the tracked function
        /// `query`, both called by the names they are declared with, and taking the same salsa
        /// struct as their only argument.
        ///
        /// A persisted memo that read `query` is then saved as depending on `fingerprint` of the
        /// same argument, not on everything `query` read. It stays valid across an edit that makes
        /// `query` read something else and give the same answer, because `fingerprint` is verified
        /// as a query is: it runs again and, giving the same value as before, does not change.
        ///
        /// The value of `fingerprint` must determine what anything can read of the value of
        /// `query`: if it leaves something out, a memo that read that stays valid when it changes.
        /// `fingerprint` must be asked for, for each argument `query` was, before a save: where it
        /// has not been, the save goes through `query` as before. Returns whether both were found.
        pub fn register_cutoff(&self, query: &str, fingerprint: &str) -> bool {
            let zalsa = self.zalsa();
            let find = |name: &str| {
                zalsa
                    .ingredients()
                    .find(|ingredient| {
                        ingredient.debug_name() == name && ingredient.as_function().is_some()
                    })
                    .map(|ingredient| ingredient.ingredient_index())
            };
            match (find(query), find(fingerprint)) {
                (Some(query), Some(fingerprint)) => {
                    zalsa.register_cutoff(query, fingerprint);
                    true
                }
                _ => false,
            }
        }

        /// Returns a type implementing [`serde::Serialize`], that can be used to serialize the
        /// current state of the database.
        ///
        /// Cancels other workers and waits for their database handles to be dropped.
        /// Use `try_serialize` to retain inner codec errors and their sources.
        ///
        /// The snapshot retains exclusive access until serialization finishes:
        ///
        /// ```compile_fail,E0502
        /// use salsa::Database;
        /// fn overlap(db: &mut dyn Database) {
        ///     let saved = <dyn Database>::as_serialize(db);
        ///     let revision = db.zalsa().current_revision();
        ///     serde_json::to_vec(&saved).unwrap();
        /// }
        /// ```
        pub fn as_serialize(&mut self) -> impl serde::Serialize + '_ {
            SerializeDatabase::new(self)
        }

        /// Serialize a snapshot, retaining codec, spill-read and output errors with their sources.
        ///
        /// The error records this call site. Helpers can forward their caller with
        /// `#[track_caller]`. Custom Serde implementations must themselves retain any
        /// sources; errors already converted to text cannot be recovered.
        ///
        /// Cancels other workers and waits for their database handles to be dropped.
        /// A failed save can leave partial output in the supplied serializer.
        #[track_caller]
        pub fn try_serialize<S>(&mut self, serializer: S) -> Result<S::Ok, crate::SaveError>
        where
            S: serde::Serializer,
            S::Error: Send + Sync + 'static,
        {
            let errors = SaveContext::new();
            let result = serde::Serialize::serialize(
                &SerializeDatabase::with_errors(self, Some(&errors)),
                serializer,
            );
            errors.finish(result)
        }

        /// How large each ingredient that is saved is, in the encoding `encoded_size` measures: the
        /// name of the ingredient and what `encoded_size` says of what is saved of it. This
        /// encodes the whole database once more, so it is for finding out where the size of a
        /// saved database is, not for every save.
        pub fn ingredient_sizes(
            &mut self,
            encoded_size: &dyn Fn(&dyn erased_serde::Serialize) -> usize,
        ) -> Vec<(&'static str, usize)> {
            let zalsa = self.zalsa_mut();
            let inspection = zalsa.exclusive_memos().into_inspection();
            let zalsa = inspection.storage();
            zalsa.begin_save();
            let _ends = zalsa.save_ends();
            // Measured as a binary state is, which is what the sizes are of.
            let _blobs = crate::blob::Writing::enter(true);
            inspection
                .ingredients()
                .filter(|ingredient| ingredient.ingredient_ref().should_serialize(zalsa))
                .map(|ingredient| {
                    let name = ingredient.ingredient_ref().debug_name();
                    let saved = SerializeIngredient(ingredient, None);
                    (name, encoded_size(&saved))
                })
                .collect()
        }

        /// Say how the state this database was restored from cut each ingredient into chunks (by
        /// ingredient index), so that a save can leave to it the entries nothing has changed (see
        /// [`PlannedChunk`](crate::PlannedChunk)). It is used by the next [`Self::save_segments`](crate::Database#method.save_segments).
        pub fn set_chunk_plan(&mut self, plan: Vec<(u32, Vec<crate::chunks::PlannedChunk>)>) {
            self.zalsa_mut().set_chunk_plan(plan);
        }

        /// Save the database as a header and then one serialization per ingredient, in the order a
        /// restore has to read them, so that each can be written (and later reused or read) by
        /// itself and only one is encoded at a time. `header` is given what [`SegmentHeader`]
        /// deserializes; `segment` is given each ingredient with what names it.
        ///
        /// Cancels other workers and waits for their database handles to be dropped.
        pub fn save_segments<E>(
            &mut self,
            header: impl FnOnce(&dyn erased_serde::Serialize) -> Result<(), E>,
            segment: impl FnMut(Segment, &dyn erased_serde::Serialize) -> Result<(), E>,
        ) -> Result<(), E> {
            self.save_segments_with_errors(None, header, segment)
        }

        /// Save segments while retaining inner codec and callback errors and this call site.
        ///
        /// Like `save_segments`, callbacks serialize synchronously. On error,
        /// output already written by earlier callbacks remains the caller's responsibility.
        #[track_caller]
        pub fn try_save_segments<E>(
            &mut self,
            header: impl FnOnce(&dyn erased_serde::Serialize) -> Result<(), E>,
            segment: impl FnMut(Segment, &dyn erased_serde::Serialize) -> Result<(), E>,
        ) -> Result<(), crate::SaveError>
        where
            E: Into<Box<dyn std::error::Error + Send + Sync>>,
        {
            let errors = SaveContext::new();
            let result = self.save_segments_with_errors(Some(&errors), header, segment);
            errors.finish(result)
        }

        fn save_segments_with_errors<E>(
            &mut self,
            errors: Option<&SaveContext>,
            header: impl FnOnce(&dyn erased_serde::Serialize) -> Result<(), E>,
            mut segment: impl FnMut(Segment, &dyn erased_serde::Serialize) -> Result<(), E>,
        ) -> Result<(), E> {
            let zalsa = self.zalsa_mut();
            let inspection = zalsa.exclusive_memos().into_inspection();
            let zalsa = inspection.storage();
            zalsa.begin_save();
            let _ends = zalsa.save_ends();
            // Every state can be reused by a later save: what dependencies are compared with is written as it is, so a memo that is
            // not verified is found out of date by the process after as by this one (see `stamps`). Said, for what did not verify.
            // Looking is a visit of every memo, which is not done for a message nobody asked for.
            if crate::tracing::diag_enabled!(INFO, target: "salsa::persistence") {
                let not_verified: Vec<&'static str> = zalsa
                    .ingredients()
                    .filter(|ingredient| ingredient.should_serialize(zalsa))
                    .filter(|ingredient| !ingredient.as_persist().all_verified_now(zalsa))
                    .map(|ingredient| ingredient.debug_name())
                    .collect();
                crate::tracing::diag!(INFO, target: "salsa::persistence",
                    ingredients_with_memos_not_verified = not_verified.len() as u64,
                    first_of_them = ?not_verified.iter().take(8).collect::<Vec<_>>(),
                    "persisted memos not verified now are written with the revision they were"
                );
            }
            let mut ingredients = inspection
                .ingredients()
                .filter(|ingredient| ingredient.ingredient_ref().should_serialize(zalsa))
                .collect::<Vec<_>>();
            // Structs before the tracked functions whose memos refer to them.
            ingredients.sort_by_key(|ingredient| ingredient.ingredient_ref().jar_kind());
            let format = RecordedFormat::default();
            header(&SerializeHeader {
                format: &format,
                runtime: zalsa.runtime(),
                pages: zalsa.page_owners(),
                ingredients: ingredients
                    .iter()
                    .map(|i| i.ingredient_ref().ingredient_index().as_u32())
                    .collect(),
            })?;
            // The ingredients are saved as the header says, whatever serializers they are given to.
            let _blobs = crate::blob::Writing::enter(format.blobs());
            // A memo is saved with the edges it was restored with; which of its own edges are saved
            // as the watermark depends on the durability of what they read, so a write that changed
            // one makes the memos of every function suspect.
            let durabilities_held = zalsa
                .ingredients()
                .all(|ingredient| !ingredient.as_persist().changed_durability());
            if !durabilities_held {
                let changed: Vec<_> = zalsa
                    .ingredients()
                    .filter(|ingredient| ingredient.as_persist().changed_durability())
                    .map(|ingredient| {
                        (
                            ingredient.debug_name(),
                            ingredient.as_persist().changed_durability_by(),
                        )
                    })
                    .collect();
                crate::tracing::diag!(INFO, target: "salsa::save_reuse",
                    changed = ?changed,
                    "a write changed the durability of an input, so no ingredient of tracked functions is copied whole"
                );
            }
            for inspected in ingredients {
                let ingredient = inspected.ingredient_ref();
                let untouched = ingredient.as_persist().unchanged_since_restore();
                let durable = durabilities_held || ingredient.as_function().is_none();
                // Whether every memo is verified is a visit of every memo: it is looked at when the rest says the ingredient may be copied.
                let verified =
                    untouched && durable && ingredient.as_persist().all_verified_now(zalsa);
                let named = Segment {
                    index: ingredient.ingredient_index().as_u32(),
                    name: ingredient.debug_name(),
                    file: ingredient.location().file,
                    kind: match ingredient.jar_kind() {
                        crate::zalsa::JarKind::Struct => SegmentKind::Struct,
                        crate::zalsa::JarKind::TrackedFn => SegmentKind::Memos,
                        crate::zalsa::JarKind::Rows => SegmentKind::Struct,
                    },
                    // An ingredient whose memos have not all stayed current is encoded again: what the last state wrote says they were.
                    unchanged: untouched && verified && durable,
                };
                if !named.unchanged {
                    crate::tracing::diag!(INFO, target: "salsa::save_reuse",
                        ingredient = named.name,
                        untouched,
                        verified_when_the_rest_held = verified,
                        durable,
                        touched_by = ingredient.as_persist().touched_by().as_deref().unwrap_or("-"),
                        "an ingredient is saved from what it holds, and not copied whole"
                    );
                }
                segment(named, &SerializeIngredient(inspected, errors))?;
            }
            Ok(())
        }

        /// Every ingredient that is saved when it has something to save, or not, by index: its name and
        /// the file it is declared in. What a state restores into has to number its ingredients as the
        /// one that saved it did, and this is how that is checked.
        pub fn ingredient_layout(&mut self) -> Vec<(u32, &'static str, &'static str)> {
            let zalsa = self.zalsa_mut();
            let zalsa: &Zalsa = zalsa;
            zalsa
                .ingredients()
                .map(|ingredient| {
                    (
                        ingredient.ingredient_index().as_u32(),
                        ingredient.debug_name(),
                        ingredient.location().file,
                    )
                })
                .collect()
        }

        /// Restore one ingredient that [`Self::save_segments`](crate::Database#method.save_segments) wrote, from `deserializer`. Segments
        /// are restored in the order they were written, and [`Self::finish_segments`](crate::Database#method.finish_segments) follows the last.
        pub fn restore_segment<'db, D>(
            &mut self,
            header: &SegmentHeader,
            index: u32,
            deserializer: D,
        ) -> Result<(), D::Error>
        where
            D: serde::Deserializer<'db>,
        {
            let _blobs = crate::blob::Reading::enter(header._format.blobs());
            let zalsa = self.zalsa_mut();
            let _restoring =
                crate::stamps::Restoring::enter(header.runtime.current_revision(), zalsa.nonce());
            // The pages the header lists are made before the first slot is written; once they are, this finds them there, so each segment
            // may be the first this database is given.
            zalsa
                .restore_pages(&header.pages)
                .map_err(crate::restore::state_error)?;
            let index = restore_ingredient_index(zalsa, index)?;
            zalsa.invalidate_memo_layers();
            let started = std::time::Instant::now();
            let (mut ingredient, decoding) = zalsa.decoding(index);
            let result =
                DeserializeIngredient(ingredient.ingredient(), decoding).deserialize(deserializer);
            let name = ingredient.ingredient().debug_name();
            crate::tracing::event!(
                DEBUG,
                ingredient = name,
                micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                "deserialized an ingredient"
            );
            #[cfg(feature = "accumulator")]
            if result.is_ok() {
                zalsa.exclusive_memos().finish_restoring_accumulators(index);
            }
            result
        }

        /// Restore a segment, retaining typed dependency failures and the
        /// requesting caller. Concrete deserializer errors and their source chains
        /// survive ingredient type erasure.
        ///
        /// This compatibility API modifies the database in place. Use
        /// [`Self::begin_restore`](crate::Database#method.begin_restore) for atomic restoration across all segments.
        #[track_caller]
        pub fn try_restore_segment<'de, D>(
            &mut self,
            header: &SegmentHeader,
            index: u32,
            deserializer: D,
        ) -> Result<(), crate::RestoreError>
        where
            D: serde::Deserializer<'de>,
            D::Error: Send + Sync + 'static,
        {
            let errors = crate::restore::RestoreContext::enter();
            errors.finish(self.restore_segment(header, index, deserializer))
        }

        /// Stage a segmented snapshot without changing this database until commit.
        ///
        /// Restore every segment in the manifest's order, then call
        /// [`RestoreTransaction::commit`]. Before commit, an error, unwind, or dropped
        /// transaction discards the incoming state. The mutable borrow prevents queries from
        /// observing an incomplete restore. Headers saved before manifests were
        /// added are rejected; the legacy streaming API still accepts them.
        /// Like `try_deserialize`, successful commit replaces all query state while
        /// retaining host configuration. Staging holds old and incoming values in
        /// memory together without copying the old state. Cancels other workers.
        #[track_caller]
        pub fn begin_restore(
            &mut self,
            header: SegmentHeader,
        ) -> Result<RestoreTransaction<'_>, crate::RestoreError> {
            use crate::RestoreStateError;
            let errors = crate::restore::RestoreContext::enter();
            let indices = header
                .ingredients
                .as_ref()
                .ok_or_else(|| errors.state(RestoreStateError::MissingManifest))?;
            let zalsa = self.zalsa_mut_for_inspection();
            let count = zalsa.ingredients().count();
            let mut seen = crate::hash::FxHashSet::default();
            let mut previous_kind = crate::zalsa::JarKind::Struct;
            for &index in indices {
                let Some(ingredient) = zalsa.admit_ingredient(index) else {
                    return Err(errors.state(RestoreStateError::InvalidIngredient { index, count }));
                };
                if !seen.insert(index) {
                    return Err(errors.state(RestoreStateError::DuplicateIngredient { index }));
                }
                let kind = zalsa.lookup_ingredient(ingredient).jar_kind();
                if kind < previous_kind {
                    return Err(errors.state(RestoreStateError::IngredientOrder { index }));
                }
                previous_kind = kind;
            }
            let staged = zalsa.stage_restore();
            staged
                .restore_pages(&header.pages)
                .map_err(|error| errors.state(error))?;
            Ok(RestoreTransaction {
                db: self,
                staged: Some(staged),
                header,
                next: 0,
            })
        }

        /// Take the runtime's state from the header, once every segment is restored.
        pub fn finish_segments(&mut self, mut header: SegmentHeader) {
            let zalsa = self.zalsa_mut();
            zalsa.runtime_mut().deserialize_from(&mut header.runtime);
            // What the ingredients hold now is what the state holds.
            for ingredient in zalsa.ingredients() {
                ingredient.as_persist().mark_restored();
            }
        }

        /// Deserialize the database using a [`serde::Deserializer`].
        ///
        /// This method will modify the database in-place based on the serialized data.
        pub fn deserialize<'db, D>(&mut self, deserializer: D) -> Result<(), D::Error>
        where
            D: serde::Deserializer<'db>,
        {
            DeserializeDatabase(self.zalsa_mut()).deserialize(deserializer)
        }

        /// Atomically replace the database from a snapshot, retaining original
        /// deserializer errors, typed validation details, and the requesting caller.
        ///
        /// After other workers have been cancelled, a decoding failure or unwind
        /// discards the staged replacement. Existing inputs,
        /// memos, ownership links, and runtime revisions remain intact. Success
        /// replaces all query state; IDs from the previous state must be discarded.
        /// Host configuration and extensions are retained. Staging holds both the
        /// old and incoming state in memory until publication; it does not clone
        /// or serialize the old values. Deserializer side effects outside Salsa
        /// are not rolled back. Old values are dropped after publication; if an
        /// application destructor panics, the replacement remains installed.
        #[track_caller]
        pub fn try_deserialize<'de, D>(
            &mut self,
            deserializer: D,
        ) -> Result<(), crate::RestoreError>
        where
            D: serde::Deserializer<'de>,
            D::Error: Send + Sync + 'static,
        {
            let errors = crate::restore::RestoreContext::enter();
            let mut staged = self.zalsa_mut_for_inspection().stage_restore();
            errors.finish(DeserializeDatabase(&mut staged).deserialize(deserializer))?;
            self.zalsa_commit_restore(staged);
            Ok(())
        }
    }

    // Ownership declarations change the memo encoding. Reject snapshots that cannot
    // distinguish absent policy from a proved shared declaration before loading memos.
    //
    // Every stamp (the revision a memo was verified at, a slot interned at, an input changed at) is written as
    // the first revision when it says only that the thing was current as of the save, and the state is read back so (see
    // `stamps`). The number is also how the entries of each ingredient are saved: 4 as the fields they are made of, which
    // is what a serializer for people to read (JSON) writes, and 5 as bytes of their own (see `blob`), which is what any
    // other writes. A restore does what the number says, so what it reads from may be any deserializer, and a state of
    // another number is refused: a state of another build is saved again.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum FormatVersion {
        Fields,
        Blobs,
    }

    impl FormatVersion {
        /// What a save writes, given whether its serializer is for people to read.
        fn written_by(human_readable: bool) -> Self {
            if human_readable {
                Self::Fields
            } else {
                Self::Blobs
            }
        }

        /// Whether the entries of the ingredients are bytes of their own.
        fn blobs(self) -> bool {
            self == Self::Blobs
        }
    }

    impl serde::Serialize for FormatVersion {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_u32(match self {
                Self::Fields => 4,
                Self::Blobs => 5,
            })
        }
    }

    impl<'de> serde::Deserialize<'de> for FormatVersion {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            match <u32 as serde::Deserialize>::deserialize(deserializer)? {
                4 => Ok(Self::Fields),
                5 => Ok(Self::Blobs),
                _ => Err(de::Error::custom("unsupported Salsa ownership format")),
            }
        }
    }

    /// The format a save writes: for the serializer that writes it to say, by its kind.
    struct WrittenFormat;

    impl serde::Serialize for WrittenFormat {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            FormatVersion::written_by(serializer.is_human_readable()).serialize(serializer)
        }
    }

    /// The format a segmented save writes, kept for the ingredients that follow, which may be written by other serializers.
    #[derive(Default)]
    struct RecordedFormat(std::cell::Cell<Option<FormatVersion>>);

    impl RecordedFormat {
        /// Whether the ingredients are saved as bytes of their own, once the format is written.
        fn blobs(&self) -> bool {
            self.0.get().is_some_and(FormatVersion::blobs)
        }
    }

    impl serde::Serialize for RecordedFormat {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            let format = FormatVersion::written_by(serializer.is_human_readable());
            self.0.set(Some(format));
            format.serialize(serializer)
        }
    }

    /// Names an ingredient written by [`Database::save_segments`](crate::Database#method.save_segments): its index in the database, which
    /// a restore needs, and its name, which says what it is.
    #[derive(Clone, Copy, Debug)]
    pub struct Segment {
        pub index: u32,
        pub name: &'static str,
        /// The source file the ingredient is declared in: who it belongs to, for a caller that keeps
        /// what one crate made apart from what another did.
        pub file: &'static str,
        /// Whether what the ingredient would encode is what the state the database was restored from
        /// holds: nothing has changed it (and, for a tracked function, whose memos' edges are saved as
        /// sets of what they read, no write has changed the durability of an input). The encoding is
        /// then the one that state holds.
        pub unchanged: bool,
        /// What the ingredient is, which says what a restore may leave out of it.
        pub kind: SegmentKind,
    }

    /// What an ingredient that is saved is, for a host that cuts what it writes into chunks.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SegmentKind {
        /// What other entries refer to (an input, an interned value, a tracked struct): all of it is
        /// restored, since what refers to an entry that is not there is wrong.
        Struct,
        /// The memos of a query: one that is not restored is run again when something reads it,
        /// and gives what it gave.
        Memos,
    }

    /// What a segmented state says before its ingredients: its format and the runtime's state. It is serialized by [`Database::save_segments`](crate::Database#method.save_segments) and read back by the
    /// restore.
    #[derive(serde::Deserialize)]
    pub struct SegmentHeader {
        #[serde(rename = "format")]
        _format: FormatVersion,
        runtime: Runtime,
        /// The owner of each page of the table, in the order of the pages: what a restore makes before it writes a slot.
        pages: Vec<u32>,
        #[serde(default)]
        ingredients: Option<Vec<u32>>,
    }

    /// An atomic, exclusively borrowed segmented restore.
    ///
    /// Only a successful [`Self::commit`] publishes the incoming state. Dropping
    /// this handle, failing a segment, or unwinding before commit leaves the database unchanged.
    /// A failed transaction cannot be reused or committed.
    #[must_use = "restore segments and commit, or drop to abort"]
    pub struct RestoreTransaction<'db> {
        db: &'db mut dyn Database,
        staged: Option<Zalsa>,
        header: SegmentHeader,
        next: usize,
    }

    impl RestoreTransaction<'_> {
        /// Decode the next segment, retaining its concrete errors and this caller.
        #[track_caller]
        pub fn restore_segment<'de, D>(
            &mut self,
            index: u32,
            deserializer: D,
        ) -> Result<(), crate::RestoreError>
        where
            D: de::Deserializer<'de>,
            D::Error: Send + Sync + 'static,
        {
            use crate::RestoreStateError;
            let errors = crate::restore::RestoreContext::enter();
            // Taking first ensures that even a caught application panic aborts the transaction.
            let mut staged = self
                .staged
                .take()
                .ok_or_else(|| errors.state(RestoreStateError::Aborted))?;
            let expected = self
                .header
                .ingredients
                .as_ref()
                .and_then(|indices| indices.get(self.next))
                .copied()
                .ok_or_else(|| errors.state(RestoreStateError::ExtraSegment { index }))?;
            if index != expected {
                return Err(errors.state(RestoreStateError::UnexpectedSegment {
                    expected,
                    actual: index,
                }));
            }
            let _restoring = crate::stamps::Restoring::enter(
                self.header.runtime.current_revision(),
                staged.nonce(),
            );
            let _blobs = crate::blob::Reading::enter(self.header._format.blobs());
            let index = IngredientIndex::from_stored(index); // validated by begin_restore
            let (mut ingredient, decoding) = staged.decoding(index);
            let result =
                DeserializeIngredient(ingredient.ingredient(), decoding).deserialize(deserializer);
            errors.finish(result)?;
            #[cfg(feature = "accumulator")]
            staged
                .exclusive_memos()
                .finish_restoring_accumulators(index);
            self.next += 1;
            self.staged = Some(staged);
            Ok(())
        }

        /// Publish the replacement after every declared segment succeeds.
        /// Old values are dropped afterwards; if an application destructor panics,
        /// the replacement remains installed.
        #[track_caller]
        pub fn commit(mut self) -> Result<(), crate::RestoreError> {
            use crate::RestoreStateError;
            let errors = crate::restore::RestoreContext::enter();
            let mut staged = self
                .staged
                .take()
                .ok_or_else(|| errors.state(RestoreStateError::Aborted))?;
            if let Some(&index) = self
                .header
                .ingredients
                .as_ref()
                .and_then(|indices| indices.get(self.next))
            {
                return Err(errors.state(RestoreStateError::MissingSegment { index }));
            }
            staged
                .runtime_mut()
                .deserialize_from(&mut self.header.runtime);
            self.db.zalsa_commit_restore(staged);
            Ok(())
        }
    }

    #[derive(serde::Serialize)]
    struct SerializeHeader<'db> {
        format: &'db RecordedFormat,
        runtime: &'db Runtime,
        pages: Vec<u32>,
        ingredients: Vec<u32>,
    }

    #[derive(serde::Serialize)]
    #[serde(rename = "Database")]
    pub struct SerializeDatabase<'db> {
        format: WrittenFormat,
        runtime: &'db Runtime,
        pages: Vec<u32>,
        ingredients: SerializeIngredients<'db>,
    }

    impl<'db> SerializeDatabase<'db> {
        /// Acquires exclusive storage access for the lifetime of the serializer.
        fn new(db: &'db mut dyn Database) -> Self {
            Self::with_errors(db, None)
        }

        fn with_errors(db: &'db mut dyn Database, errors: Option<&'db SaveContext>) -> Self {
            let zalsa = db.zalsa_mut();
            zalsa.begin_save();
            let inspection = zalsa.exclusive_memos().into_inspection();
            let zalsa = inspection.storage();
            Self {
                format: WrittenFormat,
                runtime: zalsa.runtime(),
                pages: zalsa.page_owners(),
                ingredients: SerializeIngredients(inspection, errors),
            }
        }
    }

    struct SerializeIngredients<'db>(crate::zalsa::MemoInspection<'db>, Option<&'db SaveContext>);

    impl serde::Serialize for SerializeIngredients<'_> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let SerializeIngredients(inspection, errors) = self;
            let zalsa = inspection.storage();
            let _ends = zalsa.save_ends();
            // The format written before this was the one of this serializer's kind, and it is the same serializer.
            let _blobs = crate::blob::Writing::enter(!serializer.is_human_readable());

            let mut ingredients = inspection
                .ingredients()
                .filter(|ingredient| ingredient.ingredient_ref().should_serialize(zalsa))
                .collect::<Vec<_>>();

            // Ensure structs are serialized before tracked functions, as deserializing a
            // memo requires its input struct to have been deserialized.
            ingredients.sort_by_key(|ingredient| ingredient.ingredient_ref().jar_kind());

            let mut map = serializer.serialize_map(Some(ingredients.len()))?;
            for ingredient in ingredients {
                map.serialize_entry(
                    &ingredient.ingredient_ref().ingredient_index().as_u32(),
                    &SerializeIngredient(ingredient, *errors),
                )?;
            }

            map.end()
        }
    }

    struct SerializeIngredient<'db>(crate::zalsa::Inspected<'db>, Option<&'db SaveContext>);

    impl serde::Serialize for SerializeIngredient<'_> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let mut result = None;
            let mut serializer = Some(serializer);

            let mut callback = |serialize: &dyn erased_serde::Serialize| {
                let serializer = serializer.take().expect(
                    "`Ingredient::serialize` must invoke the serialization callback only once",
                );
                result = Some(erased_serde::serialize(serialize, serializer))
            };

            if let Some(errors) = self.1 {
                self.0.serialize_with_errors(errors, &mut callback);
            } else {
                self.0.serialize(&mut callback);
            }

            result.expect("`Ingredient::serialize` must invoke the serialization callback")
        }
    }

    #[derive(serde::Deserialize)]
    #[serde(field_identifier, rename_all = "lowercase")]
    enum DatabaseField {
        Format,
        Runtime,
        Pages,
        Ingredients,
    }

    pub struct DeserializeDatabase<'db>(pub &'db mut Zalsa);

    impl<'de> de::DeserializeSeed<'de> for DeserializeDatabase<'_> {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: de::Deserializer<'de>,
        {
            // Note that we have to deserialize using a manual visitor here because the
            // `Deserialize` derive does not support fields that use `DeserializeSeed`.
            deserializer.deserialize_struct(
                "Database",
                &["format", "runtime", "pages", "ingredients"],
                self,
            )
        }
    }

    impl<'de> serde::de::Visitor<'de> for DeserializeDatabase<'_> {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("struct Database")
        }

        fn visit_seq<V>(self, mut seq: V) -> Result<(), V::Error>
        where
            V: SeqAccess<'de>,
        {
            let format: FormatVersion = seq
                .next_element()?
                .ok_or_else(|| de::Error::invalid_length(0, &self))?;
            let mut runtime: Runtime = seq
                .next_element()?
                .ok_or_else(|| de::Error::invalid_length(1, &self))?;
            let pages: Vec<u32> = seq
                .next_element()?
                .ok_or_else(|| de::Error::invalid_length(2, &self))?;
            self.0
                .restore_pages(&pages)
                .map_err(crate::restore::state_error)?;
            let _restoring =
                crate::stamps::Restoring::enter(runtime.current_revision(), self.0.nonce());
            let _blobs = crate::blob::Reading::enter(format.blobs());
            let () = seq
                .next_element_seed(DeserializeIngredients(self.0))?
                .ok_or_else(|| de::Error::invalid_length(3, &self))?;

            self.0.runtime_mut().deserialize_from(&mut runtime);
            Ok(())
        }

        fn visit_map<V>(self, mut map: V) -> Result<(), V::Error>
        where
            V: serde::de::MapAccess<'de>,
        {
            let mut format = None;
            let mut runtime = None;
            let mut pages_restored = false;
            let mut ingredients = None;

            while let Some(key) = map.next_key()? {
                match key {
                    DatabaseField::Format => {
                        if format.is_some() {
                            return Err(de::Error::duplicate_field("format"));
                        }
                        format = Some(map.next_value::<FormatVersion>()?);
                    }
                    DatabaseField::Runtime => {
                        if runtime.is_some() {
                            return Err(serde::de::Error::duplicate_field("runtime"));
                        }

                        runtime = Some(map.next_value()?);
                    }
                    DatabaseField::Pages => {
                        if pages_restored {
                            return Err(serde::de::Error::duplicate_field("pages"));
                        }
                        let pages = map.next_value::<Vec<u32>>()?;
                        self.0
                            .restore_pages(&pages)
                            .map_err(crate::restore::state_error)?;
                        pages_restored = true;
                    }
                    DatabaseField::Ingredients => {
                        if !pages_restored {
                            return Err(de::Error::custom(
                                "the pages must come before the ingredients",
                            ));
                        }
                        if format.is_none() {
                            return Err(de::Error::missing_field("format before ingredients"));
                        }
                        if ingredients.is_some() {
                            return Err(serde::de::Error::duplicate_field("ingredients"));
                        }

                        // The stamps stand for the revision the state was saved at, which is
                        // the runtime's: it has to be known before the ingredients.
                        let Some(runtime) = runtime.as_ref() else {
                            return Err(de::Error::custom(
                                "the runtime must come before the ingredients",
                            ));
                        };
                        let _restoring = crate::stamps::Restoring::enter(
                            Runtime::current_revision(runtime),
                            self.0.nonce(),
                        );
                        let _blobs =
                            crate::blob::Reading::enter(format.is_some_and(FormatVersion::blobs));
                        ingredients = Some(map.next_value_seed(DeserializeIngredients(self.0))?);
                    }
                }
            }

            let _ = format.ok_or_else(|| de::Error::missing_field("format"))?;
            let mut runtime = runtime.ok_or_else(|| serde::de::Error::missing_field("runtime"))?;
            let () = ingredients.ok_or_else(|| serde::de::Error::missing_field("ingredients"))?;
            debug_assert!(pages_restored, "the ingredients came after the pages");

            self.0.runtime_mut().deserialize_from(&mut runtime);

            Ok(())
        }
    }

    fn restore_ingredient_index<E: de::Error>(
        zalsa: &Zalsa,
        index: u32,
    ) -> Result<IngredientIndex, E> {
        zalsa.admit_ingredient(index).ok_or_else(|| {
            crate::restore::state_error(crate::RestoreStateError::InvalidIngredient {
                index,
                count: zalsa.ingredients().count(),
            })
        })
    }

    struct DeserializeIngredients<'db>(&'db mut Zalsa);

    impl<'de> serde::de::Visitor<'de> for DeserializeIngredients<'_> {
        type Value = ();

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map")
        }

        fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
        where
            M: serde::de::MapAccess<'de>,
        {
            let DeserializeIngredients(zalsa) = self;

            zalsa.invalidate_memo_layers();

            let mut seen = crate::hash::FxHashSet::default();
            let mut previous_kind = crate::zalsa::JarKind::Struct;
            while let Some(index) = access.next_key::<u32>()? {
                if !seen.insert(index) {
                    return Err(crate::restore::state_error(
                        crate::RestoreStateError::DuplicateIngredient { index },
                    ));
                }
                let index = restore_ingredient_index(zalsa, index)?;
                let kind = zalsa.lookup_ingredient(index).jar_kind();
                if kind < previous_kind {
                    return Err(crate::restore::state_error(
                        crate::RestoreStateError::IngredientOrder {
                            index: index.as_u32(),
                        },
                    ));
                }
                previous_kind = kind;

                // The ingredient is held exclusively beside what its decode may use of the rest of the storage: nothing is
                // taken out of the registry.
                //
                // Deserialize the ingredient, and say how long it took: which ingredient a restore
                // waits for is not otherwise visible.
                let started = std::time::Instant::now();
                let (mut ingredient, decoding) = zalsa.decoding(index);
                let result = access
                    .next_value_seed(DeserializeIngredient(ingredient.ingredient(), decoding));
                let name = ingredient.ingredient().debug_name();
                crate::tracing::event!(
                    DEBUG,
                    ingredient = name,
                    micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                    "deserialized an ingredient"
                );
                result?;
                #[cfg(feature = "accumulator")]
                zalsa.exclusive_memos().finish_restoring_accumulators(index);
            }

            Ok(())
        }
    }

    impl<'de> serde::de::DeserializeSeed<'de> for DeserializeIngredients<'_> {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_map(self)
        }
    }

    struct DeserializeIngredient<'db>(&'db mut dyn Ingredient, crate::zalsa::Decoding<'db>);

    impl<'de> serde::de::DeserializeSeed<'de> for DeserializeIngredient<'_> {
        type Value = ();

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            crate::restore::deserialize_ingredient(self.0, self.1, deserializer)
        }
    }
}

#[cfg(feature = "persistence")]
pub use persistence::{RestoreTransaction, Segment, SegmentHeader, SegmentKind};

#[cfg(feature = "salsa_unstable")]
pub use memory_usage::{IngredientInfo, PageInfo};

#[cfg(feature = "salsa_unstable")]
pub(crate) use memory_usage::{MemoInfo, SlotInfo};

#[cfg(feature = "salsa_unstable")]
mod memory_usage {
    use hashbrown::HashMap;

    use crate::Database;

    impl dyn Database {
        /// Returns memory usage information about ingredients in the database.
        ///
        /// **WARNING:** Just like an ordinary write, this method triggers
        /// cancellation. It blocks until all other database handles are dropped,
        /// which can deadlock if the current thread owns another handle.
        pub fn memory_usage(&mut self) -> DatabaseInfo {
            // Measuring fields and memos requires exclusive access to their storage.
            // `Database::trigger_cancellation` can be overridden by safe downstream code,
            // so it cannot provide this guarantee. Call `zalsa_mut` directly, relying
            // on the unsafe `ZalsaDatabase` contract to cancel and drain other handles.
            let exclusive = self.zalsa_mut().exclusive_memos();
            let inspection = exclusive.inspection();
            let zalsa = inspection.storage();

            let mut queries = HashMap::new();
            let mut structs = Vec::new();
            let mut page_infos = zalsa.table().page_infos();
            let page_capacity = zalsa.table().page_capacity();

            for input_ingredient in inspection.ingredients() {
                let Some(input_info) = input_ingredient.memory_usage() else {
                    continue;
                };
                let input_ingredient = input_ingredient.ingredient_ref();

                let mut size_of_fields = 0;
                let mut size_of_metadata = 0;
                let mut count = 0;
                let mut heap_size_of_fields = None;

                for input_slot in input_info {
                    count += 1;
                    size_of_fields += input_slot.size_of_fields;
                    size_of_metadata += input_slot.size_of_metadata;

                    if let Some(slot_heap_size) = input_slot.heap_size_of_fields {
                        heap_size_of_fields =
                            Some(heap_size_of_fields.unwrap_or_default() + slot_heap_size);
                    }

                    for memo in input_slot.memos {
                        let info = queries.entry(memo.debug_name).or_insert(IngredientInfo {
                            debug_name: memo.output.debug_name,
                            ..Default::default()
                        });

                        info.count += 1;
                        info.size_of_fields += memo.output.size_of_fields;
                        info.size_of_metadata += memo.output.size_of_metadata;

                        if let Some(memo_heap_size) = memo.output.heap_size_of_fields {
                            info.heap_size_of_fields =
                                Some(info.heap_size_of_fields.unwrap_or_default() + memo_heap_size);
                        }
                    }
                }

                structs.push(IngredientInfo {
                    count,
                    size_of_fields,
                    size_of_metadata,
                    heap_size_of_fields,
                    debug_name: input_ingredient.debug_name(),
                    page_info: Some(
                        page_infos
                            .remove(&input_ingredient.ingredient_index())
                            .unwrap_or_else(|| PageInfo::empty(page_capacity)),
                    ),
                });
            }

            DatabaseInfo { structs, queries }
        }
    }

    /// Memory usage information about ingredients in the Salsa database.
    pub struct DatabaseInfo {
        /// Information about any Salsa structs.
        pub structs: Vec<IngredientInfo>,

        /// Memory usage information for memoized values of a given query, keyed
        /// by the query function name.
        pub queries: HashMap<&'static str, IngredientInfo>,
    }

    /// Information about instances of a particular Salsa ingredient.
    #[derive(Default, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct IngredientInfo {
        debug_name: &'static str,
        count: usize,
        size_of_metadata: usize,
        size_of_fields: usize,
        heap_size_of_fields: Option<usize>,
        page_info: Option<PageInfo>,
    }

    impl IngredientInfo {
        /// Returns the debug name of the ingredient.
        pub fn debug_name(&self) -> &'static str {
            self.debug_name
        }

        /// Returns the total stack size of the fields of any instances of this ingredient, in bytes.
        pub fn size_of_fields(&self) -> usize {
            self.size_of_fields
        }

        /// Returns the total heap size of the fields of any instances of this ingredient, in bytes.
        ///
        /// Returns `None` if the ingredient doesn't specify a `heap_size` function.
        pub fn heap_size_of_fields(&self) -> Option<usize> {
            self.heap_size_of_fields
        }

        /// Returns the total size of Salsa metadata of any instances of this ingredient, in bytes.
        pub fn size_of_metadata(&self) -> usize {
            self.size_of_metadata
        }

        /// Returns the number of instances of this ingredient.
        pub fn count(&self) -> usize {
            self.count
        }

        /// Returns page occupancy information for this ingredient.
        ///
        /// Returns `None` for query summaries. Struct ingredients without any non-empty pages
        /// return page information with zero counts.
        pub fn page_info(&self) -> Option<&PageInfo> {
            self.page_info.as_ref()
        }
    }

    /// Page occupancy information for a Salsa struct ingredient.
    ///
    /// Empty pages are excluded. Page fill is the number of slots that have been initialized, so
    /// slots remain included after their values are deleted or made available for reuse.
    /// Percentiles use the nearest-rank method across the ingredient's non-empty pages.
    #[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct PageInfo {
        page_count: usize,
        page_capacity: usize,
        excess_capacity: usize,
        p25_fill: usize,
        p50_fill: usize,
        p75_fill: usize,
        p90_fill: usize,
        p99_fill: usize,
    }

    impl PageInfo {
        pub(crate) fn from_page_fills(
            page_capacity: usize,
            mut page_fills: Vec<usize>,
        ) -> Option<Self> {
            if page_fills.is_empty() {
                return None;
            }

            debug_assert!(
                page_fills
                    .iter()
                    .all(|&fill| fill > 0 && fill <= page_capacity)
            );
            page_fills.sort_unstable();

            let percentile = |percentile: usize| {
                let rank = (page_fills.len() * percentile).div_ceil(100);
                page_fills[rank - 1]
            };

            Some(Self {
                page_count: page_fills.len(),
                page_capacity,
                excess_capacity: page_fills.iter().map(|&fill| page_capacity - fill).sum(),
                p25_fill: percentile(25),
                p50_fill: percentile(50),
                p75_fill: percentile(75),
                p90_fill: percentile(90),
                p99_fill: percentile(99),
            })
        }

        fn empty(page_capacity: usize) -> Self {
            Self {
                page_count: 0,
                page_capacity,
                excess_capacity: 0,
                p25_fill: 0,
                p50_fill: 0,
                p75_fill: 0,
                p90_fill: 0,
                p99_fill: 0,
            }
        }

        /// Returns the number of non-empty pages allocated for this ingredient.
        pub fn page_count(&self) -> usize {
            self.page_count
        }

        /// Returns the number of slots that can be stored in each page.
        pub fn page_capacity(&self) -> usize {
            self.page_capacity
        }

        /// Returns the number of unused slots across all non-empty pages.
        pub fn excess_capacity(&self) -> usize {
            self.excess_capacity
        }

        /// Returns the 25th percentile of initialized slots per non-empty page.
        pub fn p25_fill(&self) -> usize {
            self.p25_fill
        }

        /// Returns the 50th percentile of initialized slots per non-empty page.
        pub fn p50_fill(&self) -> usize {
            self.p50_fill
        }

        /// Returns the 75th percentile of initialized slots per non-empty page.
        pub fn p75_fill(&self) -> usize {
            self.p75_fill
        }

        /// Returns the 90th percentile of initialized slots per non-empty page.
        pub fn p90_fill(&self) -> usize {
            self.p90_fill
        }

        /// Returns the 99th percentile of initialized slots per non-empty page.
        pub fn p99_fill(&self) -> usize {
            self.p99_fill
        }
    }

    /// Memory usage information about a particular instance of struct, input or output.
    pub struct SlotInfo {
        pub(crate) debug_name: &'static str,
        pub(crate) size_of_metadata: usize,
        pub(crate) size_of_fields: usize,
        pub(crate) heap_size_of_fields: Option<usize>,
        pub(crate) memos: Vec<MemoInfo>,
    }

    /// Memory usage information about a particular memo.
    pub struct MemoInfo {
        pub(crate) debug_name: &'static str,
        pub(crate) output: SlotInfo,
    }

    #[cfg(test)]
    mod tests {
        use super::PageInfo;

        #[test]
        fn page_info_uses_nearest_rank_percentiles() {
            let page_info = PageInfo::from_page_fills(128, (1..=100).collect()).unwrap();

            assert_eq!(page_info.page_count(), 100);
            assert_eq!(page_info.page_capacity(), 128);
            assert_eq!(page_info.excess_capacity(), 7_750);
            assert_eq!(page_info.p25_fill(), 25);
            assert_eq!(page_info.p50_fill(), 50);
            assert_eq!(page_info.p75_fill(), 75);
            assert_eq!(page_info.p90_fill(), 90);
            assert_eq!(page_info.p99_fill(), 99);
        }

        #[test]
        fn page_info_is_none_without_page_fills() {
            assert_eq!(PageInfo::from_page_fills(128, Vec::new()), None);
        }
    }
}

impl dyn Database + '_ {
    /// Runs `f` with this handle's [`Scratch`] of kind `S`, for the borrow of the database that `self` is.
    ///
    /// It is the same value on each call until the database is reached by mutable access (a new
    /// revision, or [`Database::exclusive`]), and a fresh one after, so what `S` holds of the database
    /// cannot outlive what it refers to.
    pub fn with_scratch<'db, S: crate::Scratch, R>(
        &'db self,
        f: impl FnOnce(&mut S::At<'db>) -> R,
    ) -> R {
        crate::zalsa::ZalsaDatabase::zalsa_local(self)
            .with_scratch::<S, R>(crate::zalsa::ZalsaDatabase::zalsa(self), f)
    }
}

/// The proof that a database is used by nothing else for as long as it is held: made by
/// [`Database::exclusive`], and by nothing else.
///
/// It borrows the database mutably, so anything that was borrowed from the database is gone, and it is
/// made after the other handles were cancelled and drained, so no other thread holds one.
///
/// ```
/// use salsa::Database;
///
/// let mut db = salsa::DatabaseImpl::new();
/// let proof = db.exclusive();
/// drop(proof);
/// // The database is usable again once the proof is gone.
/// db.synthetic_write(salsa::Durability::LOW);
/// ```
///
/// ```compile_fail
/// use salsa::Database;
///
/// let mut db = salsa::DatabaseImpl::new();
/// let proof = db.exclusive();
/// // The database is borrowed by the proof, so it cannot be used meanwhile.
/// db.synthetic_write(salsa::Durability::LOW);
/// drop(proof);
/// ```
pub struct Exclusive<'db> {
    /// The borrow the proof is of, which the walker reads through.
    #[cfg(feature = "persistence")]
    zalsa: &'db mut crate::zalsa::Zalsa,
    /// Without persistence there is no walker, so the proof is the borrow and nothing more.
    #[cfg(not(feature = "persistence"))]
    _borrow: std::marker::PhantomData<&'db mut ()>,
}

impl std::fmt::Debug for Exclusive<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Exclusive").finish()
    }
}

/// The databases that exist in the process, and the gate that creating one passes.
static DATABASES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static GATE: std::sync::RwLock<()> = std::sync::RwLock::new(());

/// One database's place in the count of those that exist: made with its storage, and ends with it.
pub(crate) struct Exists(());

impl Exists {
    pub(crate) fn new() -> Self {
        // Creating a database waits while a [`Sole`] is held, and counts itself where it cannot be missed.
        let _gate = GATE
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        DATABASES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(())
    }
}

impl Drop for Exists {
    fn drop(&mut self) {
        DATABASES.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Exclusive<'_> {
    /// Says to `tracer` every handle that the database keeps, as [`Database::trace_handles`] does, and
    /// nothing else can run or change what it says while it does: this is the proof of that.
    ///
    /// Taken before [`Self::sole`], the handles it says are the ones that exist when the sole proof is held,
    /// since neither the database nor any other can be used in between.
    #[cfg(feature = "persistence")]
    pub fn trace_handles(&mut self, tracer: &mut dyn crate::Tracer) {
        self.zalsa.trace_handles(tracer);
    }

    /// The proof that this is the only database in the process, which no other can join for as long as it is held.
    ///
    /// [`Exclusive`] says that nothing else uses this database. It does not say that nothing else
    /// holds what this database does not own, like a global store that every database interns into:
    /// another database's thread could hold a value of it that is not counted, and what is freed on the
    /// strength of exclusive access to this one would be freed under it. `None` says that there is
    /// another database, or one is being made, and a caller that frees what is shared leaves it.
    pub fn sole(&self) -> Option<Sole<'_>> {
        let gate = match GATE.try_write() {
            Ok(gate) => gate,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return None,
        };
        (DATABASES.load(std::sync::atomic::Ordering::SeqCst) == 1).then_some(Sole {
            _gate: gate,
            _borrow: std::marker::PhantomData,
        })
    }
}

/// The proof that the database that [`Exclusive`] is of is the only one in the process, made by
/// [`Exclusive::sole`]. While it is held, no database can be made.
#[must_use]
pub struct Sole<'a> {
    /// Held for as long as the proof is: while it is, no database can be made.
    _gate: std::sync::RwLockWriteGuard<'static, ()>,
    _borrow: std::marker::PhantomData<&'a ()>,
}
