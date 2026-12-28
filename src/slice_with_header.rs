//! One allocation that holds a header followed by an inline slice, and the builder that fills it.
//!
//! This is the whole of the heap allocation that the edges of a derived origin live in (`OriginAndExtra` in `zalsa_local`): the layout, the
//! raw allocation, the initialised prefix, and the drop. Nothing else in the crate allocates by layout.

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::marker::PhantomData;
use std::mem::ManuallyDrop;
use std::ptr;
use std::ptr::NonNull;

/// Owns one allocation containing a header followed by an inline slice:
///
/// ```text
/// +-----------+---------+---------+-----+
/// | header: H | item: T | item: T | ... |
/// +-----------+---------+---------+-----+
/// ```
///
/// This type defines the physical layout and owns completed allocations reconstructed from
/// `OriginAndExtra`. `OriginAndExtra` records the semantic origin and selects the concrete `H`
/// and `T` encoded by its tag. Derived origins use `()` or `QueryRevisionsExtraInner` as the
/// header and `PackedQueryEdge` or `QueryEdge` as the slice element.
pub(crate) struct SliceWithHeader<H, T> {
    allocation: NonNull<()>,
    layout: Layout,
    marker: PhantomData<(H, T)>,
}

impl<H, T> SliceWithHeader<H, T> {
    /// The elements are never dropped: the allocation is freed without visiting them. That holds of any `T` that owns nothing, which
    /// is checked where a `T` is first used, so a type with a destructor is not a type this can hold.
    const ELEMENTS_NEED_NO_DROP: () = assert!(
        !std::mem::needs_drop::<T>(),
        "the elements of a slice with a header are freed without being dropped"
    );

    /// Allocates storage for the header and slice, returning a builder that initializes the slice
    /// incrementally. Construction may switch from packed to wide edges, so the caller retains the
    /// header until it finishes the selected builder. The builder tracks the initialized prefix and
    /// deallocates unfinished storage on drop. Once complete, the allocation is transferred to
    /// `OriginAndExtra`, which reconstructs borrowed slices or owned [`SliceWithHeader`] values
    /// using the layout encoded in its tag.
    #[inline]
    pub(crate) fn allocate(length: usize) -> SliceWithHeaderBuilder<H, T> {
        let () = Self::ELEMENTS_NEED_NO_DROP;
        let (layout, slice_offset) = Self::layout(length);
        let allocation = if layout.size() == 0 {
            if std::mem::align_of::<H>() >= std::mem::align_of::<T>() {
                NonNull::<H>::dangling().cast()
            } else {
                NonNull::<T>::dangling().cast()
            }
        } else {
            // SAFETY: `layout` has non-zero size.
            unsafe { NonNull::new(alloc(layout)) }.unwrap_or_else(|| handle_alloc_error(layout))
        }
        .cast();

        // SAFETY: `slice_offset` was computed from the layout used for this allocation.
        let slice = unsafe { allocation.cast::<u8>().byte_add(slice_offset).cast::<T>() };
        SliceWithHeaderBuilder {
            allocation,
            slice,
            layout,
            length,
            initialized: 0,
            marker: PhantomData,
        }
    }

    pub(crate) const fn layout(length: usize) -> (Layout, usize) {
        let slice = match Layout::array::<T>(length) {
            Ok(slice) => slice,
            Err(_) => panic!("slice allocation is too large"),
        };
        let (layout, slice_offset) = match Layout::new::<H>().extend(slice) {
            Ok(layout) => layout,
            Err(_) => panic!("slice-with-header allocation is too large"),
        };
        (layout, slice_offset)
    }

    /// # Safety
    ///
    /// `allocation` must point to a live allocation completed by
    /// `SliceWithHeaderBuilder::<H, T>::finish` for exactly `length` elements. Its header and all
    /// elements must remain initialized and the allocation must remain alive for the lifetime of
    /// the returned slice.
    pub(crate) const unsafe fn slice(allocation: NonNull<()>, length: usize) -> NonNull<[T]> {
        let (_, slice_offset) = Self::layout(length);
        // SAFETY: Caller obligation and the offset was computed from the matching layout.
        let slice = unsafe { allocation.cast::<u8>().byte_add(slice_offset).cast::<T>() };
        NonNull::slice_from_raw_parts(slice, length)
    }

    /// # Safety
    ///
    /// `allocation` must point to a live allocation completed by
    /// `SliceWithHeaderBuilder::<H, T>::finish` for exactly `length` elements. Its header and all
    /// elements must be initialized, and the caller must transfer unique ownership of the
    /// allocation to the returned value.
    pub(crate) const unsafe fn from_raw_parts(allocation: NonNull<()>, length: usize) -> Self {
        let () = Self::ELEMENTS_NEED_NO_DROP;
        SliceWithHeader {
            allocation,
            layout: Self::layout(length).0,
            marker: PhantomData,
        }
    }

    pub(crate) fn into_raw(self) -> NonNull<()> {
        ManuallyDrop::new(self).allocation
    }
}

impl<H, T> Drop for SliceWithHeader<H, T> {
    fn drop(&mut self) {
        // SAFETY: The allocation starts with an initialized `H` and is uniquely owned. No slice
        // elements require dropping: `ELEMENTS_NEED_NO_DROP` holds of `T`.
        unsafe { ptr::drop_in_place(self.allocation.cast::<H>().as_ptr()) };
        if self.layout.size() != 0 {
            // SAFETY: `Drop` runs exactly once while the allocation is uniquely owned.
            unsafe { dealloc(self.allocation.cast().as_ptr(), self.layout) };
        }
    }
}

/// Builds a [`SliceWithHeader`] allocation while tracking its initialized prefix.
pub(crate) struct SliceWithHeaderBuilder<H, T> {
    allocation: NonNull<()>,
    slice: NonNull<T>,
    layout: Layout,
    length: usize,
    initialized: usize,
    marker: PhantomData<fn() -> H>,
}

impl<H, T> SliceWithHeaderBuilder<H, T> {
    #[inline]
    pub(crate) const fn push(&mut self, item: T) {
        assert!(
            self.initialized < self.length,
            "attempted to initialize more slice elements than allocated"
        );
        // SAFETY: The initialized prefix is shorter than the allocation and this element has not
        // been initialized yet.
        unsafe { self.slice.add(self.initialized).write(item) };
        self.initialized += 1;
    }

    #[inline]
    pub(crate) fn extend(&mut self, items: impl IntoIterator<Item = T>) {
        for item in items {
            self.push(item);
        }
    }

    #[inline]
    pub(crate) const fn initialized_slice(&self) -> &[T] {
        // SAFETY: `initialized` tracks the contiguous prefix written by `push`.
        unsafe { std::slice::from_raw_parts(self.slice.as_ptr(), self.initialized) }
    }

    #[inline]
    pub(crate) fn finish(self, header: H) -> SliceWithHeader<H, T> {
        assert_eq!(
            self.initialized, self.length,
            "not all allocated slice elements were initialized"
        );
        let this = ManuallyDrop::new(self);
        // SAFETY: The allocation starts with space for `H` and the header is initialized once.
        unsafe { this.allocation.cast().write(header) };
        SliceWithHeader {
            allocation: this.allocation,
            layout: this.layout,
            marker: PhantomData,
        }
    }
}

impl<H, T> Drop for SliceWithHeaderBuilder<H, T> {
    fn drop(&mut self) {
        if self.layout.size() != 0 {
            // SAFETY: `allocation` was created with `layout` and is still uniquely owned.
            unsafe { dealloc(self.allocation.cast().as_ptr(), self.layout) };
        }
    }
}
