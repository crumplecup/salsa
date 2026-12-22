use tracing::Level;

use crate::storage::HasStorage;
use crate::storage_layout::Jars;
use crate::{Database, Storage};

/// Default database implementation that you can use if you don't
/// require any custom user data. `L` names its jars.
pub struct DatabaseImpl<L: Jars<Self>> {
    storage: Storage<Self>,
}

impl<L: Jars<Self>> Clone for DatabaseImpl<L> {
    fn clone(&self) -> Self {
        Self {
            storage: self.storage.clone(),
        }
    }
}

impl<L: Jars<Self>> Default for DatabaseImpl<L> {
    fn default() -> Self {
        Self {
            // Default behavior: trace events at DEBUG when detailed tracing is enabled.
            storage: Storage::new(
                if cfg!(feature = "detailed-trace") && tracing::enabled!(Level::DEBUG) {
                    Some(Box::new(|zalsa, event| {
                        crate::tracing::debug!("salsa_event({:?})", event.kind.debug(zalsa))
                    }))
                } else {
                    None
                },
            ),
        }
    }
}

impl<L: Jars<Self>> DatabaseImpl<L> {
    /// Create a new database; equivalent to `Self::default`.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn storage(&self) -> &Storage<Self> {
        &self.storage
    }
}

impl<L: Jars<Self>> Database for DatabaseImpl<L> {}

// SAFETY: The `storage` and `storage_mut` fields return a reference to the same storage field owned by `self`.
impl<L: Jars<Self>> crate::storage_layout::HasJars for DatabaseImpl<L> {
    type Jars = L;
    type Scratches = ();
}

// SAFETY: The `storage` and `storage_mut` fields return a reference to the same storage field owned by `self`.
unsafe impl<L: Jars<Self>> HasStorage for DatabaseImpl<L> {
    #[inline(always)]
    fn storage(&self) -> &Storage<Self> {
        &self.storage
    }

    #[inline(always)]
    fn storage_mut(&mut self) -> &mut Storage<Self> {
        &mut self.storage
    }
}
