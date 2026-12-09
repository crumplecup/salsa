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

/// The tracked structs held for each key, with the identity each was made with.
pub(super) type HeldStructs = FxHashMap<Id, Vec<(Identity, Id)>>;

/// What a state holds of each key's kept result that was given back: what it read, and its bytes.
pub(super) type GivenBack = FxHashMap<Id, (crate::variants::Read, Arc<[u8]>)>;

#[derive(Default)]
pub(super) struct Layers {
    /// Whether a layer is being recorded: looked at before the log is, so that a query that runs again when nothing is recorded takes no lock.
    pub(super) recording: AtomicBool,

    /// While a layer is being recorded: the keys that got a memo for the first time, which the state before the flip does not have.
    pub(super) recorded_created: Mutex<Vec<Id>>,

    /// What the memos of the layer being recorded read, said while it was in force: each moves to `variants` when the layer takes it out of its slot.
    pub(super) pending_variants: Mutex<FxHashMap<Id, crate::variants::Read>>,

    /// Whether `pending_variants` may hold anything, so that replacing a memo takes its lock only
    /// when it might: set and cleared with the lock held.
    pub(super) has_pending_variants: AtomicBool,

    /// The tracked structs each key's memos have made that a flip is why they stopped, or started, making them: kept allocated and given back to the next run
    /// that makes them, so that a struct a context declares is the same struct each time the context is flipped in, in this process or a later one.
    pub(super) held: Mutex<HeldStructs>,

    /// Whether there is a held struct: looked at before the map is.
    pub(super) has_held: AtomicBool,

    /// What a state holds of a kept result that was given back, for it to be kept again as it is: one that reads the same is the same result.
    pub(super) given_back: Mutex<GivenBack>,

    /// Whether there is a kept result: looked at before the map is, so that a query that runs when none is takes no lock.
    pub(super) has_variants: AtomicBool,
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
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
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
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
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
}
