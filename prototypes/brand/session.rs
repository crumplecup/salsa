//! Option 2: the long-lived host and its snapshots are unbranded and `'static`; a brand exists only
//! for the length of a session, which a job opens on the snapshot it was given.
#![allow(dead_code)]

use std::marker::PhantomData;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_NONCE: AtomicU64 = AtomicU64::new(1);

struct Shared {
    nonce: u64,
    inputs: Mutex<Vec<i32>>,
}

/// The owner: lives as long as the process, as `AnalysisHost` does.
pub struct Host(Arc<Shared>);

/// An owned, `'static`, `Send` view: what a `'static` thread pool is given.
#[derive(Clone)]
pub struct Snapshot(Arc<Shared>);

/// Stored anywhere, across sessions and threads: it names an input and the database it is of.
#[derive(Clone, Copy, Debug)]
pub struct RawCell {
    id: u32,
    nonce: u64,
}

#[derive(Clone, Copy)]
struct Brand<'b>(PhantomData<fn(&'b ()) -> &'b ()>);

/// One session's view. `'b` is fresh for each `session` call and invariant.
pub struct Session<'b> {
    shared: &'b Shared,
    _brand: Brand<'b>,
}

/// Of one session, and only valid inside it.
#[derive(Clone, Copy)]
pub struct Cell<'b> {
    id: u32,
    _brand: Brand<'b>,
}

impl<'b> Cell<'b> {
    pub fn is_branded(&self) -> bool {
        true
    }
}

#[derive(Debug)]
pub struct Foreign;

impl Host {
    pub fn new() -> Self {
        Host(Arc::new(Shared {
            nonce: NEXT_NONCE.fetch_add(1, Ordering::Relaxed),
            inputs: Mutex::default(),
        }))
    }
    pub fn snapshot(&self) -> Snapshot {
        Snapshot(self.0.clone())
    }
    pub fn new_cell(&self, value: i32) -> RawCell {
        let mut inputs = self.0.inputs.lock().unwrap();
        inputs.push(value);
        RawCell { id: (inputs.len() - 1) as u32, nonce: self.0.nonce }
    }
    pub fn set(&mut self, cell: RawCell, value: i32) {
        assert_eq!(cell.nonce, self.0.nonce);
        self.0.inputs.lock().unwrap()[cell.id as usize] = value;
    }
}

impl Snapshot {
    /// The bubble: handles made inside are of this session and cannot leave it.
    pub fn session<R>(&self, f: impl for<'b> FnOnce(&Session<'b>) -> R) -> R {
        f(&Session { shared: &self.0, _brand: Brand(PhantomData) })
    }
}

impl<'b> Session<'b> {
    /// The door: the one runtime check, where an unbranded name becomes a branded handle.
    pub fn adopt(&self, raw: RawCell) -> Result<Cell<'b>, Foreign> {
        if raw.nonce == self.shared.nonce {
            Ok(Cell { id: raw.id, _brand: Brand(PhantomData) })
        } else {
            Err(Foreign)
        }
    }
    pub fn nonce(&self) -> u64 {
        self.shared.nonce
    }
    /// Back out of the bubble, to be stored.
    pub fn raw(&self, cell: Cell<'b>) -> RawCell {
        RawCell { id: cell.id, nonce: self.shared.nonce }
    }
    /// No check: the handle's type says it is of this session.
    pub fn get(&self, cell: Cell<'b>) -> i32 {
        self.shared.inputs.lock().unwrap()[cell.id as usize]
    }
}
