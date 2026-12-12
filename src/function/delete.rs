use std::ptr::NonNull;

/// Stores the list of memos that have been deleted so they can be freed
/// once the next revision starts. See the comment on the field
/// `deleted_entries` of [`IngredientImpl`](super::IngredientImpl) for more details.
///
/// With persistence the queue does not know the type of what it holds: [`ErasedQueue`] keeps the
/// function that frees its entries, once, and each entry is the allocation's pointer alone. Its code is
/// then compiled once, whatever the number of queries, so the push that every re-executed query ends
/// with is one shared function that stays warm in the cache, and an entry is as small as upstream's:
/// the buckets that hold them are freed and allocated again each revision, large and late, at the top of
/// the heap, and their size decides how much of it is returned to the system and faulted in again.
#[cfg(feature = "persistence")]
pub(super) struct DeletedEntries<T> {
    queue: ErasedQueue,
    memo: std::marker::PhantomData<fn(T)>,
}

/// What [`DeletedEntries`] does without knowing the type of its entries.
#[cfg(feature = "persistence")]
pub(super) struct ErasedQueue {
    memos: boxcar::Vec<Retired>,
    /// Frees an entry as the type it was a `Box` of.
    free: unsafe fn(NonNull<()>),
    /// The type of every entry.
    type_id: std::any::TypeId,
}

/// Without persistence nothing is retired but the memos of one query, so the queue is typed: an entry
/// is the allocation's pointer alone, as in upstream, and not a pointer and the function that frees it,
/// which makes every bucket of the queue half as large again. The buckets are freed and allocated again
/// each revision, large and late, at the top of the heap: their size decides how much of it is
/// returned to the system and faulted in again.
#[cfg(not(feature = "persistence"))]
pub(super) struct DeletedEntries<T> {
    memos: boxcar::Vec<Retired<T>>,
}

#[cfg(not(feature = "persistence"))]
impl<T> Default for DeletedEntries<T> {
    fn default() -> Self {
        Self {
            memos: Default::default(),
        }
    }
}

/// An allocation the queue owns: queued, it is freed when the queue is cleared, which an exclusive
/// borrow of the queue's storage proves its aliases have expired by.
#[cfg(feature = "persistence")]
struct Retired(NonNull<()>);

/// The typed entry: the allocation, freed when the entry is dropped.
///
/// It holds the same owner that everything else which holds a memo's allocation holds, so what it
/// may be sent and shared with is what that owner says (`T: Send`, `T: Sync`), and is not a
/// second claim made here. It is `None` only while it is being dropped.
#[cfg(not(feature = "persistence"))]
struct Retired<T>(Option<SharedBox<T>>);

#[cfg(not(feature = "persistence"))]
const _: () = assert!(
    std::mem::size_of::<Retired<u64>>() == std::mem::size_of::<NonNull<u64>>(),
    "an entry of the queue is the allocation's pointer alone"
);

#[cfg(feature = "persistence")]
// SAFETY: `push_owned` only accepts types that are `Send`, as `Box<T>` requires of its owner.
unsafe impl Send for Retired {}
#[cfg(feature = "persistence")]
// SAFETY: The queue exposes no access to the allocation, and `push_owned` only accepts types
// that are `Sync`.
unsafe impl Sync for Retired {}

#[cfg(not(feature = "persistence"))]
impl<T> Drop for Retired<T> {
    fn drop(&mut self) {
        let Some(owner) = self.0.take() else { return };
        // SAFETY: The owner transferred the allocation to the queue exactly once, and only the queue's
        // `clear`, through an exclusive borrow of the publishing storage, or its own drop drops it. The
        // allocation was made as a `Box<T>`.
        unsafe { drop(Box::from_raw(owner.into_raw().as_ptr())) };
    }
}

/// Frees an allocation made as a `Box<T>`.
///
/// # Safety
///
/// `memo` must have come from a `Box<T>` that nothing else owns or will free.
#[cfg(feature = "persistence")]
unsafe fn free_box<T>(memo: NonNull<()>) {
    // SAFETY: Guaranteed by the caller.
    drop(unsafe { Box::from_raw(memo.cast::<T>().as_ptr()) });
}

// SAFETY: This owner has the same thread transfer requirements as `Box<T>`.
unsafe impl<T: Send> Send for SharedBox<T> {}
// SAFETY: Shared access exposes only `&T`, as with `Box<T>`.
unsafe impl<T: Sync> Sync for SharedBox<T> {}

/// Forgets the entries of a queue when dropped. Entries own nothing by themselves, so forgetting them
/// frees nothing: after a panic while freeing, the entries not yet freed leak, and none is freed twice.
#[cfg(feature = "persistence")]
struct ForgetOnDrop<'a>(&'a mut boxcar::Vec<Retired>);

#[cfg(feature = "persistence")]
impl Drop for ForgetOnDrop<'_> {
    fn drop(&mut self) {
        // Clearing in place keeps the queue's buckets for the next revision's retirements.
        self.0.clear();
    }
}

#[cfg(not(feature = "persistence"))]
impl<T: Send + Sync + 'static> DeletedEntries<T> {
    /// Transfer an owned memo to the queue without reconstructing its pointer.
    #[inline]
    pub(super) fn push_owned(&self, memo: SharedBox<T>) {
        self.memos.push(Retired(Some(memo)));
    }

    /// Free all deleted memos, keeping the list available for reuse.
    ///
    /// The queue belongs to an ingredient of the storage that published its allocations, so
    /// a mutable borrow excludes their readers, which borrow that storage.
    pub(super) fn clear(&mut self) -> usize {
        let count = self.memos.count();
        self.memos.clear();
        count
    }
}

#[cfg(feature = "persistence")]
impl<T: Send + Sync + 'static> Default for DeletedEntries<T> {
    fn default() -> Self {
        Self {
            queue: ErasedQueue {
                memos: Default::default(),
                free: free_box::<T>,
                type_id: std::any::TypeId::of::<T>(),
            },
            memo: std::marker::PhantomData,
        }
    }
}

#[cfg(feature = "persistence")]
impl<T: Send + Sync + 'static> DeletedEntries<T> {
    /// Transfer an owned memo to the queue without reconstructing its pointer.
    #[inline]
    pub(super) fn push_owned(&self, memo: SharedBox<T>) {
        self.queue.push_ptr(memo.into_raw().cast());
    }

    /// The queue without the type of its entries, for what does not know it.
    #[inline]
    pub(super) fn erased(&self) -> &ErasedQueue {
        &self.queue
    }

    /// Free all deleted memos, keeping the list available for reuse.
    ///
    /// The queue belongs to an ingredient of the storage that published its allocations, so
    /// a mutable borrow excludes their readers, which borrow that storage.
    pub(super) fn clear(&mut self) -> usize {
        self.queue.clear()
    }

    /// Deduplication must retire displaced allocations just like publication.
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

#[cfg(feature = "persistence")]
impl ErasedQueue {
    /// The one copy of the push, whatever is retired.
    #[inline(never)]
    fn push_ptr(&self, memo: NonNull<()>) {
        self.memos.push(Retired(memo));
    }

    /// Transfer an owner that no longer knows its type to the queue.
    ///
    /// # Panics
    ///
    /// If the owner is not of the type the queue holds.
    pub(super) fn push_erased(&self, memo: OwnedMemo) {
        assert_eq!(
            memo.vtable.type_id, self.type_id,
            "an owned memo is of another type than its queue"
        );
        let (value, _) = memo.into_parts();
        self.push_ptr(value);
    }

    fn clear(&mut self) -> usize {
        let count = self.memos.count();
        // Every revision clears every function's queue and most are empty: iterating one would scan all
        // of its bucket slots to find nothing.
        if count == 0 {
            return 0;
        }
        let free = self.free;
        let guard = ForgetOnDrop(&mut self.memos);
        for (_, retired) in guard.0.iter() {
            // SAFETY: The owner transferred the allocation to the queue exactly once, and only this
            // clear, through an exclusive borrow of the publishing storage, or the queue's drop frees it,
            // after which the guard forgets the entry. `free` is the function for the type the
            // allocation was made as.
            unsafe { free(retired.0) };
        }
        drop(guard);
        count
    }
}

#[cfg(feature = "persistence")]
impl Drop for ErasedQueue {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Owns an allocation while allowing aliases created by memo publication.
///
/// Unlike `Box`, moving this owner does not assert exclusive access to the
/// allocation. A published allocation is freed only with proof that its aliases
/// have expired: an exclusive capability, a revision boundary, or exclusive access
/// to its storage's deletion queue. Dropping the owner without such proof leaks it.
pub(super) struct SharedBox<T> {
    value: NonNull<T>,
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
            value: NonNull::from(Box::leak(value)),
            publication: None,
        }
    }

    /// Take ownership of an allocation displaced from one of `zalsa`'s memo slots. Its
    /// published aliases borrow `zalsa` and cannot survive its next exclusive revision change.
    #[cfg(any(not(feature = "persistence"), test))]
    pub(super) fn displaced(
        value: crate::table::memo::Displaced<T>,
        zalsa: &crate::zalsa::Zalsa,
    ) -> Self {
        #[cfg(not(feature = "persistence"))]
        let _ = zalsa;
        Self {
            value: value.into_raw(),
            #[cfg(feature = "persistence")]
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        }
    }

    /// Adopt an allocation as if published in `zalsa`, so tests can hold aliases to it.
    ///
    /// # Safety
    ///
    /// `value` must come from `Box::into_raw` (or an equivalent leak) and have no
    /// other owner. Aliases must not outlive `zalsa`'s next exclusive revision change.
    #[cfg(all(test, not(feature = "shuttle")))]
    pub(super) unsafe fn from_raw(value: NonNull<T>, zalsa: &crate::zalsa::Zalsa) -> Self {
        #[cfg(not(feature = "persistence"))]
        let _ = zalsa;
        Self {
            value,
            #[cfg(feature = "persistence")]
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        }
    }

    #[cfg(feature = "persistence")]
    pub(super) fn as_ref(&self) -> &T {
        // SAFETY: This owner keeps the allocation alive and exposes shared access only.
        unsafe { self.value.as_ref() }
    }

    /// Transfer ownership without asserting exclusive access to the allocation.
    fn into_raw(self) -> NonNull<T> {
        let value = self.value;
        std::mem::forget(self);
        value
    }

    /// The same ownership, with its type remembered only to be checked, so that what holds it is not
    /// compiled once for each type.
    #[cfg(feature = "persistence")]
    pub(super) fn erase(self) -> OwnedMemo
    where
        T: Send + Sync + 'static,
    {
        let publication = self.publication;
        OwnedMemo {
            value: self.into_raw().cast(),
            vtable: &OwnedVTableOf::<T>::VTABLE,
            publication,
        }
    }

    /// A fresh allocation is unique. A published one becomes unique only after
    /// an exclusive revision boundary in the storage that published it.
    #[cfg(feature = "persistence")]
    pub(super) fn can_reclaim(&self, zalsa: &crate::zalsa::Zalsa) -> bool {
        self.publication.is_none_or(|(storage, revision)| {
            storage == zalsa.nonce() && revision < zalsa.current_revision()
        })
    }

    #[cfg(feature = "persistence")]
    pub(super) fn try_into_box(self, zalsa: &crate::zalsa::Zalsa) -> Result<Box<T>, Self> {
        if !self.can_reclaim(zalsa) {
            return Err(self);
        }
        // SAFETY: The owner transfers the allocation exactly once. Publication aliases cannot
        // outlive the checked exclusive revision boundary, and fresh allocations have never
        // been published.
        Ok(unsafe { Box::from_raw(self.into_raw().as_ptr()) })
    }
}

/// What an [`OwnedMemo`] does with the type it has forgotten.
#[cfg(feature = "persistence")]
struct OwnedVTable {
    type_id: std::any::TypeId,
    /// Frees the allocation, as the `Box<T>` it was made as.
    free: unsafe fn(NonNull<()>),
    /// Gives the allocation as a unique `Box<T>`, as a `Box<dyn Any>`.
    into_any: unsafe fn(NonNull<()>) -> Box<dyn std::any::Any + Send>,
}

#[cfg(feature = "persistence")]
struct OwnedVTableOf<T>(std::marker::PhantomData<T>);

#[cfg(feature = "persistence")]
impl<T: Send + Sync + 'static> OwnedVTableOf<T> {
    const VTABLE: OwnedVTable = OwnedVTable {
        type_id: std::any::TypeId::of::<T>(),
        free: free_box::<T>,
        into_any: into_any::<T>,
    };
}

/// # Safety
///
/// As [`free_box`].
#[cfg(feature = "persistence")]
unsafe fn into_any<T: Send + 'static>(memo: NonNull<()>) -> Box<dyn std::any::Any + Send> {
    // SAFETY: Guaranteed by the caller.
    unsafe { Box::from_raw(memo.cast::<T>().as_ptr()) }
}

/// A [`SharedBox`] that does not know its type, for the state of memo layers, which is then
/// compiled once and not once for each query. The ingredient that put a memo in knows its type
/// and asks for it by that, which is checked.
#[cfg(feature = "persistence")]
pub(super) struct OwnedMemo {
    value: NonNull<()>,
    vtable: &'static OwnedVTable,
    publication: Option<(
        crate::nonce::Nonce<crate::zalsa::StorageNonce>,
        crate::Revision,
    )>,
}

#[cfg(feature = "persistence")]
impl OwnedMemo {
    /// The memo, which must be a `T`: the type that was erased.
    pub(super) fn downcast_ref<T: 'static>(&self) -> &T {
        assert_eq!(
            self.vtable.type_id,
            std::any::TypeId::of::<T>(),
            "an owned memo is of another type"
        );
        // SAFETY: The type was checked, and this owner keeps the allocation alive and exposes
        // shared access only.
        unsafe { self.value.cast::<T>().as_ref() }
    }

    /// The same ownership as a [`SharedBox`] of its type, which must be `T`.
    pub(super) fn into_shared<T: Send + Sync + 'static>(self) -> SharedBox<T> {
        assert_eq!(
            self.vtable.type_id,
            std::any::TypeId::of::<T>(),
            "an owned memo is of another type"
        );
        let publication = self.publication;
        SharedBox {
            value: self.into_parts().0.cast(),
            publication,
        }
    }

    /// Reclaim through a mutable borrow of the owning storage's exclusive guard,
    /// including allocations retired in its current revision, giving the memo as the `Any` it is.
    /// A foreign capability returns the owner unchanged, preserving live readers.
    pub(super) fn try_reclaim_exclusive(
        self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> Result<Box<dyn std::any::Any + Send>, Self> {
        if self
            .publication
            .is_some_and(|(storage, _)| storage != access.storage().nonce())
        {
            return Err(self);
        }
        let into_any = self.vtable.into_any;
        // SAFETY: The owner transfers the allocation exactly once. The capability excludes all
        // publication aliases in this storage, including references borrowed from its exclusive
        // memo guard, so creating a unique box does not invalidate live aliases. `into_any` is the function
        // for the type it was made as.
        Ok(unsafe { into_any(self.into_parts().0) })
    }

    /// Free now through the owning storage's exclusive capability. A foreign owner is leaked
    /// rather than freed, preserving that storage's readers.
    pub(super) fn release_exclusive(self, access: &crate::zalsa::MemoReclamation<'_>) {
        drop(self.try_reclaim_exclusive(access));
    }

    /// Publish this memo in `table`, and give the memo it displaced, of the same type, to the caller.
    ///
    /// The returned pointer is the one the table holds, which covers the whole allocation.
    pub(super) fn publish(
        self,
        zalsa: &crate::zalsa::Zalsa,
        table: crate::table::memo::MemoTableWithTypes<'_>,
        index: crate::zalsa::MemoIngredientIndex,
    ) -> (NonNull<crate::table::memo::DummyMemo>, Option<OwnedMemo>) {
        let vtable = self.vtable;
        let (value, _) = self.into_parts();
        let new = value.cast();
        // SAFETY: `value` is the allocation of the `Box<T>` this owner held alone, which `into_parts`
        // released without freeing, and the vtable's type id is `T`'s, as `erase` made it.
        let unpublished = unsafe { crate::table::memo::Unpublished::new(new, vtable.type_id) };
        // A type mismatch panics here, with `value` not yet owned by the table: it is leaked, not
        // freed, which is the safe side for a bug that cannot happen.
        let old = table.insert_erased(index, unpublished);
        let old = old.map(|old| OwnedMemo {
            value: old.cast(),
            vtable,
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        });
        (new, old)
    }

    /// The allocation, to read what is the same for every type of memo.
    pub(super) fn as_ptr(&self) -> NonNull<crate::table::memo::DummyMemo> {
        self.value.cast()
    }

    /// The allocation and the function that frees it, without dropping the owner.
    fn into_parts(self) -> (NonNull<()>, unsafe fn(NonNull<()>)) {
        let parts = (self.value, self.vtable.free);
        std::mem::forget(self);
        parts
    }
}

// SAFETY: `erase` only accepts types that are `Send`, as `Box<T>` requires of its owner.
#[cfg(feature = "persistence")]
unsafe impl Send for OwnedMemo {}
// SAFETY: Shared access exposes only `&T` of a `Sync` type, as with `Box<T>`.
#[cfg(feature = "persistence")]
unsafe impl Sync for OwnedMemo {}

#[cfg(feature = "persistence")]
impl Drop for OwnedMemo {
    fn drop(&mut self) {
        // As `SharedBox`: a published allocation is freed only with proof that its aliases expired.
        if self.publication.is_some() {
            LEAKED_PUBLICATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(WARN, target: "salsa::leak",
                "a published memo was dropped outside retirement and is leaked"
            );
            return;
        }
        // SAFETY: An allocation that was never published has no aliases, and this owner
        // transfers it exactly once.
        unsafe { (self.vtable.free)(self.value) };
    }
}

impl<T> Drop for SharedBox<T> {
    fn drop(&mut self) {
        #[cfg(feature = "persistence")]
        let published = self.publication.is_some();
        // Without persistence every owner is of a published allocation.
        #[cfg(not(feature = "persistence"))]
        let published = true;
        if published {
            // Without proof that its aliases expired, freeing could invalidate a live reader.
            LEAKED_PUBLICATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::tracing::diag!(WARN, target: "salsa::leak",
                "a published memo was dropped outside retirement and is leaked"
            );
            return;
        }
        // SAFETY: An allocation that was never published has no aliases, and this owner
        // transfers it exactly once.
        unsafe { drop(Box::from_raw(self.value.as_ptr())) };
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

    pub(super) fn as_ptr(&self) -> NonNull<crate::table::memo::DummyMemo> {
        self.memo
            .as_ref()
            .expect("memo ownership is transferred once")
            .as_ptr()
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
        let pointer = NonNull::from(Box::leak(Box::new(CountDrop(drops.clone()))));
        // SAFETY: The reader expires before borrowing the owning storage exclusively.
        let reader = unsafe { pointer.as_ref() };
        // SAFETY: The sole owner is retained on rejection, then reclaimed after the reader expires.
        let owner = unsafe { SharedBox::from_raw(pointer, &zalsa) };
        let owner = {
            let mut memos = foreign.exclusive_memos();
            owner
                .erase()
                .try_reclaim_exclusive(&memos.reclamation())
                .expect_err("foreign storage cannot reclaim this allocation")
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
        let pointer = NonNull::from(Box::leak(Box::new(CountDrop(drops.clone()))));
        // SAFETY: The allocation remains in the queue until after this reader's last use.
        let reader = unsafe { pointer.as_ref() };
        let mut queue = DeletedEntries::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            // SAFETY: This is the sole owner, and the guard retains it through unwinding.
            let owner = unsafe { SharedBox::from_raw(pointer, &zalsa) };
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
        let pointer = NonNull::from(Box::leak(Box::new(CountDrop(drops.clone()))));
        // SAFETY: The reader's last use precedes exclusive queue cleanup.
        let reader = unsafe { pointer.as_ref() };
        // SAFETY: Ownership moves from the variant into the deletion queue below.
        let owner = unsafe { SharedBox::from_raw(pointer, &zalsa) };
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
        let pointer = NonNull::from(Box::leak(Box::new(CountDrop(drops.clone()))));
        // SAFETY: The leaked allocation stays valid, so this reader outlives its owner.
        let reader = unsafe { pointer.as_ref() };
        // SAFETY: This is the sole owner, and the test frees the allocation only once below.
        let owner = unsafe { SharedBox::from_raw(pointer, &zalsa) };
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
        let pointer = NonNull::from(Box::leak(Box::new(CountDrop(drops.clone()))));
        // SAFETY: This is the sole owner, and no reader is created.
        let owner = unsafe { SharedBox::from_raw(pointer, &zalsa) };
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
        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone()))).erase();
        assert_eq!(
            owner.downcast_ref::<CountDrop>().0.load(Ordering::SeqCst),
            0
        );
        drop(owner);
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    /// An erased owner gives its memo back only as the type it was made as. A wrong type panics
    /// before anything is reinterpreted, and the owner that unwinds frees its allocation through
    /// the type's own vtable, once.
    #[cfg(feature = "persistence")]
    #[test]
    fn an_erased_owner_is_read_only_as_its_own_type() {
        let drops = Arc::new(AtomicUsize::new(0));
        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone()))).erase();
        let wrong = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            owner.downcast_ref::<String>().len()
        }));
        assert!(wrong.is_err(), "reading it as another type must panic");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            0,
            "a refused read frees nothing"
        );

        let wrong = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = owner.into_shared::<String>();
        }));
        assert!(wrong.is_err(), "taking it as another type must panic");
        assert_eq!(
            drops.load(Ordering::SeqCst),
            1,
            "the unwinding owner freed it once"
        );

        let owner = SharedBox::from_box(Box::new(CountDrop(drops.clone()))).erase();
        let typed = owner.into_shared::<CountDrop>();
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        drop(typed);
        assert_eq!(drops.load(Ordering::SeqCst), 2);
    }

    #[cfg(feature = "persistence")]
    #[test]
    fn published_allocations_require_a_revision_boundary_in_their_own_storage() {
        let mut zalsa = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let mut foreign = crate::zalsa::Zalsa::new::<crate::DatabaseImpl>(None, Vec::new());
        let pointer = NonNull::from(Box::leak(Box::new(String::from("still borrowed"))));
        // SAFETY: This reader's last use precedes the owning storage's revision change.
        let reader = unsafe { pointer.as_ref() };
        // SAFETY: The only published reader expires before reclamation below.
        let owner = unsafe { SharedBox::from_raw(pointer, &zalsa) };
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
            let pointer = NonNull::from(Box::leak(Box::new(CountDrop(drops.clone()))));
            // SAFETY: The only owner is given to the queue, and nothing reads it.
            queue.push_owned(unsafe { SharedBox::from_raw(pointer, &zalsa) });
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
