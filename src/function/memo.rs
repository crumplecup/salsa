use std::any::TypeId;
use std::fmt::{Debug, Formatter};
use std::marker::PhantomData;
use std::ptr::NonNull;

use crate::cycle::{CycleHeads, empty_cycle_heads};
#[cfg(feature = "persistence")]
use crate::function::maybe_changed_after::ShallowUpdate;
use crate::function::{Configuration, IngredientImpl};
use crate::key::DatabaseKeyIndex;
use crate::memo_ingredient_indices::MemoIndex;
use crate::revision::AtomicRevision;
use crate::sync::atomic::Ordering;
use crate::table::memo::{DummyMemo, MemoSlot, MemoTableWithTypesMut, ToDynMemo};
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryOriginRef, QueryRevisions};
use crate::{Event, EventKind, Id, Revision};

impl<'db, C: Configuration> crate::ingredient_cache::Bound<'db, IngredientImpl<C>> {
    /// Publish an owned allocation and retain a displaced memo on every unwind path.
    /// The returned guard can transfer ownership to another retention path; simply
    /// dropping it keeps the old allocation alive until exclusive cleanup.
    #[cfg(any(
        not(feature = "persistence"),
        all(
            test,
            feature = "macros",
            feature = "inventory",
            not(feature = "shuttle")
        )
    ))]
    pub(super) fn insert_memo_into_table_for(
        self,
        id: Id,
        memo: Box<Memo<C>>,
        memo_ingredient_index: MemoIndex<Memo<C>>,
    ) -> (
        &'db Memo<C>,
        Option<super::delete::RetireOnDrop<'db, Memo<C>>>,
    ) {
        let zalsa = self.zalsa();
        let this = self.ingredient();
        this.touched.touch();
        let (new, old) = zalsa
            .memo_table_for::<C::SalsaStruct<'_>>(id)
            .insert(memo_ingredient_index.untyped(), memo);
        // The guard immediately queues the displaced allocation, including on unwinding.
        let old = old.map(|old| {
            let old = super::delete::SharedBox::displaced(old, zalsa);
            super::delete::RetireOnDrop::new(&this.deleted_entries, old)
        });
        #[cfg(feature = "persistence")]
        if let Some(old) = &old
            && let Some(ownership) = old.as_ref().header.revisions.ownership()
        {
            ownership.supersede();
        }
        #[cfg(feature = "persistence")]
        if new.has_ram_payload()
            && let Some(ownership) = new.header.revisions.ownership()
        {
            ownership.attach(&zalsa.store.owner_index, this.database_key_index(id));
        }
        (new, old)
    }
}

impl<C: Configuration> IngredientImpl<C> {
    /// Loads the current memo for `key_index`. This does not hold any sort of
    /// lock on the `memo_map` once it returns, so this memo could immediately
    /// become outdated if other threads store into the `memo_map`.
    pub(super) fn get_memo_from_table_for<'db>(
        &'db self,
        zalsa: &'db Zalsa,
        id: Id,
        memo_ingredient_index: MemoIndex<Memo<C>>,
    ) -> Option<&'db Memo<C>> {
        self.memo_slot(zalsa, id, memo_ingredient_index).get()
    }

    /// Whether the struct that this query is of can be gone, so that a key of it may be stale.
    pub(super) const KEY_CAN_BE_STALE: bool =
        <C::SalsaStruct<'static> as crate::plumbing::SalsaStructInDb>::CAN_BE_GONE;

    /// As [`Self::memo_slot`], for a key that may be stale: the slot of the struct it names, or why it names none now. A memo
    /// that depends on a query of a tracked struct is verified through that key after the struct is gone.
    pub(super) fn try_memo_slot<'db>(
        &self,
        zalsa: &'db Zalsa,
        id: Id,
        memo_ingredient_index: MemoIndex<Memo<C>>,
    ) -> Result<MemoSlot<'db>, crate::Gone> {
        let table = zalsa.try_memo_table_for::<C::SalsaStruct<'_>>(id)?;
        // SAFETY: The table stores 'static memos (to support `Any`), but the memos remain valid
        // for `'db` because dropping them is delayed until the end of the revision.
        Ok(unsafe { MemoSlot::new(table, memo_ingredient_index.untyped()) })
    }

    #[inline]
    pub(super) fn memo_slot<'db>(
        &self,
        zalsa: &'db Zalsa,
        id: Id,
        memo_ingredient_index: MemoIndex<Memo<C>>,
    ) -> MemoSlot<'db> {
        // SAFETY: The table stores 'static memos (to support `Any`), but the memos remain valid
        // for `'db` because dropping them is delayed until the end of the revision.
        unsafe {
            MemoSlot::new(
                zalsa.memo_table_for::<C::SalsaStruct<'_>>(id),
                memo_ingredient_index.untyped(),
            )
        }
    }

    /// Evicts the existing memo for the given key, replacing it
    /// with an equivalent memo that has no value. If the memo is untracked
    /// or has values assigned as output of another query, this has no effect.
    pub(super) fn evict_value_from_memo_for(
        table: MemoTableWithTypesMut<'_>,
        memo_ingredient_index: MemoIndex<Memo<C>>,
    ) -> Eviction {
        let mut outcome = Eviction::Refused;
        let map = |memo: &mut Memo<C>| {
            if memo.header.can_evict_value() && !memo.header.may_be_provisional() {
                // Set the memo value to `None`.
                let spilled = memo.take_spilled();
                outcome = if memo.value.take().is_some() || spilled {
                    Eviction::Dropped
                } else {
                    Eviction::NoValue
                };
            }
            memo.detach_if_no_ram_payload();
        };

        table.map_memo(memo_ingredient_index.untyped(), map);
        outcome
    }
}

/// What asking for a memo's value to be dropped did.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Eviction {
    /// The value was there and is gone.
    Dropped,
    /// The memo had no value to drop.
    NoValue,
    /// The memo's origin is not one whose value can be computed again.
    Refused,
}

/// A memoized query result.
///
/// # Layout
///
/// [`ErasedMemo`] retains a pointer to the base address of the `Memo` allocation, with spatial
/// provenance covering the entire allocation, so that it can recover the typed memo. Placing
/// `header` at offset zero also lets it access [`MemoHeader`] with a direct pointer cast. The C
/// representation makes that offset stable.
#[repr(C)]
#[derive(Debug)]
pub struct Memo<C: Configuration> {
    /// Configuration-independent state used to validate and manage this memo.
    ///
    /// Must be at offset zero for [`ErasedMemo::header`].
    pub(super) header: MemoHeader,

    /// The result of the query, if we decide to memoize it.
    pub(super) value: Option<C::Output<'static>>,

    /// Where the value is kept, when it was spilled to the store (see [`crate::spill`]): the memo
    /// then has no `value` but is valid as it was, and its value is read back when asked for.
    #[cfg(feature = "persistence")]
    pub(super) spilled: Option<Box<Spilled<C>>>,
}

/// A value that is not in memory as a value: it is encoded, in the store or held here, and the copy
/// of it that was decoded, if any.
#[derive(Debug)]
#[cfg(feature = "persistence")]
pub(super) struct Spilled<C: Configuration> {
    /// Whether this is the memo a restored state held, as it was restored: the value as the bytes it was
    /// saved as. A memo that is replaced is another, and one whose value is dropped or spilled has another
    /// `Spilled` or none (see [`crate::chunks`]).
    pub(super) from_state: bool,
    /// Whether the state this was restored from wrote the memo as current: its bytes say so, and are not kept once it has stopped being.
    pub(super) saved_as_current: bool,
    pub(super) at: SpilledAt,
    pub(super) restored: std::sync::OnceLock<C::Output<'static>>,
}

/// Where an encoded value is.
#[derive(Debug)]
#[cfg(feature = "persistence")]
pub(super) enum SpilledAt {
    /// In the spill store, under this key.
    Stored(crate::spill::SpillKey),
    /// Held here as the bytes a saved state had it as, not decoded until something asks: a restored
    /// memo is valid and its value is not known until a query reads it.
    Held(Box<[u8]>),
}

/// A shared, type-erased handle to a [`Memo`].
///
/// `data` points to the base address of the `Memo<C>` allocation with spatial provenance
/// covering the entire allocation, which remains valid for shared access for `'db`, even after
/// replacement. `to_dyn_fn` and `type_id` describe the same `C`.
#[derive(Clone, Copy)]
pub(crate) struct ErasedMemo<'db> {
    /// A pointer to the base address of the [`Memo`] allocation, with spatial provenance covering
    /// the entire allocation.
    data: NonNull<DummyMemo>,

    /// Coerces `data` to a trait object using the vtable for its concrete memo type.
    to_dyn_fn: ToDynMemo,

    /// The concrete memo type, used to assert that downcasts match the registered memo type.
    type_id: TypeId,

    /// Binds shared access to the allocation lifetime.
    _lifetime: PhantomData<&'db ()>,
}

/// [`verify_header`], in one copy for every query: each query has its own fetch, and everything a fetch
/// inlines is copied into each. A header does not depend on the type of the query, so what is given is
/// the header, and one copy stays in the instruction cache for all of them, which is more than the
/// cache holds with a few dozen queries.
#[cfg(feature = "persistence")]
#[inline(never)]
pub(super) fn verified(zalsa: &Zalsa, header: &MemoHeader, key: DatabaseKeyIndex) -> bool {
    verify_header(zalsa, header, key)
}

/// What of an ingredient [`publish_memo`] marks, and hands what a memo replaced to: the queue is the one of memos of type `M`, as what is
/// published is, so what the queue is given of what a publication displaced is of its type.
#[cfg(feature = "persistence")]
pub(super) struct Retention<'a, M: 'static> {
    pub(super) touched: &'a crate::generation::Touched,
    pub(super) deleted: &'a super::delete::DeletedEntries<M>,
    pub(super) layers: &'a super::layers::Layers,
}

/// [`Retention`] without the type, which [`publish_memo`] is given: it is made only by [`publish_typed`], from a publication and a
/// retention of one type.
#[cfg(feature = "persistence")]
struct ErasedRetention<'a> {
    touched: &'a crate::generation::Touched,
    deleted: &'a super::delete::ErasedQueue,
    layers: &'a super::layers::Layers,
}

/// Where a memo that a newer one replaced went, when [`publish_memo`] could not say it is freed.
#[cfg(feature = "persistence")]
pub(super) enum Replaced<M> {
    /// It, if there was one, is queued to be freed.
    Retired,
    /// A layer is recorded or a kept result waits for its memo, and it, if there was one, is the
    /// ingredient's to place.
    ToLayers(Option<super::delete::OwnedAs<M>>),
}

/// [`Replaced`] as [`publish_memo`] says it, before it is known to be of the type that was published.
#[cfg(feature = "persistence")]
enum ErasedReplaced {
    Retired,
    ToLayers(Option<super::delete::OwnedMemo>),
}

/// Publish `memo` in `table`, which is what every query does when it has run, in one copy for every
/// query: the query knows its type only as far as it makes the allocation, and what is done with it
/// does not depend on it. A memo that has no value is published the same.
///
/// With one copy in the instruction cache and not one for each query, a query that is run again
/// ends with something that is already warm.
#[cfg(feature = "persistence")]
#[inline(never)]
fn publish_memo<'db>(
    zalsa: &'db Zalsa,
    memo: super::delete::Publication<'db>,
    ingredient: ErasedRetention<'_>,
) -> (NonNull<DummyMemo>, ErasedReplaced) {
    let ErasedRetention {
        touched,
        deleted,
        layers,
    } = ingredient;
    touched.touch();
    let (new, old) = memo.publish(zalsa);
    // The guard queues the displaced allocation, including on unwinding.
    let old = old.map(|old| super::delete::RetireErasedOnDrop::new(deleted, old));
    if let Some(old) = &old
        && let Some(ownership) = old.header().revisions.ownership()
    {
        ownership.supersede();
    }
    if !layers.recording.load(Ordering::Acquire)
        && !layers.has_pending_variants.load(Ordering::Acquire)
    {
        return (new, ErasedReplaced::Retired);
    }
    (
        new,
        ErasedReplaced::ToLayers(old.map(|old| old.into_inner())),
    )
}

/// [`publish_memo`] for a memo of `C` that has not been boxed: it makes the allocation, and gives
/// the memo as the one the table now holds. What was boxed and what it is read as are one type, here.
///
/// The table, and the queue that retains what the memo displaces, are borrowed for `'db`, so the
/// memo is valid for as long.
#[cfg(feature = "persistence")]
#[inline(always)]
pub(super) fn publish_typed<'db, C: Configuration>(
    zalsa: &'db Zalsa,
    slot: &crate::table::memo::TypedSlot<'db, Memo<C>>,
    memo: Memo<C>,
    key: DatabaseKeyIndex,
    ingredient: Retention<'db, Memo<C>>,
) -> (&'db Memo<C>, Replaced<Memo<C>>) {
    // Before the table holds it: what it owns is a member of the owners of its payload from the moment it can be read, and
    // the memo it displaces is each its own. Said here, where the memo is of its type, and not through the owner that has
    // forgotten it.
    if memo.has_ram_payload()
        && let Some(ownership) = memo.header.revisions.ownership()
    {
        ownership.attach(&zalsa.store.owner_index, key);
    }
    let owned = super::delete::SharedBox::from_box(Box::new(memo)).erase_as();
    // The publication is of a `Memo<C>` (the slot is of one), and so is the queue of the retention, so the queue is given only what the
    // publication displaced, which is of the type registered at the slot: what comes back as displaced is a `Memo<C>`.
    let Retention {
        touched,
        deleted,
        layers,
    } = ingredient;
    let (new, replaced) = publish_memo(
        zalsa,
        owned.at(slot),
        ErasedRetention {
            touched,
            deleted: deleted.erased(),
            layers,
        },
    );
    let replaced = match replaced {
        ErasedReplaced::Retired => Replaced::Retired,
        ErasedReplaced::ToLayers(old) => {
            Replaced::ToLayers(old.map(super::delete::OwnedAs::<Memo<C>>::displaced_by_publishing))
        }
    };
    // SAFETY: `new` is the base address of the `Box<Memo<C>>` made above, which the table holds and
    // keeps valid for `'db`: a memo it displaces is retired in the queue of `ingredient`, which
    // frees it only under exclusive access, and the table is borrowed for `'db`.
    (unsafe { new.cast::<Memo<C>>().as_ref() }, replaced)
}

/// Whether `header` is the header of a current answer, which is then as recent as can be said.
#[cfg(feature = "persistence")]
#[inline(always)]
fn verify_header(zalsa: &Zalsa, header: &MemoHeader, key: DatabaseKeyIndex) -> bool {
    let update = header.shallow_verify_memo(
        zalsa,
        #[cfg(feature = "detailed-trace")]
        key,
        #[cfg(feature = "detailed-trace")]
        true,
    );
    if update.yes() && !header.may_be_provisional() {
        if update != ShallowUpdate::Verified {
            header.update_shallow(zalsa, key, update);
        }
        true
    } else {
        false
    }
}

/// The cached-hit path of a fetch for every query, for a memo that is known by its header: whether it
/// is current, and if it is, the running query has read it. The one copy is shared by all queries
/// (see [`verified`]), and what it is given is the header, not the memo, so it does not depend
/// on the type of the query.
#[cfg(feature = "persistence")]
#[inline(never)]
pub(super) fn verified_and_read(
    zalsa: &Zalsa,
    zalsa_local: &crate::zalsa_local::ZalsaLocal,
    header: &MemoHeader,
    key: DatabaseKeyIndex,
) -> bool {
    if !verify_header(zalsa, header, key) {
        return false;
    }
    header.record_read_inline(zalsa_local, key);
    true
}

#[cfg(feature = "persistence")]
impl MemoHeader {
    /// Records that the running query read this memo, for every query: see [`verified_header`].
    #[inline(never)]
    pub(super) fn record_read(
        &self,
        zalsa_local: &crate::zalsa_local::ZalsaLocal,
        key: DatabaseKeyIndex,
    ) {
        self.record_read_inline(zalsa_local, key);
    }

    #[inline(always)]
    fn record_read_inline(
        &self,
        zalsa_local: &crate::zalsa_local::ZalsaLocal,
        key: DatabaseKeyIndex,
    ) {
        zalsa_local.report_tracked_read(key, &self.revisions);
    }
}

impl<'memo> ErasedMemo<'memo> {
    /// Constructs an erased handle from a memo allocation pointer and its type metadata.
    ///
    /// # Safety
    ///
    /// `data` must point to the base address of a live, aligned `Memo<C>` allocation, have
    /// spatial provenance covering the entire allocation, and remain valid for shared access for
    /// `'memo`. `to_dyn_fn` must be the trait-object coercion for `Memo<C>`, and `type_id` must be
    /// `TypeId::of::<Memo<C>>()` for that same `C`.
    #[inline]
    pub(crate) unsafe fn from_raw_parts(
        data: NonNull<DummyMemo>,
        to_dyn_fn: ToDynMemo,
        type_id: TypeId,
    ) -> Self {
        Self {
            data,
            to_dyn_fn,
            type_id,
            _lifetime: PhantomData,
        }
    }

    /// Returns the configuration-independent header without a table lookup.
    #[inline(always)]
    pub(crate) fn header(self) -> &'memo MemoHeader {
        // SAFETY: `data` points to the base address of a `Memo` allocation valid for `'memo`, with
        // spatial provenance covering the allocation, and `Memo::header` has offset zero.
        unsafe { self.data.cast::<MemoHeader>().as_ref() }
    }

    /// Returns whether the memo currently contains a value.
    #[inline]
    pub(super) fn has_value(self) -> bool {
        // SAFETY: `to_dyn_fn` matches the concrete memo allocation, which is valid for shared
        // access for `'memo`.
        unsafe { (self.to_dyn_fn)(self.data).as_ref() }.has_value()
    }

    /// A final value that can be read now without verifying dependencies.
    #[cfg(feature = "persistence")]
    pub(crate) fn has_current_value(self, revision: Revision) -> bool {
        self.header().is_verified_at(revision)
            && !self.header().may_be_provisional()
            && self.has_value()
    }

    /// Returns the concrete memo after asserting that it uses configuration `C`.
    ///
    /// # Panics
    ///
    /// Panics if the memo was created for a different configuration, matching
    /// [`MemoTableWithTypes::get`](crate::table::memo::MemoTableWithTypes::get).
    #[inline]
    pub(super) fn downcast<C: Configuration>(self) -> &'memo Memo<C> {
        assert_eq!(
            self.type_id,
            TypeId::of::<Memo<C>>(),
            "ErasedMemo downcast with the wrong configuration",
        );

        // SAFETY: The type check proves that `data` points to `Memo<C>`; the handle guarantees
        // that the allocation is valid for shared access for `'memo`.
        unsafe { self.data.cast::<Memo<C>>().as_ref() }
    }
}

#[derive(Debug)]
pub(crate) struct MemoHeader {
    /// Last revision when this memo was verified; this begins
    /// as the current revision.
    pub(super) verified_at: AtomicRevision,

    /// Revision information
    pub(super) revisions: QueryRevisions,
}

impl MemoHeader {
    fn new(revision_now: Revision, revisions: QueryRevisions) -> Self {
        debug_assert!(
            !revisions.verified_final(Ordering::Relaxed) || revisions.cycle_heads().is_empty(),
            "Memo must be finalized if it has no cycle heads"
        );
        Self {
            verified_at: AtomicRevision::from(revision_now),
            revisions,
        }
    }

    #[inline]
    pub(crate) fn origin(&self) -> QueryOriginRef<'_> {
        self.revisions.origin()
    }

    /// Tracked identities created by this query, retained independently of its value.
    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_output_ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.revisions
            .tracked_struct_ids()
            .iter()
            .map(|&(_, id)| id)
    }

    /// The ingredient and identity of each tracked output, without exposing mutable revisions.
    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_outputs(
        &self,
    ) -> impl Iterator<Item = (crate::IngredientIndex, Id)> + '_ {
        self.revisions
            .tracked_struct_ids()
            .iter()
            .map(|&(identity, id)| (identity.ingredient_index(), id))
    }

    /// What this memo's own query says about a closure that passes through it: when it last
    /// changed, and whether it is a plain derived one (see [`crate::flatten::Closure`]).
    #[cfg(feature = "persistence")]
    pub(crate) fn closure(&self) -> crate::flatten::Closure {
        crate::flatten::Closure {
            changed: self.revisions.changed_at,
            trusted: matches!(self.origin(), QueryOriginRef::Derived(_)),
        }
    }

    /// A revision stamp alone cannot make an explicitly invalidated memo current.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_verified_at(&self, revision: Revision) -> bool {
        self.verified_at.load() == revision && !self.revisions.out_of_date(Ordering::Acquire)
    }

    #[cfg(feature = "persistence")]
    /// Require replay, even if a revision stamp still says current. Keep the old memo's
    /// identities and contributions until its replacement is published. Resetting the stamp
    /// also prevents persisted metadata from presenting this as previously verified.
    pub(super) fn invalidate(&self) {
        self.verified_at.store(Revision::start());
        self.revisions.set_out_of_date(true, Ordering::Release);
    }

    /// Say the memo is valid at the current revision, which something other than walking what it
    /// reads has shown (see [`crate::flatten::Closure`]).
    #[cfg(feature = "persistence")]
    pub(crate) fn mark_verified_now(&self, zalsa: &Zalsa) {
        self.verified_at.store(zalsa.current_revision());
    }

    pub(super) fn can_evict_value(&self) -> bool {
        // Careful: Cannot evict memos whose values were
        // assigned as output of another query
        // or those with untracked inputs
        // as their values cannot be reconstructed. Nor one that is provisional, an iteration of a
        // cycle that is still running: with no value it is read as a cycle head that panicked, and
        // the query that reads it unwinds (an LRU that evicts often, as under memory pressure, meets
        // this).
        matches!(self.origin(), QueryOriginRef::Derived(_)) && !self.may_be_provisional()
    }

    /// True if this may be a provisional cycle-iteration result.
    #[inline]
    pub(super) fn may_be_provisional(&self) -> bool {
        self.revisions.may_be_provisional()
    }

    /// Cycle heads that should be propagated to dependent queries.
    #[inline(always)]
    pub(super) fn cycle_heads(&self) -> &CycleHeads {
        if self.may_be_provisional() {
            self.revisions.cycle_heads()
        } else {
            empty_cycle_heads()
        }
    }

    /// Returns `true` if this memo was part of a cycle in it's last iteration.
    #[inline(always)]
    pub(super) fn was_cycle_participant(&self) -> bool {
        !self.revisions.cycle_heads().is_empty()
    }

    /// Mark memo as having been verified in the `revision_now`, which should
    /// be the current revision.
    /// The caller is responsible to update the memo's `accumulated` state if their accumulated
    /// values have changed since.
    #[inline]
    pub(super) fn mark_as_verified(&self, zalsa: &Zalsa, database_key_index: DatabaseKeyIndex) {
        zalsa.event(&|| {
            Event::new(EventKind::DidValidateMemoizedValue {
                database_key: database_key_index,
            })
        });

        self.verified_at.store(zalsa.current_revision());
    }

    pub(super) fn mark_outputs_as_verified(
        &self,
        zalsa: &Zalsa,
        database_key_index: DatabaseKeyIndex,
    ) {
        for output in self.revisions.origin().outputs() {
            output.mark_validated_output(zalsa, database_key_index);
        }
    }

    pub(super) fn tracing_debug(&self, has_value: bool) -> impl std::fmt::Debug + use<'_> {
        struct TracingDebug<'memo> {
            header: &'memo MemoHeader,
            has_value: bool,
        }

        impl std::fmt::Debug for TracingDebug<'_> {
            fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                f.debug_struct("Memo")
                    .field(
                        "value",
                        if self.has_value {
                            &"Some(<value>)"
                        } else {
                            &"None"
                        },
                    )
                    .field("verified_at", &self.header.verified_at)
                    .field("revisions", &self.header.revisions)
                    .finish()
            }
        }

        TracingDebug {
            header: self,
            has_value,
        }
    }

    pub(super) fn remove_outputs(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex) {
        for stale_output in self.revisions.origin().outputs() {
            stale_output.remove_stale_output(zalsa, executor);
        }

        for (identity, id) in self.revisions.tracked_struct_ids() {
            let key = DatabaseKeyIndex::new(identity.ingredient_index(), *id);
            key.remove_stale_output(zalsa, executor);
        }
    }
}

impl<C: Configuration> Memo<C> {
    pub(super) fn new(
        value: Option<C::Output<'_>>,
        revision_now: Revision,
        revisions: QueryRevisions,
    ) -> Self {
        Self {
            value: value.map(|value| C::output_erasure().erase(value)),
            header: MemoHeader::new(revision_now, revisions),
            #[cfg(feature = "persistence")]
            spilled: None,
        }
    }

    /// Whether this is the memo a restored state held, as it was restored (see [`Spilled::from_state`]).
    #[cfg(feature = "persistence")]
    pub(super) fn bytes_hold_at(&self, zalsa: &Zalsa) -> bool {
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        if self.header.revisions.accumulator_summary_changed() {
            return false;
        }
        self.is_from_state()
            // A memo flagged since it was restored says so in what is written now, and not in the bytes it was restored as.
            && !self.header.revisions.out_of_date(std::sync::atomic::Ordering::Acquire)
            && (self.counts_as_current(zalsa) || self.spilled.as_ref().is_some_and(|spilled| !spilled.saved_as_current))
    }

    /// Whether a save says of the memo that it was verified in the current revision: it was, or no input of its durability has
    /// changed since it was verified, which is all that a shallow verification of it would find. A memo restored and not read since
    /// a write of a lower durability than its own is the second, and is saved as it was, and not as of an older revision, so that
    /// the bytes of it are the last file's.
    #[cfg(feature = "persistence")]
    pub(super) fn counts_as_current(&self, zalsa: &Zalsa) -> bool {
        let verified_at = self.header.verified_at.load();
        verified_at == zalsa.current_revision()
            || (!self.header.may_be_provisional()
                && self.header.revisions.cycle_heads().is_empty()
                && !self
                    .header
                    .revisions
                    .out_of_date(std::sync::atomic::Ordering::Acquire)
                && zalsa.last_changed_revision(self.header.revisions.durability) <= verified_at)
    }

    /// What a save asks of this memo's value, for the stages of a save that look at nothing else of its type.
    #[cfg(feature = "persistence")]
    pub(super) fn save_facts(&self, zalsa: &Zalsa) -> super::save::Facts {
        super::save::Facts {
            from_state: self.is_from_state(),
            holds_decoded: self.holds_decoded(),
            bytes_hold: self.bytes_hold_at(zalsa),
            in_memory: self.in_memory(),
        }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn is_from_state(&self) -> bool {
        self.value.is_none()
            && self.spilled.as_ref().is_some_and(|spilled| {
                spilled.from_state && matches!(spilled.at, SpilledAt::Held(_))
            })
    }

    /// The value if it is in memory, as computed or already decoded; a value that is only bytes is not decoded to be looked at.
    #[cfg(feature = "persistence")]
    fn value_in_memory(&self) -> Option<&C::Output<'_>> {
        let value = match self.value.as_ref() {
            Some(value) => value,
            None => self.spilled.as_ref()?.restored.get()?,
        };
        Some(C::output_erasure().restore(value))
    }

    /// The value, read back from the store if it was spilled.
    pub(super) fn value(&self) -> Option<&C::Output<'_>> {
        let value = match self.value.as_ref() {
            Some(value) => value,
            None => self.decoded()?,
        };
        Some(C::output_erasure().restore(value))
    }

    #[cfg(feature = "persistence")]
    pub(super) fn has_ram_payload(&self) -> bool {
        self.in_memory() || self.holds_bytes()
    }

    /// The value decoded from its bytes, which are read back from the store if it was spilled.
    #[cfg(feature = "persistence")]
    fn decoded(&self) -> Option<&C::Output<'static>> {
        let spilled = self.spilled.as_ref()?;
        // A failed initializer leaves OnceLock empty, so repairing a
        // transient store failure allows the same memo to be retried.
        Some(
            spilled
                .restored
                .get_or_init(|| match restore::<C>(&spilled.at) {
                    Ok(value) => value,
                    Err(error) => error.throw(),
                }),
        )
    }

    /// Without persistence a value is only ever held as computed.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn decoded(&self) -> Option<&C::Output<'static>> {
        None
    }

    /// Whether the value is held in memory as the bytes a restored state had it as.
    #[cfg(feature = "persistence")]
    fn holds_bytes(&self) -> bool {
        self.spilled
            .as_ref()
            .is_some_and(|spilled| matches!(spilled.at, SpilledAt::Held(_)))
    }

    /// Whether the value is decoded from its bytes and held in memory.
    #[cfg(feature = "persistence")]
    pub(super) fn holds_decoded(&self) -> bool {
        self.spilled
            .as_ref()
            .is_some_and(|spilled| spilled.restored.get().is_some())
    }

    #[cfg(feature = "persistence")]
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn holds_decoded(&self) -> bool {
        false
    }

    /// Forget where the value's bytes are, returning whether it had any.
    #[cfg(feature = "persistence")]
    fn take_spilled(&mut self) -> bool {
        self.spilled.take().is_some()
    }

    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn take_spilled(&mut self) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn attach_restored_ownership(
        &self,
        owners: &std::sync::Arc<crate::ownership::OwnerIndex>,
        key: DatabaseKeyIndex,
    ) {
        if self.has_ram_payload()
            && let Some(ownership) = self.header.revisions.ownership()
        {
            ownership.attach(owners, key);
        }
    }

    /// Whether a value is in memory as a value, as computed or decoded.
    #[cfg(feature = "persistence")]
    pub(super) fn in_memory(&self) -> bool {
        self.value.is_some() || self.holds_decoded()
    }

    /// Drop the value in memory. A memo that has the value as bytes can decode it again; one that
    /// does not is computed again when something reads it. Needs exclusive access to the memo, and
    /// does nothing to one whose value cannot be computed again.
    #[cfg(feature = "persistence")]
    pub(super) fn drop_in_memory_value(&mut self) {
        #[cfg(feature = "persistence")]
        if let Some(spilled) = self.spilled.as_mut() {
            spilled.restored.take();
            self.detach_if_no_ram_payload();
            return;
        }
        if self.header.can_evict_value() && !self.header.may_be_provisional() {
            self.value = None;
        }
        self.detach_if_no_ram_payload();
    }

    pub(super) fn detach_if_no_ram_payload(&self) {
        #[cfg(feature = "persistence")]
        if !self.has_ram_payload()
            && let Some(ownership) = self.header.revisions.ownership()
        {
            ownership.detach();
        }
    }

    /// Whether the memo has a value, in memory or in the store.
    pub(super) fn holds_value(&self) -> bool {
        #[cfg(feature = "persistence")]
        if self.spilled.is_some() {
            return true;
        }
        self.value.is_some()
    }

    /// Returns `true` if this memo should be serialized.
    pub(super) fn should_serialize(&self) -> bool {
        // TODO: Serialization is a good opportunity to prune old query results based on
        // the `verified_at` revision.
        self.holds_value() && !self.header.may_be_provisional()
    }

    pub(super) fn tracing_debug(&self) -> impl std::fmt::Debug + use<'_, C> {
        self.header.tracing_debug(self.holds_value())
    }

    /// Stage a spill without releasing any payload or owner membership.
    #[cfg(feature = "persistence")]
    pub(super) fn prepare_spill(
        &self,
        key: crate::DatabaseKeyIndex,
        storage: u32,
        batch: &mut crate::spill::SpillBatch<'_>,
    ) -> Result<bool, crate::SpillWriteError> {
        if !C::PERSIST || !self.header.can_evict_value() || self.header.may_be_provisional() {
            return Ok(false);
        }
        if let Some(value) = self.value.as_ref() {
            let mut bytes = Vec::new();
            if let Err(source) = C::serialize(value, &mut rmp_serde::Serializer::new(&mut bytes)) {
                if batch.ignore_encode_errors {
                    return Ok(false);
                }
                return Err(crate::SpillWriteError::new(
                    crate::SpillWriteErrorKind::Encode {
                        query: C::DEBUG_NAME,
                        key: crate::SpillKey::new(storage, key),
                    },
                    Box::new(source),
                ));
            }
            batch.write(C::DEBUG_NAME, storage, key, &bytes)?;
        } else if let Some(spilled) = self.spilled.as_ref() {
            match &spilled.at {
                SpilledAt::Held(bytes) => batch.write(C::DEBUG_NAME, storage, key, bytes)?,
                SpilledAt::Stored(_) if spilled.restored.get().is_some() => batch.decoded(key),
                SpilledAt::Stored(_) => return Ok(false),
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    /// Release only a payload whose batch has successfully flushed.
    #[cfg(feature = "persistence")]
    pub(super) fn commit_spill(
        &mut self,
        key: crate::DatabaseKeyIndex,
        storage: u32,
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
    ) {
        use crate::spill::PreparedSpill;
        let Some(prepared) = flushed.take(key) else {
            return;
        };
        if self.value.is_some() {
            self.value = None;
            self.spilled = Some(Box::new(Spilled {
                from_state: false,
                saved_as_current: false,
                at: SpilledAt::Stored(crate::SpillKey::new(storage, key)),
                restored: std::sync::OnceLock::new(),
            }));
        } else if let Some(spilled) = self.spilled.as_mut() {
            if matches!(prepared, PreparedSpill::Written { .. }) {
                spilled.at = SpilledAt::Stored(crate::SpillKey::new(storage, key));
            }
            spilled.restored.take();
        }
        match prepared {
            PreparedSpill::Written { bytes } => counters.wrote(C::DEBUG_NAME, bytes),
            PreparedSpill::Decoded => {
                counters.dropped_again.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.detach_if_no_ram_payload();
    }

    /// The value as bytes when it is not in memory as a value: what a saved state had it as, or
    /// what the store holds. `None` for a memo whose value is in memory.
    #[cfg(feature = "persistence")]
    pub(super) fn encoded(&self) -> Option<std::borrow::Cow<'_, [u8]>> {
        match self.try_encoded() {
            Ok(encoded) => encoded,
            Err(error) => error.throw(),
        }
    }

    #[cfg(feature = "persistence")]
    fn try_encoded(&self) -> Result<Option<std::borrow::Cow<'_, [u8]>>, crate::SpillError> {
        let Some(spilled) = self.spilled.as_ref() else {
            return Ok(None);
        };
        Ok(Some(match &spilled.at {
            SpilledAt::Held(bytes) => std::borrow::Cow::Borrowed(bytes),
            SpilledAt::Stored(key) => {
                std::borrow::Cow::Owned(crate::spill::read(C::DEBUG_NAME, *key)?)
            }
        }))
    }
}

/// Decode a value that was spilled or restored without being decoded.
#[cfg(feature = "persistence")]
#[track_caller]
fn restore<C: Configuration>(at: &SpilledAt) -> Result<C::Output<'static>, crate::SpillError> {
    let fetched;
    let bytes: &[u8] = match at {
        SpilledAt::Held(bytes) => bytes,
        SpilledAt::Stored(key) => {
            fetched = crate::spill::read(C::DEBUG_NAME, *key)?;
            &fetched
        }
    };
    // The value may name rows of the table of the database that is reading it.
    let _rows = crate::rows::Scope::reading_attached();
    // What is decoded is the value of a memo, which the walk of the memos keeps the handles of.
    let _decoding = crate::restoring::Decoding::of_a_value_the_walk_keeps();
    match C::deserialize(&mut rmp_serde::Deserializer::from_read_ref(bytes)) {
        Ok(value) => Ok(value),
        Err(source) => Err(crate::SpillError::new(
            crate::SpillErrorKind::Decode,
            C::DEBUG_NAME,
            match at {
                SpilledAt::Stored(key) => Some(*key),
                SpilledAt::Held(_) => None,
            },
            Some(Box::new(source)),
        )),
    }
}

impl<C: Configuration> crate::table::memo::Memo for Memo<C> {
    fn has_value(&self) -> bool {
        self.holds_value()
    }

    fn remove_outputs(&self, zalsa: &Zalsa, executor: DatabaseKeyIndex) {
        self.header.remove_outputs(zalsa, executor);
    }

    #[cfg(feature = "persistence")]
    fn trace_value(&self, tracer: &mut dyn crate::Tracer) {
        // Bytes hold no handle: a memo that was restored and not read is not decoded to say so (that would decode the
        // whole restored database, and a decode of a type needs a database attached, which the collection has not).
        if let Some(output) = self.value_in_memory() {
            C::trace_output(output, tracer);
        }
    }

    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(&self) -> crate::database::MemoInfo {
        let size_of = std::mem::size_of::<Memo<C>>() + self.header.revisions.allocation_size();
        let heap_size = self.value().map_or(Some(0), C::heap_size);

        crate::database::MemoInfo {
            debug_name: C::DEBUG_NAME,
            output: crate::database::SlotInfo {
                size_of_metadata: size_of - std::mem::size_of::<C::Output<'static>>(),
                debug_name: std::any::type_name::<C::Output<'static>>(),
                size_of_fields: std::mem::size_of::<C::Output<'static>>(),
                heap_size_of_fields: heap_size,
                memos: Vec::new(),
            },
        }
    }
}

#[cfg(feature = "persistence")]
pub(crate) mod persistence {
    use crate::function::Configuration;
    use crate::function::memo::{Memo, MemoHeader};
    use crate::revision::Revision;
    use crate::zalsa_local::QueryRevisions;
    use crate::zalsa_local::persistence::{MappedQueryRevisions, PersistentQueryOrigin};

    use serde::Deserialize;
    use serde::ser::SerializeStruct;

    /// What stands for "to be run again" where a memo says when it was last shown current: no revision is as large.
    const OUT_OF_DATE: usize = usize::MAX;

    #[derive(Clone, Copy)]
    #[cfg_attr(not(feature = "accumulator"), allow(dead_code))]
    pub(crate) enum AccumulatorReplay {
        Payloads,
        ContributorGraph,
    }

    impl AccumulatorReplay {
        pub(crate) fn reason(self) -> &'static str {
            match self {
                Self::Payloads => "reuse cannot preserve accumulator payloads",
                Self::ContributorGraph => "reuse would discard the accumulator contributor graph",
            }
        }
    }

    /// A reference to the fields of a [`Memo`], with its [`QueryRevisions`] transformed.
    pub(crate) struct MappedMemo<'memo, C: Configuration> {
        // Defer store reads until Serialize, where errors can be returned to Serde.
        memo: &'memo Memo<C>,
        /// 0 for a memo that is current at the save, which a restore gives the revision it restores; [`OUT_OF_DATE`] for one that is to be run again whatever it read;
        /// else the revision it was last shown current.
        pub(crate) verified_at: usize,
        pub(crate) revisions: MappedQueryRevisions<'memo>,
        errors: Option<&'memo crate::save::SaveContext>,
        /// The rows a value that is saved here may name parts as, or `None` where a value is written in full (see [`crate::rows`]).
        rows: Option<&'memo std::sync::Arc<crate::rows::RowTable>>,
    }

    impl<C: Configuration> Memo<C> {
        /// [`MemoHeader::accumulator_replay_for_save`].
        pub(crate) fn accumulator_replay_for_save(
            &self,
            reader: &crate::zalsa::MemoReader<'_>,
            flattener: &mut crate::flatten::EdgeFlattener,
        ) -> Option<AccumulatorReplay> {
            self.header.accumulator_replay_for_save(reader, flattener)
        }

        pub(crate) fn with_origin<'memo>(
            &'memo self,
            serialized_origin: PersistentQueryOrigin,
            at_current: bool,
            reexecute: bool,
            errors: Option<&'memo crate::save::SaveContext>,
            rows: Option<&'memo std::sync::Arc<crate::rows::RowTable>>,
        ) -> MappedMemo<'memo, C> {
            let Memo { ref header, .. } = *self;
            let MemoHeader {
                ref verified_at,
                ref revisions,
            } = *header;

            MappedMemo {
                memo: self,
                verified_at: if reexecute
                    || revisions.out_of_date(std::sync::atomic::Ordering::Acquire)
                {
                    OUT_OF_DATE
                } else if at_current {
                    0
                } else {
                    verified_at.load().as_usize()
                },
                revisions: revisions.with_origin(serialized_origin, errors),
                errors,
                rows,
            }
        }
    }

    /// What a memo says of the accumulators, which only its header tells: it is the same for every query.
    impl MemoHeader {
        /// Saves can bypass transparent unsaved queries while retaining ordered
        /// persisted contributors beside the flattened value dependency sets.
        /// Variants capture those links separately while their inputs are current.
        ///
        pub(crate) fn accumulator_replay_for_save(
            &self,
            reader: &crate::zalsa::MemoReader<'_>,
            _flattener: &mut crate::flatten::EdgeFlattener,
        ) -> Option<AccumulatorReplay> {
            let replay = self.accumulator_replay_reason(reader.storage());
            #[cfg(feature = "accumulator")]
            if matches!(replay, Some(AccumulatorReplay::ContributorGraph))
                && _flattener
                    .accumulator_graph
                    .snapshot_inputs(reader, self)
                    .is_some()
            {
                return None;
            }
            replay
        }

        /// A variant's captured links describe the graph when it was kept,
        /// independently of subsequently replaced forwarding memos. Native
        /// variants retain their own payloads even without a codec; snapshots
        /// omit those variants rather than saving partial contributions.
        pub(crate) fn accumulator_replay_for_variant(
            &self,
            zalsa: &crate::zalsa::Zalsa,
            _read: &crate::variants::Read,
        ) -> Option<AccumulatorReplay> {
            #[cfg(feature = "accumulator")]
            if _read.contribution_snapshot.is_some() {
                return None;
            }
            let replay = self.accumulator_replay_reason(zalsa);
            #[cfg(feature = "accumulator")]
            if _read
                .contributors
                .as_ref()
                .is_some_and(|links| match replay {
                    Some(AccumulatorReplay::ContributorGraph) => true,
                    // Capturing native own payloads also validates their complete
                    // contributor graph. They remain owned by this retained memo
                    // and are never encoded as a saved variant.
                    Some(AccumulatorReplay::Payloads) => !links.is_persistable(),
                    None => false,
                })
            {
                return None;
            }
            replay
        }

        /// Payloads without an opt-in codec need replay. Edges to unsaved queries
        /// and unordered dependency sets also require replay unless a save can
        /// preserve their contributor links (see `accumulator_replay_for_save`).
        /// Persisted query links and the input summary let native accumulated
        /// reads refresh any children needing replay.
        pub(crate) fn accumulator_replay_reason(
            &self,
            zalsa: &crate::zalsa::Zalsa,
        ) -> Option<AccumulatorReplay> {
            #[cfg(feature = "accumulator")]
            if zalsa.has_accumulators() {
                if let Some(snapshot) = self.revisions.contribution_snapshot() {
                    return (!snapshot.is_persistable()).then_some(AccumulatorReplay::Payloads);
                }
                if self
                    .revisions
                    .accumulated()
                    .is_some_and(|map| !map.is_persistable())
                {
                    return Some(AccumulatorReplay::Payloads);
                }
                if self.revisions.contributors().is_none()
                    && self.origin().edges().iter().any(|edge| {
                        edge.is_set()
                            || (!edge.is_watermark()
                                && !zalsa
                                    .lookup_ingredient(edge.key().ingredient_index())
                                    .is_persistable())
                    })
                {
                    return Some(AccumulatorReplay::ContributorGraph);
                }
            }
            #[cfg(not(feature = "accumulator"))]
            let _ = zalsa;
            None
        }
    }

    impl<C: Configuration> MappedMemo<'_, C> {
        #[cfg(feature = "accumulator")]
        pub(crate) fn with_contributors(
            mut self,
            contributors: Option<std::sync::Arc<[crate::zalsa_local::QueryEdge]>>,
        ) -> Self {
            self.revisions.contributors = contributors
                .or_else(|| self.revisions.contributors.take())
                .or_else(|| {
                    self.revisions
                        .contribution_snapshot
                        .as_ref()
                        .map(|_| std::sync::Arc::from([]))
                });
            self
        }

        #[cfg(feature = "accumulator")]
        pub(crate) fn with_contribution_snapshot(
            mut self,
            snapshot: Option<
                std::sync::Arc<crate::function::contribution_snapshot::ContributionSnapshot>,
            >,
        ) -> Self {
            if snapshot.is_some() && self.revisions.contributors.is_none() {
                self.revisions.contributors = Some(std::sync::Arc::from([]));
            }
            self.revisions.contribution_snapshot = snapshot.map(|snapshot| {
                crate::function::contribution_snapshot::SnapshotForSave::new(snapshot, self.errors)
            });
            self
        }
    }

    impl<C> serde::Serialize for MappedMemo<'_, C>
    where
        C: Configuration,
    {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            struct SerializeValue<'me, 'db, C: Configuration>(&'me C::Output<'db>);

            impl<C> serde::Serialize for SerializeValue<'_, '_, C>
            where
                C: Configuration,
            {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    C::serialize(self.0, serializer)
                }
            }

            struct AsBytes<'a>(&'a [u8]);

            impl serde::Serialize for AsBytes<'_> {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    serializer.serialize_bytes(self.0)
                }
            }

            let MappedMemo {
                memo,
                verified_at,
                revisions,
                errors,
                rows,
            } = self;

            let encoded = memo
                .try_encoded()
                .map_err(|source| crate::save::spill_error(*errors, source))?;
            // The value is saved as bytes of its own, so that a restore can keep them until a query
            // asks for the value.
            let mut owned = crate::blob::ValueBytes::take();
            let bytes: &[u8] = match (encoded.as_deref(), memo.value.as_ref()) {
                _ if !C::PERSIST => &[],
                (Some(encoded), _) => encoded,
                (None, Some(value)) => {
                    // A value may name rows where the save of an ingredient gave a table, and is written in full where it did not.
                    let _rows = match rows {
                        Some(table) if crate::rows::writing_enabled() => {
                            crate::rows::Scope::writing(table)
                        }
                        _ => crate::rows::Scope::none(),
                    };
                    SerializeValue::<C>(value)
                        .serialize(&mut rmp_serde::Serializer::new(&mut *owned))
                        .map_err(|source| {
                            crate::save::encode_error(
                                *errors,
                                crate::SaveErrorKind::Memo {
                                    query: C::DEBUG_NAME,
                                },
                                source,
                            )
                        })?;
                    &owned
                }
                (None, None) => {
                    return Err(<S::Error as serde::ser::Error>::custom(
                        "the memo saves nothing (`Memo::should_serialize` is `false`)",
                    ));
                }
            };

            let mut s = serializer.serialize_struct("Memo", 3)?;
            s.serialize_field("value", &AsBytes(bytes))?;
            s.serialize_field("verified_at", &verified_at)?;
            s.serialize_field("revisions", &revisions)?;
            s.end()
        }
    }

    impl<'de, C> serde::Deserialize<'de> for Memo<C>
    where
        C: Configuration,
    {
        fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            #[derive(Deserialize)]
            #[serde(rename = "Memo")]
            pub struct DeserializeMemo {
                value: EncodedValue,
                verified_at: usize,
                revisions: QueryRevisions,
            }

            /// The value as the bytes it was saved as.
            struct EncodedValue(Vec<u8>);

            impl<'de> serde::Deserialize<'de> for EncodedValue {
                fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
                where
                    D: serde::Deserializer<'de>,
                {
                    struct Bytes;

                    impl<'de> serde::de::Visitor<'de> for Bytes {
                        type Value = EncodedValue;

                        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                            f.write_str("the bytes of a memo's value")
                        }

                        fn visit_bytes<E>(self, bytes: &[u8]) -> Result<EncodedValue, E> {
                            Ok(EncodedValue(bytes.to_vec()))
                        }

                        fn visit_byte_buf<E>(self, bytes: Vec<u8>) -> Result<EncodedValue, E> {
                            Ok(EncodedValue(bytes))
                        }

                        fn visit_seq<A>(self, mut seq: A) -> Result<EncodedValue, A::Error>
                        where
                            A: serde::de::SeqAccess<'de>,
                        {
                            let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                            while let Some(byte) = seq.next_element::<u8>()? {
                                bytes.push(byte);
                            }
                            Ok(EncodedValue(bytes))
                        }
                    }

                    deserializer.deserialize_bytes(Bytes)
                }
            }

            let memo = DeserializeMemo::deserialize(deserializer)?;

            // The value stays as the bytes it was saved as until a query reads the memo.
            // A memo is current as of when it was last shown to be, and what has been written since is newer: the revision of the save for one current then.
            let saved_as_current = memo.verified_at == 0;
            let out_of_date = memo.verified_at == OUT_OF_DATE;
            let verified_at = if saved_as_current {
                crate::stamps::restored_current().unwrap_or_else(Revision::start)
            } else if out_of_date {
                Revision::start()
            } else {
                Revision::from(memo.verified_at)
            };
            let mut restored = Memo::<C>::new(None, verified_at, memo.revisions);
            restored
                .header
                .revisions
                .set_out_of_date(out_of_date, std::sync::atomic::Ordering::Release);
            if !C::PERSIST {
                return Ok(restored);
            }
            restored.spilled = Some(Box::new(super::Spilled {
                from_state: false,
                saved_as_current: false,
                at: super::SpilledAt::Held(memo.value.0.into_boxed_slice()),
                restored: std::sync::OnceLock::new(),
            }));
            if let Some(spilled) = restored.spilled.as_mut() {
                spilled.from_state = true;
                spilled.saved_as_current = saved_as_current;
            }
            Ok(restored)
        }
    }
}

#[cfg(all(
    test,
    feature = "macros",
    feature = "inventory",
    not(feature = "shuttle")
))]
mod publication_tests {
    use super::*;
    use crate::id::AsId;
    use crate::zalsa::ZalsaDatabase;

    #[salsa::input]
    struct Key {}

    #[salsa::tracked(returns(ref))]
    fn payload(_db: &dyn crate::Database, _key: Key) -> String {
        "original".to_owned()
    }

    #[test]
    fn publication_retires_displaced_allocations_on_unwinding_and_normal_drop() {
        let db = crate::DatabaseImpl::default();
        let key = Key::new(&db);
        let original = payload(&db, key);
        let zalsa = db.zalsa();
        let ingredient = payload::fn_ingredient_(&db, zalsa);
        let index = ingredient.memo_ingredient_index(zalsa, key.as_id());
        let memo = Box::new(Memo::new(
            Some("replacement".to_owned()),
            zalsa.current_revision(),
            QueryRevisions::empty(),
        ));
        let (replacement, retired) =
            ingredient.insert_memo_into_table_for(key.as_id(), memo, index);
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _retired = retired;
            panic!("interrupted before choosing a retention path");
        }));
        assert!(failure.is_err());
        assert_eq!(original, "original");
        assert_eq!(replacement.value().unwrap(), "replacement");
        let memo = Box::new(Memo::new(
            Some("latest".to_owned()),
            zalsa.current_revision(),
            QueryRevisions::empty(),
        ));
        let (latest, retired) = ingredient.insert_memo_into_table_for(key.as_id(), memo, index);
        drop(retired);
        assert_eq!(original, "original");
        assert_eq!(replacement.value().unwrap(), "replacement");
        assert_eq!(latest.value().unwrap(), "latest");
    }

    #[test]
    fn publication_rejects_a_foreign_ingredient_before_replacing_any_memo() {
        let owner = crate::DatabaseImpl::default();
        let key = Key::new(&owner);
        let original = payload(&owner, key);
        let ingredient = payload::fn_ingredient_(&owner, owner.zalsa());
        let other = crate::DatabaseImpl::default();
        let other_key = Key::new(&other);
        let other_original = payload(&other, other_key);
        let index = ingredient.memo_ingredient_index(owner.zalsa(), key.as_id());
        let memo = Box::new(Memo::new(
            Some("foreign".to_owned()),
            other.zalsa().current_revision(),
            QueryRevisions::empty(),
        ));
        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // The ingredient is another storage's: it cannot be shown to be this one's.
            crate::ingredient_cache::Bound::checked(other.zalsa(), ingredient.ingredient())
                .insert_memo_into_table_for(other_key.as_id(), memo, index)
        }));
        assert!(rejected.is_err());
        assert_eq!(original, "original");
        assert_eq!(other_original, "original");
    }
}

#[cfg(all(not(feature = "shuttle"), target_pointer_width = "64"))]
mod _memory_usage {
    use crate::cycle::CycleRecoveryStrategy;
    use crate::ingredient::Location;
    use crate::plumbing::{self, IngredientIndices, MemoIngredientSingletonIndex, SalsaStructInDb};
    use crate::table::memo::MemoTableWithTypes;
    use crate::zalsa::Zalsa;
    use crate::{Database, Id};

    use std::any::TypeId;
    use std::num::NonZeroUsize;

    // Required by `ErasedMemo::header`.
    const _: () = assert!(std::mem::offset_of!(super::Memo<DummyConfiguration>, header) == 0);
    const _: () = assert!(
        std::mem::offset_of!(super::Memo<DummyConfiguration>, value)
            == std::mem::size_of::<super::MemoHeader>()
    );

    // Memos are stored a lot, make sure their size doesn't randomly increase.
    const _: [(); std::mem::size_of::<super::MemoHeader>()] =
        [(); std::mem::size_of::<[usize; 4]>()];
    // With persistence, a word more: where a value held as bytes is (a null pointer when none is).
    #[cfg(feature = "persistence")]
    const _: [(); std::mem::size_of::<super::Memo<DummyConfiguration>>()] =
        [(); std::mem::size_of::<[usize; 6]>()];
    #[cfg(not(feature = "persistence"))]
    const _: [(); std::mem::size_of::<super::Memo<DummyConfiguration>>()] =
        [(); std::mem::size_of::<[usize; 5]>()];
    const _: [(); std::mem::size_of::<super::ErasedMemo<'static>>()] =
        [(); std::mem::size_of::<[usize; 4]>()];

    struct DummyStruct;

    impl SalsaStructInDb for DummyStruct {
        type MemoIngredientMap = MemoIngredientSingletonIndex;
        const LEAF_TYPE_IDS: &'static [TypeId] = &[];

        fn lookup_ingredient_index(_: &Zalsa) -> IngredientIndices {
            unimplemented!()
        }

        fn cast(_: Id, _: TypeId) -> Option<Self> {
            unimplemented!()
        }

        fn memo_table(_: &Zalsa, _: Id) -> MemoTableWithTypes<'_> {
            unimplemented!()
        }

        const CAN_BE_GONE: bool = false;

        fn try_memo_table(_: &Zalsa, _: Id) -> Result<MemoTableWithTypes<'_>, crate::Gone> {
            unimplemented!()
        }

        fn entries(_: &Zalsa) -> impl Iterator<Item = crate::DatabaseKeyIndex> + '_ {
            std::iter::empty()
        }
    }

    struct DummyConfiguration;

    impl super::Configuration for DummyConfiguration {
        const DEBUG_NAME: &'static str = "";
        const LOCATION: Location = Location { file: "", line: 0 };
        const PERSIST: bool = false;
        const CYCLE_STRATEGY: CycleRecoveryStrategy = CycleRecoveryStrategy::Panic;

        type DbView = dyn Database;
        type SalsaStruct<'db> = DummyStruct;
        type Input<'db> = ();
        type Output<'db> = NonZeroUsize;
        type Eviction = crate::function::eviction::NoopEviction;

        fn values_equal<'db>(_: &Self::Output<'db>, _: &Self::Output<'db>) -> bool {
            unimplemented!()
        }

        fn output_erasure() -> crate::erasure::Erasure<crate::erasure::OutputOf<Self>> {
            crate::erasure::Erasure::lifetime_free()
        }

        fn trace_output(_: &Self::Output<'_>, _: &mut dyn crate::Tracer) {}

        fn id_to_input(_: &Zalsa, _: Id) -> Self::Input<'_> {
            unimplemented!()
        }

        fn execute<'db>(_: &'db Self::DbView, _: Self::Input<'db>) -> Self::Output<'db> {
            unimplemented!()
        }

        fn cycle_initial<'db>(
            _: &'db Self::DbView,
            _: Id,
            _: Option<&Self::Output<'db>>,
            _: Self::Input<'db>,
        ) -> Self::Output<'db> {
            unimplemented!()
        }

        fn recover_from_cycle<'db>(
            _: &'db Self::DbView,
            _: &crate::Cycle,
            _: &Self::Output<'db>,
            value: Self::Output<'db>,
            _: Self::Input<'db>,
        ) -> Self::Output<'db> {
            value
        }

        fn serialize<S>(_: &Self::Output<'_>, _: S) -> Result<S::Ok, S::Error>
        where
            S: plumbing::serde::Serializer,
        {
            unimplemented!()
        }

        fn deserialize<'de, D>(_: D) -> Result<Self::Output<'static>, D::Error>
        where
            D: plumbing::serde::Deserializer<'de>,
        {
            unimplemented!()
        }
    }
}

#[cfg(all(test, feature = "persistence", not(feature = "shuttle")))]
mod validity_tests {
    use super::*;

    #[test]
    fn an_invalidated_memo_cannot_be_verified_by_a_revision_stamp() {
        let revision = Revision::start().next();
        let header = MemoHeader::new(revision, QueryRevisions::empty());
        assert!(header.is_verified_at(revision));
        header.invalidate();
        assert!(!header.is_verified_at(revision));
        // Bulk marking or a stale saved stamp is not permission to clear explicit invalidation.
        header.verified_at.store(revision);
        assert!(!header.is_verified_at(revision));
        assert!(
            header.can_evict_value(),
            "invalidation is separate from eviction eligibility"
        );
    }
}

#[cfg(feature = "persistence")]
impl<C: Configuration> super::delete::Headed for Memo<C> {
    fn header(&self) -> &MemoHeader {
        &self.header
    }

    fn trace_handles(&self, tracer: &mut dyn crate::Tracer) {
        use crate::table::memo::Memo as _;
        self.trace_value(tracer);
    }
}
