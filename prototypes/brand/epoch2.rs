//! Epoch brand: a pool that outlives every epoch, typed by the epoch while it is read.
//!
//! The tension this explores: a handle's lifetime is an epoch (valid until the next sweep, which needs `&mut`), the
//! aggregate it lives in is invariant in that lifetime (as `rustc_type_ir`'s are), and the pool outlives every epoch, so
//! it is stored at `'static`. Today every read relabels `At<'static>` as `At<'db>` (six transmutes). Here the relabel
//! is made once per epoch, on the container, and every read inside is a plain field read.
//!
//! The one relabel is in [`Host::epoch`]. Everything else is safe code, and the compile-fail files (`ef*.rs`) check
//! what makes the one relabel sound: a handle cannot come from another pool, outlive its epoch, enter a `'static`
//! thread, be forged, or be alive when the sweep (which needs `&mut`) runs.
#![allow(dead_code)]

use std::marker::PhantomData;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Counts nodes actually freed, so the tests can see the sweep free memory.
pub static FREED: AtomicUsize = AtomicUsize::new(0);

/// The data of one interned value. It is invariant in `'b`, as `TyKind<DbInterner<'b>>` is, so nothing here relies on
/// covariance.
pub struct Kind<'b> {
    tag: Tag<'b>,
    _invariant: PhantomData<fn(&'b ()) -> &'b ()>,
}

enum Tag<'b> {
    Leaf(i32),
    Pair(Handle<'b>, Handle<'b>),
}

impl<'b> Kind<'b> {
    pub fn leaf(value: i32) -> Self {
        Kind { tag: Tag::Leaf(value), _invariant: PhantomData }
    }

    pub fn pair(a: Handle<'b>, b: Handle<'b>) -> Self {
        Kind { tag: Tag::Pair(a, b), _invariant: PhantomData }
    }

    /// The sum of the leaves below: a read of the whole structure, with no relabel anywhere.
    pub fn sum(&self) -> i32 {
        match &self.tag {
            Tag::Leaf(value) => *value,
            Tag::Pair(a, b) => a.kind().sum() + b.kind().sum(),
        }
    }
}

pub struct Node<'b> {
    kind: Kind<'b>,
}

impl Drop for Node<'_> {
    fn drop(&mut self) {
        FREED.fetch_add(1, Ordering::Relaxed);
    }
}

/// A handle: `Copy`, no count. Its lifetime is the epoch. The field is private, so only the pool makes one.
#[derive(Clone, Copy)]
pub struct Handle<'b>(&'b Node<'b>);

impl<'b> Handle<'b> {
    pub fn kind(self) -> &'b Kind<'b> {
        &self.0.kind
    }
}

/// What the pool holds, typed by the lifetime it is read at. At rest it is `Store<'static>`.
struct Store<'b> {
    /// Every node that is alive.
    nodes: Mutex<Vec<Arc<Node<'b>>>>,
    /// The roots that survive a sweep: the memos.
    memos: Mutex<Vec<Handle<'b>>>,
}

/// A name for a memo, with no lifetime: it is stored anywhere, across epochs and threads.
#[derive(Clone, Copy, Debug)]
pub struct MemoId(u32);

/// The owner of the pool. It outlives every epoch, as the database does.
pub struct Host {
    store: Store<'static>,
}

/// One epoch's view. `'b` is the epoch, fresh for each call of [`Host::epoch`] and invariant.
pub struct Epoch<'b> {
    store: &'b Store<'b>,
}

impl Host {
    pub fn new() -> Self {
        Host { store: Store { nodes: Mutex::default(), memos: Mutex::default() } }
    }

    /// Reads the pool for one epoch. `'b` is fresh, and what is made in `f` cannot leave it.
    ///
    /// This is the one relabel. It is sound because of what the types around it say:
    /// - only [`Epoch::alloc`] makes a [`Handle`], so every handle `Store<'b>` can hold names a node that the store
    ///   itself owns (`Stored`);
    /// - the store is borrowed shared for all of `'b`, and a sweep needs `&mut Host`, so no handle of `'b` is alive
    ///   when nodes are freed (`Excluded`);
    /// - the nodes that survive a sweep are the ones reached from the memos, which is what keeps every handle
    ///   in `Store<'static>` valid between epochs (`Reached`).
    pub fn epoch<'x, R>(&'x self, f: impl for<'b> FnOnce(&Epoch<'b>) -> R) -> R {
        // SAFETY: see above. The layout of `Store<'b>` does not depend on `'b`.
        let store = unsafe { std::mem::transmute::<&'x Store<'static>, &'x Store<'x>>(&self.store) };
        f(&Epoch { store })
    }

    /// Frees what no memo reaches. It needs `&mut self`, so no epoch is open: no handle of any `'b` exists.
    pub fn sweep(&mut self) -> usize {
        let memos = self.store.memos.get_mut().unwrap().clone();
        let mut reached: Vec<*const Node<'static>> = Vec::new();
        let mut work = memos;
        while let Some(handle) = work.pop() {
            let address = handle.0 as *const Node<'static>;
            if reached.contains(&address) {
                continue;
            }
            reached.push(address);
            if let Tag::Pair(a, b) = &handle.kind().tag {
                work.push(*a);
                work.push(*b);
            }
        }
        let nodes = self.store.nodes.get_mut().unwrap();
        let before = nodes.len();
        // Dropping the `Arc` frees the node. Nothing can hold a handle to it: no epoch is open, and every memo's
        // closure is in `reached`.
        nodes.retain(|node| reached.contains(&Arc::as_ptr(node)));
        before - nodes.len()
    }

    pub fn len(&mut self) -> usize {
        self.store.nodes.get_mut().unwrap().len()
    }
}

impl<'b> Epoch<'b> {
    fn alloc(&self, kind: Kind<'b>) -> Handle<'b> {
        let node = Arc::new(Node { kind });
        // SAFETY: the `Arc` goes into the store and is dropped only by `sweep`, which needs `&mut Host`, and this
        // epoch holds `&Host` for all of `'b`. So the node outlives `'b`, and its address does not move.
        let handle = Handle(unsafe { &*Arc::as_ptr(&node) });
        self.store.nodes.lock().unwrap().push(node);
        handle
    }

    pub fn leaf(&self, value: i32) -> Handle<'b> {
        self.alloc(Kind::leaf(value))
    }

    pub fn pair(&self, a: Handle<'b>, b: Handle<'b>) -> Handle<'b> {
        self.alloc(Kind::pair(a, b))
    }

    /// Keeps `handle` across a sweep: the memo table is the root set.
    pub fn remember(&self, handle: Handle<'b>) -> MemoId {
        let mut memos = self.store.memos.lock().unwrap();
        memos.push(handle);
        MemoId((memos.len() - 1) as u32)
    }

    /// A memo, read in this epoch.
    pub fn recall(&self, id: MemoId) -> Handle<'b> {
        self.store.memos.lock().unwrap()[id.0 as usize]
    }
}
