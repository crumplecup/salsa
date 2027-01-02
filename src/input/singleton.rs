use crate::Id;
use crate::sync::atomic::{AtomicU64, Ordering};

mod sealed {
    pub trait Sealed {}
}

/// The refusal of a second input of a struct that is a singleton: there is one, and what makes another is answered with this.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct SingletonMade;

impl std::fmt::Display for SingletonMade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a singleton struct may not be duplicated")
    }
}

impl std::error::Error for SingletonMade {}

pub trait SingletonChoice: sealed::Sealed + Default {
    /// What making an input gives: the input itself when any number may be made, and the input or the refusal when only one may.
    type Made<T>;
    /// What `made` holds, changed by `f`: the refusal stays the refusal.
    fn made<T, U>(made: Self::Made<T>, f: impl FnOnce(T) -> U) -> Self::Made<U>;
    /// Runs `cb`, which makes the one input, and gives what it made with the id, or the refusal if there is one already.
    fn with_scope<K, T>(&self, cb: impl FnOnce() -> (Id<K>, T)) -> Self::Made<(Id<K>, T)>;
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
    type Made<T> = Result<T, SingletonMade>;

    fn made<T, U>(made: Self::Made<T>, f: impl FnOnce(T) -> U) -> Self::Made<U> {
        made.map(f)
    }

    fn with_scope<K, T>(&self, cb: impl FnOnce() -> (Id<K>, T)) -> Self::Made<(Id<K>, T)> {
        if self.index.load(Ordering::Acquire) != 0 {
            return Err(SingletonMade);
        }
        let (id, made) = cb();
        self.index
            .compare_exchange(0, id.as_bits(), Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| SingletonMade)?;
        Ok((id, made))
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
    type Made<T> = T;

    fn made<T, U>(made: Self::Made<T>, f: impl FnOnce(T) -> U) -> Self::Made<U> {
        f(made)
    }

    fn with_scope<K, T>(&self, cb: impl FnOnce() -> (Id<K>, T)) -> Self::Made<(Id<K>, T)> {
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
