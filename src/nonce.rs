use crate::sync::atomic::{AtomicU32, Ordering};
use std::marker::PhantomData;
use std::num::NonZeroU32;

/// A type to generate nonces. Store it in a static and each nonce it produces will be unique from other nonces.
/// The type parameter `T` just serves to distinguish different kinds of nonces.
pub(crate) struct NonceGenerator<T> {
    value: AtomicU32,
    phantom: PhantomData<T>,
}

/// A "nonce" is a value that gets created exactly once.
/// We use it to mark the database storage so we can be sure we're seeing the same database.
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Nonce<T>(NonZeroU32, PhantomData<T>);

impl<T> NonceGenerator<T> {
    pub(crate) const fn new() -> Self {
        Self {
            // start at 1 so we can detect rollover more easily
            value: AtomicU32::new(1),
            phantom: PhantomData,
        }
    }

    pub(crate) fn nonce(&self) -> Nonce<T> {
        // Leave an exhausted generator exhausted even if the panic is caught. Wrapping
        // would let a subsequent call duplicate a still-live storage's identity.
        let mut value = self.value.load(Ordering::Relaxed);
        loop {
            let next = value.checked_add(1).expect("storage nonce exhausted");
            match self.value.compare_exchange_weak(
                value,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(actual) => value = actual,
            }
        }

        Nonce(NonZeroU32::new(value).unwrap(), self.phantom)
    }
}

impl<T> std::hash::Hash for Nonce<T> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<T> Nonce<T> {
    #[cfg(not(feature = "inventory"))]
    pub(crate) fn into_u32(self) -> NonZeroU32 {
        self.0
    }
}

#[cfg(all(test, not(feature = "shuttle")))]
mod tests {
    use super::*;

    #[test]
    fn exhaustion_does_not_reuse_storage_identities_after_a_caught_panic() {
        let generator = NonceGenerator::<()> {
            value: AtomicU32::new(u32::MAX - 1),
            phantom: PhantomData,
        };
        assert_eq!(generator.nonce().0.get(), u32::MAX - 1);
        for _ in 0..2 {
            assert!(std::panic::catch_unwind(|| generator.nonce()).is_err());
            assert_eq!(generator.value.load(Ordering::Relaxed), u32::MAX);
        }
    }
}
