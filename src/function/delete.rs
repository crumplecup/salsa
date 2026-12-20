use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicPtr, Ordering};

#[cfg(feature = "persistence")]
use crate::Id;

/// Stores the list of memos that have been deleted so they can be freed
/// once the next revision starts. See the comment on the field
/// `deleted_entries` of [`IngredientImpl`](super::IngredientImpl) for more details.
///
/// What the queue holds is kept by [`ErasedQueue`], which does not know the type of its entries:
/// each is the allocation's pointer alone, as in upstream, so the buckets that hold them are as
/// small as upstream's. They are freed and allocated again each revision, large and late, at the
/// top of the heap, and their size decides how much of it is returned to the system and faulted in
/// again. With persistence the push that every re-executed query ends with is one shared function
/// that stays warm in the cache, whatever the number of queries.
///
/// The type is known where it is needed: what goes in is a [`SharedBox<T>`], and what comes out is
/// freed as a `Box<T>`, with the [`Expired`] proof that only the queue's exclusive borrow makes.
pub(super) struct DeletedEntries<T: 'static> {
    queue: ErasedQueue,
    /// Every entry of the queue is the allocation of a `Box<T>`, and the queue owns it: it is
    /// `Send` and `Sync` as a `Box<T>` is.
    holds: Holds<T>,
}

/// What [`DeletedEntries`] does without knowing the type of its entries.
pub(super) struct ErasedQueue {
    /// Allocations made as a `Box` of the type `type_id` is of, which only the queue's owner frees.
    memos: boxcar::Vec<AtomicPtr<()>>,
    /// The memos that a layer being recorded took out of their slots, which are retired into this queue.
    #[cfg(feature = "persistence")]
    log: Log,
}

/// The memos a layer being recorded keeps, which the queue they are retired into holds. Only [`DeletedEntries<T>`] puts one in, as the
/// type of its entries, so whatever the log holds is of the queue's type, and moving one to the queue needs no check of it.
#[cfg(feature = "persistence")]
#[derive(Default)]
struct Log {
    /// While a layer is being recorded: the memos that a query running again replaced, as they were, in the order they were replaced. They are
    /// kept and not freed, so that the state before the flip can be put back (see `Zalsa::end_memo_layer`).
    recorded: std::sync::Mutex<Option<Vec<(Id, OwnedMemo)>>>,
    /// While a layer is being recorded: the memos that made tracked structs and were replaced. What they made cannot be put back by putting
    /// them back, so they are not kept: they are made out of date at each swap, and run again against the state that is swapped in.
    stale: std::sync::Mutex<Vec<(Id, OwnedMemo)>>,
}

/// A memo that came out of the log of a queue, whose type is the queue's. It is given to nothing but that queue, or reclaimed as the memo
/// it is.
#[cfg(feature = "persistence")]
pub(super) struct Logged(OwnedMemo);

#[cfg(feature = "persistence")]
impl Logged {
    pub(super) fn header(&self) -> &super::memo::MemoHeader {
        self.0.header()
    }

    /// See [`OwnedMemo::try_reclaim_exclusive`].
    pub(super) fn try_reclaim_exclusive(
        self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> Result<Box<dyn crate::table::memo::Memo>, Self> {
        self.0.try_reclaim_exclusive(access).map_err(Self)
    }

    pub(super) fn release_exclusive(self, access: &crate::zalsa::MemoReclamation<'_>) {
        self.0.release_exclusive(access);
    }
}

#[cfg(feature = "persistence")]
impl ErasedQueue {
    fn log<R>(
        &self,
        of: impl FnOnce(&mut Option<Vec<(Id, OwnedMemo)>>, &mut Vec<(Id, OwnedMemo)>) -> R,
    ) -> R {
        let mut recorded = self
            .log
            .recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stale = self
            .log
            .stale
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        of(&mut recorded, &mut stale)
    }

    /// Starts keeping the memos that are replaced.
    pub(super) fn start_recording(&self) {
        self.log(|recorded, _| {
            recorded.get_or_insert_with(Vec::new);
        });
    }

    /// Stops keeping them, and frees what was kept, through `release`.
    pub(super) fn stop_recording(&self, release: impl FnMut(Logged)) {
        let kept = self.log(|recorded, _| recorded.take());
        kept.into_iter()
            .flatten()
            .map(|(_, memo)| Logged(memo))
            .for_each(release);
    }

    /// The log of the memos that were replaced.
    pub(super) fn take_recorded(&self) -> Vec<(Id, Logged)> {
        let kept = self.log(|recorded, _| recorded.take());
        kept.into_iter()
            .flatten()
            .map(|(id, memo)| (id, Logged(memo)))
            .collect()
    }

    /// The memos that made structs and were replaced.
    pub(super) fn take_recorded_stale(&self) -> Vec<(Id, Logged)> {
        let kept = self.log(|_, stale| std::mem::take(stale));
        kept.into_iter()
            .map(|(id, memo)| (id, Logged(memo)))
            .collect()
    }

    /// The keys of everything the log holds.
    pub(super) fn recorded_ids(&self) -> Vec<Id> {
        self.log(|recorded, stale| {
            recorded
                .iter()
                .flatten()
                .chain(stale.iter())
                .map(|(id, _)| *id)
                .collect()
        })
    }

    /// Says every handle the log's memos hold.
    pub(super) fn trace_recorded(&self, tracer: &mut dyn crate::Tracer) {
        self.log(|recorded, stale| {
            for (_, memo) in recorded.iter().flatten().chain(stale.iter()) {
                memo.trace_handles(tracer);
            }
        });
    }

    /// Retires what is recorded, which is freed when the queue is cleared.
    pub(super) fn retire_recorded(&mut self) {
        let recorded = self
            .log
            .recorded
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .unwrap_or_default();
        let stale = std::mem::take(
            self.log
                .stale
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for (_, memo) in recorded.into_iter().chain(stale) {
            self.push_ptr(memo.into_raw().cast());
        }
    }

    /// Retires a memo that came out of the log, which is freed when the queue is cleared.
    pub(super) fn retire_logged(&self, memo: Logged) {
        self.push_ptr(memo.0.into_raw().cast());
    }
}

/// Proof that what a queue holds are allocations of `Box<T>`.
///
/// The queue is made with it (`DeletedEntries::default`) and is the only one to hold it, and what
/// is put in the queue is a [`SharedBox<T>`] or an owner that its ingredient gave with the queue of
/// the same `T` (`memo::Retention`) or that came out of the queue's own log, so what comes out is
/// of `T` by having been let in: nothing is asked of an entry as it is freed.
struct Holds<T>(PhantomData<Box<T>>);

/// An allocation of a queue that is to be freed: what a `Box<T>` made, that nothing else owns.
struct Retiring<T>(NonNull<T>);

impl<T> Retiring<T> {
    /// An entry of the queue that `holds` says is of `T`.
    fn of_entry(entry: NonNull<()>, _holds: &Holds<T>) -> Self {
        Self(entry.cast())
    }
}

/// Proof that the aliases of what a queue holds have expired.
///
/// A queue belongs to an ingredient of the storage that published its allocations, and their
/// readers borrow that storage, so an exclusive borrow of the queue, or its drop, is the end of
/// them. The only way to have the proof is to have that borrow: this has no other constructor.
struct Expired(());

impl Expired {
    fn of<T: 'static>(_queue: &mut DeletedEntries<T>) -> Self {
        Self(())
    }

    /// The allocation as the `Box` it was made as. This is the one place an allocation of a queue
    /// or an owner is made a `Box` again.
    fn reclaim<T>(&self, allocation: Retiring<T>) -> Box<T> {
        // SAFETY: `Retiring` is the allocation of a `Box<T>`, handed over by its only owner, and
        // `self` is the proof that no alias of it is alive.
        unsafe { Box::from_raw(allocation.0.as_ptr()) }
    }

    /// Frees an allocation.
    fn free<T>(&self, allocation: Retiring<T>) {
        drop(self.reclaim(allocation));
    }
}

/// When a memo was published: in which storage, and in which revision. Nothing if it never was.
#[cfg(feature = "persistence")]
type Published = Option<(
    crate::nonce::Nonce<crate::zalsa::StorageNonce>,
    crate::Revision,
)>;

/// What each way an allocation can be known to have no aliases says, as the proof.
#[cfg(feature = "persistence")]
impl Expired {
    /// A published allocation has none after an exclusive revision boundary in its storage.
    fn by_revision(published: Published, zalsa: &crate::zalsa::Zalsa) -> Option<Self> {
        published
            .is_none_or(|(storage, revision)| {
                storage == zalsa.nonce() && revision < zalsa.current_revision()
            })
            .then_some(Self(()))
    }

    /// Exclusive access to the storage that published an allocation excludes its readers, those
    /// borrowed from the access itself included.
    fn by_exclusive_access(
        published: Published,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> Option<Self> {
        published
            .is_none_or(|(storage, _)| storage == access.storage().nonce())
            .then_some(Self(()))
    }

    /// An allocation that was never published has no aliases.
    fn by_never_published(published: Published) -> Option<Self> {
        published.is_none().then_some(Self(()))
    }
}

/// The allocation of an [`OwnedMemo`] that has forgotten its type. Only the owner makes one, and only to give it to a function of its own
/// [`OwnedVTable`], which is the one made for the type that was forgotten: the constructors of the owner are the only place that pairs a
/// vtable with an allocation, so a function of the vtable is never given another type's allocation.
#[cfg(feature = "persistence")]
struct ErasedRetiring {
    allocation: NonNull<()>,
}

#[cfg(feature = "persistence")]
impl ErasedRetiring {
    /// The allocation as the `T` that the vtable this is given to was made for.
    fn of_own_vtable<T: 'static>(self) -> Retiring<T> {
        Retiring(self.allocation.cast())
    }
}

impl<T: 'static> Default for DeletedEntries<T> {
    fn default() -> Self {
        Self {
            queue: ErasedQueue {
                memos: Default::default(),
                #[cfg(feature = "persistence")]
                log: Log::default(),
            },
            holds: Holds(PhantomData),
        }
    }
}

impl<T: Send + Sync + 'static> DeletedEntries<T> {
    /// Transfer an owned memo to the queue without reconstructing its pointer.
    #[inline]
    pub(super) fn push_owned(&self, memo: SharedBox<T>) {
        self.queue.push_ptr(memo.into_raw().cast());
    }

    /// Keeps `memo`, which a run of `id` replaced, in the log of the layer being recorded: as it was, or among those to run again if it made
    /// structs. When no layer is recorded, it is retired.
    #[cfg(feature = "persistence")]
    pub(super) fn record_or_retire(&self, id: Id, memo: SharedBox<T>, makes_structs: bool)
    where
        T: Headed + crate::table::memo::Memo,
    {
        let memo = self.queue.log(|recorded, stale| {
            let Some(log) = recorded.as_mut() else {
                return Some(memo);
            };
            let memo = memo.erase();
            if makes_structs {
                stale.push((id, memo));
            } else {
                log.push((id, memo));
            }
            None
        });
        if let Some(memo) = memo {
            self.push_owned(memo);
        }
    }

    /// The queue without the type of its entries, for what does not know it.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(super) fn erased(&self) -> &ErasedQueue {
        &self.queue
    }

    /// [`Self::erased`], through the exclusive borrow of the queue.
    #[cfg(feature = "persistence")]
    pub(super) fn erased_mut(&mut self) -> &mut ErasedQueue {
        &mut self.queue
    }

    /// Free all deleted memos, keeping the list available for reuse.
    ///
    /// The queue belongs to an ingredient of the storage that published its allocations, so
    /// a mutable borrow excludes their readers, which borrow that storage.
    pub(super) fn clear(&mut self) -> usize {
        self.free_all()
    }

    /// Deduplication must retire displaced allocations just like publication.
    #[cfg(feature = "persistence")]
    pub(super) fn retire_matching_variants(
        &self,
        variants: &mut Vec<crate::variants::Kept<SharedBox<T>>>,
        read: &crate::variants::Read,
    ) {
        for index in (0..variants.len()).rev() {
            if variants[index]
                .held
                .as_ref()
                .is_some_and(|(held, _)| held == read)
            {
                let mut replaced = variants.swap_remove(index);
                if let Some((read, memo)) = replaced.held.take() {
                    self.push_owned(memo);
                    drop(read);
                }
            }
        }
    }
}

impl<T: 'static> DeletedEntries<T> {
    fn free_all(&mut self) -> usize {
        let count = self.queue.memos.count();
        // Every revision clears every function's queue and most are empty: iterating one would scan all
        // of its bucket slots to find nothing.
        if count == 0 {
            return 0;
        }
        let expired = Expired::of(self);
        let guard = ForgetOnDrop(&mut self.queue.memos);
        for (_, entry) in guard.0.iter() {
            // Each entry is read once, and the guard forgets them all after, or on unwinding.
            if let Some(entry) = NonNull::new(entry.load(Ordering::Relaxed)) {
                expired.free(Retiring::of_entry(entry, &self.holds));
            }
        }
        drop(guard);
        count
    }
}

impl<T: 'static> Drop for DeletedEntries<T> {
    fn drop(&mut self) {
        self.free_all();
    }
}

/// Forgets the entries of a queue when dropped. Entries own nothing by themselves, so forgetting them
/// frees nothing: after a panic while freeing, the entries not yet freed leak, and none is freed twice.
struct ForgetOnDrop<'a>(&'a mut boxcar::Vec<AtomicPtr<()>>);

impl Drop for ForgetOnDrop<'_> {
    fn drop(&mut self) {
        // Clearing in place keeps the queue's buckets for the next revision's retirements.
        self.0.clear();
    }
}

impl ErasedQueue {
    /// The one copy of the push, whatever is retired.
    #[cfg_attr(feature = "persistence", inline(never))]
    #[cfg_attr(not(feature = "persistence"), inline)]
    fn push_ptr(&self, memo: NonNull<()>) {
        self.memos.push(AtomicPtr::new(memo.as_ptr()));
    }

    /// Transfer an owner that no longer knows its type to the queue. What gives one is given the queue by its own ingredient with the
    /// memo (see `memo::Retention`), so the owner is of the type of the queue.
    #[cfg(feature = "persistence")]
    #[inline]
    pub(super) fn push_erased(&self, memo: OwnedMemo) {
        self.push_ptr(memo.into_raw().cast());
    }
}

/// The pointer of an allocation made as a `Box<T>`, held as a `Box<T>` holds it for what may be sent and
/// shared.
struct Owned<T>(NonNull<T>);

// SAFETY: This owner has the same thread transfer requirements as `Box<T>`.
unsafe impl<T: Send> Send for Owned<T> {}
// SAFETY: Shared access exposes only `&T`, as with `Box<T>`.
unsafe impl<T: Sync> Sync for Owned<T> {}

impl<T> Owned<T> {
    #[inline(always)]
    fn new(pointer: NonNull<T>) -> Self {
        Self(pointer)
    }

    #[inline(always)]
    fn get(&self) -> NonNull<T> {
        self.0
    }
}

/// What an [`OwnedMemo`] holds a pointer to, whatever its type is: nothing is read as it.
#[cfg(feature = "persistence")]
struct Erased;

/// Owns an allocation while allowing aliases created by memo publication.
///
/// Unlike `Box`, moving this owner does not assert exclusive access to the
/// allocation. A published allocation is freed only with proof that its aliases
/// have expired: an exclusive capability, a revision boundary, or exclusive access
/// to its storage's deletion queue. Dropping the owner without such proof leaks it.
pub(super) struct SharedBox<T> {
    value: Owned<T>,
    /// A shared publication can have aliases throughout its retirement revision. Without
    /// persistence every owner is of a published allocation, and nothing asks when it was published.
    #[cfg(feature = "persistence")]
    publication: Option<(
        crate::nonce::Nonce<crate::zalsa::StorageNonce>,
        crate::Revision,
    )>,
}

impl<T> SharedBox<T> {
    #[cfg(feature = "persistence")]
    pub(super) fn from_box(value: Box<T>) -> Self {
        Self {
            value: Owned::new(NonNull::from(Box::leak(value))),
            publication: None,
        }
    }

    /// Take ownership of an allocation displaced from one of `zalsa`'s memo slots. Its
    /// published aliases borrow `zalsa` and cannot survive its next exclusive revision change.
    #[cfg(any(
        not(feature = "persistence"),
        all(
            test,
            feature = "macros",
            feature = "inventory",
            not(feature = "shuttle")
        )
    ))]
    pub(super) fn displaced(
        value: crate::table::memo::Displaced<T>,
        zalsa: &crate::zalsa::Zalsa,
    ) -> Self {
        #[cfg(not(feature = "persistence"))]
        let _ = zalsa;
        Self {
            value: Owned::new(value.into_raw()),
            #[cfg(feature = "persistence")]
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        }
    }

    /// A fresh allocation as if published in `zalsa`, so tests can hold aliases to it. A published
    /// owner is only ever less able to free than one that is not.
    #[cfg(all(test, not(feature = "shuttle")))]
    pub(super) fn published(value: Box<T>, zalsa: &crate::zalsa::Zalsa) -> Self {
        #[cfg(not(feature = "persistence"))]
        let _ = zalsa;
        Self {
            value: Owned::new(NonNull::from(Box::leak(value))),
            #[cfg(feature = "persistence")]
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        }
    }

    /// Where the allocation is, for a test to read it as a published reader does.
    #[cfg(all(test, not(feature = "shuttle")))]
    pub(super) fn pointer(&self) -> NonNull<T> {
        self.value.get()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn as_ref(&self) -> &T {
        // SAFETY: This owner keeps the allocation alive and exposes shared access only.
        unsafe { self.value.get().as_ref() }
    }

    /// Transfer ownership without asserting exclusive access to the allocation.
    fn into_raw(self) -> NonNull<T> {
        let value = self.value.get();
        std::mem::forget(self);
        value
    }

    /// The same ownership, with its type remembered only to be checked, so that what holds it is not
    /// compiled once for each type.
    #[cfg(feature = "persistence")]
    pub(super) fn erase(self) -> OwnedMemo
    where
        T: Headed + crate::table::memo::Memo,
    {
        let publication = self.publication;
        OwnedMemo {
            value: Owned::new(self.into_raw().cast()),
            vtable: &OwnedVTableOf::<T>::VTABLE,
            publication,
        }
    }

    /// [`Self::erase`], with the type kept in the token that says what is owned.
    #[cfg(feature = "persistence")]
    pub(super) fn erase_as(self) -> OwnedAs<T>
    where
        T: Headed + crate::table::memo::Memo,
    {
        OwnedAs(self.erase(), std::marker::PhantomData)
    }

    /// [`Self::erase`] for what has no header, which tests of ownership are made with.
    #[cfg(all(test, feature = "persistence", not(feature = "shuttle")))]
    fn erase_unheaded(self) -> OwnedMemo
    where
        T: crate::table::memo::Memo,
    {
        let publication = self.publication;
        OwnedMemo {
            value: Owned::new(self.into_raw().cast()),
            vtable: &OwnedVTableOf::<T>::UNHEADED,
            publication,
        }
    }

    /// A fresh allocation is unique. A published one becomes unique only after
    /// an exclusive revision boundary in the storage that published it.
    #[cfg(feature = "persistence")]
    pub(super) fn can_reclaim(&self, zalsa: &crate::zalsa::Zalsa) -> bool {
        Expired::by_revision(self.publication, zalsa).is_some()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn try_into_box(self, zalsa: &crate::zalsa::Zalsa) -> Result<Box<T>, Self> {
        match Expired::by_revision(self.publication, zalsa) {
            Some(expired) => Ok(expired.reclaim(Retiring(self.into_raw()))),
            None => Err(self),
        }
    }
}

/// The allocation of an [`OwnedMemo`] given up to be published: made by no one but the owner, so
/// that what is published is what the owner was.
#[cfg(feature = "persistence")]
pub(crate) struct Leaked {
    memo: NonNull<crate::table::memo::DummyMemo>,
}

#[cfg(feature = "persistence")]
impl Leaked {
    pub(crate) fn into_memo(self) -> NonNull<crate::table::memo::DummyMemo> {
        self.memo
    }
}

/// An [`OwnedMemo`] that is known to own an `M`: the type it forgot is kept in the type of the token,
/// and only an owner of an `M` is made one.
#[cfg(feature = "persistence")]
pub(super) struct OwnedAs<M>(OwnedMemo, std::marker::PhantomData<fn() -> M>);

#[cfg(feature = "persistence")]
impl<M: crate::table::memo::Memo> OwnedAs<M> {
    /// This memo, to be published in `slot`: the slot is the position registered for the type of the
    /// memo in its table, so the table is not asked what type is there.
    pub(super) fn at<'a>(self, slot: &crate::table::memo::TypedSlot<'a, M>) -> Publication<'a> {
        Publication {
            owner: self.0,
            at: slot.registered(),
        }
    }

    /// The same ownership as a [`SharedBox`] of the type it is known to be of.
    pub(super) fn into_shared(self) -> SharedBox<M>
    where
        M: Send + Sync + 'static,
    {
        let publication = self.0.publication;
        SharedBox {
            value: Owned::new(self.0.into_raw().cast()),
            publication,
        }
    }

    /// The memo that a [`Publication`] made from an owner of an `M` displaced, which is of the type registered at the position it was
    /// published at, and so an `M`. Only the function that publishes an `M` and takes back what it displaced says so.
    pub(super) fn displaced_by_publishing(displaced: OwnedMemo) -> Self {
        Self(displaced, std::marker::PhantomData)
    }
}

/// An [`OwnedMemo`] with the table and position it is published at, which are of its type: made only
/// by [`OwnedAs::at`], from a slot of that type.
#[cfg(feature = "persistence")]
pub(super) struct Publication<'a> {
    owner: OwnedMemo,
    at: crate::table::memo::Registered<'a>,
}

#[cfg(feature = "persistence")]
impl Publication<'_> {
    /// Publish the memo, and give the memo it displaced, of the same type, to the caller.
    ///
    /// The returned pointer is the one the table holds, which covers the whole allocation.
    pub(super) fn publish(
        self,
        zalsa: &crate::zalsa::Zalsa,
    ) -> (NonNull<crate::table::memo::DummyMemo>, Option<OwnedMemo>) {
        let Self { owner, at } = self;
        let vtable = owner.vtable;
        let value = owner.into_raw();
        let new = value.cast();
        // `value` is the allocation of the `Box<T>` the owner held alone, which `into_raw` released
        // without freeing: nothing but the table owns it from here on.
        let old = at.publish(crate::table::memo::Unpublished::from_leaked(Leaked {
            memo: new,
        }));
        let old = old.map(|old| OwnedMemo {
            value: Owned::new(old.cast()),
            vtable,
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        });
        (new, old)
    }
}

/// What an [`OwnedMemo`] does with the type it has forgotten. Each of these is the function of
/// the type that was erased, which can only be given an allocation of that type: it is checked.
#[cfg(feature = "persistence")]
struct OwnedVTable {
    /// Frees the allocation.
    free: fn(&Expired, ErasedRetiring),
    /// Gives the allocation as the memo it is.
    into_memo: fn(&Expired, ErasedRetiring) -> Box<dyn crate::table::memo::Memo>,
    /// The header of the memo, which every memo has and which is all that does not depend on its query's types.
    header: fn(&OwnedMemo) -> &super::memo::MemoHeader,
    /// Says every handle that the memo holds, which a type that is erased can still say: it is made where the type is known.
    trace: fn(&OwnedMemo, &mut dyn crate::Tracer),
}

/// What has the header of a memo, and says the handles that it holds.
#[cfg(feature = "persistence")]
pub(super) trait Headed {
    fn header(&self) -> &super::memo::MemoHeader;

    fn trace_handles(&self, tracer: &mut dyn crate::Tracer);
}

#[cfg(feature = "persistence")]
struct OwnedVTableOf<T>(std::marker::PhantomData<T>);

#[cfg(feature = "persistence")]
impl<T: crate::table::memo::Memo> OwnedVTableOf<T> {
    /// What an owner of something that has no header is given, for tests of the ownership.
    #[cfg(all(test, feature = "persistence", not(feature = "shuttle")))]
    const UNHEADED: OwnedVTable = OwnedVTable {
        free: |expired, allocation| expired.free(allocation.of_own_vtable::<T>()),
        into_memo: |expired, allocation| expired.reclaim(allocation.of_own_vtable::<T>()),
        header: |_| panic!("an owned value of a test has no header"),
        trace: |_, _| {},
    };
}

#[cfg(feature = "persistence")]
impl<T: Headed + crate::table::memo::Memo> OwnedVTableOf<T> {
    const VTABLE: OwnedVTable = OwnedVTable {
        free: |expired, allocation| expired.free(allocation.of_own_vtable::<T>()),
        into_memo: |expired, allocation| expired.reclaim(allocation.of_own_vtable::<T>()),
        header: |memo| memo.of_own_vtable::<T>().header(),
        trace: |memo, tracer| memo.of_own_vtable::<T>().trace_handles(tracer),
    };
}

/// A [`SharedBox`] that does not know its type, for the state of memo layers, which is then
/// compiled once and not once for each query. The ingredient that put a memo in knows its type
/// and asks for it by that, which is checked.
#[cfg(feature = "persistence")]
pub(super) struct OwnedMemo {
    value: Owned<Erased>,
    vtable: &'static OwnedVTable,
    publication: Option<(
        crate::nonce::Nonce<crate::zalsa::StorageNonce>,
        crate::Revision,
    )>,
}

#[cfg(feature = "persistence")]
impl OwnedMemo {
    /// The header of the memo, whatever the type that was erased.
    pub(super) fn header(&self) -> &super::memo::MemoHeader {
        (self.vtable.header)(self)
    }

    /// Says every handle that the memo holds, whatever the type that was erased.
    pub(super) fn trace_handles(&self, tracer: &mut dyn crate::Tracer) {
        (self.vtable.trace)(self, tracer);
    }

    /// The memo as the `T` that this owner's own vtable was made for: only the functions of that vtable call it.
    fn of_own_vtable<T: 'static>(&self) -> &T {
        // SAFETY: The vtable is the one this owner was made with, which is the vtable of the type of the allocation (the constructors
        // are the only place that pairs them), and this owner keeps the allocation alive and exposes shared access only.
        unsafe { self.value.get().cast::<T>().as_ref() }
    }

    /// Reclaim through a mutable borrow of the owning storage's exclusive guard,
    /// including allocations retired in its current revision, giving the memo as the memo it is.
    /// A foreign capability returns the owner unchanged, preserving live readers.
    pub(super) fn try_reclaim_exclusive(
        self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> Result<Box<dyn crate::table::memo::Memo>, Self> {
        let Some(expired) = Expired::by_exclusive_access(self.publication, access) else {
            return Err(self);
        };
        let into_memo = self.vtable.into_memo;
        Ok(into_memo(&expired, self.into_retiring()))
    }

    /// Free now through the owning storage's exclusive capability. A foreign owner is leaked
    /// rather than freed, preserving that storage's readers.
    pub(super) fn release_exclusive(self, access: &crate::zalsa::MemoReclamation<'_>) {
        drop(self.try_reclaim_exclusive(access));
    }

    /// The allocation, without dropping the owner.
    fn into_raw(self) -> NonNull<Erased> {
        let value = self.value.get();
        std::mem::forget(self);
        value
    }

    /// The allocation, to be freed as the type it was made as, without dropping the owner.
    fn into_retiring(self) -> ErasedRetiring {
        let retiring = ErasedRetiring {
            allocation: self.value.get().cast(),
        };
        std::mem::forget(self);
        retiring
    }
}

#[cfg(feature = "persistence")]
impl Drop for OwnedMemo {
    fn drop(&mut self) {
        // As `SharedBox`: a published allocation is freed only with proof that its aliases expired.
        let Some(expired) = Expired::by_never_published(self.publication) else {
            LEAKED_PUBLICATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(WARN, target: "salsa::leak",
                "a published memo was dropped outside retirement and is leaked"
            );
            return;
        };
        (self.vtable.free)(
            &expired,
            ErasedRetiring {
                allocation: self.value.get().cast(),
            },
        );
    }
}

impl<T> Drop for SharedBox<T> {
    fn drop(&mut self) {
        // Without persistence every owner is of a published allocation.
        #[cfg(feature = "persistence")]
        if let Some(expired) = Expired::by_never_published(self.publication) {
            expired.free(Retiring(self.value.get()));
            return;
        }
        // Without proof that its aliases expired, freeing could invalidate a live reader.
        LEAKED_PUBLICATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        crate::tracing::diag!(WARN, target: "salsa::leak",
            "a published memo was dropped outside retirement and is leaked"
        );
    }
}

/// Published allocations dropped without proof that their readers expired, which are leaked.
pub(crate) static LEAKED_PUBLICATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// Keep an incoming published allocation alive if validation or a codec unwinds
/// before another retention path accepts ownership.
pub(super) struct RetireOnDrop<'a, T: Send + Sync + 'static> {
    queue: &'a DeletedEntries<T>,
    memo: Option<SharedBox<T>>,
}

impl<'a, T: Send + Sync + 'static> RetireOnDrop<'a, T> {
    pub(super) fn new(queue: &'a DeletedEntries<T>, memo: SharedBox<T>) -> Self {
        Self {
            queue,
            memo: Some(memo),
        }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn as_ref(&self) -> &T {
        self.memo
            .as_ref()
            .expect("memo ownership is transferred once")
            .as_ref()
    }

    pub(super) fn into_inner(mut self) -> SharedBox<T> {
        self.memo
            .take()
            .expect("memo ownership is transferred once")
    }
}

impl<T: Send + Sync + 'static> Drop for RetireOnDrop<'_, T> {
    fn drop(&mut self) {
        if let Some(memo) = self.memo.take() {
            self.queue.push_owned(memo);
        }
    }
}

/// [`RetireOnDrop`] for an owner that does not know its type.
#[cfg(feature = "persistence")]
pub(super) struct RetireErasedOnDrop<'a> {
    queue: &'a ErasedQueue,
    memo: Option<OwnedMemo>,
}

#[cfg(feature = "persistence")]
impl<'a> RetireErasedOnDrop<'a> {
    pub(super) fn new(queue: &'a ErasedQueue, memo: OwnedMemo) -> Self {
        Self {
            queue,
            memo: Some(memo),
        }
    }

    pub(super) fn header(&self) -> &super::memo::MemoHeader {
        self.memo
            .as_ref()
            .expect("memo ownership is transferred once")
            .header()
    }

    pub(super) fn into_inner(mut self) -> OwnedMemo {
        self.memo
            .take()
            .expect("memo ownership is transferred once")
    }
}

#[cfg(feature = "persistence")]
impl Drop for RetireErasedOnDrop<'_> {
    fn drop(&mut self) {
        if let Some(memo) = self.memo.take() {
            self.queue.push_erased(memo);
        }
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountDrop(Arc<AtomicUsize>);

    impl crate::table::memo::Memo for CountDrop {
        fn has_value(&self) -> bool {
            false
        }

        fn remove_outputs(&self, _: &crate::zalsa::Zalsa, _: crate::DatabaseKeyIndex) {}

        #[cfg(feature = "salsa_unstable")]
        fn memory_usage(&self) -> crate::database::MemoInfo {
            unimplemented!("a memo of a test")
        }
    }

    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn exclusive_reclamation_checks_storage_and_accepts_current_revision() {
        let mut zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let mut foreign = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The reader expires before borrowing the owning storage exclusively.
        let reader = unsafe { pointer.as_ref() };
        let owner = {
            let mut memos = foreign.exclusive_memos();
            let Err(owner) = owner
                .erase_unheaded()
                .try_reclaim_exclusive(&memos.reclamation())
            else {
                panic!("foreign storage cannot reclaim this allocation");
            };
            owner
        };
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        let revision = zalsa.current_revision();
        {
            let mut memos = zalsa.exclusive_memos();
            let boxed = owner
                .try_reclaim_exclusive(&memos.reclamation())
                .ok()
                .expect("exclusive access excludes current-revision readers");
            assert_eq!(drops.load(Ordering::SeqCst), 0);
            drop(boxed);
        }
        assert_eq!(zalsa.current_revision(), revision);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn owned_transfers_defer_destruction_and_drop_exactly_once() {
        let drops = Arc::new(AtomicUsize::new(0));
        let mut queue = DeletedEntries::default();
        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone())));
        let guard = RetireOnDrop::new(&queue, owner);
        queue.push_owned(guard.into_inner());
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        assert_eq!(queue.clear(), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(queue.clear(), 0);
        drop(queue);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unwinding_retires_published_allocations_without_invalidating_readers() {
        let zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The allocation remains in the queue until after this reader's last use.
        let reader = unsafe { pointer.as_ref() };
        let mut queue = DeletedEntries::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = RetireOnDrop::new(&queue, owner);
            panic!("a codec or dependency validation panicked");
        }));
        assert!(result.is_err());
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        assert_eq!(queue.clear(), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn replacing_duplicate_variants_preserves_readers_until_exclusive_cleanup() {
        let zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The reader's last use precedes exclusive queue cleanup.
        let reader = unsafe { pointer.as_ref() };
        let mut variants = vec![crate::variants::Kept {
            held: Some((crate::variants::Read::default(), owner)),
            saved: None,
            idle_since: None,
            used: true,
        }];
        let mut queue = DeletedEntries::default();
        queue.retire_matching_variants(&mut variants, &crate::variants::Read::default());
        assert!(variants.is_empty());
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        assert_eq!(queue.clear(), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_a_published_owner_outside_retirement_leaks_instead_of_freeing() {
        let zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The leaked allocation stays valid, so this reader outlives its owner.
        let reader = unsafe { pointer.as_ref() };
        let leaked = LEAKED_PUBLICATIONS.load(Ordering::Relaxed);
        drop(owner);
        assert!(LEAKED_PUBLICATIONS.load(Ordering::Relaxed) > leaked);
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        // SAFETY: The owner leaked its allocation and the reader's last use is above.
        drop(unsafe { Box::from_raw(pointer.as_ptr()) });
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_a_queue_frees_its_retired_allocations() {
        let zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let queue = DeletedEntries::default();
        queue.push_owned(owner);
        drop(queue);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// A fresh allocation has no aliases, so dropping its owner frees it: the one drop that does.
    #[cfg(feature = "persistence")]
    #[test]
    fn dropping_an_unpublished_owner_frees_its_allocation() {
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone())));
        assert_eq!(owner.as_ref().0.load(Ordering::SeqCst), 0);
        drop(owner);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// The same for an owner that has forgotten its type: its vtable frees the allocation.
    #[cfg(feature = "persistence")]
    #[test]
    fn dropping_an_unpublished_erased_owner_frees_its_allocation() {
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone()))).erase_unheaded();
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(owner);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// An owner that has forgotten its type and is given back as the type it is known to be of is the same allocation, which it frees once.
    #[cfg(feature = "persistence")]
    #[test]
    fn an_erased_owner_given_back_as_its_type_is_the_allocation_it_was() {
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone()))).erase_unheaded();
        let typed = OwnedAs::<CountDrop>(owner, PhantomData).into_shared();
        assert_eq!(typed.as_ref().0.load(Ordering::SeqCst), 0);
        assert_eq!(drops.load(Ordering::SeqCst), 0);
        drop(typed);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn published_allocations_require_a_revision_boundary_in_their_own_storage() {
        let mut zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let mut foreign = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let owner = SharedBox::published(Box::new(String::from("still borrowed")), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: This reader's last use precedes the owning storage's revision change.
        let reader = unsafe { pointer.as_ref() };
        let owner = owner.try_into_box(&zalsa).expect_err("same revision");
        assert_eq!(reader, "still borrowed");
        foreign.new_revision();
        let owner = owner.try_into_box(&foreign).expect_err("foreign storage");
        zalsa.new_revision();
        let value = owner.try_into_box(&zalsa).ok().expect("readers expired");
        assert_eq!(*value, "still borrowed");
        let fresh = SharedBox::from_box(value);
        assert_eq!(
            *fresh.try_into_box(&foreign).ok().expect("unpublished"),
            "still borrowed"
        );
    }

    /// The typed queue of the build without persistence holds the owner that everything else
    /// holds, and what it was sent and shared with is that owner's.
    #[cfg(not(feature = "persistence"))]
    #[test]
    fn a_typed_queue_frees_what_it_holds_once_and_is_sent_as_its_memos_are() {
        fn send_and_sync<T: Send + Sync>() {}
        send_and_sync::<DeletedEntries<CountDrop>>();

        let zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let drops = Arc::new(AtomicUsize::new(0));
        let push = |queue: &DeletedEntries<CountDrop>| {
            queue.push_owned(SharedBox::published(
                Box::new(CountDrop(drops.clone())),
                &zalsa,
            ));
        };

        let mut queue = DeletedEntries::<CountDrop>::default();
        push(&queue);
        push(&queue);
        assert_eq!(drops.load(Ordering::SeqCst), 0, "queued, not freed");
        assert_eq!(queue.clear(), 2);
        assert_eq!(drops.load(Ordering::SeqCst), 2, "freed by the clear");
        drop(queue);
        assert_eq!(drops.load(Ordering::SeqCst), 2, "nothing is freed again");

        let queue = DeletedEntries::<CountDrop>::default();
        push(&queue);
        drop(queue);
        assert_eq!(
            drops.load(Ordering::SeqCst),
            3,
            "one never cleared is freed with the queue"
        );
    }
}
