//! Giving the values of persisted memos to a store when memory is short, and taking them back when
//! something asks.
//!
//! A memo that is spilled keeps everything that says whether it is still valid (what it read, when it
//! was verified) and loses only its value, which is written to the store. The next query that reads
//! the memo finds it valid, and its value is read back from the store and decoded, not computed again.
//! A value that was read back and is spilled again is not written again: the store still holds it.
//!
//! Only the values of persisted queries can be spilled, since they are the ones that can be encoded.

#[cfg(feature = "persistence")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

#[cfg(feature = "persistence")]
mod error;
#[cfg(feature = "persistence")]
pub use error::{SpillError, SpillErrorKind, SpillWriteError, SpillWriteErrorKind};

/// Where a memo's value is kept in a store: the query, and the key it was asked with. The store is the
/// database's (`spill(Store)`), so no more is needed to tell it from another's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SpillKey {
    /// The query.
    pub ingredient: u32,
    /// The key the query was asked with.
    pub id: u64,
}

impl SpillKey {
    #[cfg(feature = "persistence")]
    pub(crate) fn new(key: crate::DatabaseKeyIndex) -> Self {
        Self {
            ingredient: key.ingredient_index().as_u32(),
            id: key.key_index().as_bits(),
        }
    }
}

/// A place values are spilled to, which must give back what was put in it.
///
/// The type is named on the database (`#[salsa::db(.., spill(Store))]`) and the storage owns a value of it: a database that names none has
/// [`NoSpill`], which holds nothing. A read of a spilled value is given the store as a token, so there is no store to look for.
pub trait SpillStore: Send + Sync + 'static {
    /// Whether the store can be written to and read from now. A store that is not (one that is set and unset, and is unset) is not
    /// spilled to, and a spill of its database does nothing.
    fn available(&self) -> bool {
        true
    }

    /// Keep `bytes` under `key`, replacing what was there.
    fn put(&self, key: SpillKey, bytes: &[u8]);

    /// Stage a value, retaining the original error if storage fails.
    /// Salsa calls this hook rather than `put`. Fallible stores should override it.
    /// A successful call accepts the bytes for the next [`Self::try_flush`].
    /// That flush can fail and discard staged writes. Failed writes and flushes
    /// must preserve previously flushed values.
    fn try_put(
        &self,
        key: SpillKey,
        bytes: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.put(key, bytes);
        Ok(())
    }

    /// What was put under `key`.
    fn get(&self, key: SpillKey) -> Option<Vec<u8>>;

    /// Read a value, distinguishing missing data from a storage failure.
    ///
    /// Salsa uses this entry point for restoration and saving spilled memos.
    /// Fallible stores should override it and return their original error,
    /// preserving its source chain. Existing infallible stores can use the default.
    fn try_get(
        &self,
        key: SpillKey,
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.get(key))
    }

    /// Called when a spill is over, so that a store that keeps what it was given in memory to write
    /// it together can write the rest.
    fn flush(&self) {}

    /// Finish a batch, making its bytes available through [`Self::try_get`].
    /// Salsa releases resident payloads only after this succeeds. A failed flush
    /// may discard staged writes, but must preserve previously flushed values.
    /// This is a readability guarantee; crash durability is the store's policy.
    fn try_flush(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        self.flush();
        Ok(())
    }
}

/// The store of a database that names none: a database that does not spill never has a spilled memo, and its spill does nothing.
#[derive(Default, Clone, Copy, Debug)]
pub struct NoSpill;

impl SpillStore for NoSpill {
    fn available(&self) -> bool {
        false
    }

    fn put(&self, _: SpillKey, _: &[u8]) {}

    fn get(&self, _: SpillKey) -> Option<Vec<u8>> {
        None
    }
}

impl<S: SpillStore> SpillStore for Arc<S> {
    fn available(&self) -> bool {
        (**self).available()
    }

    fn put(&self, key: SpillKey, bytes: &[u8]) {
        (**self).put(key, bytes);
    }

    fn try_put(
        &self,
        key: SpillKey,
        bytes: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        (**self).try_put(key, bytes)
    }

    fn get(&self, key: SpillKey) -> Option<Vec<u8>> {
        (**self).get(key)
    }

    fn try_get(
        &self,
        key: SpillKey,
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        (**self).try_get(key)
    }

    fn flush(&self) {
        (**self).flush();
    }

    fn try_flush(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        (**self).try_flush()
    }
}

/// A store that is set and unset while databases that hold it run: the handles are clones of one place, and each database names
/// `spill(Swappable<Store>)`. Of a type, not erased: it holds a `Store`, and is [unavailable](SpillStore::available) until one is set.
pub struct Swappable<S>(Arc<RwLock<Option<Arc<S>>>>);

impl<S> Clone for Swappable<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S> Default for Swappable<S> {
    fn default() -> Self {
        Self(Arc::new(RwLock::new(None)))
    }
}

impl<S> std::fmt::Debug for Swappable<S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Swappable").finish_non_exhaustive()
    }
}

impl<S: SpillStore> Swappable<S> {
    /// Use `store` for the values spilled from now on (and read back), or none.
    pub fn set(&self, store: Option<Arc<S>>) {
        *self.0.write().unwrap_or_else(|p| p.into_inner()) = store;
    }

    fn current(&self) -> Option<Arc<S>> {
        self.0.read().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

/// What a read finds in a store that was unset after it was spilled to: the value is not there.
fn unset() -> Box<dyn std::error::Error + Send + Sync> {
    "the spill store was unset".into()
}

impl<S: SpillStore> SpillStore for Swappable<S> {
    fn available(&self) -> bool {
        self.current().is_some_and(|store| store.available())
    }

    fn put(&self, key: SpillKey, bytes: &[u8]) {
        if let Some(store) = self.current() {
            store.put(key, bytes);
        }
    }

    fn try_put(
        &self,
        key: SpillKey,
        bytes: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        match self.current() {
            Some(store) => store.try_put(key, bytes),
            None => Err(unset()),
        }
    }

    fn get(&self, key: SpillKey) -> Option<Vec<u8>> {
        self.current()?.get(key)
    }

    fn try_get(
        &self,
        key: SpillKey,
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        match self.current() {
            Some(store) => store.try_get(key),
            None => Err(unset()),
        }
    }

    fn flush(&self) {
        if let Some(store) = self.current() {
            store.flush();
        }
    }

    fn try_flush(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        match self.current() {
            Some(store) => store.try_flush(),
            None => Err(unset()),
        }
    }
}

#[cfg(feature = "persistence")]
/// Prepared writes. Payloads stay in their memos until flushing produces a commit token.
#[doc(hidden)]
pub struct SpillBatch<'a, S: SpillStore> {
    store: &'a S,
    prepared: crate::hash::FxHashMap<crate::DatabaseKeyIndex, PreparedSpill>,
    #[cfg(feature = "persistence")]
    pub(crate) ignore_encode_errors: bool,
}

#[cfg(feature = "persistence")]
pub(crate) enum PreparedSpill {
    #[cfg(feature = "persistence")]
    Written { bytes: u64 },
    #[cfg(feature = "persistence")]
    Decoded,
}

#[cfg(feature = "persistence")]
impl<'a, S: SpillStore> SpillBatch<'a, S> {
    pub(crate) fn new(store: &'a S, ignore_encode_errors: bool) -> Self {
        #[cfg(not(feature = "persistence"))]
        let _ = ignore_encode_errors;
        Self {
            store,
            prepared: Default::default(),
            #[cfg(feature = "persistence")]
            ignore_encode_errors,
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn write(
        &mut self,
        query: &'static str,
        key: crate::DatabaseKeyIndex,
        bytes: &[u8],
    ) -> Result<(), SpillWriteError> {
        let store_key = SpillKey::new(key);
        self.store.try_put(store_key, bytes).map_err(|source| {
            SpillWriteError::new(
                SpillWriteErrorKind::Write {
                    query,
                    key: store_key,
                },
                source,
            )
        })?;
        self.prepared.insert(
            key,
            PreparedSpill::Written {
                bytes: bytes.len() as u64,
            },
        );
        Ok(())
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn decoded(&mut self, key: crate::DatabaseKeyIndex) {
        self.prepared.insert(key, PreparedSpill::Decoded);
    }

    pub(crate) fn len(&self) -> usize {
        self.prepared.len()
    }

    pub(crate) fn flush(self) -> Result<FlushedSpills, SpillWriteError> {
        self.store
            .try_flush()
            .map_err(|source| SpillWriteError::new(SpillWriteErrorKind::Flush, source))?;
        Ok(FlushedSpills {
            prepared: self.prepared,
        })
    }
}

#[cfg(feature = "persistence")]
/// Only a successfully flushed batch can authorize payload release.
/// Kept inside an exclusive spill transaction, so its exact memos cannot change between passes.
#[doc(hidden)]
pub struct FlushedSpills {
    prepared: crate::hash::FxHashMap<crate::DatabaseKeyIndex, PreparedSpill>,
}

#[cfg(feature = "persistence")]
impl FlushedSpills {
    pub(crate) fn keys(&self) -> impl Iterator<Item = crate::DatabaseKeyIndex> + '_ {
        self.prepared.keys().copied()
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn take(&mut self, key: crate::DatabaseKeyIndex) -> Option<PreparedSpill> {
        self.prepared.remove(&key)
    }
}

#[cfg(feature = "persistence")]
#[track_caller]
pub(crate) fn read<S: SpillStore>(
    store: &S,
    query: &'static str,
    key: SpillKey,
) -> Result<Vec<u8>, SpillError> {
    match store.try_get(key) {
        Ok(Some(bytes)) => Ok(bytes),
        Ok(None) => Err(SpillError::new(
            SpillErrorKind::MissingValue,
            query,
            Some(key),
            None,
        )),
        Err(source) => Err(SpillError::new(
            SpillErrorKind::Read,
            query,
            Some(key),
            Some(source),
        )),
    }
}

#[cfg(feature = "persistence")]
/// What a spill did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SpillReport {
    /// Values written to the store and dropped from memory.
    pub written: u64,
    /// The bytes written.
    pub bytes: u64,
    /// Values that had been read back and were dropped again: the store already held them.
    pub dropped_again: u64,
    /// What each query wrote: its name, how many values, and their bytes, the largest first.
    pub by_query: Vec<SpilledQuery>,
}

#[cfg(feature = "persistence")]
/// What one query wrote in a spill.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpilledQuery {
    /// The query's name.
    pub query: &'static str,
    /// How many values.
    pub values: u64,
    /// Their encoded bytes.
    pub bytes: u64,
}

#[cfg(feature = "persistence")]
/// A spill's counts, added to by the ingredients (which are visited one at a time).
#[doc(hidden)]
#[derive(Default)]
pub struct SpillCounters {
    pub(crate) written: AtomicU64,
    pub(crate) bytes: AtomicU64,
    pub(crate) dropped_again: AtomicU64,
    by_query: std::sync::Mutex<std::collections::BTreeMap<&'static str, (u64, u64)>>,
}

#[cfg(feature = "persistence")]
impl SpillCounters {
    /// Count a value of `query` written, `bytes` long.
    #[cfg(feature = "persistence")]
    pub(crate) fn wrote(&self, query: &'static str, bytes: u64) {
        self.written.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        if let Ok(mut by_query) = self.by_query.lock() {
            let entry = by_query.entry(query).or_default();
            entry.0 += 1;
            entry.1 += bytes;
        }
    }

    pub(crate) fn report(&self) -> SpillReport {
        let mut by_query: Vec<SpilledQuery> = self
            .by_query
            .lock()
            .map(|by_query| {
                by_query
                    .iter()
                    .map(|(query, (values, bytes))| SpilledQuery {
                        query,
                        values: *values,
                        bytes: *bytes,
                    })
                    .collect()
            })
            .unwrap_or_default();
        by_query.sort_by_key(|spilled| std::cmp::Reverse(spilled.bytes));
        SpillReport {
            written: self.written.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            dropped_again: self.dropped_again.load(Ordering::Relaxed),
            by_query,
        }
    }
}
