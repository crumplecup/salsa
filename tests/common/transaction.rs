//! Restoring a segmented state as the manifest says: the transaction says which segment is next, and the caller restores that one.

#![allow(dead_code)]

/// Restores every segment of `transaction` in the order its manifest gives, each by `restore` (which finds the bytes of the segment that
/// it is given the right to restore, and says how to read them), and commits.
pub fn drive<'db, Db: salsa::Database>(
    transaction: salsa::RestoreTransaction<'db, Db>,
    mut restore: impl FnMut(
        salsa::ExpectedSegment<'db, Db>,
    ) -> Result<salsa::RestoreTransaction<'db, Db>, salsa::RestoreError>,
) -> Result<salsa::Restoration, salsa::RestoreError> {
    let mut step = transaction.step();
    loop {
        match step {
            salsa::RestoreStep::Segment(expected) => step = restore(expected)?.step(),
            salsa::RestoreStep::Complete(complete) => return Ok(complete.commit()),
        }
    }
}
