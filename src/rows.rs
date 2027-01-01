//! Rows: byte strings that the values of a save share.
//!
//! A value that is saved can have the same part many times over: the type of a variable is written out in full wherever it
//! is the type of one, and a program has a few thousand types and a few hundred thousand variables. Compression does not
//! take that out: what repeats is far apart, and a compressor still has to be run over all of it by a restore. A *row* is a part
//! that the code that writes a value gave a name to instead of writing it out (see [`intern`]): the first time, the bytes
//! go to a table of the saved state, and each time after, only the number of the row is written. The code that reads the
//! value gives the number back ([`read`]) and gets the bytes.
//!
//! What a row holds is for the code that makes it to say: Salsa keeps bytes. A row may name other rows, which were made before
//! it, so a type is a row of the rows of the types it is made of.
//!
//! # What holds
//!
//! * The table only grows. A row's number is the same from when it is made to when the table is dropped, in every state
//!   that has it, so the bytes of a value that was saved can be kept as they are by a state that is saved again (a memo
//!   that was restored and was not read is written as the bytes it had), and a chunk of a file that has rows in it is the
//!   same chunk in the file after.
//! * A row is immutable, and the table is read with no more than a shared lock for the time it takes to find the page a row
//!   is in, so values that are decoded at once on many threads read it at once.
//! * Rows are numbered in the order they are first asked for. Saving asks in one order (the ingredients, and the memos of
//!   each, in the order they are saved in), so the same state is saved as the same bytes.
//! * Rows are used for the values of memos only: they are what is read when a value is, which is after a restore, and a restore
//!   has the table by then. What is restored when its ingredient is (an input, a tracked or interned struct) is written in
//!   full.
//!
//! # Where it lives
//!
//! The table is an ingredient of every database that persists (the last one, so it is saved after the values that make its rows
//! and restored after the memos that name them), saved as pages: runs of rows with numbers one after another. A save that made
//! rows adds a page to the file and leaves the pages of the last save where they are.

use crate::Database;
use parking_lot::RwLock;
use std::cell::RefCell;
use std::sync::Arc;

use crate::hash::FxHashMap;

/// A page of the table is cut when it holds this many bytes: a chunk of a file is a number of pages, and what is read or
/// kept is a chunk.
const PAGE_BYTES: usize = 1 << 20;

/// The number of a row in the table of the state it was made in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RowId(u32);

impl RowId {
    /// The row with this number. Only a number that [`RowId::get`] gave is the number of a row.
    pub const fn new(number: u32) -> Self {
        Self(number)
    }

    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Rows with numbers one after another, which is what is saved at once and, as a chunk, what a restore reads at once.
#[derive(Debug)]
struct Page {
    first: u32,
    /// Where each row ends in `bytes`.
    ends: Box<[u32]>,
    bytes: Box<[u8]>,
    /// What the code that reads rows made of each (see [`RowReader::cached`]), set once and read by every thread with no lock: made when
    /// a row of the page is first made into something.
    made: std::sync::OnceLock<Box<[Made]>>,
}

/// What was made of a row: set once, and then read by anything that asks.
type Made = std::sync::OnceLock<Arc<dyn std::any::Any + Send + Sync>>;

impl Page {
    fn count(&self) -> u32 {
        self.ends.len() as u32
    }

    /// Whether the page has the row.
    fn has(&self, number: u32) -> bool {
        number >= self.first && number - self.first < self.count()
    }

    /// What was made of the row `number` of this page.
    fn made(&self, number: u32) -> Option<&Made> {
        self.made
            .get_or_init(|| (0..self.ends.len()).map(|_| Made::new()).collect())
            .get((number - self.first) as usize)
    }

    fn row(&self, number: u32) -> &[u8] {
        let at = (number - self.first) as usize;
        let start = if at == 0 {
            0
        } else {
            self.ends[at - 1] as usize
        };
        &self.bytes[start..self.ends[at] as usize]
    }

    /// The bytes a page is saved as: how many rows, where each ends, and what they hold. Numbers are little-endian.
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + 4 * self.ends.len() + self.bytes.len());
        out.extend_from_slice(&self.count().to_le_bytes());
        for end in &*self.ends {
            out.extend_from_slice(&end.to_le_bytes());
        }
        out.extend_from_slice(&self.bytes);
        out
    }

    fn decode(first: u32, data: &[u8]) -> Result<Self, &'static str> {
        let (count, rest) = data
            .split_first_chunk::<4>()
            .ok_or("a page of rows is cut short")?;
        let count = u32::from_le_bytes(*count) as usize;
        let ends_len = count
            .checked_mul(4)
            .filter(|len| *len <= rest.len())
            .ok_or("a page of rows says it has more rows than it has bytes")?;
        let (ends, bytes) = rest.split_at(ends_len);
        let ends: Box<[u32]> = ends
            .as_chunks::<4>()
            .0
            .iter()
            .map(|end| u32::from_le_bytes(*end))
            .collect();
        let mut previous = 0;
        for &end in &*ends {
            if end < previous {
                return Err("the rows of a page end out of order");
            }
            previous = end;
        }
        if previous as usize != bytes.len() {
            return Err("the rows of a page do not end where its bytes do");
        }
        first
            .checked_add(count as u32)
            .ok_or("a page of rows has numbers past the last")?;
        Ok(Self {
            first,
            ends,
            bytes: bytes.into(),
            made: std::sync::OnceLock::new(),
        })
    }
}

/// Rows made since the last that a page was made of: not in a file yet.
#[derive(Debug, Default)]
struct Pending {
    ends: Vec<u32>,
    bytes: Vec<u8>,
}

impl Pending {
    fn push(&mut self, row: &[u8]) {
        self.bytes.extend_from_slice(row);
        self.ends
            .push(u32::try_from(self.bytes.len()).expect("fewer than 4 GiB of rows are made"));
    }

    fn row(&self, at: usize) -> Option<&[u8]> {
        let end = *self.ends.get(at)? as usize;
        let start = if at == 0 {
            0
        } else {
            self.ends[at - 1] as usize
        };
        Some(&self.bytes[start..end])
    }

    /// The rows as pages that start at `first`, each of about [`PAGE_BYTES`].
    fn pages(&self, first: u32) -> Vec<Page> {
        let mut pages = Vec::new();
        let (mut from, mut start) = (0, 0usize);
        for (at, &end) in self.ends.iter().enumerate() {
            let last = at + 1 == self.ends.len();
            if end as usize - start >= PAGE_BYTES || last {
                let base = if from == 0 {
                    0
                } else {
                    self.ends[from - 1] as usize
                };
                pages.push(Page {
                    first: first + from as u32,
                    ends: self.ends[from..=at]
                        .iter()
                        .map(|end| end - base as u32)
                        .collect(),
                    bytes: self.bytes[base..end as usize].into(),
                    made: std::sync::OnceLock::new(),
                });
                from = at + 1;
                start = end as usize;
            }
        }
        pages
    }
}

/// Where the rows that are equal are found: by a hash of their bytes. Built when the table is first asked to make a row, which a
/// state that is only read never does.
#[derive(Debug, Default)]
struct Index {
    /// The newest row of each hash.
    heads: FxHashMap<u64, u32>,
    /// For each row, the row before it of its hash, or `NONE`.
    chain: Vec<u32>,
}

const NONE: u32 = u32::MAX;

impl Index {
    fn insert(&mut self, hash: u64, number: u32) {
        debug_assert_eq!(self.chain.len(), number as usize);
        let before = self.heads.insert(hash, number).unwrap_or(NONE);
        self.chain.push(before);
    }
}

fn hash_of(bytes: &[u8]) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    hasher.write(bytes);
    hasher.write_usize(bytes.len());
    hasher.finish()
}

#[derive(Debug, Default)]
struct Inner {
    /// The rows that are in a file, as pages in order: shared with the readers that were made since the last page was added, which find
    /// a row in them with no lock.
    pages: Arc<Vec<Arc<Page>>>,
    /// How many rows the pages have.
    len: u32,
    pending: Pending,
    index: Option<Index>,
}

impl Inner {
    fn row(&self, number: u32) -> Option<&[u8]> {
        if number < self.len {
            let at = self
                .pages
                .partition_point(|page| page.first + page.count() <= number);
            Some(self.pages[at].row(number))
        } else {
            self.pending.row((number - self.len) as usize)
        }
    }

    fn total(&self) -> u32 {
        self.len + self.pending.ends.len() as u32
    }

    /// The row that has `bytes`, of the hash `hash` of them, if the index is built and there is one.
    fn find(&self, hash: u64, bytes: &[u8]) -> Option<u32> {
        let index = self.index.as_ref()?;
        let mut at = index.heads.get(&hash).copied().unwrap_or(NONE);
        while at != NONE {
            if self.row(at) == Some(bytes) {
                return Some(at);
            }
            at = index.chain[at as usize];
        }
        None
    }

    fn ensure_index(&mut self) {
        if self.index.is_some() {
            return;
        }
        let mut index = Index::default();
        index.chain.reserve(self.total() as usize);
        for number in 0..self.total() {
            let row = self
                .row(number)
                .expect("every number below the total is a row");
            index.insert(hash_of(row), number);
        }
        self.index = Some(index);
    }
}

/// How many parts what a table keeps for the code that reads and writes is in, each with a lock of its own: threads that save or read at
/// once ask about different things, and meet in a lock only where the things are in the same part.
const SHARDS: usize = 64;

/// What a save decided of the things it met, by kind and address: a row, or that the thing is too small to be one (`INLINE`).
type Decisions = FxHashMap<(std::any::TypeId, usize), u32>;

/// The decision that a thing is too small to be a row (a row number is less than this, see `NONE`).
const INLINE: u32 = u32::MAX;

/// The rows of a database: see the [module](self).
pub struct RowTable {
    inner: RwLock<Inner>,
    /// What the saves of the table decided of what they met (see [`RowWriter::known`]).
    decided: Box<[RwLock<Decisions>]>,
}

impl Default for RowTable {
    fn default() -> Self {
        Self {
            inner: RwLock::default(),
            decided: (0..SHARDS).map(|_| RwLock::default()).collect(),
        }
    }
}

/// Where a thing that is at `address` is decided: threads that save at once meet things at different addresses.
fn shard_of(address: usize) -> usize {
    (((address >> 3) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - SHARDS.trailing_zeros()))
        as usize
}

impl std::fmt::Debug for RowTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RowTable")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

impl RowTable {
    /// A table with no rows, for a state that is saved or restored outside a database (a test of how a value is written, say).
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn read_inner(&self) -> parking_lot::RwLockReadGuard<'_, Inner> {
        self.inner.read()
    }

    fn write_inner(&self) -> parking_lot::RwLockWriteGuard<'_, Inner> {
        self.inner.write()
    }

    /// The number of the row that holds `bytes`: the one that does, or a new one.
    ///
    /// A row that is there is found with the table held for reading, and the hash of the bytes is made before any lock is: saves on
    /// many threads meet the same rows again and again, and only the first to make one has the table to itself.
    pub(crate) fn intern(&self, bytes: &[u8]) -> RowId {
        let hash = hash_of(bytes);
        if let Some(found) = self.read_inner().find(hash, bytes) {
            return RowId(found);
        }
        let mut inner = self.write_inner();
        inner.ensure_index();
        // Another thread may have made it since the table was read.
        if let Some(found) = inner.find(hash, bytes) {
            return RowId(found);
        }
        let number = inner.total();
        assert!(number < NONE, "fewer than 2^32 rows are made");
        inner.pending.push(bytes);
        inner
            .index
            .as_mut()
            .expect("built above")
            .insert(hash, number);
        RowId(number)
    }

    /// What the row holds, if there is one of that number.
    pub(crate) fn read<R>(&self, row: RowId, then: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let page = {
            let inner = self.read_inner();
            if row.0 < inner.len {
                let at = inner
                    .pages
                    .partition_point(|page| page.first + page.count() <= row.0);
                Arc::clone(&inner.pages[at])
            } else {
                // A row that no file has yet: only a value that was made in this process names it, and it is not decoded from
                // bytes. It is copied so that `then` may read other rows.
                let copy = inner.row(row.0)?.to_vec();
                drop(inner);
                return Some(then(&copy));
            }
        };
        Some(then(page.row(row.0)))
    }

    /// What the save that is over decided of what it met is forgotten: it was of where things were, which is not where they are
    /// when the next save is made, and was held for the many millions of them there are.
    pub(crate) fn forget_decided(&self) {
        for shard in &*self.decided {
            let mut shard = shard.write();
            shard.clear();
            shard.shrink_to_fit();
        }
    }

    /// What a save decided of the thing of kind `kind` at `address`: `Some(INLINE)` if it is too small to be a row.
    fn decision(&self, kind: std::any::TypeId, address: usize) -> Option<u32> {
        self.decided[shard_of(address)]
            .read()
            .get(&(kind, address))
            .copied()
    }

    fn decide(&self, kind: std::any::TypeId, address: usize, value: u32) {
        self.decided[shard_of(address)]
            .write()
            .entry((kind, address))
            .or_insert(value);
    }

    /// Whether rows were made that no file has.
    pub(crate) fn has_pending(&self) -> bool {
        !self.read_inner().pending.ends.is_empty()
    }

    /// How many rows there are.
    pub(crate) fn len(&self) -> u32 {
        self.read_inner().total()
    }

    /// The rows that a file has now: the pending ones are written, so they are pages. A save does this once it is written; a table that
    /// is used with no database does it where it stands for a state that was restored (whose rows are all pages, which is what
    /// [`RowReader::cached`] keeps what it makes of).
    pub fn promote(&self) {
        let mut inner = self.write_inner();
        if inner.pending.ends.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut inner.pending);
        for page in pending.pages(inner.len) {
            inner.len += page.count();
            Arc::make_mut(&mut inner.pages).push(Arc::new(page));
        }
    }

    /// What a save writes: for each page of the file, then for each page of what is pending, the number of its first row and its bytes.
    fn pages_to_save(&self) -> (Vec<(u32, Vec<u8>)>, usize) {
        let inner = self.read_inner();
        let mut pages: Vec<(u32, Vec<u8>)> = inner
            .pages
            .iter()
            .map(|page| (page.first, page.encode()))
            .collect();
        let promoted = pages.len();
        pages.extend(
            inner
                .pending
                .pages(inner.len)
                .iter()
                .map(|page| (page.first, page.encode())),
        );
        (pages, promoted)
    }

    /// The table a state was restored as: the pages it had, one after the other.
    fn from_pages(pages: Vec<Page>) -> Self {
        let len = pages.last().map_or(0, |page| page.first + page.count());
        Self {
            inner: RwLock::new(Inner {
                pages: Arc::new(pages.into_iter().map(Arc::new).collect()),
                len,
                pending: Pending::default(),
                index: None,
            }),
            decided: (0..SHARDS).map(|_| RwLock::default()).collect(),
        }
    }
}

static WRITING_ENABLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether the saves of this process make rows (they do, unless this was turned off): a value that is saved is written in full where
/// they do not. For measuring what rows cost and save, as the same work in the same binary with and without them; the state it
/// leaves is a state that has no rows, which restores as any other.
pub fn set_writing(enabled: bool) {
    WRITING_ENABLED.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the saves of this process make rows: see [`set_writing`].
pub(crate) fn writing_enabled() -> bool {
    WRITING_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

/// What a save decided of a thing that it met (see [`RowWriter::known`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// No rows are being made: write the thing in full.
    NoRows,
    /// Nothing was decided of the thing yet: decide, and [`RowWriter::remember`] it.
    Unknown,
    /// It is too small to be a row, and is written in full wherever it is met.
    Inline,
    /// It is this row, wherever it is met.
    Row(RowId),
}

// ---------------------------------------------------------------------------------------------------------------------
// The capabilities of a save and of a read
// ---------------------------------------------------------------------------------------------------------------------

/// What the code that saves a value is given to make rows with: the table of the database it is saving, for as long as `'t` is.
///
/// This is the context that [`Persist::save`](crate::Persist::save) takes in place of the thread's scope: a value that is
/// saved is given the writer of the save, and passes it to the parts that it is made of, so the parts cannot be written to the table of
/// another save, and a value that is written with no table is written with no writer.
pub struct RowWriter<'t> {
    table: &'t RowTable,
    /// Whether rows are made: they are not where a save turned them off ([`set_writing`]) or where the save has no table.
    enabled: bool,
    /// What this save has decided of the things it met, by kind and address: found without asking the table's lock.
    decided: RefCell<Decisions>,
}

impl<'t> RowWriter<'t> {
    /// A writer into `table`. `None` has the writer write everything in full.
    pub(crate) fn new(table: Option<&'t RowTable>) -> RowWriter<'t> {
        static NONE: std::sync::OnceLock<RowTable> = std::sync::OnceLock::new();
        RowWriter {
            enabled: table.is_some() && writing_enabled(),
            table: table.unwrap_or_else(|| NONE.get_or_init(RowTable::default)),
            decided: RefCell::default(),
        }
    }

    /// A writer that has no table: what is written with it is written in full.
    pub fn into_nothing() -> RowWriter<'static> {
        RowWriter::new(None)
    }

    /// A writer into `table`, for a state that is saved outside a database (a test of how a value is written, say).
    pub fn into_table(table: &'t RowTable) -> RowWriter<'t> {
        Self::new(Some(table))
    }

    /// Whether [`intern`](Self::intern) gives rows: what is worth writing as a row is a question that costs something to ask, and
    /// is not asked where there is no table.
    pub fn is_writing(&self) -> bool {
        self.enabled
    }

    /// The number of a row that holds `bytes`, made if there is none: `None` where rows are not made, where what is written has to
    /// be the whole of it. A value that is written with rows must be read with them.
    pub fn intern(&self, bytes: &[u8]) -> Option<RowId> {
        self.enabled.then(|| self.table.intern(bytes))
    }

    /// What this save decided of the thing of kind `K` that is at `address`: what the things of a kind that are met many times in
    /// the values of a save are asked about each time, and a row is made for one the first time. A kind is a type that names what is
    /// remembered (the type that is interned, say), so that things of different kinds that are at one address do not meet.
    ///
    /// ```ignore
    /// match rows.known::<Name>(address) {
    ///     Known::Row(row) => /* write the number */,
    ///     Known::Inline | Known::NoRows => /* write it in full */,
    ///     Known::Unknown => { /* make its bytes, rows.intern them, rows.remember the answer, write as above */ }
    /// }
    /// ```
    pub fn known<K: 'static>(&self, address: usize) -> Known {
        if !self.enabled {
            return Known::NoRows;
        }
        let kind = std::any::TypeId::of::<K>();
        // What this save has of the answer is found without a lock that other threads write.
        if let Some(&value) = self.decided.borrow().get(&(kind, address)) {
            return Self::known_of(value);
        }
        match self.table.decision(kind, address) {
            None => Known::Unknown,
            Some(value) => {
                self.decided.borrow_mut().insert((kind, address), value);
                Self::known_of(value)
            }
        }
    }

    fn known_of(value: u32) -> Known {
        if value == INLINE {
            Known::Inline
        } else {
            Known::Row(RowId(value))
        }
    }

    /// What was decided of the thing of kind `K` at `address`: that it is `row`, or that it is too small to be one (`None`). It is held
    /// until the save is over, which holds the things, so that the address is the thing's for as long as it is remembered.
    pub fn remember<K: 'static>(&self, address: usize, row: Option<RowId>) {
        if !self.enabled {
            return;
        }
        let kind = std::any::TypeId::of::<K>();
        let value = row.map_or(INLINE, |row| row.0);
        self.table.decide(kind, address, value);
        self.decided.borrow_mut().insert((kind, address), value);
    }
}

/// What the code that reads a value is given to find rows with: the table of the database that it is reading, for as long as `'t` is.
pub struct RowReader<'t> {
    table: &'t RowTable,
    /// The pages that the table had when the reader was made: a row of a file is found in them with no lock, and what is made of it is
    /// kept in its page, set once.
    pages: Arc<Vec<Arc<Page>>>,
}

impl<'t> RowReader<'t> {
    pub(crate) fn new(table: &'t RowTable) -> RowReader<'t> {
        RowReader {
            pages: Arc::clone(&table.read_inner().pages),
            table,
        }
    }

    /// A reader of `table`, for a state that is restored outside a database.
    pub fn of_table(table: &'t RowTable) -> RowReader<'t> {
        Self::new(table)
    }

    /// The evidence that what is read with this reader is held by a memo or by the fields of an interned value, which the walk of the database
    /// finds the handles of: what a handle is made from when it is read (see [`Persist`](crate::Persist)).
    pub const fn evidence(&self) -> crate::Restoring {
        crate::Restoring::of_a_reader()
    }

    /// The page of the file that has the row, if there is one.
    fn page_of(&self, row: RowId) -> Option<&Arc<Page>> {
        let at = self
            .pages
            .partition_point(|page| page.first + page.count() <= row.0);
        self.pages.get(at).filter(|page| page.has(row.0))
    }

    /// What the row `row` holds, given to `then`: `None` if it has no such row, which a value that was not made by a save of this state
    /// or one that it was restored from does not name.
    pub fn read<R>(&self, row: RowId, then: impl FnOnce(&[u8]) -> R) -> Option<R> {
        match self.page_of(row) {
            Some(page) => Some(then(page.row(row.0))),
            // Not in a file when this reader was made: the table has it, if it has it at all.
            None => self.table.read(row, then),
        }
    }

    /// What `make` makes of the bytes of the row `row`, made once for the database and kept: the same as [`read`](Self::read) for a row
    /// that is read once, and a row that a thousand values name is made into what it stands for the first time and cloned after. `T` is
    /// what the code that reads the row means by it (a type, say, that the bytes say how to build and that is interned when built). `None`
    /// as `read` says it, or if `make` says so.
    ///
    /// `make` runs where no lock is held, and may read other rows. Two threads that ask at once may both make it: they make the same
    /// thing, and one is kept. A row that is found again is read from memory that nothing writes, so threads that read the same rows do
    /// not wait for each other.
    pub fn cached<T: Clone + Send + Sync + 'static>(
        &self,
        row: RowId,
        make: impl FnOnce(&[u8]) -> Option<T>,
    ) -> Option<T> {
        let Some(page) = self.page_of(row) else {
            // A row that no file has yet: only a value that was made in this process names it, and it is not kept.
            return self.table.read(row, make)?;
        };
        let slot = page.made(row.0)?;
        if let Some(found) = slot.get() {
            return match found.downcast_ref::<T>() {
                Some(value) => Some(value.clone()),
                // Another kind of thing was made of this row: not kept.
                None => make(page.row(row.0)),
            };
        }
        let value = make(page.row(row.0))?;
        // Another thread may have set it since: what it set is the same, and is the one that is kept.
        let _ = slot.set(Arc::new(value.clone()));
        Some(value)
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The table as an ingredient of the database
// ---------------------------------------------------------------------------------------------------------------------

use std::fmt;

use crate::function::VerifyResult;
use crate::hash::{FxHashSet, FxIndexSet};
use crate::ingredient::{Ingredient, Location};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{DatabaseKeyIndex, Id, Revision};

/// The rows of a database, saved and restored as an ingredient: after the values that name them when saving, and after the memos
/// that hold those values when restoring (a value is not decoded until something reads it).
pub(crate) struct RowsIngredient {
    index: IngredientIndex,
    table: Arc<RowTable>,
}

impl RowsIngredient {
    pub(crate) fn new(index: IngredientIndex) -> Self {
        Self {
            index,
            table: Arc::default(),
        }
    }

    fn of<Db: Database>(zalsa: &Zalsa<Db>) -> &Self {
        zalsa.universal().rows()
    }

    /// The table of the database `zalsa` is the storage of.
    pub(crate) fn table_of<Db: Database>(zalsa: &Zalsa<Db>) -> Arc<RowTable> {
        Arc::clone(&Self::of(zalsa).table)
    }
}

impl fmt::Debug for RowsIngredient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RowsIngredient")
            .field("index", &self.index)
            .finish()
    }
}

impl<Db: Database> Ingredient<Db> for RowsIngredient {
    #[cfg(feature = "persistence")]
    type Kept = ();

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    type Key = crate::table::column::Erased;

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_kept_fields(&self) {}

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        self.collect_edges(reader, edge, serialized_edges, flattener);
        true
    }

    fn flatten_cycle_head_dependencies(
        &self,
        zalsa: &Zalsa<Db>,
        _round: Option<&crate::round::Round<'_, Db>>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        self.flatten_cycle_head(zalsa, id, flattened_input_outputs, seen);
        true
    }

    fn location(&self) -> &'static Location {
        &const {
            Location {
                file: file!(),
                line: line!(),
            }
        }
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.index
    }

    fn maybe_changed_after(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        _input: Id<Self::Key>,
        _revision: Revision,
    ) -> VerifyResult {
        // Nothing depends on a row: a value that names one is a value, and is as current as the memo that has it.
        VerifyResult::unchanged()
    }

    fn fmt_index(&self, index: Id, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(fmt, "rows({index:?})")
    }

    fn debug_name(&self) -> &'static str {
        "rows"
    }

    fn is_persistable(&self) -> bool {
        true
    }

    /// Saved where there are memos to save (a value that names rows is a memo's), and where a state that was restored had rows. Whether
    /// the values name any is not known until they are written, and the header of a state says which ingredients it has before
    /// that, so it is saved whether or not they will: a table that has no rows is an empty map.
    fn should_serialize(&self, zalsa: &Zalsa<Db>) -> bool {
        self.table.len() > 0
            || zalsa.ingredients().any(|ingredient| {
                ingredient.jar_kind() == JarKind::TrackedFn && ingredient.should_serialize()
            })
    }

    fn serialize<'db, S: serde::Serializer>(
        &'db self,
        inspection: crate::zalsa::IngredientInspection<'db, Db>,
        form: crate::blob::Form,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let (pages, promoted) = self.table.pages_to_save();
        let plan = inspection.storage().chunk_plan_of(self.index);
        serde::Serialize::serialize(
            &SerializeRows {
                pages,
                promoted,
                plan,
                form,
            },
            serializer,
        )
    }

    fn deserialize<'de, D: serde::Deserializer<'de>>(
        &mut self,
        zalsa: crate::zalsa::Decoding<'_, Db>,
        deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        let mut pages = Vec::new();
        let restored = serde::de::DeserializeSeed::deserialize(
            DeserializeRows {
                pages: &mut pages,
                form: zalsa.frame().form(),
            },
            deserializer,
        )?;
        if restored.is_ok() {
            self.table = Arc::new(RowTable::from_pages(pages));
        }
        Ok(restored)
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Rows
    }

    fn keys_are_slots(&self) -> bool {
        false
    }

    fn field_changed_at(&self, _zalsa: &Zalsa<Db>, _id: Id) -> Option<Revision> {
        None
    }
}

impl RowsIngredient {
    fn collect_edges<Db: Database>(
        &self,
        _reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) {
        serialized_edges.insert(edge);
    }

    fn flatten_cycle_head<Db: Database>(
        &self,
        _zalsa: &Zalsa<Db>,
        _id: Id,
        _flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
    }
}

impl<Db: Database> crate::ingredient::PersistIngredient<Db> for RowsIngredient {
    /// Nothing is pending: what the table holds is what a file has.
    fn unchanged_since_restore(&self) -> bool {
        !self.table.has_pending()
    }

    /// The rows that were made are in the file that was written (or were restored from one): they are pages now.
    fn mark_restored(&self) {
        self.table.promote();
    }

    fn copy_restore_configuration(&self, _target: &mut Self) {}
}

/// What is saved: the pages, each as an entry keyed by the number of its first row. A page that a file already has, as the plan
/// says how the last state cut the entries, is a marker (see [`crate::chunks`]) for the chunk it is in.
struct SerializeRows {
    pages: Vec<(u32, Vec<u8>)>,
    /// How many of the pages are in a file: the others were made since.
    promoted: usize,
    plan: Option<Arc<Vec<crate::chunks::PlannedChunk>>>,
    /// The form the entries are saved in, which the state being saved says.
    form: crate::blob::Form,
}

/// The bytes of a page, which are bytes to the format and not a list of numbers.
struct PageBytes<'a>(&'a [u8]);

impl serde::Serialize for PageBytes<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

impl serde::Serialize for SerializeRows {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut writer = crate::blob::Writer::new(self.form);
        let keys: Vec<String> = self
            .pages
            .iter()
            .map(|(first, _)| crate::chunks::number_key(u64::from(*first)))
            .collect();
        // For each run of the pages, the chunk of the plan it is, or else one page.
        let mut runs: Vec<(usize, Option<usize>)> = Vec::new();
        if let Some(plan) = self.plan.as_ref().filter(|plan| !plan.is_empty()) {
            let first: FxHashMapStr<'_> = plan
                .iter()
                .enumerate()
                .map(|(index, chunk)| (chunk.first_key.as_str(), index))
                .collect();
            let mut at = 0;
            while at < self.pages.len() {
                if at < self.promoted
                    && let Some(&index) = first.get(keys[at].as_str())
                {
                    let chunk = &plan[index];
                    let end =
                        at.saturating_add(usize::try_from(chunk.entries).unwrap_or(usize::MAX));
                    if end <= self.promoted
                        && crate::chunks::key_digest(keys[at..end].iter().map(String::as_str))
                            == chunk.keys
                    {
                        runs.push((at, Some(index)));
                        at = end;
                        continue;
                    }
                }
                runs.push((at, None));
                at += 1;
            }
        } else {
            runs.extend((0..self.pages.len()).map(|at| (at, None)));
        }

        let mut map = serializer.serialize_map(Some(runs.len()))?;
        for (at, reused) in runs {
            if let Some(index) = reused {
                map.serialize_entry(&format!("{}{index}", crate::chunks::REUSED_PREFIX), &())?;
                continue;
            }
            let (first, bytes) = &self.pages[at];
            writer.entry(
                &mut map,
                &u64::from(*first),
                &PageBytes(bytes),
                serde::ser::Error::custom,
            )?;
        }
        map.end()
    }
}

type FxHashMapStr<'a> = crate::hash::FxHashMap<&'a str, usize>;

/// The bytes of a page, as the format gives them.
struct PageBuf(Vec<u8>);

impl<'de> serde::Deserialize<'de> for PageBuf {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = PageBuf;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("the bytes of a page of rows")
            }

            fn visit_bytes<E: serde::de::Error>(self, bytes: &[u8]) -> Result<PageBuf, E> {
                Ok(PageBuf(bytes.to_vec()))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, bytes: Vec<u8>) -> Result<PageBuf, E> {
                Ok(PageBuf(bytes))
            }

            // A format that has no bytes writes them as a list of numbers.
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<PageBuf, A::Error> {
                let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(byte) = seq.next_element::<u8>()? {
                    bytes.push(byte);
                }
                Ok(PageBuf(bytes))
            }
        }

        deserializer.deserialize_bytes(Visitor)
    }
}

struct DeserializeRows<'a> {
    pages: &'a mut Vec<Page>,
    form: crate::blob::Form,
}

impl<'de> serde::de::DeserializeSeed<'de> for DeserializeRows<'_> {
    type Value = crate::restore::Restored;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> serde::de::Visitor<'de> for DeserializeRows<'_> {
    type Value = crate::restore::Restored;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a map of pages of rows")
    }

    fn visit_map<M: serde::de::MapAccess<'de>>(self, access: M) -> Result<Self::Value, M::Error> {
        use serde::de::Error;
        crate::restore::draining_map(access, |mut access| {
            while let Some(first) = access.next_key::<u64>()? {
                let bytes: PageBuf =
                    crate::restore::refused!(crate::blob::next_value(&mut access, self.form)?);
                let first = u32::try_from(first).map_err(Error::custom)?;
                let expected = self
                    .pages
                    .last()
                    .map_or(0, |page| page.first + page.count());
                if first != expected {
                    return Err(Error::custom(format!(
                        "a page of rows starts at {first}, and the one before it ends at {expected}"
                    )));
                }
                self.pages
                    .push(Page::decode(first, &bytes.0).map_err(Error::custom)?);
            }
            Ok(Ok(()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_bytes_are_one_row_and_numbers_follow_the_first_time_a_row_is_asked_for() {
        let table = RowTable::default();
        let a = table.intern(b"alpha");
        let b = table.intern(b"beta");
        assert_eq!((a.get(), b.get()), (0, 1));
        assert_eq!(table.intern(b"alpha"), a);
        assert_eq!(table.intern(b"beta"), b);
        assert_eq!(table.intern(b"").get(), 2, "an empty row is a row");
        assert_eq!(table.intern(b"").get(), 2);
        assert_eq!(table.len(), 3);
        assert_eq!(
            table.read(a, |bytes| bytes.to_vec()),
            Some(b"alpha".to_vec())
        );
        assert_eq!(table.read(RowId::new(3), |_| ()), None);
    }

    #[test]
    fn rows_that_are_promoted_are_read_as_they_were_and_keep_their_numbers() {
        let table = RowTable::default();
        let made: Vec<(RowId, Vec<u8>)> = (0..1000u32)
            .map(|n| {
                let bytes = format!("row {n} {}", "x".repeat((n % 17) as usize)).into_bytes();
                (table.intern(&bytes), bytes)
            })
            .collect();
        assert!(table.has_pending());
        table.promote();
        assert!(!table.has_pending());
        for (id, bytes) in &made {
            assert_eq!(
                table.read(*id, |row| row.to_vec()).as_deref(),
                Some(&bytes[..])
            );
            assert_eq!(table.intern(bytes), *id, "an old row is found again");
        }
        let next = table.intern(b"a new one");
        assert_eq!(next.get(), 1000);
        assert!(table.has_pending());
    }

    #[test]
    fn a_page_is_cut_when_it_is_big_and_the_pages_are_read_as_one_table() {
        let table = RowTable::default();
        let big = vec![7u8; PAGE_BYTES / 4];
        let ids: Vec<RowId> = (0..10u8)
            .map(|n| {
                let mut row = big.clone();
                row.push(n);
                table.intern(&row)
            })
            .collect();
        let (pages, promoted) = table.pages_to_save();
        assert_eq!(promoted, 0);
        assert!(pages.len() >= 2, "{} pages", pages.len());
        assert_eq!(pages[0].0, 0);
        table.promote();
        let (again, promoted) = table.pages_to_save();
        assert_eq!(promoted, again.len());
        assert_eq!(
            pages, again,
            "what is saved is the same before and after it was written"
        );
        for (n, id) in ids.iter().enumerate() {
            assert_eq!(table.read(*id, |row| *row.last().unwrap()), Some(n as u8));
        }
    }

    #[test]
    fn a_saved_page_is_decoded_to_what_it_was_and_a_damaged_one_is_refused() {
        let table = RowTable::default();
        for word in ["one", "", "three", "four"] {
            table.intern(word.as_bytes());
        }
        let (pages, _) = table.pages_to_save();
        let (first, bytes) = &pages[0];
        let page = Page::decode(*first, bytes).unwrap();
        assert_eq!(page.row(2), b"three");
        assert_eq!(page.row(1), b"");

        assert!(
            Page::decode(0, &bytes[..bytes.len() - 1]).is_err(),
            "bytes are missing"
        );
        assert!(Page::decode(0, &bytes[..3]).is_err());
        let mut longer = bytes.clone();
        longer.push(0);
        assert!(
            Page::decode(0, &longer).is_err(),
            "bytes that no row ends at"
        );
        let mut unordered = bytes.clone();
        unordered[4..8].copy_from_slice(&9u32.to_le_bytes());
        assert!(Page::decode(0, &unordered).is_err());
        let mut many = vec![0xff; 4];
        many.extend_from_slice(&[0; 8]);
        assert!(
            Page::decode(0, &many).is_err(),
            "more rows than there are bytes for"
        );
    }

    #[test]
    fn a_table_that_is_restored_finds_the_rows_it_has_and_adds_after_them() {
        let made = RowTable::default();
        for word in ["a", "bb", "ccc"] {
            made.intern(word.as_bytes());
        }
        let (pages, _) = made.pages_to_save();
        let restored = RowTable::from_pages(
            pages
                .iter()
                .map(|(first, bytes)| Page::decode(*first, bytes).unwrap())
                .collect(),
        );
        assert_eq!(restored.len(), 3);
        assert!(!restored.has_pending());
        assert_eq!(
            restored.intern(b"bb").get(),
            1,
            "found, though no row was made in this process"
        );
        assert_eq!(restored.intern(b"dddd").get(), 3);
    }

    #[test]
    fn rows_are_made_where_a_writer_has_a_table_and_not_otherwise() {
        let table = RowTable::new();
        let none = RowWriter::into_nothing();
        assert_eq!(none.intern(b"x"), None, "no table");
        assert!(!none.is_writing());
        let writer = RowWriter::into_table(&table);
        assert!(writer.is_writing());
        let id = writer.intern(b"x").expect("a table is given");
        assert_eq!(writer.intern(b"x"), Some(id));
        let reader = RowReader::of_table(&table);
        assert_eq!(reader.read(id, |row| row.to_vec()), Some(b"x".to_vec()));
        // A read may read another row: nothing is held while it runs.
        assert_eq!(
            reader.read(id, |_| reader.read(id, |row| row.len())),
            Some(Some(1))
        );
        assert_eq!(reader.read(RowId::new(9), |_| ()), None, "no such row");
    }

    #[test]
    fn what_is_made_of_a_row_is_made_once_and_not_kept_when_it_is_not_made() {
        let table = RowTable::new();
        let id = table.intern(b"seven");
        let other = table.intern(b"other");
        // Rows that a file has (a restored table has no others) keep what is made of them; the pending ones are not kept.
        table.promote();
        let reader = RowReader::of_table(&table);
        let made = std::cell::Cell::new(0);
        let length = |bytes: &[u8]| {
            made.set(made.get() + 1);
            Some(bytes.len())
        };
        assert_eq!(reader.cached(id, length), Some(5));
        assert_eq!(reader.cached(id, length), Some(5));
        assert_eq!(made.get(), 1, "the second is the first, kept");
        // Another kind of thing made of the row is made, and does not replace the first.
        assert_eq!(
            reader.cached(id, |bytes| Some(bytes.to_vec())),
            Some(b"seven".to_vec())
        );
        assert_eq!(reader.cached(id, length), Some(5));
        // A row that makes nothing is asked again.
        assert_eq!(reader.cached::<usize>(other, |_| None), None);
        assert_eq!(reader.cached(other, length), Some(5));
        assert_eq!(reader.cached(RowId::new(99), length), None, "no such row");
        // Making one thing may read another.
        let outer = reader.cached(id, |_| reader.cached(other, |bytes| Some(bytes.len() + 1)));
        assert_eq!(
            outer,
            Some(5),
            "the first kind of thing is the one that is kept"
        );
    }

    #[test]
    fn what_a_save_decided_of_a_thing_is_found_for_every_value_and_kinds_do_not_meet() {
        struct Names;
        struct Paths;
        let none = RowWriter::into_nothing();
        assert_eq!(none.known::<Names>(0x10), Known::NoRows, "no table");
        let table = RowTable::new();
        {
            let writer = RowWriter::into_table(&table);
            assert_eq!(writer.known::<Names>(0x10), Known::Unknown);
            let row = writer.intern(b"a name that is long").unwrap();
            writer.remember::<Names>(0x10, Some(row));
            writer.remember::<Names>(0x18, None);
            assert_eq!(writer.known::<Names>(0x10), Known::Row(row));
            assert_eq!(writer.known::<Names>(0x18), Known::Inline);
            assert_eq!(
                writer.known::<Paths>(0x10),
                Known::Unknown,
                "a kind of its own"
            );
        }
        // The next value that is saved into the table in the save finds what was decided, and the next save does not: the
        // things are not where they were.
        let writer = RowWriter::into_table(&table);
        assert!(matches!(writer.known::<Names>(0x10), Known::Row(_)));
        assert_eq!(writer.known::<Names>(0x18), Known::Inline);
        table.forget_decided();
        assert_eq!(
            RowWriter::into_table(&table).known::<Names>(0x10),
            Known::Unknown,
            "what a save decided is of the save"
        );
        // Another table has not decided it.
        let other = RowTable::new();
        assert_eq!(
            RowWriter::into_table(&other).known::<Names>(0x10),
            Known::Unknown
        );
    }

    #[test]
    fn what_is_decided_is_right_when_there_are_many_things() {
        struct Things;
        let table = RowTable::new();
        let writer = RowWriter::into_table(&table);
        const THINGS: usize = 3 * (1 << 13);
        let rows: Vec<Option<RowId>> = (0..THINGS)
            .map(|n| {
                writer
                    .intern(format!("a thing that is long enough {n}").as_bytes())
                    .filter(|_| n % 7 != 0)
            })
            .collect();
        for (n, row) in rows.iter().enumerate() {
            writer.remember::<Things>(0x1000 + n * 16, *row);
        }
        // What the writer has, and what a writer of the same table that has not seen the things finds in the table.
        let fresh = RowWriter::into_table(&table);
        for writer in [&writer, &fresh] {
            for (n, row) in rows.iter().enumerate().rev() {
                let expected = row.map_or(Known::Inline, Known::Row);
                assert_eq!(
                    writer.known::<Things>(0x1000 + n * 16),
                    expected,
                    "thing {n}"
                );
            }
        }
    }

    #[test]
    fn what_is_made_of_a_row_is_right_when_there_are_many_rows() {
        let table = RowTable::new();
        let writer = RowWriter::into_table(&table);
        const ROWS: usize = 3 * (1 << 13);
        let rows: Vec<RowId> = (0..ROWS)
            .map(|n| {
                writer
                    .intern(format!("a row that is long enough {n}").as_bytes())
                    .unwrap()
            })
            .collect();
        let reader = RowReader::of_table(&table);
        for _ in 0..2 {
            for (n, row) in rows.iter().enumerate() {
                let length = reader.cached(*row, |bytes| Some(bytes.len())).unwrap();
                assert_eq!(
                    length,
                    format!("a row that is long enough {n}").len(),
                    "row {n}"
                );
            }
        }
        // What was made as one thing is not given as another.
        assert_eq!(
            reader
                .cached(rows[5], |bytes| Some(bytes.to_vec()))
                .map(|it| it.len()),
            Some("a row that is long enough 5".len())
        );
        // Another table's row of the same number is not this one's.
        let other = RowTable::new();
        let theirs = RowWriter::into_table(&other)
            .intern(b"another table's row, that is long enough")
            .unwrap();
        assert_eq!(theirs.get(), 0);
        assert_eq!(
            RowReader::of_table(&other).cached(theirs, |bytes| Some(bytes.len())),
            Some(40)
        );
    }

    #[test]
    fn rows_are_read_on_many_threads_at_once() {
        let table = Arc::new(RowTable::default());
        let ids: Vec<RowId> = (0..5000u32)
            .map(|n| table.intern(format!("row {n}").as_bytes()))
            .collect();
        table.promote();
        std::thread::scope(|scope| {
            for thread in 0..8 {
                let (table, ids) = (&table, &ids);
                scope.spawn(move || {
                    let reader = RowReader::of_table(table);
                    for (n, id) in ids.iter().enumerate().skip(thread) {
                        let expected = format!("row {n}");
                        assert_eq!(
                            reader.read(*id, |row| row == expected.as_bytes()),
                            Some(true)
                        );
                    }
                });
            }
        });
    }
}
