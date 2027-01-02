use crossbeam_utils::CachePadded;

use crate::Revision;
use crate::durability::Durability;
use crate::function::Custody;
use crate::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use crate::table::Table;

/// What a write raised of the runtime: every level of durability from the lowest through [`Raised::through`] was last changed at
/// [`Raised::revision`]. Only [`Runtime::report_tracked_write`] makes one, so it is the runtime's word that the levels were raised, and the
/// levels that a write can raise are not those of a durability that never changes.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Raised {
    revision: Revision,
    through: Durability,
}

impl Raised {
    /// The revision that the levels were raised to: the present, when the write was made.
    pub fn revision(self) -> Revision {
        self.revision
    }

    /// The highest durability that was raised: the durability of the value that the write replaced, which is what queries that read it
    /// could have been depending on.
    pub fn through(self) -> Durability {
        self.through
    }
}

#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub struct Runtime {
    /// Set to true when the current revision has been cancelled.
    /// This is done when we an input is being changed. The flag
    /// is set back to false once the input has been changed.
    #[cfg_attr(feature = "persistence", serde(skip))]
    revision_cancelled: AtomicBool,

    /// Distinguishes provisional cycle results created before and after cancelling other handles
    /// within the same revision. Reset when the revision advances.
    #[cfg_attr(feature = "persistence", serde(skip))]
    cancellation_count: AtomicU8,

    /// Stores the "last change" revision for values of each duration.
    /// This vector is always of length at least 1 (for Durability 0)
    /// but its total length depends on the number of durations. The
    /// element at index 0 is special as it represents the "current
    /// revision".  In general, we have the invariant that revisions
    /// in here are *declining* -- that is, `revisions[i] >=
    /// revisions[i + 1]`, for all `i`. This is because when you
    /// modify a value with durability D, that implies that values
    /// with durability less than D may have changed too.
    revisions: [Revision; Durability::LEN],

    /// Where the threads that wait for one another's claims meet.
    ///
    /// Keep its lock off the cache line that stores the current revision.
    /// Otherwise, locking it invalidates a line that every worker
    /// reads when fetching a memo.
    #[cfg_attr(feature = "persistence", serde(skip))]
    custody: CachePadded<Custody>,

    /// The numbers of the tasks that run on this storage.
    #[cfg_attr(feature = "persistence", serde(skip))]
    tasks: crate::task::Tasks,

    /// What is counted under the exclusive access that changes the storage (see [`crate::statistics`]).
    #[cfg_attr(feature = "persistence", serde(skip))]
    counts: crate::statistics::Exclusive,

    /// Data for instances
    #[cfg_attr(feature = "persistence", serde(skip))]
    table: Table,
}

#[derive(Copy, Clone, Debug)]
pub struct Stamp {
    pub durability: Durability,
    pub changed_at: Revision,
}

pub fn stamp(revision: Revision, durability: Durability) -> Stamp {
    Stamp {
        durability,
        changed_at: revision,
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime {
            revisions: [Revision::start(); Durability::LEN],
            revision_cancelled: Default::default(),
            cancellation_count: Default::default(),
            custody: Default::default(),
            tasks: Default::default(),
            counts: Default::default(),
            table: Default::default(),
        }
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fmt.debug_struct("Runtime")
            .field("revisions", &self.revisions)
            .field("revision_cancelled", &self.revision_cancelled)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// What was counted under the exclusive access that changes the storage.
    #[cfg(feature = "statistics")]
    #[inline]
    pub(crate) const fn counts(&self) -> &crate::statistics::Exclusive {
        &self.counts
    }

    /// What is counted under the exclusive access that changes the storage, to be counted in.
    #[inline]
    pub(crate) fn counts_mut(&mut self) -> &mut crate::statistics::Exclusive {
        &mut self.counts
    }

    /// The table, and what is counted, each to be written.
    #[cfg(feature = "persistence")]
    pub(crate) fn table_and_counts_mut(
        &mut self,
    ) -> (&mut Table, &mut crate::statistics::Exclusive) {
        (&mut self.table, &mut self.counts)
    }

    #[inline]
    pub(crate) fn current_revision(&self) -> Revision {
        self.revisions[0]
    }

    /// Reports that an input with durability `durability` changed.
    /// This will update the 'last changed at' values for every durability
    /// less than or equal to `durability` to the current revision, which `now` is, and says what it raised.
    pub(crate) fn report_tracked_write(
        &mut self,
        durability: crate::durability::Changeable,
        now: crate::zalsa::CurrentRevision,
    ) -> Raised {
        let through = durability.durability();
        self.revisions[1..=through.index()].fill(now.revision());
        Raised {
            revision: now.revision(),
            through,
        }
    }

    /// The revision in which values with durability `d` may have last
    /// changed.  For D0, this is just the current revision. But for
    /// higher levels of durability, this value may lag behind the
    /// current revision. If we encounter a value of durability Di,
    /// then, we can check this function to get a "bound" on when the
    /// value may have changed, which allows us to skip walking its
    /// dependencies.
    #[inline]
    pub(crate) fn last_changed_revision(&self, d: Durability) -> Revision {
        match self.revisions.get(d.index()) {
            Some(&revision) => revision,
            None => never_changed_revision(),
        }
    }

    #[inline]
    pub(crate) fn load_cancellation_flag(&self) -> bool {
        self.revision_cancelled.load(Ordering::Acquire)
    }

    pub(crate) fn cancellation_count(&self) -> u8 {
        self.cancellation_count.load(Ordering::Acquire)
    }

    pub(crate) fn set_cancellation_flag(&self) {
        crate::tracing::trace!("set_cancellation_flag");
        self.revision_cancelled.store(true, Ordering::Release);
    }

    pub(crate) fn reset_cancellation_flag(&self) {
        self.revision_cancelled.store(false, Ordering::Release);
    }

    pub(crate) fn bump_cancellation_count(&mut self) -> bool {
        let count = self.cancellation_count.get_mut();
        let Some(next) = count.checked_add(1) else {
            return true;
        };
        *count = next;
        false
    }

    /// Returns the [`Table`] used to store the value of salsa structs
    #[inline]
    pub(crate) fn table(&self) -> &Table {
        &self.table
    }

    pub(crate) fn table_mut(&mut self) -> &mut Table {
        &mut self.table
    }

    /// Increments the "current revision" counter and clears
    /// the cancellation flag.
    ///
    /// This should only be done by the storage when the state is "quiescent".
    pub(crate) fn new_revision(&mut self) -> Revision {
        let r_old = self.current_revision();
        let r_new = r_old.next();
        self.revisions[0] = r_new;
        self.counts.note_revision();
        *self.cancellation_count.get_mut() = 0;
        crate::tracing::info!("new_revision: {r_old:?} -> {r_new:?}");
        // Said as an execution is, so that the step of the program that asked for it is told.
        crate::tracing::diag!(INFO, target: "salsa::function::execute", "new_revision({r_new:?})");
        r_new
    }

    #[inline]
    pub(crate) fn custody(&self) -> &Custody {
        &self.custody
    }

    /// The numbers of the tasks that run on this storage, which a session leases one of while it runs.
    pub(crate) fn tasks(&self) -> &crate::task::Tasks {
        &self.tasks
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn deserialize_from(&mut self, other: &mut Runtime) {
        // The only field that is serialized is `revisions`.
        self.revisions = other.revisions;
    }
}

#[cold]
#[inline(never)]
fn never_changed_revision() -> Revision {
    Revision::start()
}

#[cfg(test)]
mod tests {
    use super::Runtime;
    use crate::Revision;

    #[test]
    fn cancellation_count_overflow_requires_revision_bump() {
        crate::in_execution(|| {
            let mut runtime = Runtime::default();

            for _ in 0..u8::MAX {
                assert!(!runtime.bump_cancellation_count());
            }

            assert!(runtime.bump_cancellation_count());
            runtime.new_revision();

            assert_eq!(runtime.current_revision(), Revision::start().next());
            assert_eq!(runtime.cancellation_count(), 0);
        });
    }
}
