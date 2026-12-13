//! Whether an ingredient has been written to since the database was restored.
//!
//! A save can leave an ingredient's encoding to what the state it was restored from holds, when nothing
//! has changed what it would encode: a memo inserted, replaced or dropped, a struct made, written or freed.
//! Each ingredient says so with one of these, which is touched wherever it changes (and is only ever
//! set, until a restore ends and clears it).

#[cfg(feature = "persistence")]
use std::sync::atomic::{AtomicBool, Ordering};

/// Set when the ingredient changes.
#[cfg(feature = "persistence")]
#[derive(Debug, Default)]
pub(crate) struct Touched {
    touched: AtomicBool,
    /// Where it was first touched since it was last cleared, so that a save that writes an ingredient whole can say why. With
    /// `SALSA_TRACE_TOUCH` set, the stack of the first touch too.
    first: std::sync::Mutex<Option<String>>,
}

/// Without persistence nothing is saved, so nothing asks whether an ingredient changed: the mark
/// takes no space and touching it does nothing.
#[cfg(not(feature = "persistence"))]
#[derive(Debug, Default)]
pub(crate) struct Touched;

#[cfg(feature = "persistence")]
impl Touched {
    /// The ingredient changed.
    #[inline]
    #[track_caller]
    pub(crate) fn touch(&self) {
        // Read first: most writes are after the first, and a shared store makes the line bounce.
        if !self.touched.load(Ordering::Relaxed) {
            self.first_touch(std::panic::Location::caller());
        }
    }

    #[cold]
    #[inline(never)]
    fn first_touch(&self, at: &'static std::panic::Location<'static>) {
        let mut first = self
            .first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if first.is_none() {
            let mut said = format!("{}:{}", at.file(), at.line());
            if std::env::var_os("SALSA_TRACE_TOUCH").is_some() {
                said.push_str(&format!("\n{}", std::backtrace::Backtrace::force_capture()));
            }
            *first = Some(said);
        }
        self.touched.store(true, Ordering::Relaxed);
    }

    /// Where it was first touched since it was cleared.
    pub(crate) fn touched_by(&self) -> Option<String> {
        self.first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Whether it has changed since the last [`Self::clear`].
    pub(crate) fn is_touched(&self) -> bool {
        self.touched.load(Ordering::Relaxed)
    }

    /// What the ingredient holds now is what a state it was restored from holds.
    pub(crate) fn clear(&self) {
        self.touched.store(false, Ordering::Relaxed);
        *self
            .first
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

#[cfg(not(feature = "persistence"))]
impl Touched {
    /// The ingredient changed, which nothing asks.
    #[inline(always)]
    pub(crate) fn touch(&self) {}
}
