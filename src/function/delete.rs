use crate::Database;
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
    /// The memos that a layer being recorded took out of their slots, which are retired into this queue.
    #[cfg(feature = "persistence")]
    log: Log<T>,
    /// Every entry of the queue is the allocation of a `Box<T>`, and the queue owns it: it is
    /// `Send` and `Sync` as a `Box<T>` is.
    holds: Holds<T>,
}

/// What [`DeletedEntries`] does without knowing the type of its entries.
pub(super) struct ErasedQueue {
    /// Allocations made as a `Box` of the type `type_id` is of, which only the queue's owner frees.
    memos: boxcar::Vec<AtomicPtr<()>>,
}

/// The memos a layer being recorded keeps, which the queue they are retired into holds. Only [`DeletedEntries<T>`] puts one in, as the
/// type of its entries, so whatever the log holds is of the queue's type, and moving one to the queue needs no check of it.
#[cfg(feature = "persistence")]
struct Log<T> {
    /// While a layer is being recorded: the memos that a query running again replaced, as they were, in the order they were replaced. They are
    /// kept and not freed, so that the state before the flip can be put back (see `Zalsa::end_memo_layer`).
    recorded: std::sync::Mutex<Option<Replaced<T>>>,
    /// While a layer is being recorded: the memos that made tracked structs and were replaced. What they made cannot be put back by putting
    /// them back, so they are not kept: they are made out of date at each swap, and run again against the state that is swapped in.
    stale: std::sync::Mutex<Replaced<T>>,
}

/// Memos that a query running again replaced, by key, in the order they were.
#[cfg(feature = "persistence")]
type Replaced<T> = Vec<(Id, SharedBox<T>)>;

#[cfg(feature = "persistence")]
impl<T> Default for Log<T> {
    fn default() -> Self {
        Self {
            recorded: Default::default(),
            stale: Default::default(),
        }
    }
}

/// A memo that came out of the log of the queue of memos of type `M`, so it is an `M`. It is given to nothing but that queue, or reclaimed
/// as the memo it is.
#[cfg(feature = "persistence")]
pub(super) struct Logged<M>(SharedBox<M>);

#[cfg(feature = "persistence")]
impl<M> Logged<M> {
    pub(super) fn header(&self) -> &super::memo::MemoHeader<M::Db>
    where
        M: Headed,
    {
        self.0.as_ref().header()
    }

    /// The memo as the box it was made as, through the exclusive reclamation of the storage that has the ingredient whose log it came out
    /// of: there is no other storage to give, and nothing to compare (see [`Expired::of_own_log`]).
    pub(super) fn reclaim<'a, Db: Database>(
        self,
        access: crate::zalsa::OwnReclamation<'a, '_, Db>,
    ) -> crate::table::memo::Slotted<'a, M>
    where
        M: crate::table::memo::Memo<Db = Db>,
    {
        let expired = Expired::of_own_log(access);
        let allocation = Retiring(self.0.into_raw());
        crate::table::memo::Slotted::taken(
            expired.reclaim(allocation),
            access.access().reading().pools(),
        )
    }

    /// Frees the memo, its slots given back to the pools of the storage it came out of the log of.
    pub(super) fn release<Db: Database>(self, access: crate::zalsa::OwnReclamation<'_, '_, Db>)
    where
        M: crate::table::memo::Memo<Db = Db>,
    {
        drop(self.reclaim(access));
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
    fn by_revision<Db: Database>(
        published: Published,
        zalsa: &crate::zalsa::Zalsa<Db>,
    ) -> Option<Self> {
        published
            .is_none_or(|(storage, revision)| {
                storage == zalsa.nonce() && revision < zalsa.current_revision()
            })
            .then_some(Self(()))
    }

    /// Exclusive reclamation of the storage that has an ingredient excludes the readers of what its log holds, those borrowed from the
    /// access itself included. The log of an ingredient holds only what its own storage published: a memo gets in only through
    /// [`Bound::retain_replaced_in_layers`], which is the `Bound` ingredient's, in the storage that the `Bound` says it is in, and that
    /// storage is the one `access` is of, as an ingredient is in one storage for as long as it is. So there is no publishing storage to
    /// compare with the one reclaiming.
    fn of_own_log<Db: Database>(_access: crate::zalsa::OwnReclamation<'_, '_, Db>) -> Self {
        Self(())
    }

    /// An allocation that was never published has no aliases.
    fn by_never_published(published: Published) -> Option<Self> {
        published.is_none().then_some(Self(()))
    }
}

impl<T: 'static> Default for DeletedEntries<T> {
    fn default() -> Self {
        Self {
            queue: ErasedQueue {
                memos: Default::default(),
            },
            #[cfg(feature = "persistence")]
            log: Log::default(),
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
    pub(super) fn record_or_retire(&self, id: Id, memo: SharedBox<T>, makes_structs: bool) {
        let memo = self.log(|recorded, stale| {
            let Some(log) = recorded.as_mut() else {
                return Some(memo);
            };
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

    /// Stops keeping the memos that are replaced, and frees what was kept, through `release`.
    #[cfg(feature = "persistence")]
    pub(super) fn stop_recording(&self, release: impl FnMut(Logged<T>)) {
        self.take_recorded_raw()
            .into_iter()
            .map(|(_, memo)| Logged(memo))
            .for_each(release);
    }

    /// The log of the memos that were replaced: each is a memo of this queue's type, as only [`Self::record_or_retire`] puts one in it.
    #[cfg(feature = "persistence")]
    pub(super) fn take_recorded(&self) -> Vec<(Id, Logged<T>)> {
        self.take_recorded_raw()
            .into_iter()
            .map(|(id, memo)| (id, Logged(memo)))
            .collect()
    }

    /// The memos that made structs and were replaced, in the same way.
    #[cfg(feature = "persistence")]
    pub(super) fn take_recorded_stale(&self) -> Vec<(Id, Logged<T>)> {
        self.take_recorded_stale_raw()
            .into_iter()
            .map(|(id, memo)| (id, Logged(memo)))
            .collect()
    }

    /// Retires a memo that came out of the log, which is freed when the queue is cleared.
    #[cfg(feature = "persistence")]
    pub(super) fn retire_logged(&self, memo: Logged<T>) {
        self.queue.push_ptr(memo.0.into_raw().cast());
    }

    /// Free all deleted memos, keeping the list available for reuse.
    ///
    /// The queue belongs to an ingredient of the storage that published its allocations, so
    /// a mutable borrow excludes their readers, which borrow that storage.
    pub(super) fn clear(&mut self, pools: &mut T::Pools) -> usize
    where
        T: Retire,
    {
        self.free_by(|expired, allocation| T::retire(expired.reclaim(allocation), pools))
    }

    /// Deduplication must retire displaced allocations just like publication.
    #[cfg(feature = "persistence")]
    pub(super) fn retire_matching_variants<Db: crate::Database>(
        &self,
        variants: &mut Vec<crate::variants::Kept<Db, SharedBox<T>>>,
        read: &crate::variants::Read<Db>,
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

#[cfg(feature = "persistence")]
impl<T: 'static> DeletedEntries<T> {
    pub(super) fn log<R>(
        &self,
        of: impl FnOnce(&mut Option<Vec<(Id, SharedBox<T>)>>, &mut Vec<(Id, SharedBox<T>)>) -> R,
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

    /// The log of the memos that were replaced, ended.
    fn take_recorded_raw(&self) -> Vec<(Id, SharedBox<T>)> {
        self.log(|recorded, _| recorded.take())
            .into_iter()
            .flatten()
            .collect()
    }

    /// The memos that made structs and were replaced.
    fn take_recorded_stale_raw(&self) -> Vec<(Id, SharedBox<T>)> {
        self.log(|_, stale| std::mem::take(stale))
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
            self.queue.push_ptr(memo.into_raw().cast());
        }
    }
}

/// What a memo that is freed under [`Expired`] gives back as it goes. The pools are borrowed exclusively, as the queue is: nothing that
/// reads what the memo holds in them is alive, which is what lets a memo hand back the slots it holds there (see `wishing_tree`).
pub(super) trait Retire: Sized + 'static {
    /// The pools whose slots a memo holds.
    type Pools;

    /// Frees the memo, giving back what it holds in `pools`. A memo that holds nothing there is dropped.
    fn retire(self: Box<Self>, _pools: &mut Self::Pools) {}
}

impl<T: 'static> DeletedEntries<T> {
    fn free_all(&mut self) -> usize {
        self.free_by(|expired, allocation| expired.free(allocation))
    }

    /// Frees every entry, each by `free`, which is given the proof and the allocation.
    fn free_by(&mut self, mut free: impl FnMut(&Expired, Retiring<T>)) -> usize {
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
                free(&expired, Retiring::of_entry(entry, &self.holds));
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
    pub(super) fn displaced<Db: Database>(
        value: crate::table::column::Displaced<T>,
        zalsa: &crate::zalsa::Zalsa<Db>,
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
    #[cfg(all(test, not(shuttle)))]
    pub(super) fn published<Db: crate::Database>(
        value: Box<T>,
        zalsa: &crate::zalsa::Zalsa<Db>,
    ) -> Self {
        #[cfg(not(feature = "persistence"))]
        let _ = zalsa;
        Self {
            value: Owned::new(NonNull::from(Box::leak(value))),
            #[cfg(feature = "persistence")]
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        }
    }

    /// Where the allocation is, for a test to read it as a published reader does.
    #[cfg(all(test, not(shuttle)))]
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

    /// A fresh allocation is unique. A published one becomes unique only after
    /// an exclusive revision boundary in the storage that published it.
    #[cfg(feature = "persistence")]
    pub(super) fn can_reclaim<Db: Database>(&self, zalsa: &crate::zalsa::Zalsa<Db>) -> bool {
        Expired::by_revision(self.publication, zalsa).is_some()
    }

    #[cfg(feature = "persistence")]
    pub(super) fn try_into_box<Db: Database>(
        self,
        zalsa: &crate::zalsa::Zalsa<Db>,
    ) -> Result<Box<T>, Self> {
        match Expired::by_revision(self.publication, zalsa) {
            Some(expired) => Ok(expired.reclaim(Retiring(self.into_raw()))),
            None => Err(self),
        }
    }
}

/// What has the header of a memo, and says the handles that it holds.
#[cfg(feature = "persistence")]
pub(super) trait Headed {
    type Db: crate::Database;

    fn header(&self) -> &super::memo::MemoHeader<Self::Db>;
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

#[cfg(all(test, not(shuttle)))]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountDrop(Arc<AtomicUsize>);

    /// The pools of a test: how many memos were handed back.
    #[derive(Default)]
    struct Handed(usize);

    impl Retire for CountDrop {
        type Pools = Handed;

        fn retire(self: Box<Self>, pools: &mut Handed) {
            pools.0 += 1;
        }
    }

    impl crate::table::memo::Memo for CountDrop {
        type Db = crate::DatabaseImpl<crate::storage_layout::Empty>;
        #[cfg(feature = "persistence")]
        fn give_back(&mut self, _pools: &crate::reading::Pools<Self::Db>) {}
        #[cfg(feature = "persistence")]
        fn vacant() -> Box<Self> {
            unimplemented!("a memo of a test")
        }
        #[cfg(feature = "salsa_unstable")]
        fn memory_usage(
            &self,
            _reading: crate::reading::Reading<'_, Self::Db>,
        ) -> crate::database::MemoInfo {
            unimplemented!("a memo of a test")
        }
    }

    impl Drop for CountDrop {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// What a log holds is reclaimed through the reclamation of the storage that has the ingredient of the log, after the readers of the
    /// current revision, which exclusive access excludes.
    #[cfg(feature = "persistence")]
    #[test]
    fn a_logged_memo_is_reclaimed_by_the_reclamation_of_its_own_storage() {
        let mut zalsa =
            crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
                crate::event::TraceEvents,
                crate::NoSpill,
            );
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The reader expires before borrowing the owning storage exclusively.
        let reader = unsafe { pointer.as_ref() };
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        let revision = zalsa.current_revision();
        {
            let mut memos = zalsa.exclusive_memos();
            let access = memos.reclamation();
            let own = access.own_for_test();
            let boxed = Logged::<CountDrop>(owner).reclaim(own);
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
        let mut handed = Handed::default();
        assert_eq!(queue.clear(&mut handed), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        assert_eq!(handed.0, 1, "the memo went through retire, with the pools");
        assert_eq!(queue.clear(&mut handed), 0);
        drop(queue);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn unwinding_retires_published_allocations_without_invalidating_readers() {
        let zalsa = crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
            crate::event::TraceEvents,
            crate::NoSpill,
        );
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
        assert_eq!(queue.clear(&mut Handed::default()), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn replacing_duplicate_variants_preserves_readers_until_exclusive_cleanup() {
        let zalsa = crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
            crate::event::TraceEvents,
            crate::NoSpill,
        );
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::published(Box::new(CountDrop(drops.clone())), &zalsa);
        let pointer = owner.pointer();
        // SAFETY: The reader's last use precedes exclusive queue cleanup.
        let reader = unsafe { pointer.as_ref() };
        let mut variants = vec![crate::variants::Kept {
            held: Some((
                crate::variants::Read::<crate::DatabaseImpl<crate::storage_layout::Empty>>::default(
                ),
                owner,
            )),
            saved: None,
            idle_since: None,
            used: true,
        }];
        let mut queue = DeletedEntries::default();
        queue.retire_matching_variants(
            &mut variants,
            &crate::variants::Read::<crate::DatabaseImpl<crate::storage_layout::Empty>>::default(),
        );
        assert!(variants.is_empty());
        assert_eq!(reader.0.load(Ordering::SeqCst), 0);
        assert_eq!(queue.clear(&mut Handed::default()), 1);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn dropping_a_published_owner_outside_retirement_leaks_instead_of_freeing() {
        let zalsa = crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
            crate::event::TraceEvents,
            crate::NoSpill,
        );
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
        let zalsa = crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
            crate::event::TraceEvents,
            crate::NoSpill,
        );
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

    #[cfg(feature = "persistence")]
    #[test]
    fn published_allocations_require_a_revision_boundary_in_their_own_storage() {
        let mut zalsa =
            crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
                crate::event::TraceEvents,
                crate::NoSpill,
            );
        let mut foreign =
            crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new_unleased(
                crate::event::TraceEvents,
                crate::NoSpill,
            );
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

        let zalsa = crate::zalsa::Zalsa::<crate::DatabaseImpl<crate::storage_layout::Empty>>::new(
            crate::event::TraceEvents,
            crate::NoSpill,
        );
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
        assert_eq!(queue.clear(&mut Handed::default()), 2);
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
