//! The state a query's memos keep for memo layers that does not depend on the query's types.
//!
//! The ingredient of every query holds one of these. Nothing here is generic, so its code is
//! compiled once instead of once per query, and does not sit among the hot functions of each.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};

use super::delete::{DeletedEntries, OwnedMemo};
use crate::generation::Touched;
use crate::hash::FxHashMap;
use crate::tracked_struct::Identity;
use crate::zalsa::Zalsa;
use crate::{Id, sync::Arc};

/// The tracked structs held for each key, with the identity each was made with.
pub(super) type HeldStructs = FxHashMap<Id, Vec<(Identity, Id)>>;

/// The memos a layer being recorded keeps, by key.
pub(super) type RecordedMemos = Vec<(Id, OwnedMemo)>;

/// What a state holds of each key's kept result that was given back: what it read, and its bytes.
pub(super) type GivenBack = FxHashMap<Id, (crate::variants::Read, Arc<[u8]>)>;

/// What a query's memos keep for memo layers. The flags are looked at by every query that runs or
/// replaces a memo, and are all there is of it in the ingredient: the rest is behind a pointer, so that
/// an ingredient is no larger for layers that nothing uses.
#[derive(Default)]
pub(super) struct Layers {
    /// Whether a layer is being recorded: looked at before the log is, so that a query that runs again when nothing is recorded takes no lock.
    pub(super) recording: AtomicBool,

    /// Whether `pending_variants` may hold anything, so that replacing a memo takes its lock only
    /// when it might: set and cleared with the lock held.
    pub(super) has_pending_variants: AtomicBool,

    /// Whether there is a held struct: looked at before the map is.
    pub(super) has_held: AtomicBool,

    /// Whether there is a kept result: looked at before the map is, so that a query that runs when none is takes no lock.
    pub(super) has_variants: AtomicBool,

    /// What is looked at only when a flag says there is something to look at.
    pub(super) cold: Box<Cold>,
}

/// The state of [`Layers`] that is behind a flag.
#[derive(Default)]
pub(super) struct Cold {
    /// While a layer is being recorded: the keys that got a memo for the first time, which the state before the flip does not have.
    pub(super) recorded_created: Mutex<Vec<Id>>,

    /// While a layer is being recorded: the memos that a query running again replaced, as they were, in the order they were replaced. They are kept and not freed, so that
    /// the state before the flip can be put back (see `Zalsa::end_memo_layer`).
    pub(super) recorded: Mutex<Option<RecordedMemos>>,

    /// While a layer is being recorded: the keys of the memos that made tracked structs and were replaced. What they made cannot be put back by putting them back, so they are
    /// not kept: they are made out of date at each swap, and run again against the state that is swapped in.
    pub(super) recorded_stale: Mutex<RecordedMemos>,

    /// What the memos of the layer being recorded read, said while it was in force: each moves to `variants` when the layer takes it out of its slot.
    pub(super) pending_variants: Mutex<FxHashMap<Id, crate::variants::Read>>,

    /// The tracked structs each key's memos have made that a flip is why they stopped, or started, making them: kept allocated and given back to the next run
    /// that makes them, so that a struct a context declares is the same struct each time the context is flipped in, in this process or a later one.
    pub(super) held: Mutex<HeldStructs>,

    /// What a state holds of a kept result that was given back, for it to be kept again as it is: one that reads the same is the same result.
    pub(super) given_back: Mutex<GivenBack>,
}

impl Layers {
    /// Hold `structs`, which a memo of `id` made.
    pub(super) fn hold(
        &self,
        touched: &Touched,
        id: Id,
        structs: impl IntoIterator<Item = (Identity, Id)>,
    ) {
        let mut structs = structs.into_iter().peekable();
        if structs.peek().is_none() {
            return;
        }
        let mut held = self
            .cold
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let of_key = held.entry(id).or_default();
        for (identity, made) in structs {
            of_key.retain(|(before, _)| *before != identity);
            of_key.push((identity, made));
        }
        self.has_held.store(true, Ordering::Release);
        touched.touch();
    }

    /// The held structs of `id` that are still there.
    pub(super) fn held_of_key(&self, zalsa: &Zalsa, id: Id) -> Vec<(Identity, Id)> {
        let held = self
            .cold
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(of_key) = held.get(&id) else {
            return Vec::new();
        };
        let there = |made: Id| {
            zalsa
                .lookup_ingredient(zalsa.ingredient_index(made))
                .existence(zalsa, made)
                == crate::Existence::Exists
        };
        of_key
            .iter()
            .copied()
            .filter(|&(_, made)| there(made))
            .collect()
    }

    /// Starts a run of `id` from the identities of its held structs that are still there.
    #[cold]
    #[inline(never)]
    pub(super) fn seed_held_of_key(
        &self,
        zalsa: &Zalsa,
        id: Id,
        active_query: &crate::zalsa_local::ActiveQueryGuard<'_>,
    ) {
        let held = self.held_of_key(zalsa, id);
        if !held.is_empty() {
            active_query.seed_tracked_struct_ids(&held);
        }
    }

    /// Of the structs a run of `id` did not make again, those to delete while a layer is recorded
    /// or a struct is held: none while a flip is recorded, which holds them, and not the held ones after.
    #[cold]
    #[inline(never)]
    pub(super) fn hold_stale(
        &self,
        touched: &Touched,
        zalsa: &Zalsa,
        id: Id,
        stale: &mut Vec<(Identity, Id)>,
    ) {
        let dormant = |identity: &Identity, made: Id| {
            zalsa
                .lookup_ingredient(identity.ingredient_index())
                .set_dormant(zalsa, made)
        };
        if self.recording.load(Ordering::Acquire) {
            for (identity, made) in stale.iter() {
                dormant(identity, *made);
            }
            self.hold(touched, id, stale.drain(..));
        } else if self.has_held.load(Ordering::Acquire)
            && let Some(of_key) = self
                .cold
                .held
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&id)
        {
            stale.retain(|(identity, made)| {
                let held = of_key.iter().any(|(held, _)| held == identity);
                if held {
                    dormant(identity, *made);
                }
                !held
            });
        }
    }

    /// A memo of `id` that was not there before is made while a layer is recorded.
    pub(super) fn note_created(&self, id: Id) {
        self.cold
            .recorded_created
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id);
    }

    /// What the replaced memo of `id` read, said while it was in force, if it is waited for.
    pub(super) fn take_pending_read(&self, id: Id) -> Option<crate::variants::Read> {
        if !self.has_pending_variants.load(Ordering::Acquire) {
            return None;
        }
        let mut pending = self
            .cold
            .pending_variants
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let read = pending.remove(&id);
        if pending.is_empty() {
            self.has_pending_variants.store(false, Ordering::Release);
        }
        read
    }

    /// Keeps `memo`, which a run of `id` replaced, in the layer being recorded: as it was, or
    /// among those to run again if it made structs. Not kept, it is given back.
    pub(super) fn record_replaced(
        &self,
        id: Id,
        memo: OwnedMemo,
        makes_structs: bool,
    ) -> Result<(), OwnedMemo> {
        let mut recorded = self
            .cold
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(log) = recorded.as_mut() else {
            return Err(memo);
        };
        if makes_structs {
            self.cold
                .recorded_stale
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((id, memo));
        } else {
            log.push((id, memo));
        }
        Ok(())
    }

    /// Starts or ends recording. Ending frees what was kept, through `release`.
    pub(super) fn set_recording(&self, on: bool, release: impl FnMut(OwnedMemo)) {
        let mut recorded = self
            .cold
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if on {
            recorded.get_or_insert_with(Vec::new);
        } else {
            // What was kept is freed now.
            recorded
                .take()
                .into_iter()
                .flatten()
                .map(|(_, memo)| memo)
                .for_each(release);
        }
        self.recording.store(on, Ordering::Release);
    }

    /// Takes the log of the memos that were replaced, ends recording.
    pub(super) fn take_recorded(&self) -> RecordedMemos {
        self.recording.store(false, Ordering::Release);
        self.cold
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default()
    }

    /// Takes the memos that made structs and were replaced.
    pub(super) fn take_recorded_stale(&self) -> RecordedMemos {
        std::mem::take(
            &mut *self
                .cold
                .recorded_stale
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// The keys of everything the layer being recorded has a memo or a log of.
    pub(super) fn recorded_keys(&self) -> Vec<Id> {
        let mut keys: Vec<Id> = self
            .cold
            .recorded
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .flatten()
            .map(|(id, _)| *id)
            .collect();
        keys.extend(
            self.cold
                .recorded_created
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .copied(),
        );
        keys.extend(
            self.cold
                .recorded_stale
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .map(|(id, _)| *id),
        );
        keys
    }

    /// Hands what is recorded to the deletion queue, which frees it when it is cleared.
    pub(super) fn retire_recorded(&mut self, queue: &DeletedEntries) {
        let recorded = self
            .cold
            .recorded
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        let stale = std::mem::take(
            self.cold
                .recorded_stale
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner),
        );
        for (_, memo) in recorded.into_iter().chain(stale) {
            queue.push_erased(memo);
        }
    }
}
