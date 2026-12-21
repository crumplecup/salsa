//! What a layout check says when it fails: which type, how large it is, and what it was held to.
//!
//! A size that is held (an `Id` that costs nothing for its kind, an error that is one pointer) is checked by a test that returns
//! these, and not by an `assert!` in a `const` block, which can only stop the compiler, and cannot say what the size is.

use std::fmt;
use std::mem::size_of;

/// A type that is not the size it is held to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LayoutError {
    /// The type, by name.
    pub(crate) what: &'static str,
    /// Its size in bytes.
    pub(crate) found: usize,
    /// What it is held to.
    pub(crate) held: Held,
}

/// How a size is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Held {
    /// To this size exactly.
    Exactly(usize),
    /// To no more than this.
    #[cfg(feature = "persistence")]
    AtMost(usize),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.held {
            Held::Exactly(size) => write!(
                f,
                "`{}` is {} bytes, and is held to exactly {size}",
                self.what, self.found
            ),
            #[cfg(feature = "persistence")]
            Held::AtMost(size) => write!(
                f,
                "`{}` is {} bytes, and is held to at most {size}",
                self.what, self.found
            ),
        }
    }
}

/// Every layout error of a set of checks, so that one run says all that is wrong and not the first.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct LayoutErrors(pub(crate) Vec<LayoutError>);

impl fmt::Display for LayoutErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for error in &self.0 {
            writeln!(f, "{error}")?;
        }
        Ok(())
    }
}

impl LayoutErrors {
    /// `Ok` if nothing was found wrong.
    pub(crate) fn into_result(self) -> Result<(), Self> {
        if self.0.is_empty() { Ok(()) } else { Err(self) }
    }

    /// `T` is exactly `size` bytes.
    pub(crate) fn exactly<T>(&mut self, size: usize) {
        self.hold::<T>(Held::Exactly(size));
    }

    /// `T` is at most `size` bytes.
    #[cfg(feature = "persistence")]
    pub(crate) fn at_most<T>(&mut self, size: usize) {
        self.hold::<T>(Held::AtMost(size));
    }

    fn hold<T>(&mut self, held: Held) {
        let found = size_of::<T>();
        let held_ok = match held {
            Held::Exactly(size) => found == size,
            #[cfg(feature = "persistence")]
            Held::AtMost(size) => found <= size,
        };
        if !held_ok {
            self.0.push(LayoutError {
                what: std::any::type_name::<T>(),
                found,
                held,
            });
        }
    }
}
