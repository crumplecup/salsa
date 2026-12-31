//! The state a query's memos keep for memo layers that does not depend on the query's types.
//!
//! The ingredient of every query holds one of these. Nothing here is generic, so its code is
//! compiled once instead of once per query, and does not sit among the hot functions of each.

use std::sync::Mutex;
use std::sync::PoisonError;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::generation::Touched;
use crate::hash::FxHashMap;
use crate::tracked_struct::Identity;
use crate::zalsa::Zalsa;
use crate::{Id, sync::Arc};

/// A key of a query of this table as a number to look up by: it is never opened as a slot here (that is [`memo_slot`](super::IngredientImpl::memo_slot), which tells
/// whether it names one), so what a saved state gives is kept as it is.
pub(super) type Slot = Id;

/// The tracked structs held for each key, with the identity each was made with.
pub(super) type HeldStructs = FxHashMap<Slot, Vec<(Identity, Id)>>;

/// What a state holds of each key's kept result that was given back: what it read, and its bytes.
pub(super) type GivenBack<Db> = FxHashMap<Slot, (crate::variants::Read<Db>, Arc<[u8]>)>;

/// What a query's memos keep for memo layers. The flags are looked at by every query that runs or
/// replaces a memo, and are all there is of it in the ingredient: the rest is behind a pointer, so that
/// an ingredient is no larger for layers that nothing uses.
pub(super) struct Layers<Db: crate::Database> {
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
    pub(super) cold: Box<Cold<Db>>,
}

/// The state of [`Layers`] that is behind a flag.
pub(super) struct Cold<Db: crate::Database> {
    /// While a layer is being recorded: the keys that got a memo for the first time, which the state before the flip does not have.
    pub(super) recorded_created: Mutex<Vec<Slot>>,

    // The memos a recorded layer keeps are in the log of the queue they are retired into (`delete::ErasedQueue`).
    /// What the memos of the layer being recorded read, said while it was in force: each moves to `variants` when the layer takes it out of its slot.
    pub(super) pending_variants: Mutex<FxHashMap<Slot, crate::variants::Read<Db>>>,

    /// The tracked structs each key's memos have made that a flip is why they stopped, or started, making them: kept allocated and given back to the next run
    /// that makes them, so that a struct a context declares is the same struct each time the context is flipped in, in this process or a later one.
    pub(super) held: Mutex<HeldStructs>,

    /// What a state holds of a kept result that was given back, for it to be kept again as it is: one that reads the same is the same result.
    pub(super) given_back: Mutex<GivenBack<Db>>,
}

impl<Db: crate::Database> Default for Layers<Db> {
    fn default() -> Self {
        Self {
            recording: Default::default(),
            has_pending_variants: Default::default(),
            has_held: Default::default(),
            has_variants: Default::default(),
            cold: Default::default(),
        }
    }
}

impl<Db: crate::Database> Default for Cold<Db> {
    fn default() -> Self {
        Self {
            recorded_created: Default::default(),
            pending_variants: Default::default(),
            held: Default::default(),
            given_back: Default::default(),
        }
    }
}

impl<Db: crate::Database> Layers<Db> {
    /// Hold `structs`, which a memo of `id` made.
    pub(super) fn hold(
        &self,
        touched: &Touched,
        id: Slot,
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
    pub(super) fn held_of_key(&self, zalsa: &Zalsa<Db>, id: Slot) -> Vec<(Identity, Id)> {
        let held = self
            .cold
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(of_key) = held.get(&id) else {
            return Vec::new();
        };
        // Each was made by the ingredient its identity names, which says what became of it.
        let there = |identity: &Identity, made: Id| {
            zalsa
                .ingredient_at(identity.ingredient_index())
                .existence(made)
                == crate::Existence::Exists
        };
        of_key
            .iter()
            .copied()
            .filter(|(identity, made)| there(identity, *made))
            .collect()
    }

    /// Starts a run of `id` from the identities of its held structs that are still there.
    #[cold]
    #[inline(never)]
    pub(super) fn seed_held_of_key(
        &self,
        zalsa: &Zalsa<Db>,
        id: Slot,
        active_query: &mut crate::zalsa_local::ActiveQueryGuard<'_, Db, crate::zalsa_local::Fresh>,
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
        zalsa: &Zalsa<Db>,
        id: Slot,
        stale: &mut Vec<(Identity, Id)>,
    ) {
        let dormant = |identity: &Identity, made: Id| {
            zalsa
                .ingredient_at(identity.ingredient_index())
                .set_dormant(made)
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
    pub(super) fn note_created(&self, id: Slot) {
        self.cold
            .recorded_created
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(id);
    }

    /// What the replaced memo of `id` read, said while it was in force, if it is waited for.
    pub(super) fn take_pending_read(&self, id: Slot) -> Option<crate::variants::Read<Db>> {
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

    /// The keys that got a memo for the first time while a layer is being recorded.
    pub(super) fn created_keys(&self) -> Vec<Slot> {
        self.cold
            .recorded_created
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
