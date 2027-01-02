#[cfg(feature = "persistence")]
use crate::Database;
use std::fmt::{Debug, Formatter};

use crate::function::claim::{Claim, MayPublish};
use crate::function::{Configuration, IngredientImpl};
use crate::key::DatabaseKeyIndex;
use crate::revision::AtomicRevision;
#[cfg(feature = "persistence")]
use crate::sync::atomic::Ordering;
use crate::table::column::SlotGuardMut;
use crate::table::memo::TypedSlot;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryOriginRef, QueryRevisions};
use crate::{Event, EventKind, Id, Revision};

/// What publishing a memo in its slot gives: the memo as it is read from the slot, and the one it displaced, which is buried when it is
/// dropped.
#[cfg(any(
    not(feature = "persistence"),
    all(test, feature = "macros", not(shuttle))
))]
pub(super) type Published<'db, C> = (
    super::Current<'db, C>,
    Option<super::delete::BuryOnDrop<'db, Memo<C>>>,
);

impl<'db, C: super::Inputs> crate::ingredient_cache::Bound<'db, IngredientImpl<C>, C::DbView> {
    /// Publish a memo and bury the one it displaced on every unwind path. The returned guard can hand the displaced memo to another
    /// retention path; simply dropping it gives the memo to the dead, which drops it when the column is swept. The pool is full when it has
    /// no slot for the memo, which is then given back its slots and not published.
    #[cfg(any(
        not(feature = "persistence"),
        all(test, feature = "macros", not(shuttle))
    ))]
    pub(super) fn insert_memo_into_table_for(
        self,
        #[cfg_attr(not(feature = "persistence"), allow(unused_variables))] id: Id,
        memo: Box<Memo<C>>,
        slot: &TypedSlot<'db, Memo<C>, C::StructShape>,
        right: MayPublish,
        lane: &mut crate::table::column::MemoLane<Memo<C>>,
    ) -> Result<Published<'db, C>, crate::wishing_tree::Full> {
        let zalsa = self.zalsa();
        let this = self.ingredient();
        this.touched.touch();
        let (new, old) = match slot.publish(memo, right, lane) {
            Ok(published) => published,
            Err(memo) => {
                drop(crate::table::memo::Slotted::taken(
                    memo,
                    zalsa.reading().pools(),
                ));
                return Err(crate::wishing_tree::Full);
            }
        };
        // The slot holds it now: it is the slot's, and it was made in this revision.
        let settled = super::Current::published(new);
        // The guard buries the displaced memo, including on unwinding.
        let old = old.map(|old| super::delete::BuryOnDrop::new(slot.column().pool(), old));
        #[cfg(feature = "persistence")]
        if let Some(old) = &old
            && let Some(ownership) = old
                .memo()
                .and_then(|old| old.header.revisions.ownership(zalsa.reading()))
        {
            ownership.supersede();
        }
        #[cfg(feature = "persistence")]
        if new.has_ram_payload()
            && let Some(ownership) = new.header.revisions.ownership(zalsa.reading())
        {
            ownership.attach(&zalsa.store.owner_index, this.database_key_index(id));
        }
        Ok((settled, old))
    }
}

/// The slot of a query's memo, with the tag of the struct it is of.
pub(super) type TaggedSlot<'db, C> = (
    Id<<C as super::Configuration>::StructShape>,
    TypedSlot<'db, Memo<C>, <C as super::Configuration>::StructShape>,
);

impl<C: super::Inputs> IngredientImpl<C> {
    /// Loads the current memo for `key_index`. This does not hold any sort of
    /// lock on the `memo_map` once it returns, so this memo could immediately
    /// become outdated if other threads store into the `memo_map`.
    pub(super) fn get_memo_from_table_for<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Option<&'db Memo<C>> {
        self.memo_slot_at(zalsa, tag).ok()?.get()
    }

    /// [`Self::get_memo_from_table_for`] for a key that was read back as a number (a dependency, an output, an entry of a map),
    /// whose struct is told here to be one this query is of.
    pub(super) fn get_memo_for_erased<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id,
    ) -> Option<&'db Memo<C>> {
        self.memo_slot(zalsa, id).ok()?.get()
    }

    /// The slot of the memo of this query for the struct `id` (as a guard of its slot and the column of the query: the memo
    /// stays where it is for `'db`, because a replaced one is freed only under exclusive access to the storage), or why `id`
    /// names none now. A key that is read from a dependency, an output or a cycle head may be of a struct that is gone, and a
    /// memo that depends on a query of a tracked struct is verified through that key after the struct is gone. For a struct that
    /// is never gone the answer is always the slot.
    #[inline]
    pub(super) fn memo_slot<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id,
    ) -> Result<TypedSlot<'db, Memo<C>, C::StructShape>, crate::Gone> {
        Ok(self.memo_slot_tagged(zalsa, id)?.1)
    }

    /// [`Self::memo_slot`], with the tag that `id` was told to be: the slot as a `Many` is what claiming a query is keyed by.
    #[inline]
    pub(super) fn memo_slot_tagged<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        id: Id,
    ) -> Result<TaggedSlot<'db, C>, crate::Gone> {
        let tag = C::tag_if_of(zalsa, id).ok_or(crate::Gone::Absent)?;
        Ok((tag, self.memo_slot_at(zalsa, tag)?))
    }

    /// As [`Self::memo_slot`], for the tag of a slot.
    #[inline]
    pub(super) fn memo_slot_at<'db>(
        &'db self,
        zalsa: &'db Zalsa<C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Result<TypedSlot<'db, Memo<C>, C::StructShape>, crate::Gone> {
        let guard = C::open(zalsa, tag)?;
        Ok(TypedSlot::from_parts(&self.column, guard))
    }

    /// Evicts the existing memo for the given key, replacing it
    /// with an equivalent memo that has no value. If the memo is untracked
    /// or has values assigned as output of another query, this has no effect.
    pub(super) fn evict_value_from_memo_for(
        column: &mut crate::table::column::Column<Memo<C>, C::StructShape>,
        guard: &mut SlotGuardMut<'_>,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) -> Eviction {
        let mut outcome = Eviction::Refused;
        let map = |memo: &mut Memo<C>| {
            if memo.header.can_evict_value(reading) {
                // Set the memo value to `None`.
                outcome = match std::mem::replace(&mut memo.residence, Residence::Unkept) {
                    Residence::Unkept => Eviction::NoValue,
                    _ => Eviction::Dropped,
                };
            }
            memo.detach_if_no_ram_payload(reading);
        };

        column.map(guard, map);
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

/// The memo a claimed query held when a run of it, or a value given to it, began: what the new result is compared with.
///
/// Only [`Previous::under`] makes one, and it takes a claim: the memo is of the claimed key and was read while the claim was held,
/// not before it was taken, when another thread could still have replaced it.
pub struct Previous<'db, C: super::Inputs>(super::Old<'db, C>);

impl<C: super::Inputs> Clone for Previous<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: super::Inputs> Copy for Previous<'_, C> {}

impl<'db, C: super::Inputs> Previous<'db, C> {
    /// The memo of the claimed key as what runs under the claim's rounds sees it: the newest that an iteration of a cycle made and has
    /// not settled, in the innermost round that has one; and the memo the slot holds, if it holds one, when no round has.
    #[inline(always)]
    pub(super) fn under<T: crate::zalsa_local::Top<C::DbView>>(
        claim: &Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
    ) -> Option<Self> {
        claim
            .guard()
            .round()
            .and_then(|round| round.find::<C>(claim.tag()))
            .map(super::Old::from)
            .or_else(|| {
                claim
                    .slot()
                    .get()
                    .map(|memo| super::Old::Settled(super::Settled::held(memo)))
            })
            .map(Self)
    }
}

impl<'db, C: super::Inputs> Previous<'db, C> {
    #[inline(always)]
    pub(super) fn header(self) -> &'db MemoHeader<C::DbView> {
        self.0.header()
    }

    /// Whether it holds a value, which a memo in a slot may not.
    #[inline(always)]
    pub(super) fn holds_value(self) -> bool {
        self.0.holds_value()
    }

    /// Where it was found, which says what reading it makes of a reader.
    #[inline(always)]
    pub(super) fn old(self) -> super::Old<'db, C> {
        self.0
    }

    /// The value it held, to compare a new one with.
    #[inline(always)]
    pub(super) fn value(self, zalsa: &crate::zalsa::Zalsa<C::DbView>) -> Option<&'db C::Output> {
        self.0.value(zalsa)
    }
}

/// A memoized query result.
///
/// # Layout
///
/// [`MemoRef`] retains a pointer to the base address of the `Memo` allocation, with spatial
/// provenance covering the entire allocation, so that it can recover the typed memo. Placing
/// `header` at offset zero also lets it access [`MemoHeader`] with a direct pointer cast. The C
/// representation makes that offset stable.
#[repr(C)]
#[derive(Debug)]
pub struct Memo<C: Configuration> {
    /// Configuration-independent state used to validate and manage this memo.
    ///
    /// Must be at offset zero for [`MemoRef::header`].
    pub(super) header: MemoHeader<C::DbView>,

    /// Where the result of the query is, if we decide to memoize it.
    pub(super) residence: Residence<C>,
}

/// Where the value of a memo is: the states that it has, and no other. A value that is held and bytes that say where it is cannot both
/// be, and a memo with neither is one whose value is computed again when something reads it.
pub(super) enum Residence<C: Configuration> {
    /// No value is kept.
    Unkept,
    /// The value, as it was computed.
    Valued(C::Output),
    /// The value as bytes, in the store (see [`crate::spill`]) or held here: the memo is valid as it was, and its value is read back
    /// when asked for.
    #[cfg(feature = "persistence")]
    Spilled(Box<Spilled<C>>),
}

impl<C: Configuration> std::fmt::Debug for Residence<C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unkept => f.write_str("Unkept"),
            Self::Valued(_) => f.write_str("Valued(..)"),
            #[cfg(feature = "persistence")]
            Self::Spilled(spilled) => f.debug_tuple("Spilled").field(&spilled.at).finish(),
        }
    }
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
    pub(super) restored: std::sync::OnceLock<C::Output>,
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

/// The store of the database that a query is of: what a read of a spilled value is given.
#[cfg(feature = "persistence")]
pub(super) type SpillOf<C> =
    <<C as Configuration>::DbView as crate::storage_layout::HasJars>::Spill;

/// A shared handle to a [`Memo`] that does not say its query: the header, which every memo has, and the memo as what every memo is.
pub struct MemoRef<'db, Db: crate::Database> {
    header: &'db MemoHeader<Db>,
    /// Whether the memo holds a value, as it did when the handle was made.
    has_value: bool,
}

/// [`verify_header`], in one copy for every query: each query has its own fetch, and everything a fetch
/// inlines is copied into each. A header does not depend on the type of the query, so what is given is
/// the header, and one copy stays in the instruction cache for all of them, which is more than the
/// cache holds with a few dozen queries.
#[cfg(feature = "persistence")]
#[inline(never)]
pub(super) fn verified<'h, Db: Database>(
    zalsa: &Zalsa<Db>,
    header: &'h MemoHeader<Db>,
    key: DatabaseKeyIndex,
) -> Option<Verified<'h, Db>> {
    verify_header(zalsa, header, key)
}

/// What of an ingredient [`publish_typed`] marks, and what it says when a publication displaced a memo.
#[cfg(feature = "persistence")]
pub(super) struct Retention<'a, Db: crate::Database> {
    pub(super) touched: &'a crate::generation::Touched,
    pub(super) layers: &'a super::layers::Layers<Db>,
}

/// Where a memo that a newer one replaced went, when [`publish_typed`] could not say it is freed.
#[cfg(feature = "persistence")]
pub(super) enum Replaced<M: crate::table::memo::Memo> {
    /// It, if there was one, is buried: it is dropped when the column is swept.
    Retired,
    /// A layer is recorded or a kept result waits for its memo, and it, if there was one, is the
    /// ingredient's to place.
    ToLayers(Option<super::delete::Retained<M>>),
}

/// Publish a memo of `C` that has not been boxed: it makes the allocation, and gives the memo as the one the table now holds. A column that
/// is full has no slot for it, and the memo is given back its slots and not published.
///
/// The table, and the layers that retain what the memo displaces, are borrowed for `'db`, so the
/// memo is valid for as long.
#[cfg(feature = "persistence")]
#[inline(always)]
pub(super) fn publish_typed<'db, C: Configuration>(
    zalsa: &'db Zalsa<C::DbView>,
    slot: &crate::table::memo::TypedSlot<'db, Memo<C>, C::StructShape>,
    memo: Memo<C>,
    key: DatabaseKeyIndex,
    ingredient: Retention<'db, C::DbView>,
    right: MayPublish,
    lane: &mut crate::table::column::MemoLane<Memo<C>>,
) -> Result<(super::Current<'db, C>, Replaced<Memo<C>>), crate::wishing_tree::Full> {
    // Before the table holds it: what it owns is a member of the owners of its payload from the moment it can be read, and
    // the memo it displaces is each its own. Said here, where the memo is of its type, and not through the owner that has
    // forgotten it.
    let attached = memo.has_ram_payload()
        && memo
            .header
            .revisions
            .ownership(zalsa.reading())
            .inspect(|ownership| ownership.attach(&zalsa.store.owner_index, key))
            .is_some();
    let (new, displaced) = match slot.publish(Box::new(memo), right, lane) {
        Ok(published) => published,
        Err(memo) => {
            // Nothing holds it: it is no member of the owners of its payload, and it gives back what it holds.
            if attached && let Some(ownership) = memo.header.revisions.ownership(zalsa.reading()) {
                ownership.supersede();
            }
            drop(crate::table::memo::Slotted::taken(
                memo,
                zalsa.reading().pools(),
            ));
            return Err(crate::wishing_tree::Full);
        }
    };
    let Retention { touched, layers } = ingredient;
    touched.touch();
    // The guard buries the displaced memo, including on unwinding.
    let old =
        displaced.map(|displaced| super::delete::BuryOnDrop::new(slot.column().pool(), displaced));
    if let Some(old) = &old
        && let Some(ownership) = old
            .memo()
            .and_then(|old| old.header.revisions.ownership(zalsa.reading()))
    {
        ownership.supersede();
    }
    let replaced = if !layers.recording.load(Ordering::Acquire)
        && !layers.has_pending_variants.load(Ordering::Acquire)
    {
        Replaced::Retired
    } else {
        Replaced::ToLayers(
            old.and_then(super::delete::BuryOnDrop::into_inner)
                .map(super::delete::Retained::Parked),
        )
    };
    Ok((super::Current::published(new), replaced))
}

/// `header` as the header of a current answer, which is then as recent as can be said, if it is one.
#[cfg(feature = "persistence")]
#[inline(always)]
fn verify_header<'h, Db: Database>(
    zalsa: &Zalsa<Db>,
    header: &'h MemoHeader<Db>,
    key: DatabaseKeyIndex,
) -> Option<Verified<'h, Db>> {
    header
        .shallow_verify_memo(
            zalsa,
            #[cfg(feature = "detailed-trace")]
            key,
            #[cfg(feature = "detailed-trace")]
            true,
        )
        .into_verified(zalsa, key)
}

/// The cached-hit path of a fetch for every query, for a memo that is known by its header: whether it
/// is current, and if it is, the running query has read it. The one copy is shared by all queries
/// (see [`verified`]), and what it is given is the header, not the memo, so it does not depend
/// on the type of the query.
#[cfg(feature = "persistence")]
#[inline(never)]
pub(super) fn verified_and_read<
    'h,
    'r,
    Db: Database,
    S: crate::round::Standing<'r, Db>,
    T: crate::zalsa_local::Top<Db>,
>(
    zalsa: &Zalsa<Db>,
    zalsa_local: &mut crate::zalsa_local::Local<'_, 'r, Db, S, crate::zalsa_local::Runs, T>,
    header: &'h MemoHeader<Db>,
    key: DatabaseKeyIndex,
) -> Option<Verified<'h, Db>> {
    let verified = verify_header(zalsa, header, key)?;
    header.record_settled_read(zalsa_local, key, zalsa.reading());
    Some(verified)
}

impl<Db: crate::Database> MemoHeader<Db> {
    /// Records that the running query read this memo, which a slot holds: see [`verified_and_read`].
    #[inline(always)]
    pub(super) fn record_settled_read<
        'r,
        S: crate::round::Standing<'r, Db>,
        T: crate::zalsa_local::Top<Db>,
    >(
        &self,
        zalsa_local: &mut crate::zalsa_local::Local<'_, 'r, Db, S, crate::zalsa_local::Runs, T>,
        key: DatabaseKeyIndex,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        zalsa_local.report_settled_read(key, &self.revisions, reading);
    }

    /// Records that the running query read this memo, which a round holds: the reader is the cycle's, and is driven by what that round
    /// says of its owner.
    #[inline(always)]
    pub(super) fn record_unsettled_read<
        'r,
        S: crate::round::Standing<'r, Db>,
        T: crate::zalsa_local::Top<Db>,
    >(
        &self,
        zalsa_local: &mut crate::zalsa_local::Local<'_, 'r, Db, S, crate::zalsa_local::Runs, T>,
        key: DatabaseKeyIndex,
        driver: crate::round::Driven<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        zalsa_local.report_unsettled_read(key, &self.revisions, driver, reading);
    }

    /// Records that the running query read this memo, which a round holds, of a head that is running: the reader is the cycle's, and
    /// depends on that head alone.
    #[inline(always)]
    pub(super) fn record_head_read<
        'r,
        S: crate::round::Standing<'r, Db>,
        T: crate::zalsa_local::Top<Db>,
    >(
        &self,
        zalsa_local: &mut crate::zalsa_local::Local<'_, 'r, Db, S, crate::zalsa_local::Runs, T>,
        key: DatabaseKeyIndex,
        driven: crate::round::Driven<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) {
        zalsa_local.report_head_read(key, &self.revisions, driven, reading);
    }
}

/// The memo of a key as what runs under a round finds it, with where: in a round, which is a cycle's iteration that has not settled, or
/// in the slot, which is settled.
pub enum Found<'db, Db: crate::Database> {
    Settled(MemoRef<'db, Db>),
    Unsettled(MemoRef<'db, Db>),
}

impl<Db: crate::Database> Clone for MemoRef<'_, Db> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: crate::Database> Copy for MemoRef<'_, Db> {}

impl<'memo, Db: crate::Database> MemoRef<'memo, Db> {
    /// The handle of a memo.
    #[inline(always)]
    pub(crate) fn of<C: Configuration<DbView = Db>>(memo: &'memo Memo<C>) -> Self {
        Self {
            header: &memo.header,
            has_value: memo.holds_value(),
        }
    }

    /// The handle of a memo that a round holds, which holds its value.
    #[inline(always)]
    pub(crate) fn held(header: &'memo MemoHeader<Db>) -> Self {
        Self {
            header,
            has_value: true,
        }
    }

    /// Returns the configuration-independent header.
    #[inline(always)]
    pub(crate) fn header(self) -> &'memo MemoHeader<Db> {
        self.header
    }

    /// Returns whether the memo currently contains a value.
    #[inline]
    pub(super) fn has_value(self) -> bool {
        self.has_value
    }

    /// A final value that can be read now without verifying dependencies.
    #[cfg(feature = "persistence")]
    pub(crate) fn has_current_value(self, revision: Revision) -> bool {
        self.header().is_verified_at(revision) && self.has_value()
    }
}

#[derive(Debug)]
pub struct MemoHeader<Db: crate::Database> {
    /// Last revision when this memo was verified; this begins
    /// as the current revision.
    pub(super) verified_at: VerifiedAt,

    /// Revision information
    pub(super) revisions: QueryRevisions<Db>,
}

/// The revision a memo was last found current at. Anything reads it and only this module writes it: a memo that exists is stamped
/// by [`MemoHeader::stamp`] and the other stamps, each of which says what it takes.
#[derive(Debug)]
pub struct VerifiedAt(AtomicRevision);

impl VerifiedAt {
    #[inline(always)]
    fn new(revision: Revision) -> Self {
        Self(AtomicRevision::from(revision))
    }

    #[inline(always)]
    pub(super) fn load(&self) -> Revision {
        self.0.load()
    }

    #[inline(always)]
    pub(super) fn is(&self, revision: Revision) -> bool {
        self.0.is(revision)
    }
}

/// What a check that found a memo current gives: the header the check was made of, which is the only one it can stamp. An
/// implementor is declared where its check is, with a field that only that module can fill.
pub(crate) trait Shown<'h, Db: crate::Database> {
    fn header(self) -> &'h MemoHeader<Db>;
}

/// The proof that a memo's header is current in this revision: it was stamped by a check that showed it so ([`MemoHeader::stamp`]), or it was
/// found stamped already ([`MemoHeader::verified_now`]). Nothing else makes one, so whatever is handed one does not ask the header again, and
/// whoever holds a header's `Verified` holds that header's and no other's (the checks that make it are given the header, for any lifetime).
pub(crate) struct Verified<'h, Db: crate::Database>(&'h MemoHeader<Db>);

impl<'h, Db: crate::Database> Verified<'h, Db> {
    /// The header that was shown current.
    #[inline(always)]
    pub(crate) fn header(&self) -> &'h MemoHeader<Db> {
        self.0
    }
}

impl<Db: crate::Database> MemoHeader<Db> {
    #[inline(always)]
    fn new(
        revision_now: Revision,
        revisions: crate::zalsa_local::Building<Db>,
        publishing: crate::reading::Publishing<'_, Db>,
    ) -> Result<Self, crate::wishing_tree::Full> {
        Ok(Self {
            verified_at: VerifiedAt::new(revision_now),
            revisions: revisions.publish(publishing)?,
        })
    }

    #[inline(always)]
    pub(crate) fn origin<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> QueryOriginRef<'a> {
        self.revisions.origin(reading)
    }

    /// Tracked identities created by this query, retained independently of its value.
    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_output_ids<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> impl Iterator<Item = Id> + 'a {
        self.revisions
            .tracked_struct_ids(reading)
            .iter()
            .map(|&(_, id)| id)
    }

    /// The ingredient and identity of each tracked output, without exposing mutable revisions.
    #[cfg(feature = "persistence")]
    pub(crate) fn tracked_outputs<'a>(
        &'a self,
        reading: crate::reading::Reading<'a, Db>,
    ) -> impl Iterator<Item = (crate::IngredientIndex, Id)> + 'a {
        self.revisions
            .tracked_struct_ids(reading)
            .iter()
            .map(|&(identity, id)| (identity.ingredient_index(), id))
    }

    /// What this memo's own query says about a closure that passes through it: when it last
    /// changed, and whether it is a plain derived one (see [`crate::flatten::Closure`]).
    #[cfg(feature = "persistence")]
    pub(crate) fn closure(
        &self,
        reading: crate::reading::Reading<'_, Db>,
    ) -> crate::flatten::Closure {
        crate::flatten::Closure {
            changed: self.revisions.changed_at,
            trusted: matches!(self.origin(reading), QueryOriginRef::Derived(_)),
        }
    }

    /// A revision stamp alone cannot make an explicitly invalidated memo current.
    #[cfg(feature = "persistence")]
    pub(crate) fn is_verified_at(&self, revision: Revision) -> bool {
        self.verified_at.is(revision) && !self.revisions.out_of_date(Ordering::Acquire)
    }

    #[cfg(feature = "persistence")]
    /// Require replay, even if a revision stamp still says current. Keep the old memo's
    /// identities and contributions until its replacement is published. Resetting the stamp
    /// also prevents persisted metadata from presenting this as previously verified.
    pub(super) fn invalidate(&self) {
        self.verified_at.0.store(Revision::start());
        self.revisions.set_out_of_date(true, Ordering::Release);
    }

    /// [`Self::stamp`] with no event said of it: certification by the sets a save has, of which there are a great many.
    #[cfg(feature = "persistence")]
    pub(super) fn stamp_silently<'h>(shown: impl Shown<'h, Db>, zalsa: &Zalsa<Db>)
    where
        Db: 'h,
    {
        shown.header().verified_at.0.store(zalsa.current_revision());
    }

    /// Stamps a memo that nothing else can reach, which `&mut` says: one that was taken out of what kept it, to be put back.
    #[cfg(feature = "persistence")]
    pub(super) fn stamp_owned(&mut self, current: Revision) {
        self.verified_at.0.store(current);
    }

    pub(super) fn can_evict_value(&self, reading: crate::reading::Reading<'_, Db>) -> bool {
        // Careful: Cannot evict memos whose values were
        // assigned as output of another query
        // or those with untracked inputs
        // as their values cannot be reconstructed. Nor one that is provisional, an iteration of a
        // cycle that is still running: with no value it is read as a cycle head that panicked, and
        // the query that reads it unwinds (an LRU that evicts often, as under memory pressure, meets
        // this).
        matches!(self.origin(reading), QueryOriginRef::Derived(_))
    }

    /// Returns `true` if this memo was part of a cycle in it's last iteration.
    #[inline(always)]
    pub(super) fn was_cycle_participant(&self, reading: crate::reading::Reading<'_, Db>) -> bool {
        !self.revisions.cycle_heads(reading).is_empty()
    }

    /// The header as verified, if it was stamped in `now` already.
    #[inline(always)]
    pub(super) fn verified_now(&self, now: Revision) -> Option<Verified<'_, Db>> {
        self.verified_at.is(now).then_some(Verified(self))
    }

    /// Marks the memo that was shown current as verified in this revision, and gives the proof that it is.
    /// The caller is responsible to update the memo's `accumulated` state if their accumulated
    /// values have changed since.
    #[inline]
    pub(crate) fn stamp<'h>(
        shown: impl Shown<'h, Db>,
        zalsa: &Zalsa<Db>,
        database_key_index: DatabaseKeyIndex,
    ) -> Verified<'h, Db>
    where
        Db: 'h,
    {
        let header = shown.header();
        zalsa.event(|| {
            Event::new(EventKind::DidValidateMemoizedValue {
                database_key: database_key_index,
            })
        });

        header.verified_at.0.store(zalsa.current_revision());
        Verified(header)
    }

    pub(super) fn mark_outputs_as_verified(
        &self,
        zalsa: &Zalsa<Db>,
        database_key_index: DatabaseKeyIndex,
    ) {
        for output in self.revisions.origin(zalsa.reading()).outputs() {
            output.mark_validated_output(zalsa, database_key_index);
        }
    }

    pub(super) fn tracing_debug(&self, has_value: bool) -> impl std::fmt::Debug + use<'_, Db> {
        struct TracingDebug<'memo, Db: crate::Database> {
            header: &'memo MemoHeader<Db>,
            has_value: bool,
        }

        impl<Db: crate::Database> std::fmt::Debug for TracingDebug<'_, Db> {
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

    /// Removes what this memo made, as the memo of `executor`. The values that a query specified are not removed: they stay, stale, and are
    /// dirty if read.
    pub(crate) fn remove_outputs(&self, zalsa: &Zalsa<Db>, executor: DatabaseKeyIndex) {
        for (identity, id) in self.revisions.tracked_struct_ids(zalsa.reading()) {
            let key = DatabaseKeyIndex::new(identity.ingredient_index(), *id);
            key.delete_stale_struct(zalsa, executor);
        }
    }

    /// What this memo made, as an owned list, for removing it after the memo is dropped.
    #[cfg(feature = "persistence")]
    pub(crate) fn stale_outputs(
        &self,
        reading: crate::reading::Reading<'_, Db>,
    ) -> crate::table::column::StaleOutputs {
        crate::table::column::StaleOutputs::new(
            self.revisions
                .tracked_struct_ids(reading)
                .iter()
                .map(|(identity, id)| DatabaseKeyIndex::new(identity.ingredient_index(), *id)),
        )
    }
}

/// A memo that is retired gives back the slots it holds in the pools, and is dropped.
impl<C: Configuration> super::delete::Retire for Memo<C> {
    type Pools = crate::reading::Pools<C::DbView>;

    fn retire(mut self: Box<Self>, pools: &mut crate::reading::Pools<C::DbView>) {
        self.header.revisions.give_back(pools);
    }
}

/// A memo that owns everything it holds: what a layer has, which can outlive the storage that made the memo. It is [`Memo`] with its
/// revisions detached from the pools (see [`DetachedRevisions`](crate::zalsa_local::DetachedRevisions)), so the two cannot be mixed up.
#[cfg(feature = "persistence")]
pub(super) struct DetachedMemo<C: Configuration> {
    verified_at: Revision,
    revisions: crate::zalsa_local::DetachedRevisions<C::DbView>,
    residence: Residence<C>,
}

#[cfg(feature = "persistence")]
impl<C: Configuration> Memo<C> {
    /// What the memo held, as a memo that owns everything: its slots in the pools are given back, and what is left in `self` holds none.
    pub(super) fn detach(&mut self, pools: &crate::reading::Pools<C::DbView>) -> DetachedMemo<C> {
        DetachedMemo {
            verified_at: self.header.verified_at.load(),
            revisions: std::mem::replace(&mut self.header.revisions, QueryRevisions::empty())
                .into_detached(pools),
            residence: std::mem::replace(&mut self.residence, Residence::Unkept),
        }
    }
}

#[cfg(feature = "persistence")]
impl<C: Configuration> DetachedMemo<C> {
    /// A memo that is restored: it owns what it holds, which no pool is at hand to take.
    fn restored(
        verified_at: Revision,
        revisions: crate::zalsa_local::DetachedRevisions<C::DbView>,
    ) -> Self {
        Self {
            verified_at,
            revisions,
            residence: Residence::Unkept,
        }
    }

    /// The memo put back where the pools are: its edges are dealt slots and its extra data is published into one.
    pub(super) fn attach<'p>(
        self,
        pools: &'p crate::reading::Pools<C::DbView>,
    ) -> Result<crate::table::memo::Slotted<'p, Memo<C>>, crate::wishing_tree::Full> {
        let memo = Box::new(Memo {
            header: MemoHeader {
                verified_at: VerifiedAt::new(self.verified_at),
                revisions: self.revisions.attach(pools)?,
            },
            residence: self.residence,
        });
        Ok(crate::table::memo::Slotted::taken(memo, pools))
    }
}

/// The header of the memo of a run that is done, with the ids of the structs it made as many as they are from here on.
fn header_of<Db: crate::Database>(
    revision_now: Revision,
    mut revisions: crate::zalsa_local::Building<Db>,
    publishing: crate::reading::Publishing<'_, Db>,
) -> Result<MemoHeader<Db>, crate::wishing_tree::Full> {
    #[cfg(feature = "persistence")]
    revisions.shrink_tracked_struct_ids();
    #[cfg(not(feature = "persistence"))]
    if let Some(tracked_struct_ids) = revisions.tracked_struct_ids_mut() {
        tracked_struct_ids.shrink_to_fit();
    }
    MemoHeader::new(revision_now, revisions, publishing)
}

/// What a run made, before it is anywhere: a memo that holds its value, which no memo a run makes does not. Only a value makes one, so
/// that what holds one need not ask whether there is a value to read; and it is no memo until a slot is to hold it
/// ([`Self::into_memo`]), because a memo in a slot may be spilled, and its value is then not in memory.
pub struct Valued<C: Configuration> {
    header: MemoHeader<C::DbView>,
    value: C::Output,
}

impl<C: Configuration> Valued<C> {
    pub(super) fn new(
        value: C::Output,
        revision_now: Revision,
        revisions: crate::zalsa_local::Building<C::DbView>,
        publishing: crate::reading::Publishing<'_, C::DbView>,
    ) -> Result<Self, crate::wishing_tree::Full> {
        Ok(Self {
            header: header_of(revision_now, revisions, publishing)?,
            value,
        })
    }

    #[inline(always)]
    pub(crate) fn header(&self) -> &MemoHeader<C::DbView> {
        &self.header
    }

    #[inline(always)]
    pub(crate) fn value(&self) -> &C::Output {
        &self.value
    }

    /// The memo a slot is given to hold.
    #[inline(always)]
    pub(super) fn into_memo(self) -> Memo<C> {
        self.into()
    }
}

impl<C: Configuration> From<Valued<C>> for Memo<C> {
    #[inline(always)]
    fn from(valued: Valued<C>) -> Self {
        Self {
            header: valued.header,
            residence: Residence::Valued(valued.value),
        }
    }
}

impl<C: Configuration> Memo<C> {
    /// How many dependency edges this memo has of its own, which a restore counts as what it gave.
    #[cfg(all(feature = "persistence", feature = "statistics"))]
    pub(crate) fn edges_of_its_own(
        &self,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) -> usize {
        self.header.origin(reading).edges().len()
    }

    /// Whether this is the memo a restored state held, as it was restored (see [`Spilled::from_state`]).
    #[cfg(feature = "persistence")]
    pub(super) fn bytes_hold_at(&self, zalsa: &Zalsa<C::DbView>) -> bool {
        #[cfg(all(feature = "accumulator", feature = "persistence"))]
        if self.header.revisions.accumulator_summary_changed() {
            return false;
        }
        self.is_from_state()
            // A memo flagged since it was restored says so in what is written now, and not in the bytes it was restored as.
            && !self.header.revisions.out_of_date(std::sync::atomic::Ordering::Acquire)
            && (self.counts_as_current(zalsa) || self.spilled().is_some_and(|spilled| !spilled.saved_as_current))
    }

    /// Whether a save says of the memo that it was verified in the current revision: it was, or no input of its durability has
    /// changed since it was verified, which is all that a shallow verification of it would find. A memo restored and not read since
    /// a write of a lower durability than its own is the second, and is saved as it was, and not as of an older revision, so that
    /// the bytes of it are the last file's.
    #[cfg(feature = "persistence")]
    pub(super) fn counts_as_current(&self, zalsa: &Zalsa<C::DbView>) -> bool {
        let verified_at = self.header.verified_at.load();
        verified_at == zalsa.current_revision()
            || (self
                .header
                .revisions
                .cycle_heads(zalsa.reading())
                .is_empty()
                && !self
                    .header
                    .revisions
                    .out_of_date(std::sync::atomic::Ordering::Acquire)
                && zalsa.last_changed_revision(self.header.revisions.durability) <= verified_at)
    }

    /// What a save asks of this memo's value, for the stages of a save that look at nothing else of its type.
    #[cfg(feature = "persistence")]
    pub(super) fn save_facts(&self, zalsa: &Zalsa<C::DbView>) -> super::save::Facts {
        if self.is_from_state() {
            super::save::Facts::Restored {
                decoded: self.holds_decoded(),
                bytes_hold: self.bytes_hold_at(zalsa),
            }
        } else {
            super::save::Facts::Made {
                in_memory: self.in_memory(),
            }
        }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn is_from_state(&self) -> bool {
        self.spilled()
            .is_some_and(|spilled| spilled.from_state && matches!(spilled.at, SpilledAt::Held(_)))
    }

    /// The value if it is in memory, as computed or already decoded; a value that is only bytes is not decoded to be looked at.
    #[cfg(feature = "salsa_unstable")]
    pub(super) fn value_in_memory(&self) -> Option<&C::Output> {
        match &self.residence {
            Residence::Valued(value) => Some(value),
            #[cfg(feature = "persistence")]
            Residence::Spilled(spilled) => spilled.restored.get(),
            Residence::Unkept => None,
        }
    }

    /// The value if the memo holds one in memory, which without persistence is where a value is.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    pub(super) fn value_in_ram(&self) -> Option<&C::Output> {
        self.valued()
    }

    /// The value, if it is held as one: as computed.
    #[inline(always)]
    pub(super) fn valued(&self) -> Option<&C::Output> {
        match &self.residence {
            Residence::Valued(value) => Some(value),
            #[cfg(feature = "persistence")]
            Residence::Spilled(_) => None,
            Residence::Unkept => None,
        }
    }

    /// Where the value is, if it is bytes.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(super) fn spilled(&self) -> Option<&Spilled<C>> {
        match &self.residence {
            Residence::Spilled(spilled) => Some(spilled),
            Residence::Valued(_) | Residence::Unkept => None,
        }
    }

    #[cfg(feature = "persistence")]
    #[inline(always)]
    fn spilled_mut(&mut self) -> Option<&mut Spilled<C>> {
        match &mut self.residence {
            Residence::Spilled(spilled) => Some(spilled),
            Residence::Valued(_) | Residence::Unkept => None,
        }
    }

    /// The value, read back from `spill` (the database's store) if it was spilled.
    #[inline(always)]
    pub(crate) fn value(&self, zalsa: &crate::zalsa::Zalsa<C::DbView>) -> Option<&C::Output> {
        match self.valued() {
            Some(value) => Some(value),
            None => self.decoded(zalsa),
        }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn has_ram_payload(&self) -> bool {
        self.in_memory() || self.holds_bytes()
    }

    /// The value decoded from its bytes, which are read back from the store if it was spilled.
    #[cfg(feature = "persistence")]
    #[inline(never)]
    fn decoded(&self, zalsa: &crate::zalsa::Zalsa<C::DbView>) -> Option<&C::Output> {
        let spilled = self.spilled()?;
        // A failed initializer leaves OnceLock empty, so repairing a
        // transient store failure allows the same memo to be retried.
        Some(
            spilled
                .restored
                .get_or_init(|| match restore::<C>(zalsa, &spilled.at) {
                    Ok(value) => value,
                    Err(error) => error.throw(),
                }),
        )
    }

    /// Without persistence a value is only ever held as computed.
    #[cfg(not(feature = "persistence"))]
    #[inline(always)]
    fn decoded(&self, _zalsa: &crate::zalsa::Zalsa<C::DbView>) -> Option<&C::Output> {
        None
    }

    /// Whether the value is held in memory as the bytes a restored state had it as.
    #[cfg(feature = "persistence")]
    fn holds_bytes(&self) -> bool {
        self.spilled()
            .is_some_and(|spilled| matches!(spilled.at, SpilledAt::Held(_)))
    }

    /// Whether the value is decoded from its bytes and held in memory.
    #[cfg(feature = "persistence")]
    pub(super) fn holds_decoded(&self) -> bool {
        self.spilled()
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
    #[cfg(feature = "persistence")]
    pub(crate) fn attach_restored_ownership(
        &self,
        owners: &std::sync::Arc<crate::ownership::OwnerIndex>,
        key: DatabaseKeyIndex,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) {
        if self.has_ram_payload()
            && let Some(ownership) = self.header.revisions.ownership(reading)
        {
            ownership.attach(owners, key);
        }
    }

    /// Whether a value is in memory as a value, as computed or decoded.
    #[cfg(feature = "persistence")]
    pub(super) fn in_memory(&self) -> bool {
        self.valued().is_some() || self.holds_decoded()
    }

    /// Drop the value in memory. A memo that has the value as bytes can decode it again; one that
    /// does not is computed again when something reads it. Needs exclusive access to the memo, and
    /// does nothing to one whose value cannot be computed again.
    #[cfg(feature = "persistence")]
    pub(super) fn drop_in_memory_value(&mut self, reading: crate::reading::Reading<'_, C::DbView>) {
        #[cfg(feature = "persistence")]
        if let Some(spilled) = self.spilled_mut() {
            spilled.restored.take();
            self.detach_if_no_ram_payload(reading);
            return;
        }
        if self.header.can_evict_value(reading) {
            self.residence = Residence::Unkept;
        }
        self.detach_if_no_ram_payload(reading);
    }

    pub(super) fn detach_if_no_ram_payload(&self, reading: crate::reading::Reading<'_, C::DbView>) {
        #[cfg(not(feature = "persistence"))]
        let _ = reading;
        #[cfg(feature = "persistence")]
        if !self.has_ram_payload()
            && let Some(ownership) = self.header.revisions.ownership(reading)
        {
            ownership.detach();
        }
    }

    /// Whether the memo has a value, in memory or in the store.
    pub(super) fn holds_value(&self) -> bool {
        !matches!(self.residence, Residence::Unkept)
    }

    /// Returns `true` if this memo should be serialized.
    pub(super) fn should_serialize(&self) -> bool {
        // TODO: Serialization is a good opportunity to prune old query results based on
        // the `verified_at` revision.
        self.holds_value()
    }

    /// Stage a spill without releasing any payload or owner membership.
    #[cfg(feature = "persistence")]
    pub(super) fn prepare_spill(
        &self,
        key: crate::DatabaseKeyIndex,
        batch: &mut crate::spill::SpillBatch<
            '_,
            <C::DbView as crate::storage_layout::HasJars>::Spill,
        >,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) -> Result<bool, crate::SpillWriteError> {
        if !C::PERSIST || !self.header.can_evict_value(reading) {
            return Ok(false);
        }
        if let Some(value) = self.valued() {
            let mut bytes = Vec::new();
            // A spilled value is written in full: the store holds no table.
            let rows = crate::rows::RowWriter::new(None);
            if let Err(source) =
                C::serialize(value, &rows, &mut rmp_serde::Serializer::new(&mut bytes))
            {
                if batch.ignore_encode_errors {
                    return Ok(false);
                }
                return Err(crate::SpillWriteError::new(
                    crate::SpillWriteErrorKind::Encode {
                        query: C::DEBUG_NAME,
                        key: crate::SpillKey::new(key),
                    },
                    Box::new(source),
                ));
            }
            batch.write(C::DEBUG_NAME, key, &bytes)?;
        } else if let Some(spilled) = self.spilled() {
            match &spilled.at {
                SpilledAt::Held(bytes) => batch.write(C::DEBUG_NAME, key, bytes)?,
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
        flushed: &mut crate::spill::FlushedSpills,
        counters: &crate::spill::SpillCounters,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) {
        use crate::spill::PreparedSpill;
        let Some(prepared) = flushed.take(key) else {
            return;
        };
        if self.valued().is_some() {
            self.residence = Residence::Spilled(Box::new(Spilled {
                from_state: false,
                saved_as_current: false,
                at: SpilledAt::Stored(crate::SpillKey::new(key)),
                restored: std::sync::OnceLock::new(),
            }));
        } else if let Some(spilled) = self.spilled_mut() {
            if matches!(prepared, PreparedSpill::Written { .. }) {
                spilled.at = SpilledAt::Stored(crate::SpillKey::new(key));
            }
            spilled.restored.take();
        }
        match prepared {
            PreparedSpill::Written { bytes } => counters.wrote(C::DEBUG_NAME, bytes),
            PreparedSpill::Decoded => {
                counters.dropped_again.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.detach_if_no_ram_payload(reading);
    }

    /// The value as bytes when it is not in memory as a value: what a saved state had it as, or
    /// what the store holds. `None` for a memo whose value is in memory.
    #[cfg(feature = "persistence")]
    pub(super) fn encoded(&self, spill: &SpillOf<C>) -> Option<std::borrow::Cow<'_, [u8]>> {
        match self.try_encoded(spill) {
            Ok(encoded) => encoded,
            Err(error) => error.throw(),
        }
    }

    #[cfg(feature = "persistence")]
    fn try_encoded(
        &self,
        spill: &SpillOf<C>,
    ) -> Result<Option<std::borrow::Cow<'_, [u8]>>, crate::SpillError> {
        let Some(spilled) = self.spilled() else {
            return Ok(None);
        };
        Ok(Some(match &spilled.at {
            SpilledAt::Held(bytes) => std::borrow::Cow::Borrowed(bytes),
            SpilledAt::Stored(key) => {
                std::borrow::Cow::Owned(crate::spill::read(spill, C::DEBUG_NAME, *key)?)
            }
        }))
    }
}

/// Decode a value that was spilled or restored without being decoded.
#[cfg(feature = "persistence")]
#[track_caller]
fn restore<C: Configuration>(
    zalsa: &crate::zalsa::Zalsa<C::DbView>,
    at: &SpilledAt,
) -> Result<C::Output, crate::SpillError> {
    let fetched;
    let bytes: &[u8] = match at {
        SpilledAt::Held(bytes) => bytes,
        SpilledAt::Stored(key) => {
            fetched = crate::spill::read(zalsa.spill(), C::DEBUG_NAME, *key)?;
            &fetched
        }
    };
    // The value may name rows of the table of the database that is reading it: the one `zalsa` is the state of.
    let table = crate::rows::RowsIngredient::table_of(zalsa);
    match C::deserialize(
        &crate::rows::RowReader::new(&table),
        &mut rmp_serde::Deserializer::from_read_ref(bytes),
    ) {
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
    type Db = C::DbView;

    fn give_back(&mut self, pools: &crate::reading::Pools<C::DbView>) {
        self.header.revisions.give_back(pools);
    }

    #[cfg(feature = "persistence")]
    fn vacant() -> Box<Self> {
        Box::new(Self {
            header: MemoHeader {
                verified_at: VerifiedAt::new(Revision::start()),
                revisions: QueryRevisions::empty(),
            },
            residence: Residence::Unkept,
        })
    }

    #[cfg(feature = "salsa_unstable")]
    fn memory_usage(
        &self,
        reading: crate::reading::Reading<'_, C::DbView>,
    ) -> crate::database::MemoInfo {
        let size_of =
            std::mem::size_of::<Memo<C>>() + self.header.revisions.allocation_size(reading);
        let heap_size = self.value_in_memory().map_or(Some(0), C::heap_size);

        crate::database::MemoInfo {
            debug_name: C::DEBUG_NAME,
            output: crate::database::SlotInfo {
                size_of_metadata: size_of - std::mem::size_of::<C::Output>(),
                debug_name: std::any::type_name::<C::Output>(),
                size_of_fields: std::mem::size_of::<C::Output>(),
                heap_size_of_fields: heap_size,
                memos: Vec::new(),
            },
        }
    }
}

#[cfg(feature = "persistence")]
pub(crate) mod persistence {
    use crate::Database;
    use crate::function::Configuration;
    use crate::function::memo::{Memo, MemoHeader};
    use crate::revision::Revision;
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
        pub(crate) revisions: MappedQueryRevisions<'memo, C::DbView>,
        errors: Option<&'memo crate::save::SaveContext>,
        /// The store the value is read from if it was spilled.
        spill: &'memo super::SpillOf<C>,
        /// The rows a value that is saved here may name parts as, or `None` where a value is written in full (see [`crate::rows`]).
        rows: Option<&'memo std::sync::Arc<crate::rows::RowTable>>,
    }

    impl<C: Configuration> Memo<C> {
        /// [`MemoHeader::accumulator_replay_for_save`].
        pub(crate) fn accumulator_replay_for_save(
            &self,
            reader: &crate::zalsa::MemoReader<'_, C::DbView>,
            flattener: &mut crate::flatten::EdgeFlattener,
            reading: crate::reading::Reading<'_, C::DbView>,
        ) -> Option<AccumulatorReplay> {
            self.header
                .accumulator_replay_for_save(reader, flattener, reading)
        }

        pub(crate) fn with_origin<'memo>(
            &'memo self,
            serialized_origin: PersistentQueryOrigin,
            at_current: bool,
            reexecute: bool,
            errors: Option<&'memo crate::save::SaveContext>,
            zalsa: &'memo crate::zalsa::Zalsa<C::DbView>,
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
                revisions: revisions.with_origin(serialized_origin, errors, zalsa.reading()),
                errors,
                spill: zalsa.spill(),
                rows,
            }
        }
    }

    /// What a memo says of the accumulators, which only its header tells: it is the same for every query.
    impl<Db: crate::Database> MemoHeader<Db> {
        /// Saves can bypass transparent unsaved queries while retaining ordered
        /// persisted contributors beside the flattened value dependency sets.
        /// Variants capture those links separately while their inputs are current.
        ///
        pub(crate) fn accumulator_replay_for_save(
            &self,
            reader: &crate::zalsa::MemoReader<'_, Db>,
            _flattener: &mut crate::flatten::EdgeFlattener,
            reading: crate::reading::Reading<'_, Db>,
        ) -> Option<AccumulatorReplay> {
            let replay = self.accumulator_replay_reason(reader.storage());
            #[cfg(feature = "accumulator")]
            if matches!(replay, Some(AccumulatorReplay::ContributorGraph))
                && _flattener
                    .accumulator_graph
                    .snapshot_inputs(reader, self, reading)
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
            zalsa: &crate::zalsa::Zalsa<Db>,
            _read: &crate::variants::Read<Db>,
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
            zalsa: &crate::zalsa::Zalsa<Db>,
        ) -> Option<AccumulatorReplay> {
            #[cfg(feature = "accumulator")]
            if zalsa.has_accumulators() {
                if let Some(snapshot) = self.revisions.contribution_snapshot(zalsa.reading()) {
                    return (!snapshot.is_persistable()).then_some(AccumulatorReplay::Payloads);
                }
                if self
                    .revisions
                    .accumulated(zalsa.reading())
                    .is_some_and(|map| !map.is_persistable())
                {
                    return Some(AccumulatorReplay::Payloads);
                }
                if self.revisions.contributors(zalsa.reading()).is_none()
                    && self.origin(zalsa.reading()).edges().iter().any(|edge| {
                        match edge.dependency() {
                            crate::flatten::Dependency::Set(_) => true,
                            crate::flatten::Dependency::Watermark => false,
                            crate::flatten::Dependency::Read(edge) => !zalsa
                                .ingredient_at(edge.key().ingredient_index())
                                .is_persistable(),
                        }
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
                std::sync::Arc<
                    crate::function::contribution_snapshot::ContributionSnapshot<C::DbView>,
                >,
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

    /// A memo whose value is bytes, which is what a state holds of it: the result of [`MappedMemo::encode`], and the only
    /// memo that is written.
    pub(crate) struct EncodedMemo<'bytes, 'memo, Db: crate::Database> {
        value: std::borrow::Cow<'bytes, [u8]>,
        verified_at: usize,
        revisions: &'bytes MappedQueryRevisions<'memo, Db>,
    }

    impl<'memo, C> MappedMemo<'memo, C>
    where
        C: Configuration,
    {
        /// The memo with its value as bytes, as the value is saved so that a restore can keep them until a query asks for it.
        ///
        /// A value that is spilled or was restored is as it is, and any other is encoded into `scratch`, which the save of the
        /// ingredient lends to each memo in turn so that it is not grown from nothing for each.
        pub(crate) fn encode<'bytes, E: serde::ser::Error>(
            &'bytes self,
            scratch: &'bytes mut Vec<u8>,
        ) -> Result<EncodedMemo<'bytes, 'memo, C::DbView>, E> {
            struct SerializeValue<'me, 't, C: Configuration>(
                &'me C::Output,
                &'me crate::rows::RowWriter<'t>,
            );

            impl<C> serde::Serialize for SerializeValue<'_, '_, C>
            where
                C: Configuration,
            {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    C::serialize(self.0, self.1, serializer)
                }
            }

            let MappedMemo {
                memo,
                verified_at,
                revisions,
                errors,
                spill,
                rows,
            } = self;

            let encoded = memo
                .try_encoded(spill)
                .map_err(|source| crate::save::spill_error(*errors, source))?;
            let value = match (encoded, memo.valued()) {
                _ if !C::PERSIST => std::borrow::Cow::Borrowed(&[][..]),
                (Some(encoded), _) => encoded,
                (None, Some(value)) => {
                    scratch.clear();
                    // A value may name rows where the save of an ingredient gave a table, and is written in full where it did not.
                    let writer = crate::rows::RowWriter::new(rows.map(|table| &**table));
                    serde::Serialize::serialize(
                        &SerializeValue::<C>(value, &writer),
                        &mut rmp_serde::Serializer::new(&mut *scratch),
                    )
                    .map_err(|source| {
                        crate::save::encode_error(
                            *errors,
                            crate::SaveErrorKind::Memo {
                                query: C::DEBUG_NAME,
                            },
                            source,
                        )
                    })?;
                    std::borrow::Cow::Borrowed(&scratch[..])
                }
                (None, None) => {
                    return Err(E::custom(
                        "the memo saves nothing (`Memo::should_serialize` is `false`)",
                    ));
                }
            };
            Ok(EncodedMemo {
                value,
                verified_at: *verified_at,
                revisions,
            })
        }
    }

    impl<Db: crate::Database> serde::Serialize for EncodedMemo<'_, '_, Db> {
        fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
        where
            S: serde::Serializer,
        {
            struct AsBytes<'a>(&'a [u8]);

            impl serde::Serialize for AsBytes<'_> {
                fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
                where
                    S: serde::Serializer,
                {
                    serializer.serialize_bytes(self.0)
                }
            }

            let mut s = serializer.serialize_struct("Memo", 3)?;
            s.serialize_field("value", &AsBytes(&self.value))?;
            s.serialize_field("verified_at", &self.verified_at)?;
            s.serialize_field("revisions", &self.revisions)?;
            s.end()
        }
    }

    /// A memo as it is saved, read with the revision that a memo saved as current is current as of: the one of the state it is
    /// restored from, or the first where it is read after the restore (a kept result, which is decoded when it is looked at).
    ///
    /// It is also given the table of sets that the ingredient of the memo installed, which the dependencies of a memo that shares its sets refer to.
    pub(in crate::function) struct SavedMemo<C: Configuration>(
        Revision,
        Option<crate::flatten::SavedSets>,
        std::marker::PhantomData<fn() -> C>,
    );

    impl<C: Configuration> SavedMemo<C> {
        pub(in crate::function) const fn new(
            current_as_of: Revision,
            sets: Option<crate::flatten::SavedSets>,
        ) -> Self {
            Self(current_as_of, sets, std::marker::PhantomData)
        }
    }

    impl<'de, C> serde::de::DeserializeSeed<'de> for SavedMemo<C>
    where
        C: Configuration,
    {
        type Value = crate::restore::Restored<super::DetachedMemo<C>>;

        fn deserialize<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            let (current, table) = (self.0, self.1);
            #[derive(Deserialize)]
            #[serde(rename = "Memo", bound = "")]
            pub struct DeserializeMemo<Db: Database> {
                value: EncodedValue,
                verified_at: usize,
                revisions: crate::zalsa_local::persistence::SavedRevisions<Db>,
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

            let memo = DeserializeMemo::<C::DbView>::deserialize(deserializer)?;

            // The value stays as the bytes it was saved as until a query reads the memo.
            // A memo is current as of when it was last shown to be, and what has been written since is newer: the revision of the save for one current then.
            let saved_as_current = memo.verified_at == 0;
            let out_of_date = memo.verified_at == OUT_OF_DATE;
            let verified_at = if saved_as_current {
                current
            } else if out_of_date {
                Revision::start()
            } else {
                Revision::from(memo.verified_at)
            };
            let revisions = match memo.revisions.resolve(table) {
                Ok(revisions) => revisions,
                Err(refusal) => return Ok(Err(refusal)),
            };
            let mut restored = super::DetachedMemo::<C>::restored(verified_at, revisions);
            restored.revisions.set_out_of_date(out_of_date);
            if !C::PERSIST {
                return Ok(Ok(restored));
            }
            restored.residence = super::Residence::Spilled(Box::new(super::Spilled {
                from_state: true,
                saved_as_current,
                at: super::SpilledAt::Held(memo.value.0.into_boxed_slice()),
                restored: std::sync::OnceLock::new(),
            }));
            Ok(Ok(restored))
        }
    }
}

#[cfg(all(test, feature = "macros", not(shuttle)))]
mod publication_tests {
    use super::*;
    use crate::Database;
    use crate::zalsa::ZalsaDatabase;

    #[salsa::input]
    struct Key {}

    #[salsa::tracked(returns(ref))]
    fn payload<'db, 'b>(
        _query: &mut crate::Query<'db, 'b, '_, impl Needs>,
        _key: crate::Branded<'db, 'b, Key>,
    ) -> Result<String, salsa::Stopped> {
        Ok("original".to_owned())
    }

    trait Needs: Database + crate::Has<Key> + crate::Has<payload> {}

    #[salsa::db(jars(Key, payload))]
    #[derive(Clone)]
    struct TestDb {
        storage: crate::Storage<Self>,
    }

    impl TestDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }

    impl Database for TestDb {}

    impl Needs for TestDb {}

    /// Deals one slot of the memo pool of `ingredient` from the lane of the thread that `lanes` is the state of, and says how many it holds.
    fn deal_one<C: crate::function::Inputs>(
        ingredient: &crate::function::IngredientImpl<C>,
        lanes: &mut crate::zalsa_local::IngredientLanes<C::DbView>,
    ) -> usize {
        let lane = C::lane_mut(lanes);
        drop(lane.grant(ingredient.column.pool()).ok().unwrap());
        lane.held()
    }

    /// What a thread was dealt of the memo pool of a query is given back with the jars that it was dealt it from, so that a thread that is
    /// done takes no slots with it.
    #[test]
    fn the_lane_of_a_thread_is_given_back_through_the_jars() {
        let (db, _outside) = TestDb::open();
        let zalsa = db.zalsa();
        let ingredient = payload::fn_ingredient_(&db, zalsa);
        let mut lanes = crate::zalsa_local::IngredientLanes::<TestDb>::default();
        assert!(deal_one(ingredient.ingredient(), &mut lanes) > 0);
        crate::storage_layout::Jars::release_lanes(zalsa.jars(), &mut lanes);
        assert_eq!(deal_one(ingredient.ingredient(), &mut lanes), 15);
    }

    #[test]
    fn publication_retires_displaced_allocations_on_unwinding_and_normal_drop() {
        let (db, mut outside) = TestDb::open();
        let key = outside
            .session(&db, |session| {
                let made = Key::new_in(session).key();
                session.detach(made)
            })
            .unwrap();
        outside
            .session(&db, |session| {
                payload::in_session(session, session.attach(key).unwrap()).unwrap();
            })
            .unwrap();
        let zalsa = db.zalsa();
        let ingredient = payload::fn_ingredient_(&db, zalsa);
        // Borrowed of the storage, as no session can lend it: it is what a replacement must leave in place.
        let original = ingredient
            .get_memo_from_table_for(zalsa, key.tag())
            .and_then(|memo| memo.value(zalsa))
            .unwrap();
        let memo = Box::new(zalsa.store.pools.publishing_once(|publishing| {
            Valued::new(
                "replacement".to_owned(),
                zalsa.current_revision(),
                crate::zalsa_local::Building::empty(),
                publishing,
            )
            .unwrap()
            .into()
        }));
        let slot = TypedSlot::of_live(ingredient, key.tag());
        let (replacement, retired) = ingredient
            .insert_memo_into_table_for(
                key.id(),
                memo,
                &slot,
                MayPublish::for_test(),
                &mut Default::default(),
            )
            .ok()
            .unwrap();
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _retired = retired;
            panic!("interrupted before choosing a retention path");
        }));
        assert!(failure.is_err());
        assert_eq!(original, "original");
        assert_eq!(
            replacement.memo().value(zalsa).unwrap(),
            &"replacement".to_owned()
        );
        let memo = Box::new(zalsa.store.pools.publishing_once(|publishing| {
            Valued::new(
                "latest".to_owned(),
                zalsa.current_revision(),
                crate::zalsa_local::Building::empty(),
                publishing,
            )
            .unwrap()
            .into()
        }));
        let (latest, retired) = ingredient
            .insert_memo_into_table_for(
                key.id(),
                memo,
                &slot,
                MayPublish::for_test(),
                &mut Default::default(),
            )
            .ok()
            .unwrap();
        drop(retired);
        assert_eq!(original, "original");
        assert_eq!(
            replacement.memo().value(zalsa).unwrap(),
            &"replacement".to_owned()
        );
        assert_eq!(latest.memo().value(zalsa).unwrap(), &"latest".to_owned());
    }
}

#[cfg(all(not(shuttle), target_pointer_width = "64"))]
mod _memory_usage {

    use crate::ingredient::Location;
    use crate::plumbing::{self, SalsaStructInDb};
    use crate::table::column::SlotGuard;
    use crate::zalsa::Zalsa;
    use crate::{Database, Id};

    use std::any::TypeId;
    use std::num::NonZeroUsize;

    // Required by `MemoRef::header`.
    const _: () = assert!(std::mem::offset_of!(super::Memo<DummyConfiguration>, header) == 0);
    const _: () = assert!(
        std::mem::offset_of!(super::Memo<DummyConfiguration>, residence)
            == std::mem::size_of::<
                super::MemoHeader<<DummyConfiguration as super::Configuration>::DbView>,
            >()
    );

    // Memos are stored a lot, make sure their size doesn't randomly increase.
    const _: [(); std::mem::size_of::<
        super::MemoHeader<<DummyConfiguration as super::Configuration>::DbView>,
    >()] = [(); std::mem::size_of::<[usize; 4]>()];
    // With persistence, a word more: where a value held as bytes is (a null pointer when none is).
    #[cfg(feature = "persistence")]
    const _: [(); std::mem::size_of::<super::Memo<DummyConfiguration>>()] =
        [(); std::mem::size_of::<[usize; 6]>()];
    #[cfg(not(feature = "persistence"))]
    const _: [(); std::mem::size_of::<super::Memo<DummyConfiguration>>()] =
        [(); std::mem::size_of::<[usize; 5]>()];
    const _: [(); std::mem::size_of::<
        super::MemoRef<'static, <DummyConfiguration as super::Configuration>::DbView>,
    >()] = [(); std::mem::size_of::<[usize; 2]>()];

    struct DummyStruct;

    impl SalsaStructInDb for DummyStruct {
        type Shape = crate::table::column::Many;
        const LEAF_TYPE_IDS: &'static [TypeId] = &[];

        type Deps = ();

        type Fate = crate::salsa_struct::Immortal;
    }

    impl<Db: Database> crate::salsa_struct::InDb<Db> for DummyStruct {
        fn indices() -> crate::memo_ingredient_indices::IngredientIndices {
            crate::memo_ingredient_indices::IngredientIndices::empty()
        }

        fn guard(_: &Zalsa<Db>, _: Id<Self::Shape>) -> SlotGuard<'_, Self::Shape> {
            unimplemented!()
        }

        fn guard_if_of(_: &Zalsa<Db>, _: Id) -> Option<SlotGuard<'_, Self::Shape>> {
            unimplemented!()
        }

        fn try_guard(
            _: &Zalsa<Db>,
            _: Id<Self::Shape>,
        ) -> Result<SlotGuard<'_, Self::Shape>, crate::Gone> {
            unimplemented!()
        }
    }

    struct DummyConfiguration;

    impl super::Configuration for DummyConfiguration {
        const DEBUG_NAME: &'static str = "";
        const LOCATION: Location = Location { file: "", line: 0 };
        const PERSIST: bool = false;
        type Cycle = crate::function::NoRecovery;
        type Role = crate::session::Member;

        type DbView = crate::DatabaseImpl<crate::storage_layout::Empty>;
        type SalsaStruct<'db> = DummyStruct;
        type StructShape = crate::table::column::Many;
        type Input<'db> = ();
        type Output = NonZeroUsize;
        type Eviction = crate::function::eviction::NoopEviction;

        fn values_equal(_: &Self::Output, _: &Self::Output) -> bool {
            unimplemented!()
        }

        fn execute<'db>(
            _: crate::function::Run<'db, '_, Self>,
        ) -> Result<Self::Output, crate::Stopped> {
            unimplemented!()
        }

        fn serialize<S>(
            _: &Self::Output,
            _: &plumbing::RowWriter<'_>,
            _: S,
        ) -> Result<S::Ok, S::Error>
        where
            S: plumbing::serde::Serializer,
        {
            unimplemented!()
        }

        fn held<H: plumbing::Holds>(_: &Self::Output, _: &mut H) {}

        fn deserialize<'de, D>(_: &plumbing::RowReader<'_>, _: D) -> Result<Self::Output, D::Error>
        where
            D: plumbing::serde::Deserializer<'de>,
        {
            unimplemented!()
        }
    }
}

#[cfg(all(test, feature = "persistence", not(shuttle)))]
mod validity_tests {
    use super::*;

    #[test]
    fn an_invalidated_memo_cannot_be_verified_by_a_revision_stamp() {
        let revision = Revision::start().next();
        let pools =
            crate::reading::Pools::<crate::DatabaseImpl<crate::storage_layout::Empty>>::default();
        let header = pools
            .publishing_once(|publishing| {
                MemoHeader::new(revision, crate::zalsa_local::Building::empty(), publishing)
            })
            .unwrap();
        assert!(header.is_verified_at(revision));
        header.invalidate();
        assert!(!header.is_verified_at(revision));
        // Bulk marking or a stale saved stamp is not permission to clear explicit invalidation.
        header.verified_at.0.store(revision);
        assert!(!header.is_verified_at(revision));
        let pools = crate::reading::Pools::default();
        assert!(
            header.can_evict_value(pools.reading()),
            "invalidation is separate from eviction eligibility"
        );
    }
}

#[cfg(feature = "persistence")]
impl<C: Configuration> super::delete::Headed for Memo<C> {
    fn header(&self) -> &MemoHeader<C::DbView> {
        &self.header
    }
}

/// The memo of a head that a read of it may be given: the newest that the rounds of the path hold of the struct `tag`, if it was verified
/// in this revision. It is also what the read puts the initial value's iteration and previous result on.
#[inline(always)]
pub(super) fn verified_head<'r, C: super::Inputs>(
    round: &'r crate::round::Round<'r, C::DbView>,
    tag: Id<C::StructShape>,
    zalsa: &Zalsa<C::DbView>,
) -> Option<crate::round::Unsettled<'r, C>> {
    round
        .chain()
        .find_map(|round| round.newest::<C>(tag))
        .map(crate::round::Held::unsettled)
        .filter(|unsettled| unsettled.header().verified_at.load() == zalsa.current_revision())
}

/// The head's own entry in a memo that is verified, if the memo says that the head is one of its heads: the memo a read of the head is
/// given as it is, with what it names the head as. It is the one rule, and the head that starts a lap and the read that finds the head
/// running both ask it of the same round, so what a lap starts from is what the reads in it are given.
#[inline(always)]
pub(super) fn adoptable<'r, C: super::Inputs>(
    unsettled: crate::round::Unsettled<'r, C>,
    me: &crate::cycle::FunctionKey,
    zalsa: &Zalsa<C::DbView>,
) -> Option<(
    crate::round::Unsettled<'r, C>,
    crate::cycle::HeadKey<C::DbView>,
)> {
    let own = unsettled
        .header()
        .revisions
        .cycle_heads(zalsa.reading())
        .head_of(me)?;
    Some((unsettled, own))
}
