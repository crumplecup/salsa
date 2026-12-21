use crate::Id;
use crate::sync::atomic::{AtomicU64, Ordering};

mod sealed {
    pub trait Sealed {}
}

pub trait SingletonChoice: sealed::Sealed + Default {
    /// Runs `cb`, which makes the one input, and gives what it made with the id.
    fn with_scope<K, T>(&self, cb: impl FnOnce() -> (Id<K>, T)) -> (Id<K>, T);
    /// As [`Self::with_scope`], for a value that is restored from a file: a second one is the error that
    /// `duplicate` makes, and not a panic, because the file is not a user of the API.
    #[cfg(feature = "persistence")]
    fn try_with_scope<T, E>(
        &self,
        duplicate: impl FnOnce() -> E,
        cb: impl FnOnce() -> Result<(Id, T), E>,
    ) -> Result<(Id, T), E>;
    fn index(&self) -> Option<Id>;
}

pub struct Singleton {
    index: AtomicU64,
}
impl sealed::Sealed for Singleton {}
impl SingletonChoice for Singleton {
    fn with_scope<K, T>(&self, cb: impl FnOnce() -> (Id<K>, T)) -> (Id<K>, T) {
        if self.index.load(Ordering::Acquire) != 0 {
            panic!("singleton struct may not be duplicated");
        }
        let (id, made) = cb();
        if self
            .index
            .compare_exchange(0, id.as_bits(), Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            panic!("singleton struct may not be duplicated");
        }
        (id, made)
    }

    #[cfg(feature = "persistence")]
    fn try_with_scope<T, E>(
        &self,
        duplicate: impl FnOnce() -> E,
        cb: impl FnOnce() -> Result<(Id, T), E>,
    ) -> Result<(Id, T), E> {
        if self.index.load(Ordering::Acquire) != 0 {
            return Err(duplicate());
        }
        let (id, made) = cb()?;
        self.index
            .compare_exchange(0, id.as_bits(), Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| duplicate())?;
        Ok((id, made))
    }

    fn index(&self) -> Option<Id> {
        Id::try_from_bits(self.index.load(Ordering::Acquire))
    }
}

impl Default for Singleton {
    fn default() -> Self {
        Self {
            index: AtomicU64::new(0),
        }
    }
}
#[derive(Default)]
pub struct NotSingleton;
impl sealed::Sealed for NotSingleton {}
impl SingletonChoice for NotSingleton {
    fn with_scope<K, T>(&self, cb: impl FnOnce() -> (Id<K>, T)) -> (Id<K>, T) {
        cb()
    }
    #[cfg(feature = "persistence")]
    fn try_with_scope<T, E>(
        &self,
        _: impl FnOnce() -> E,
        cb: impl FnOnce() -> Result<(Id, T), E>,
    ) -> Result<(Id, T), E> {
        cb()
    }
    fn index(&self) -> Option<Id> {
        None
    }
}
