use std::ptr::NonNull;

/// Stores the list of memos that have been deleted so they can be freed
/// once the next revision starts. See the comment on the field
/// `deleted_entries` of [`IngredientImpl`](super::IngredientImpl) for more details.
pub(super) struct DeletedEntries<T> {
    memos: boxcar::Vec<SharedBox<T>>,
}

// SAFETY: This owner has the same thread transfer requirements as `Box<T>`.
unsafe impl<T: Send> Send for SharedBox<T> {}
// SAFETY: Shared access exposes only `&T`, as with `Box<T>`.
unsafe impl<T: Sync> Sync for SharedBox<T> {}

impl<T> Default for DeletedEntries<T> {
    fn default() -> Self {
        Self {
            memos: Default::default(),
        }
    }
}

impl<T> DeletedEntries<T> {
    /// Transfer an owned memo to the queue without reconstructing its pointer.
    pub(super) fn push_owned(&self, memo: SharedBox<T>) {
        self.memos.push(memo);
    }

    /// Free all deleted memos, keeping the list available for reuse.
    pub(super) fn clear(&mut self) -> usize {
        let count = self.memos.count();
        self.memos.clear();
        count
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

/// Owns an allocation while allowing aliases created by memo publication.
///
/// Unlike `Box`, moving this owner does not assert exclusive access to the
/// allocation. Published aliases must expire before it is freed or moved out.
pub(super) struct SharedBox<T> {
    value: NonNull<T>,
    /// A shared publication can have aliases throughout its retirement revision.
    publication: Option<(
        crate::nonce::Nonce<crate::zalsa::StorageNonce>,
        crate::Revision,
    )>,
}

impl<T> SharedBox<T> {
    pub(super) fn from_box(value: Box<T>) -> Self {
        Self {
            value: NonNull::from(Box::leak(value)),
            publication: None,
        }
    }

    /// Take ownership of a previously published allocation.
    ///
    /// # Safety
    ///
    /// `value` must come from `Box::into_raw` (or an equivalent leak) and have no
    /// other owner. Published aliases must be bound to `zalsa` and unable to
    /// survive its next exclusive revision change. Use the deletion queue to
    /// defer dropping this owner while those aliases may remain live.
    pub(super) unsafe fn from_raw(value: NonNull<T>, zalsa: &crate::zalsa::Zalsa) -> Self {
        Self {
            value,
            publication: Some((zalsa.nonce(), zalsa.current_revision())),
        }
    }

    pub(super) fn as_ref(&self) -> &T {
        // SAFETY: This owner keeps the allocation alive and exposes shared access only.
        unsafe { self.value.as_ref() }
    }

    /// Reclaim through a mutable borrow of the owning storage's exclusive guard,
    /// including allocations retired in its current revision.
    /// A foreign capability returns the owner unchanged, preserving live readers.
    pub(super) fn try_reclaim_exclusive(
        self,
        access: &crate::zalsa::MemoReclamation<'_>,
    ) -> Result<Box<T>, Self> {
        if self
            .publication
            .is_some_and(|(storage, _)| storage != access.storage().nonce())
        {
            return Err(self);
        }
        // SAFETY: The capability excludes all publication aliases in this storage,
        // including references borrowed from its exclusive memo guard.
        Ok(unsafe { self.into_box() })
    }

    /// Transfer ownership without asserting exclusive access to the allocation.
    pub(super) fn into_raw(self) -> NonNull<T> {
        let value = self.value;
        std::mem::forget(self);
        value
    }

    /// Recover exclusive ownership of the allocation.
    ///
    /// # Safety
    ///
    /// No aliases created by publication may remain live. In particular, merely
    /// removing a memo from its slot or a retained-variant map is insufficient.
    pub(super) unsafe fn into_box(self) -> Box<T> {
        // SAFETY: The owner transfers the allocation exactly once, and the caller
        // guarantees that creating a unique box does not invalidate live aliases.
        unsafe { Box::from_raw(self.into_raw().as_ptr()) }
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
        // SAFETY: Publication aliases cannot outlive the checked exclusive
        // revision boundary. Fresh allocations have never been published.
        Ok(unsafe { self.into_box() })
    }
}

impl<T> Drop for SharedBox<T> {
    fn drop(&mut self) {
        // SAFETY: The construction/retirement contract ensures published aliases
        // have expired before the owner is dropped.
        unsafe { drop(Box::from_raw(self.value.as_ptr())) };
    }
}

/// Keep an incoming published allocation alive if validation or a codec unwinds
/// before another retention path accepts ownership.
pub(super) struct RetireOnDrop<'a, T> {
    queue: &'a DeletedEntries<T>,
    memo: Option<SharedBox<T>>,
}

impl<'a, T> RetireOnDrop<'a, T> {
    pub(super) fn new(queue: &'a DeletedEntries<T>, memo: SharedBox<T>) -> Self {
        Self {
            queue,
            memo: Some(memo),
        }
    }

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

impl<T> Drop for RetireOnDrop<'_, T> {
    fn drop(&mut self) {
        if let Some(memo) = self.memo.take() {
            self.queue.push_owned(memo);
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
                .try_reclaim_exclusive(&memos.reclamation())
                .err()
                .expect("foreign storage cannot reclaim this allocation")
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
        let owner = owner.try_into_box(&zalsa).err().expect("same revision");
        assert_eq!(reader, "still borrowed");
        foreign.new_revision();
        let owner = owner.try_into_box(&foreign).err().expect("foreign storage");
        zalsa.new_revision();
        let value = owner.try_into_box(&zalsa).ok().expect("readers expired");
        assert_eq!(*value, "still borrowed");
        let fresh = SharedBox::from_box(value);
        assert_eq!(
            *fresh.try_into_box(&foreign).ok().expect("unpublished"),
            "still borrowed"
        );
    }
}
