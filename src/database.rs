use std::borrow::Cow;

use crate::Revision;
use crate::zalsa::{IngredientIndex, ZalsaDatabase};
use crate::zalsa_local::CancellationToken;

/// The type that names a database's storage: what a handle that is kept (a [`Detached`](crate::Detached)) says it is of.
///
/// It is the type of the database itself, and made by `#[salsa::db]`; it is a trait so that a trait of yours that is the bound of a function
/// that is generic over its database can say which database that is, `trait Needs: salsa::Database + salsa::Identity<Is = MyDb>`, and a
/// handle that the function reads from a field of a struct (`Detached<Cell, MyDb>`) is then the handle it returns (`Detached<Cell, _>`).
pub trait Identity {
    /// The database whose storage this is.
    type Is: 'static + crate::storage_layout::HasJars;

    /// The proof that the database is the one it names: what the [`Outside`](crate::Outside) of a storage keeps for it, is kept for this
    /// type. It is written by `#[salsa::db]`, and compiles only where `Is` is `Self`.
    #[doc(hidden)]
    fn of_is(
        local: &mut crate::zalsa_local::DbLocal<Self::Is>,
    ) -> &mut crate::zalsa_local::DbLocal<Self>
    where
        Self: crate::storage_layout::HasJars;
}

/// The trait implemented by all Salsa databases.
/// You can create your own subtraits of this trait using the `#[salsa::db]`(`crate::db`) procedural macro.
pub trait Database: Send + ZalsaDatabase + Identity {
    /// Enforces the configured eviction policies for all tracked functions.
    ///
    /// Like [`Self::trigger_lru_eviction`], this cancels running queries and
    /// waits for outstanding snapshots to be dropped.
    #[cfg(feature = "salsa_unstable")]
    fn trigger_eviction(&mut self, outside: &mut crate::Outside<Self>) {
        self.trigger_lru_eviction(outside);
    }

    /// Enforces current eviction limits, evicting entries if necessary.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers
    /// cancellation. If you invoke it while a snapshot exists, it
    /// will block until that snapshot is dropped -- if that snapshot
    /// is owned by the current thread, this could trigger deadlock.
    fn trigger_lru_eviction(&mut self, outside: &mut crate::Outside<Self>) {
        let zalsa_mut = self.zalsa_mut(outside);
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
        outside: &mut crate::Outside<Self>,
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        after: &mut dyn FnMut(&'static str, u64),
    ) {
        let zalsa_mut = if drop {
            self.zalsa_mut(outside)
        } else {
            self.zalsa_mut_for_inspection(outside)
        };
        zalsa_mut.values_in_memory(drop, include_persisted, only, |query, held| {
            after(query, held)
        });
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
    fn tracked_output_keys(
        &mut self,
        outside: &mut crate::Outside<Self>,
        inputs: &[crate::Id],
    ) -> Vec<crate::Id> {
        self.zalsa_mut_for_inspection(outside)
            .tracked_output_keys(inputs)
    }

    /// Forget every memo keyed directly by these ids: the memo is removed, with the tracked structs it made, and
    /// whatever read it finds "no memo, so changed" and does not run it. For ids of things that no longer
    /// exist, such as the items of a module a cfg flipped away: a memo keyed by one runs against a module that is
    /// gone, which is a panic. Returns how many memos were forgotten.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn forget_memos_for_inputs(
        &mut self,
        outside: &mut crate::Outside<Self>,
        inputs: &[crate::Id],
    ) -> u64 {
        self.zalsa_mut(outside).forget_memos_for_inputs(inputs)
    }

    /// Keep the memos that queries replace when they run again, from now until `end_memo_layer`.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn record_memo_layer(&mut self, outside: &mut crate::Outside<Self>) {
        self.zalsa_mut(outside).record_memo_layer();
    }

    /// Put back the memos that were replaced since `record_memo_layer`, as they were, and give back the ones they replaced.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn end_memo_layer(
        &mut self,
        outside: &mut crate::Outside<Self>,
    ) -> crate::zalsa::MemoLayer<Self> {
        self.zalsa_mut(outside).end_memo_layer()
    }

    /// Say that what the ingredients hold is what a save wrote: the next save finds unchanged the ingredients nothing is done in after this, as one after a restore does, and a
    /// caller that keeps the encoding of the save it made can keep it of those.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[doc(hidden)]
    #[cfg(feature = "persistence")]
    fn mark_saved(&mut self, outside: &mut crate::Outside<Self>) {
        for ingredient in self.zalsa_mut(outside).ingredients() {
            ingredient.mark_restored();
        }
    }

    /// Swap a layer's memos with the ones in their slots.
    /// Panics with [`crate::MemoLayerSwapError`] if the layer belongs to another storage.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[track_caller]
    fn swap_memo_layer(
        &mut self,
        outside: &mut crate::Outside<Self>,
        layer: crate::zalsa::MemoLayer<Self>,
    ) -> crate::zalsa::MemoLayer<Self> {
        self.zalsa_mut(outside).swap_memo_layer(layer)
    }

    /// Swap a layer owned by this storage, returning a foreign layer in a typed error.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    #[track_caller]
    fn try_swap_memo_layer(
        &mut self,
        outside: &mut crate::Outside<Self>,
        layer: crate::MemoLayer<Self>,
    ) -> Result<crate::MemoLayer<Self>, crate::MemoLayerSwapError<Self>> {
        self.zalsa_mut(outside).try_swap_memo_layer(layer)
    }

    /// Forget every query result whose value changed after `revision`: what a cfg that was flipped and flipped
    /// back made of the crate while it was flipped. A value that did not change is kept, and is valid when the
    /// cfg is back; one that did is a flipped state's, and is not verified or saved. Memos that are inputs'
    /// fields, or hold a value another query assigned, are not touched. Returns how many were forgotten.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn forget_memos_changed_after(
        &mut self,
        outside: &mut crate::Outside<Self>,
        revision: crate::Revision,
    ) -> u64 {
        self.zalsa_mut(outside).forget_memos_changed_after(revision)
    }

    /// Every key the named queries hold a memo for (see `Zalsa::memo_keys`). For finding what a persisted
    /// query holds that no longer exists, without asking the query.
    ///
    /// **WARNING:** Cancels other database handles if any exist, like a write.
    #[cfg(feature = "persistence")]
    #[doc(hidden)]
    fn memo_keys(&mut self, outside: &mut crate::Outside<Self>, only: &[&str]) -> Vec<crate::Id> {
        self.zalsa_mut_for_inspection(outside).memo_keys(only)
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
    fn certify_unchanged_memos(
        &mut self,
        outside: &mut crate::Outside<Self>,
    ) -> crate::CertifyReport {
        crate::certify::certify(self.zalsa_mut_for_inspection(outside))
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
        // The id of a handle, which is of the one storage of the process: its page is there.
        let page = id.of_kind::<crate::table::column::Many>();
        zalsa
            .ingredient_at(zalsa.ingredient_index(page))
            .existence(id)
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
    fn cached_query_keys(
        &mut self,
        outside: &mut crate::Outside<Self>,
        inputs: &[crate::Id],
        only: &[&str],
    ) -> Vec<crate::Id> {
        self.zalsa_mut_for_inspection(outside)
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
        outside: &mut crate::Outside<Self>,
        inputs: &[crate::Id],
        drop: bool,
        include_persisted: bool,
        only: &[&str],
        after: &mut dyn FnMut(&'static str, u64),
    ) {
        let zalsa_mut = if drop {
            self.zalsa_mut(outside)
        } else {
            self.zalsa_mut_for_inspection(outside)
        };
        zalsa_mut.values_in_memory_for_inputs(inputs, drop, include_persisted, only, after);
    }

    /// Drop the values of every query that is not persisted: what a query computes again when
    /// something reads it, and that a saved state does not hold. Returns how many were dropped.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[cfg(feature = "persistence")]
    fn drop_regenerable_values(&mut self, outside: &mut crate::Outside<Self>) -> u64 {
        let mut dropped = 0;
        self.values_in_memory(outside, true, false, &[], &mut |_, held| dropped += held);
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
    fn spill_persisted(&mut self, outside: &mut crate::Outside<Self>) -> crate::SpillReport {
        let zalsa_mut = self.zalsa_mut(outside);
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
    fn spill_persisted_for_inputs(
        &mut self,
        outside: &mut crate::Outside<Self>,
        inputs: &[crate::Id],
    ) -> crate::SpillReport {
        self.zalsa_mut(outside).spill_persisted_for_inputs(inputs)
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
    fn try_spill_persisted(
        &mut self,
        outside: &mut crate::Outside<Self>,
    ) -> Result<crate::SpillReport, crate::SpillWriteError> {
        self.zalsa_mut(outside).try_spill_persisted()
    }

    /// Like [`Self::try_spill_persisted`], restricted to memos keyed directly by
    /// these input IDs. An empty list selects nothing and does not flush the store.
    ///
    /// **WARNING:** Just like an ordinary write, this method triggers cancellation.
    #[track_caller]
    #[cfg(feature = "persistence")]
    fn try_spill_persisted_for_inputs(
        &mut self,
        outside: &mut crate::Outside<Self>,
        inputs: &[crate::Id],
    ) -> Result<crate::SpillReport, crate::SpillWriteError> {
        self.zalsa_mut(outside)
            .try_spill_persisted_for_inputs(inputs)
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
    /// What it raised is said: a durability that never changes is not a [`crate::Changeable`], so it cannot be asked for.
    fn synthetic_write(
        &mut self,
        outside: &mut crate::Outside<Self>,
        durability: crate::Changeable,
    ) -> crate::Raised {
        let zalsa_mut = self.zalsa_mut(outside);
        zalsa_mut.new_revision();
        let now = zalsa_mut.current_revision_of_storage();
        zalsa_mut
            .runtime_mut()
            .report_tracked_write(durability, now)
    }

    /// This method cancels all outstanding computations.
    /// If you invoke it while a snapshot exists, it
    /// will block until that snapshot is dropped -- if that snapshot
    /// is owned by the current thread, this could trigger deadlock.
    fn trigger_cancellation(&mut self, outside: &mut crate::Outside<Self>) {
        let _ = self.zalsa_mut(outside);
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
    fn exclusive(&mut self, outside: &mut crate::Outside<Self>) -> Exclusive<'_, Self> {
        self.zalsa_mut(outside).end_scratch_epoch();
        Exclusive {
            _borrow: std::marker::PhantomData,
        }
    }

    /// Retrieves a [`CancellationToken`] for the current database handle.
    fn cancellation_token(&self) -> CancellationToken {
        self.cancellation().clone()
    }

    /// Return the "debug name" (i.e., the struct name, etc) for an "ingredient",
    /// which are the fine-grained components we use to track data. This is intended
    /// for debugging and the contents of the returned string are not semver-guaranteed.
    ///
    /// Ingredient indices can be extracted from [`DatabaseKeyIndex`](`crate::DatabaseKeyIndex`) values.
    fn ingredient_debug_name(&self, ingredient_index: IngredientIndex) -> Cow<'_, str> {
        Cow::Borrowed(self.zalsa().ingredient_at(ingredient_index).debug_name())
    }
}

/// The ids of the tracked structs of the ingredient named `name` that exist, without reading any of them: what a state that
/// was restored holds of a struct before the query that makes it again has.
#[cfg(feature = "persistence")]
pub fn live_struct_ids<Db: Database>(db: &Db, name: &str) -> Vec<crate::Id> {
    db.zalsa().live_struct_ids(name)
}

pub fn current_revision<Db: Database>(db: &Db) -> Revision {
    db.zalsa().current_revision()
}

#[cfg(feature = "persistence")]
pub use persistence::PersistenceExt;

#[cfg(feature = "persistence")]
mod persistence {
    use crate::save::SaveContext;
    use crate::zalsa::Zalsa;
    use crate::{Database, IngredientIndex, Runtime};

    use std::fmt;

    use serde::de::{self, DeserializeSeed, SeqAccess};
    use serde::ser::SerializeMap;

    /// What a database that can be saved and restored can do, for any database.
    pub trait PersistenceExt: crate::Database {
        /// Say how to tell what a key of a kind holds now (see `salsa::keyed::read_of`): `describe` gives a number for what the key, read under a scope, holds in the
        /// values in force, the same for the same, and a number for a key nothing holds too; `None` for what it cannot tell. A result that read keys no one describes
        /// is not kept (see [`Self::keep_variants`](crate::Database#method.keep_variants)). It reads what it reads without being depended on, and it runs no query: the
        /// session it is given is one of [`Reading`](crate::Reading), which cannot ask for one.
        fn describe_keys(
            &mut self,
            outside: &mut crate::Outside<Self>,
            kind: u32,
            describe: for<'s, 'b> fn(
                &mut crate::Session<'s, 'b, '_, Self, crate::Reading>,
                crate::Id,
                crate::Id,
            ) -> Option<u64>,
        ) where
            Self: Sized,
        {
            let describer: Box<crate::keyed::Describer<Self>> =
                Box::new(move |db: &Self, zalsa_local, scope, key| {
                    crate::session::describing_session(db, zalsa_local, |session| {
                        describe(session, scope, key)
                    })
                });
            self.zalsa_mut(outside)
                .describers_mut()
                .insert(kind, describer);
        }

        /// Say which kept results the pass that just ended had no use for: one that was neither computed nor given back since the last call, and is not marked, is idle
        /// since the current revision. A host calls it when a pass that asks what it asks has completed, so that what a cleanup drops first is what has gone longest
        /// unused. Returns how many were marked now.
        fn age_kept_results(&self) -> u64 {
            let zalsa = self.zalsa();
            let now = zalsa.current_revision().as_usize() as u64;
            let marked = zalsa
                .ingredients()
                .map(|ingredient| ingredient.age_kept(now))
                .sum();
            crate::variants::MARKED.fetch_add(marked, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(INFO, target: "salsa::variants", marked, now, "kept results the pass had no use for are marked idle");
            marked
        }

        /// Since which revision each kept result has been idle, `None` for one in use.
        fn kept_idle_since(&self) -> Vec<Option<u64>> {
            let mut found = Vec::new();
            for layered in self.zalsa().ingredients() {
                layered.kept_idle_since(&mut found);
            }
            found
        }

        /// Keep, by what each read, the results the layer being recorded has computed, while the values they read are in force: called before what a flip wrote is
        /// written back. A kept result is given back in place of running its query when everything it read holds what it held.
        ///
        /// Runs nothing: a result that read something not current is not kept. Serializing a value may need the database attached, which is the caller's to do.
        fn keep_variants(&self, outside: &mut crate::Outside<<Self as crate::Identity>::Is>) {
            self.keep_variants_in(outside, &crate::variants::KeepPass::begin());
        }

        /// As [`Self::keep_variants`], in a pass that the caller keeps, to say afterwards what the pass did.
        #[doc(hidden)]
        fn keep_variants_in(
            &self,
            outside: &mut crate::Outside<<Self as crate::Identity>::Is>,
            pass: &crate::variants::KeepPass<Self>,
        ) {
            let started = std::time::Instant::now();
            let (mut kept, mut not_kept) = (0_u64, 0_u64);
            outside.root(self, |mut zalsa_local| {
                for (said, not) in self.zalsa().ingredients().map(|ingredient| {
                    ingredient.keep_variants(self, zalsa_local.reborrow_reading(), pass)
                }) {
                    kept += said;
                    not_kept += not;
                }
            });
            crate::tracing::diag!(INFO, target: "salsa::variants", variants_kept = kept, variants_not_kept = not_kept, micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX), "the results of a flip are kept by what they read");
        }

        /// Have a layer put back the fields of the tracked struct `S`, whose fields are of the types of `F` in order, as it puts back memos: what a recorded layer writes
        /// in them is kept in the layer, and what they held before, with when each was last written, is put back. A struct whose fields a layer does not put back is
        /// written back by running again the query that made it, which dates a field with a value it may never have changed from. `F` is the fields of `S`: a type that is
        /// not is refused when the code is built.
        fn keep_fields_over_layers<S, F: Clone + 'static>(
            &mut self,
            outside: &mut crate::Outside<Self>,
        ) where
            S: crate::tracked_struct::TrackedStructInDb<Self>,
            Self: crate::zalsa::StoresJar<
                    crate::tracked_struct::JarImpl<
                        <S as crate::tracked_struct::TrackedStructInDb<Self>>::Configuration,
                    >,
                >,
            <S as crate::tracked_struct::TrackedStructInDb<Self>>::Configuration:
                crate::tracked_struct::Configuration<Fields = F>,
        {
            let zalsa = self.zalsa_mut(outside);
            let jar = <Self as crate::zalsa::StoresJar<
                crate::tracked_struct::JarImpl<
                    <S as crate::tracked_struct::TrackedStructInDb<Self>>::Configuration,
                >,
            >>::jar(zalsa);
            crate::storage_layout::Headed::<Self>::head(jar)
                .keep_fields_with(<F as Clone>::clone as fn(&F) -> F);
        }

        /// Verify every persisted memo at the current revision, running again the queries whose
        /// dependencies changed. Call it before [`Self::as_serialize`](crate::Database#method.as_serialize): a memo is saved with the
        /// dependencies of the queries it reads as they are now, and so must be valid as of now.
        fn verify_persisted_memos(
            &self,
            outside: &mut crate::Outside<<Self as crate::Identity>::Is>,
        ) {
            self.verify_persisted_memos_part(outside, 0, 1);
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
        fn verify_persisted_memos_by_closure_part(
            &self,
            outside: &mut crate::Outside<<Self as crate::Identity>::Is>,
            part: usize,
            parts: usize,
        ) {
            outside.root(self, |mut zalsa_local| {
                for (index, ingredient) in self
                    .zalsa()
                    .ingredients()
                    .filter(|ingredient| ingredient.is_persistable())
                    .enumerate()
                {
                    if index % parts.max(1) != part {
                        continue;
                    }
                    ingredient.verify_persisted_by_closure(self, zalsa_local.reborrow());
                }
            });
        }

        /// The memos of one part of `parts` of every persisted ingredient: part `part` takes the memos whose
        /// key, as a number, is `part` modulo `parts`: a part does not depend on which memos exist when it looks. Calling it for each part, each from a handle of its own on its own
        /// thread, verifies every memo as [`Self::verify_persisted_memos`](crate::Database#method.verify_persisted_memos) does, with the walks
        /// through what the memos read shared between the threads as queries are.
        fn verify_persisted_memos_part(
            &self,
            outside: &mut crate::Outside<<Self as crate::Identity>::Is>,
            part: usize,
            parts: usize,
        ) {
            outside.root(self, |mut zalsa_local| {
                for ingredient in self
                    .zalsa()
                    .ingredients()
                    .filter(|ingredient| ingredient.is_persistable())
                {
                    ingredient.verify_persisted(self, zalsa_local.reborrow(), part, parts);
                }
            });
        }

        /// [`Self::verify_persisted_memos_part`](crate::Database#method.verify_persisted_memos_part) running no query: what each memo read is walked and compared by revision, and a memo that could only be shown
        /// current by running something is left as it is, unverified. A save stores what the run has and calculates nothing.
        fn verify_persisted_memos_without_running_part(
            &self,
            outside: &mut crate::Outside<<Self as crate::Identity>::Is>,
            part: usize,
            parts: usize,
        ) {
            outside.root(self, |mut zalsa_local| {
                for ingredient in self
                    .zalsa()
                    .ingredients()
                    .filter(|ingredient| ingredient.is_persistable())
                {
                    ingredient.verify_persisted(self, zalsa_local.reborrow_reading(), part, parts);
                }
            });
        }

        /// The persisted memos that are not verified in the current revision, found by looking at each once: what a save has to walk. A save that walked every memo
        /// in each of its parts looked at all of them as many times as it had parts, to walk the few that were not current.
        fn unverified_persisted_memos(&self) -> Vec<crate::DatabaseKeyIndex> {
            let zalsa = self.zalsa();
            let mut found = Vec::new();
            for ingredient in zalsa
                .ingredients()
                .filter(|ingredient| ingredient.is_persistable())
            {
                ingredient.unverified_persisted(&mut found);
            }
            found
        }

        /// [`Self::verify_persisted_memos_without_running_part`](crate::Database#method.verify_persisted_memos_without_running_part) for the memos given, which any share of [`Self::unverified_persisted_memos`](crate::Database#method.unverified_persisted_memos) is.
        fn verify_memos_without_running(
            &self,
            outside: &mut crate::Outside<<Self as crate::Identity>::Is>,
            memos: &[crate::DatabaseKeyIndex],
        ) {
            outside.root(self, |mut zalsa_local| {
                for memo in memos {
                    self.zalsa()
                        .ingredient_at(memo.ingredient_index())
                        .verify_persisted_key(
                            self,
                            zalsa_local.reborrow_reading(),
                            memo.key_index(),
                        );
                }
            });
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
        fn register_cutoff(
            &mut self,
            outside: &mut crate::Outside<Self>,
            query: &str,
            fingerprint: &str,
        ) -> bool
        where
            Self: Sized,
        {
            let zalsa = self.zalsa();
            let find = |name: &str| {
                zalsa
                    .ingredients()
                    .find(|ingredient| ingredient.debug_name() == name && ingredient.is_function())
                    .map(|ingredient| ingredient.ingredient_index())
            };
            match (find(query), find(fingerprint)) {
                (Some(query), Some(fingerprint)) => {
                    self.zalsa_mut(outside).register_cutoff(query, fingerprint);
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
        fn as_serialize<'a>(
            &'a mut self,
            outside: &'a mut crate::Outside<Self>,
        ) -> impl serde::Serialize + 'a {
            SerializeDatabase::new(self, outside)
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
        fn try_serialize<S>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            serializer: S,
        ) -> Result<S::Ok, crate::SaveError>
        where
            S: serde::Serializer,
            S::Error: Send + Sync + 'static,
        {
            let errors = SaveContext::new();
            let result = serde::Serialize::serialize(
                &SerializeDatabase::with_errors(self, outside, Some(&errors)),
                serializer,
            );
            errors.finish(result)
        }

        /// How large each ingredient that is saved is, in the encoding `encoded_size` measures: the
        /// name of the ingredient and what `encoded_size` says of what is saved of it. This
        /// encodes the whole database once more, so it is for finding out where the size of a
        /// saved database is, not for every save.
        fn ingredient_sizes(
            &mut self,
            outside: &mut crate::Outside<Self>,
            measure: &impl Measure,
        ) -> Vec<(&'static str, usize)> {
            let zalsa = self.zalsa_mut(outside);
            let inspection = zalsa.exclusive_memos().into_inspection();
            let zalsa = inspection.storage();
            zalsa.begin_save();
            let _ends = zalsa.save_ends();
            // Measured as a binary state is, which is what the sizes are of.
            let form = crate::blob::Form::Blobs;
            inspection
                .ingredients()
                .filter(|ingredient| ingredient.ingredient_ref().should_serialize())
                .map(|ingredient| {
                    let name = ingredient.ingredient_ref().debug_name();
                    let saved = SerializeIngredient(ingredient, form, None);
                    (name, measure.size(&saved))
                })
                .collect()
        }

        /// Say how the state this database was restored from cut each ingredient into chunks (by
        /// ingredient index), so that a save can leave to it the entries nothing has changed (see
        /// [`PlannedChunk`](crate::PlannedChunk)). It is used by the next [`Self::save_segments`](crate::Database#method.save_segments).
        fn set_chunk_plan(
            &mut self,
            outside: &mut crate::Outside<Self>,
            plan: Vec<(u32, Vec<crate::chunks::PlannedChunk>)>,
        ) {
            self.zalsa_mut(outside).set_chunk_plan(plan);
        }

        /// Save the database as a header and then one serialization per ingredient, in the order a
        /// restore has to read them, so that each can be written (and later reused or read) by
        /// itself and only one is encoded at a time. `header` is given what [`SegmentHeader`]
        /// deserializes; `segment` is given each ingredient with what names it.
        ///
        /// Cancels other workers and waits for their database handles to be dropped.
        fn save_segments<K: SegmentSink>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            sink: &mut K,
        ) -> Result<(), K::Error> {
            self.save_segments_with_errors(outside, None, sink)
        }

        /// Save segments while retaining inner codec and callback errors and this call site.
        ///
        /// Like `save_segments`, callbacks serialize synchronously. On error,
        /// output already written by earlier callbacks remains the caller's responsibility.
        #[track_caller]
        fn try_save_segments<K: SegmentSink>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            sink: &mut K,
        ) -> Result<(), crate::SaveError>
        where
            K::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
        {
            let errors = SaveContext::new();
            let result = self.save_segments_with_errors(outside, Some(&errors), sink);
            errors.finish(result)
        }

        fn save_segments_with_errors<K: SegmentSink>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            errors: Option<&SaveContext>,
            sink: &mut K,
        ) -> Result<(), K::Error> {
            let zalsa = self.zalsa_mut(outside);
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
                    .filter(|ingredient| ingredient.should_serialize())
                    .filter(|ingredient| !ingredient.all_verified_now())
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
                .filter(|ingredient| ingredient.ingredient_ref().should_serialize())
                .collect::<Vec<_>>();
            // Structs before the tracked functions whose memos refer to them.
            ingredients.sort_by_key(|ingredient| ingredient.ingredient_ref().jar_kind());
            let format = RecordedFormat::default();
            sink.header(&SerializeHeader {
                format: &format,
                runtime: zalsa.runtime(),
                pages: zalsa.page_owners(),
                ingredients: ingredients
                    .iter()
                    .map(|i| i.ingredient_ref().ingredient_index().as_u32())
                    .collect(),
            })?;
            // The ingredients are saved as the header says, whatever serializers they are given to.
            let form = crate::blob::Form::of(format.blobs());
            // A memo is saved with the edges it was restored with; which of its own edges are saved
            // as the watermark depends on the durability of what they read, so a write that changed
            // one makes the memos of every function suspect.
            let durabilities_held = zalsa
                .ingredients()
                .all(|ingredient| !ingredient.changed_durability());
            if !durabilities_held {
                let changed: Vec<_> = zalsa
                    .ingredients()
                    .filter(|ingredient| ingredient.changed_durability())
                    .map(|ingredient| (ingredient.debug_name(), ingredient.changed_durability_by()))
                    .collect();
                crate::tracing::diag!(INFO, target: "salsa::save_reuse",
                    changed = ?changed,
                    "a write changed the durability of an input, so no ingredient of tracked functions is copied whole"
                );
            }
            for inspected in ingredients {
                let ingredient = inspected.ingredient_ref();
                let untouched = ingredient.unchanged_since_restore();
                let durable = durabilities_held || !ingredient.is_function();
                // Whether every memo is verified is a visit of every memo: it is looked at when the rest says the ingredient may be copied.
                let verified = untouched && durable && ingredient.all_verified_now();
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
                        touched_by = ingredient.touched_by().as_deref().unwrap_or("-"),
                        "an ingredient is saved from what it holds, and not copied whole"
                    );
                }
                sink.segment(named, &SerializeIngredient(inspected, form, errors))?;
            }
            Ok(())
        }

        /// Every ingredient that is saved when it has something to save, or not, by index: its name and
        /// the file it is declared in. What a state restores into has to number its ingredients as the
        /// one that saved it did, and this is how that is checked.
        fn ingredient_layout(
            &mut self,
            outside: &mut crate::Outside<Self>,
        ) -> Vec<(u32, &'static str, &'static str)> {
            let zalsa = self.zalsa_mut(outside);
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
        fn restore_segment<'db, D>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            header: &SegmentHeader,
            index: u32,
            deserializer: D,
        ) -> Result<(), D::Error>
        where
            D: serde::Deserializer<'db>,
        {
            // A refusal is text to the error of a format: the typed restores (`try_restore_segment`) keep what it says.
            decode_segment(self.zalsa_mut(outside), header, index, deserializer)?
                .map_err(crate::restore::Refusal::into_error)
        }

        /// Restore a segment, retaining typed dependency failures and the
        /// requesting caller. Concrete deserializer errors and their source chains
        /// survive ingredient type erasure.
        ///
        /// This compatibility API modifies the database in place. Use
        /// [`Self::begin_restore`](crate::Database#method.begin_restore) for atomic restoration across all segments.
        #[track_caller]
        fn try_restore_segment<'de, D>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            header: &SegmentHeader,
            index: u32,
            deserializer: D,
        ) -> Result<(), crate::RestoreError>
        where
            D: serde::Deserializer<'de>,
            D::Error: Send + Sync + 'static,
        {
            let errors = crate::restore::RestoreContext::enter();
            errors.finish(decode_segment(
                self.zalsa_mut(outside),
                header,
                index,
                deserializer,
            ))
        }

        /// Stage a segmented snapshot without changing this database until commit.
        ///
        /// Take [`RestoreTransaction::step`] for the segment the manifest says is next, restore it
        /// ([`ExpectedSegment::restore`]), and step again, until the step is [`RestoreStep::Complete`],
        /// which commits ([`CompleteRestore::commit`]). Before commit, an error, unwind, or dropped
        /// transaction discards the incoming state. The mutable borrow prevents queries from
        /// observing an incomplete restore. Headers saved before manifests were
        /// added are rejected; the legacy streaming API still accepts them.
        /// Like `try_deserialize`, successful commit replaces all query state while
        /// retaining host configuration. Staging holds old and incoming values in
        /// memory together without copying the old state. Cancels other workers.
        #[track_caller]
        fn begin_restore<'a>(
            &'a mut self,
            outside: &'a mut crate::Outside<Self>,
            header: SegmentHeader,
        ) -> Result<RestoreTransaction<'a, Self>, crate::RestoreError> {
            use crate::RestoreStateError;
            let errors = crate::restore::RestoreContext::enter();
            let SegmentHeader {
                _format: format,
                runtime,
                pages,
                ingredients,
            } = header;
            let indices =
                ingredients.ok_or_else(|| errors.state(RestoreStateError::MissingManifest))?;
            let zalsa = self.zalsa_mut_for_inspection(&mut *outside);
            let count = zalsa.ingredients().count();
            let mut seen = crate::hash::FxHashSet::default();
            let mut previous_kind = crate::zalsa::JarKind::Struct;
            for &index in &indices {
                let Some(ingredient) = zalsa.admit_ingredient(index) else {
                    return Err(errors.state(RestoreStateError::InvalidIngredient { index, count }));
                };
                if !seen.insert(index) {
                    return Err(errors.state(RestoreStateError::DuplicateIngredient { index }));
                }
                let kind = zalsa.ingredient_at(ingredient).jar_kind();
                if kind < previous_kind {
                    return Err(errors.state(RestoreStateError::IngredientOrder { index }));
                }
                previous_kind = kind;
            }
            let staged = zalsa.stage_restore();
            staged
                .restore_pages(&pages)
                .map_err(|error| errors.state(error))?;
            // The stamps stand for the revision the state was saved at, which is the runtime's.
            let frame = crate::restore::Frame::new(
                runtime.current_revision(),
                crate::blob::Form::of(format.blobs()),
            );
            Ok(RestoreTransaction {
                db: self,
                outside,
                staged,
                runtime,
                frame,
                remaining: indices.into_iter(),
            })
        }

        /// Take the runtime's state from the header, once every segment is restored.
        fn finish_segments(
            &mut self,
            outside: &mut crate::Outside<Self>,
            header: SegmentHeader,
        ) -> crate::Restoration {
            // Every segment is restored: the restore is finished where all of them are, once, in the order that a restore is. What it
            // gives to be committed has nothing to be committed to here (the segments were restored in place), and what it found out is
            // the caller's.
            crate::zalsa::Decoded::of(self.zalsa_mut(outside))
                .seal(header.runtime)
                .1
        }

        /// Deserialize the database using a [`serde::Deserializer`].
        ///
        /// This method will modify the database in-place based on the serialized data.
        fn deserialize<'db, D>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            deserializer: D,
        ) -> Result<crate::Restoration, D::Error>
        where
            D: serde::Deserializer<'db>,
        {
            let zalsa = self.zalsa_mut(outside);
            let runtime = DeserializeDatabase(&mut *zalsa)
                .deserialize(deserializer)?
                .map_err(crate::restore::Refusal::into_error)?;
            Ok(crate::zalsa::Decoded::of(zalsa).seal(runtime).1)
        }

        /// Atomically replace the database from a snapshot, retaining original
        /// deserializer errors, typed validation details, and the requesting caller.
        ///
        /// After other workers have been cancelled, a decoding failure or unwind
        /// discards the staged replacement. Existing inputs,
        /// memos, ownership links, and runtime revisions remain intact. Success
        /// replaces all query state; IDs from the previous state must be discarded.
        /// Host configuration is retained. Staging holds both the
        /// old and incoming state in memory until publication; it does not clone
        /// or serialize the old values. Deserializer side effects outside Salsa
        /// are not rolled back. Old values are dropped after publication; if an
        /// application destructor panics, the replacement remains installed.
        #[track_caller]
        fn try_deserialize<'de, D>(
            &mut self,
            outside: &mut crate::Outside<Self>,
            deserializer: D,
        ) -> Result<crate::Restoration, crate::RestoreError>
        where
            D: serde::Deserializer<'de>,
            D::Error: Send + Sync + 'static,
        {
            let errors = crate::restore::RestoreContext::enter();
            let mut staged = self.zalsa_mut_for_inspection(outside).stage_restore();
            let runtime =
                errors.finish(DeserializeDatabase(&mut staged).deserialize(deserializer))?;
            let (sealed, restoration) = crate::zalsa::Decoded::of(staged).seal(runtime);
            self.zalsa_commit_restore(outside, sealed);
            Ok(restoration)
        }
    }

    impl<Db: crate::Database> PersistenceExt for Db {}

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

    /// Where [`PersistenceExt::save_segments`] puts what it saves: the header, then each ingredient, each
    /// given as a value to serialize. Each is serialized by the method that is given it, with the
    /// serializer of the caller's choice, so that no serializer is erased.
    pub trait SegmentSink {
        /// What a method fails with.
        type Error;
        /// Take the header: what [`SegmentHeader`] deserializes.
        fn header<T: serde::Serialize>(&mut self, header: &T) -> Result<(), Self::Error>;
        /// Take an ingredient, named by `segment`.
        fn segment<T: serde::Serialize>(
            &mut self,
            segment: Segment,
            part: &T,
        ) -> Result<(), Self::Error>;
    }

    /// How large a value is in the encoding of the caller's choice, for [`PersistenceExt::ingredient_sizes`].
    pub trait Measure {
        fn size<T: serde::Serialize>(&self, part: &T) -> usize;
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

    /// An atomic, exclusively borrowed segmented restore, as a chain of exchanges: what it holds is given by [`Self::step`] to
    /// whoever has it, and comes back from the step that is taken, so that nothing can be restored out of the order of the manifest, no
    /// segment can be left out, and a transaction that failed has nothing left to be committed.
    ///
    /// Only a successful [`CompleteRestore::commit`] publishes the incoming state. Dropping any of the values of the chain, failing
    /// a segment, or unwinding before commit leaves the database unchanged.
    #[must_use = "restore segments and commit, or drop to abort"]
    pub struct RestoreTransaction<'db, Db: Database> {
        db: &'db mut Db,
        outside: &'db mut crate::Outside<Db>,
        staged: Zalsa<Db>,
        /// What the state says of the runtime: the stamps are restored as of its revision, and it is installed when the restore is sealed.
        runtime: Runtime,
        frame: crate::restore::Frame,
        /// The segments that the manifest says are still to come, in its order.
        remaining: std::vec::IntoIter<u32>,
    }

    /// What is next in a [`RestoreTransaction`]: the segment the manifest says, or that every one has been restored.
    #[must_use = "restore the segment, or commit, or drop to abort"]
    pub enum RestoreStep<'db, Db: Database> {
        /// The right to restore the next segment of the manifest, and only that one.
        Segment(ExpectedSegment<'db, Db>),
        /// Every segment of the manifest is restored.
        Complete(CompleteRestore<'db, Db>),
    }

    impl<'db, Db: Database> RestoreTransaction<'db, Db> {
        /// What is next: the segment that the manifest says, as the right to restore it (which [`ExpectedSegment::index`] names, so that
        /// the caller finds its bytes), or that the manifest is exhausted, as the right to commit.
        pub fn step(mut self) -> RestoreStep<'db, Db> {
            match self.remaining.next() {
                Some(index) => RestoreStep::Segment(ExpectedSegment {
                    transaction: self,
                    index,
                }),
                None => RestoreStep::Complete(CompleteRestore { transaction: self }),
            }
        }
    }

    /// The right to restore one segment of a [`RestoreTransaction`]: the one its manifest says is next. Only [`RestoreTransaction::step`]
    /// gives one, and restoring the segment gives the transaction back.
    #[must_use = "restore the segment, or drop to abort"]
    pub struct ExpectedSegment<'db, Db: Database> {
        transaction: RestoreTransaction<'db, Db>,
        index: u32,
    }

    impl<'db, Db: Database> ExpectedSegment<'db, Db> {
        /// The number of the ingredient whose segment this is to restore: what `save_segments` called it.
        pub fn index(&self) -> u32 {
            self.index
        }

        /// Decode the segment, retaining its concrete errors and this caller. A failure drops the transaction: the database is unchanged.
        #[track_caller]
        pub fn restore<'de, D>(
            mut self,
            deserializer: D,
        ) -> Result<RestoreTransaction<'db, Db>, crate::RestoreError>
        where
            D: de::Deserializer<'de>,
            D::Error: Send + Sync + 'static,
        {
            let errors = crate::restore::RestoreContext::enter();
            // The manifest was admitted by `begin_restore`: every index of it is an ingredient of the storage.
            let index = IngredientIndex::from_stored(self.index);
            let result = self.transaction.staged.decode_ingredient(
                index,
                self.transaction.frame,
                deserializer,
            );
            errors.finish(result)?;
            #[cfg(feature = "accumulator")]
            self.transaction
                .staged
                .exclusive_memos()
                .finish_restoring_accumulators(index);
            Ok(self.transaction)
        }
    }

    /// The right to publish a [`RestoreTransaction`] whose every segment is restored. Only [`RestoreTransaction::step`] gives one, and
    /// only when the manifest is exhausted.
    #[must_use = "commit the restore, or drop to abort"]
    pub struct CompleteRestore<'db, Db: Database> {
        transaction: RestoreTransaction<'db, Db>,
    }

    impl<Db: Database> CompleteRestore<'_, Db> {
        /// Publish the replacement: what was restored is said to the caller. Old values are dropped afterwards; if an application
        /// destructor panics, the replacement remains installed.
        pub fn commit(self) -> crate::Restoration {
            let RestoreTransaction {
                db,
                outside,
                staged,
                runtime,
                ..
            } = self.transaction;
            // Every segment of the manifest is restored: the restore is finished, and then published.
            let (sealed, restoration) = crate::zalsa::Decoded::of(staged).seal(runtime);
            db.zalsa_commit_restore(outside, sealed);
            restoration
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
    #[serde(rename = "Database", bound = "")]
    pub struct SerializeDatabase<'db, Db: Database> {
        format: WrittenFormat,
        runtime: &'db Runtime,
        pages: Vec<u32>,
        ingredients: SerializeIngredients<'db, Db>,
    }

    impl<'db, Db: Database> SerializeDatabase<'db, Db> {
        /// Acquires exclusive storage access for the lifetime of the serializer.
        fn new(db: &'db mut Db, outside: &mut crate::Outside<Db>) -> Self {
            Self::with_errors(db, outside, None)
        }

        fn with_errors(
            db: &'db mut Db,
            outside: &mut crate::Outside<Db>,
            errors: Option<&'db SaveContext>,
        ) -> Self {
            let zalsa = db.zalsa_mut(outside);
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

    struct SerializeIngredients<'db, Db: Database>(
        crate::zalsa::MemoInspection<'db, Db>,
        Option<&'db SaveContext>,
    );

    impl<Db: Database> serde::Serialize for SerializeIngredients<'_, Db> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            let SerializeIngredients(inspection, errors) = self;
            let zalsa = inspection.storage();
            let _ends = zalsa.save_ends();
            // The format written before this was the one of this serializer's kind, and it is the same serializer.
            let form = crate::blob::Form::of(!serializer.is_human_readable());

            let mut ingredients = inspection
                .ingredients()
                .filter(|ingredient| ingredient.ingredient_ref().should_serialize())
                .collect::<Vec<_>>();

            // Ensure structs are serialized before tracked functions, as deserializing a
            // memo requires its input struct to have been deserialized.
            ingredients.sort_by_key(|ingredient| ingredient.ingredient_ref().jar_kind());

            let mut map = serializer.serialize_map(Some(ingredients.len()))?;
            for ingredient in ingredients {
                map.serialize_entry(
                    &ingredient.ingredient_ref().ingredient_index().as_u32(),
                    &SerializeIngredient(ingredient, form, *errors),
                )?;
            }

            map.end()
        }
    }

    struct SerializeIngredient<'db, Db: Database>(
        crate::zalsa::Inspected<'db, Db>,
        crate::blob::Form,
        Option<&'db SaveContext>,
    );

    impl<Db: Database> serde::Serialize for SerializeIngredient<'_, Db> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            match self.2 {
                Some(errors) => self.0.serialize_with_errors(self.1, errors, serializer),
                None => self.0.serialize(self.1, serializer),
            }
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

    pub struct DeserializeDatabase<'db, Db: Database>(pub &'db mut Zalsa<Db>);

    impl<'de, Db: Database> de::DeserializeSeed<'de> for DeserializeDatabase<'_, Db> {
        /// What the state says of the runtime, which is what a restore finishes with (see `Decoded::seal`).
        type Value = crate::restore::Restored<Runtime>;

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

    impl<'de, Db: Database> serde::de::Visitor<'de> for DeserializeDatabase<'_, Db> {
        type Value = crate::restore::Restored<Runtime>;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("struct Database")
        }

        fn visit_seq<V>(self, seq: V) -> Result<crate::restore::Restored<Runtime>, V::Error>
        where
            V: SeqAccess<'de>,
        {
            crate::restore::draining_seq(seq, |seq| {
                let format: FormatVersion = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let runtime: Runtime = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                let pages: Vec<u32> = seq
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(2, &self))?;
                crate::restore::refused!(self.0.restore_pages(&pages).map_err(Into::into));
                let frame = crate::restore::Frame::new(
                    runtime.current_revision(),
                    crate::blob::Form::of(format.blobs()),
                );
                let restored = seq
                    .next_element_seed(DeserializeIngredients(self.0, frame))?
                    .ok_or_else(|| de::Error::invalid_length(3, &self))?;
                crate::restore::refused!(restored);
                Ok(Ok(runtime))
            })
        }

        fn visit_map<V>(self, map: V) -> Result<crate::restore::Restored<Runtime>, V::Error>
        where
            V: serde::de::MapAccess<'de>,
        {
            crate::restore::draining_map(map, |map| {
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
                            crate::restore::refused!(
                                self.0.restore_pages(&pages).map_err(Into::into)
                            );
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
                            let frame = crate::restore::Frame::new(
                                Runtime::current_revision(runtime),
                                crate::blob::Form::of(format.is_some_and(FormatVersion::blobs)),
                            );
                            let restored =
                                map.next_value_seed(DeserializeIngredients(self.0, frame))?;
                            crate::restore::refused!(restored);
                            ingredients = Some(());
                        }
                    }
                }

                let _ = format.ok_or_else(|| de::Error::missing_field("format"))?;
                let runtime = runtime.ok_or_else(|| serde::de::Error::missing_field("runtime"))?;
                let () =
                    ingredients.ok_or_else(|| serde::de::Error::missing_field("ingredients"))?;
                debug_assert!(pages_restored, "the ingredients came after the pages");
                Ok(Ok(runtime))
            })
        }
    }

    /// Restores the ingredient at `index` from `deserializer`, into the pages that `header` lists.
    fn decode_segment<'de, Db: Database, D: serde::Deserializer<'de>>(
        zalsa: &mut Zalsa<Db>,
        header: &SegmentHeader,
        index: u32,
        deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        let frame = crate::restore::Frame::new(
            header.runtime.current_revision(),
            crate::blob::Form::of(header._format.blobs()),
        );
        // The pages the header lists are made before the first slot is written; once they are, this finds them there, so each segment
        // may be the first this database is given.
        crate::restore::refused!(zalsa.restore_pages(&header.pages).map_err(Into::into));
        let index = crate::restore::refused!(restore_ingredient_index(zalsa, index));
        zalsa.invalidate_memo_layers();
        let started = std::time::Instant::now();
        let result = zalsa.decode_ingredient(index, frame, deserializer)?;
        let name = zalsa.ingredient_at(index).debug_name();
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
        Ok(result)
    }

    fn restore_ingredient_index<Db: Database>(
        zalsa: &Zalsa<Db>,
        index: u32,
    ) -> crate::restore::Restored<IngredientIndex> {
        zalsa.admit_ingredient(index).ok_or_else(|| {
            crate::RestoreStateError::InvalidIngredient {
                index,
                count: zalsa.ingredients().count(),
            }
            .into()
        })
    }

    struct DeserializeIngredients<'db, Db: Database>(&'db mut Zalsa<Db>, crate::restore::Frame);

    impl<'de, Db: Database> serde::de::Visitor<'de> for DeserializeIngredients<'_, Db> {
        type Value = crate::restore::Restored;

        fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
            formatter.write_str("a map")
        }

        fn visit_map<M>(self, access: M) -> Result<Self::Value, M::Error>
        where
            M: serde::de::MapAccess<'de>,
        {
            crate::restore::draining_map(access, |access| {
                let DeserializeIngredients(zalsa, frame) = self;

                zalsa.invalidate_memo_layers();

                let mut seen = crate::hash::FxHashSet::default();
                let mut previous_kind = crate::zalsa::JarKind::Struct;
                while let Some(index) = access.next_key::<u32>()? {
                    // A refusal is returned with the value of this entry unread, which the map is left to skip.
                    if !seen.insert(index) {
                        access.next_value::<de::IgnoredAny>()?;
                        return Ok(Err(
                            crate::RestoreStateError::DuplicateIngredient { index }.into()
                        ));
                    }
                    let index = match restore_ingredient_index(zalsa, index) {
                        Ok(index) => index,
                        Err(refusal) => {
                            access.next_value::<de::IgnoredAny>()?;
                            return Ok(Err(refusal));
                        }
                    };
                    let kind = zalsa.ingredient_at(index).jar_kind();
                    if kind < previous_kind {
                        access.next_value::<de::IgnoredAny>()?;
                        return Ok(Err(crate::RestoreStateError::IngredientOrder {
                            index: index.as_u32(),
                        }
                        .into()));
                    }
                    previous_kind = kind;

                    // The ingredient is held exclusively beside what its decode may use of the rest of the storage: nothing is
                    // taken out of the registry.
                    //
                    // Deserialize the ingredient, and say how long it took: which ingredient a restore
                    // waits for is not otherwise visible.
                    let started = std::time::Instant::now();
                    let result = access.next_value_seed(DeserializeIngredient {
                        zalsa: &mut *zalsa,
                        index,
                        frame,
                    });
                    let name = zalsa.ingredient_at(index).debug_name();
                    crate::tracing::event!(
                        DEBUG,
                        ingredient = name,
                        micros = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX),
                        "deserialized an ingredient"
                    );
                    crate::restore::refused!(result?);
                    #[cfg(feature = "accumulator")]
                    zalsa.exclusive_memos().finish_restoring_accumulators(index);
                }

                Ok(Ok(()))
            })
        }
    }

    impl<'de, Db: Database> serde::de::DeserializeSeed<'de> for DeserializeIngredients<'_, Db> {
        type Value = crate::restore::Restored;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            deserializer.deserialize_map(self)
        }
    }

    /// The decode of the ingredient at `index`, as what a map is read into.
    struct DeserializeIngredient<'db, Db: Database> {
        zalsa: &'db mut Zalsa<Db>,
        index: IngredientIndex,
        frame: crate::restore::Frame,
    }

    impl<'de, Db: Database> serde::de::DeserializeSeed<'de> for DeserializeIngredient<'_, Db> {
        type Value = crate::restore::Restored;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            self.zalsa
                .decode_ingredient(self.index, self.frame, deserializer)
        }
    }
}

#[cfg(feature = "persistence")]
pub use persistence::{
    CompleteRestore, ExpectedSegment, Measure, RestoreStep, RestoreTransaction, Segment,
    SegmentHeader, SegmentKind, SegmentSink,
};

#[cfg(feature = "salsa_unstable")]
pub use memory_usage::{IngredientInfo, PageInfo};

#[cfg(feature = "salsa_unstable")]
pub use memory_usage::MemoryUsageExt;
#[cfg(feature = "salsa_unstable")]
pub(crate) use memory_usage::{MemoInfo, SlotInfo};

#[cfg(feature = "salsa_unstable")]
mod memory_usage {
    use hashbrown::HashMap;

    /// What a database says of its memory.
    pub trait MemoryUsageExt: crate::Database {
        /// Returns memory usage information about ingredients in the database.
        ///
        /// **WARNING:** Just like an ordinary write, this method triggers
        /// cancellation. It blocks until all other database handles are dropped,
        /// which can deadlock if the current thread owns another handle.
        fn memory_usage(&mut self, outside: &mut crate::Outside<Self>) -> DatabaseInfo {
            // Measuring fields and memos requires exclusive access to their storage.
            // `Database::trigger_cancellation` can be overridden by safe downstream code,
            // so it cannot provide this guarantee. Call `zalsa_mut` directly, relying
            // on the unsafe `ZalsaDatabase` contract to cancel and drain other handles.
            let exclusive = self.zalsa_mut(outside).exclusive_memos();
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

    impl<Db: crate::Database> MemoryUsageExt for Db {}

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

/// What a database keeps for the length of a revision.
pub trait ScratchExt: crate::Database {
    /// Runs `f` with this handle's [`Scratch`] of kind `S`, for the borrow of the database that `self` is. The database names `S` in
    /// `#[salsa::db(.., scratch(S))]`.
    ///
    /// It is the same value on each call until the database is reached by mutable access (a new
    /// revision, or [`Database::exclusive`]), and a fresh one after, so what `S` holds of the database
    /// cannot outlive what it refers to.
    fn with_scratch<'db, S: crate::Scratch, R>(&'db self, f: impl FnOnce(&mut S::At<'db>) -> R) -> R
    where
        Self: crate::scratch::HasScratch<S>,
    {
        crate::scratch::HasScratch::<S>::scratch_cell(self)
            .with(crate::zalsa::ZalsaDatabase::zalsa(self).scratch_epoch(), f)
    }
}

impl<Db: crate::Database> ScratchExt for Db {}

/// What the proof borrows: the database, for `'db`, exclusively.
type Borrow<'db, Db> = std::marker::PhantomData<(&'db mut (), fn() -> Db)>;

/// The proof that a database is used by nothing else for as long as it is held: made by
/// [`Database::exclusive`], and by nothing else.
///
/// It borrows the database mutably, so anything that was borrowed from the database is gone, and it is
/// made after the other handles were cancelled and drained, so no other thread holds one.
///
/// ```
/// use salsa::Database;
///
/// let (mut db, mut outside) = salsa::DatabaseImpl::<salsa::storage_layout::Empty>::open();
/// let proof = db.exclusive(&mut outside);
/// drop(proof);
/// // The database is usable again once the proof is gone.
/// db.synthetic_write(&mut outside, salsa::Changeable::LOW);
/// ```
///
/// ```compile_fail
/// use salsa::Database;
///
/// let (mut db, mut outside) = salsa::DatabaseImpl::<salsa::storage_layout::Empty>::open();
/// let proof = db.exclusive(&mut outside);
/// // The database is borrowed by the proof, so it cannot be used meanwhile.
/// db.synthetic_write(&mut outside, salsa::Changeable::LOW);
/// drop(proof);
/// ```
pub struct Exclusive<'db, Db: Database> {
    /// The proof is the borrow and nothing more.
    _borrow: Borrow<'db, Db>,
}

impl<Db: Database> std::fmt::Debug for Exclusive<'_, Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Exclusive").finish()
    }
}

/// The one storage of the process. A handle names a slot by its number and the shape of its slot, and not by the storage it is of: that is
/// a fact of the process, since no other storage is made in it, ever. It is taken where a storage is made, the one cold place, and the
/// storage that a restore stages does not take it (it becomes the storage's contents and never exists beside it).
static CLAIMED: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

/// Takes the process for the storage of `Db`.
///
/// # Panics
///
/// If a storage was made in this process before, alive or not: a database is made once, and its handles are of it for as long as the process
/// is. A restore is of a saved state into the storage of a process that has just started.
#[track_caller]
pub(crate) fn claim_the_process<Db: 'static>() {
    let mut claimed = CLAIMED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(first) = *claimed {
        panic!(
            "a second storage was made in this process (`{}`, after `{first}`): a handle names its storage by there being only one",
            std::any::type_name::<Db>()
        );
    }
    *claimed = Some(std::any::type_name::<Db>());
}

impl<Db: Database> Exclusive<'_, Db> {
    /// The proof that this is the only database in the process.
    ///
    /// [`Exclusive`] says that nothing else uses this database. It does not say that nothing else
    /// holds what this database does not own, like a global store that every database interns into.
    /// A process makes one storage, and no more (a second is refused when it is made), so there is
    /// no other database to hold such a value, and what is freed on the strength of exclusive access
    /// to this one is freed from no one.
    #[inline]
    pub fn sole(&self) -> Sole<'_> {
        Sole {
            _borrow: std::marker::PhantomData,
        }
    }
}

/// The proof that the database that [`Exclusive`] is of is the only one in the process, made by
/// [`Exclusive::sole`]: a process has one storage, so it is made from nothing, and costs nothing.
#[must_use]
pub struct Sole<'a> {
    _borrow: std::marker::PhantomData<&'a ()>,
}
