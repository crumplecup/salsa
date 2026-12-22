//! A value that is `Debug` by a function: what a struct is shown as with the database it is read from.

use std::fmt;

/// Shows what `F` writes.
pub struct DebugWith<F>(F);

impl<F: Fn(&mut fmt::Formatter<'_>) -> fmt::Result> DebugWith<F> {
    /// A value that is formatted by `format`.
    pub fn new(format: F) -> Self {
        Self(format)
    }
}

impl<F: Fn(&mut fmt::Formatter<'_>) -> fmt::Result> fmt::Debug for DebugWith<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (self.0)(f)
    }
}
