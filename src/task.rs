//! Which task is running: the number that a claim of a query is held under, and that a thread that waits for a claim is told apart by.
//!
//! A task is not looked for in the thread. A session that starts from outside every query is given a number by the storage, for as long as it runs
//! ([`Lease`]), and what it runs is given the number as a value ([`Task`]): the `Local` that a query runs on says which task it is. A session
//! that is opened inside a session (`Session::nested`) is given the number of the one it is inside, which is what makes a claim that the outer
//! session holds a cycle for the inner one, and not something it waits for.
//!
//! A number names a task for as long as the task runs, and is given to another only after it has ended, when nothing can hold a claim or wait for it:
//! a task releases every claim before its session ends. The least number that is free is the one given, and the smaller number is the elder
//! (see `function::custody`), so a storage that runs a few tasks at a time uses few numbers however many it runs in all.

use std::num::NonZeroU32;

use crate::sync::atomic::{AtomicU64, Ordering};

/// The task that is running: what a claim is held under. It is only made by leasing a number from the storage ([`Tasks::lease`]), or from a
/// task that is running ([`Lease::task`]), so a `Task` that is in a `Local` is one that some session holds the lease of.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct Task(NonZeroU32);

impl Task {
    /// The number, as the type that says it is not zero: what a claim is held under.
    #[inline(always)]
    pub(crate) const fn non_zero(self) -> NonZeroU32 {
        self.0
    }

    /// The task that holds a number that a cell held.
    #[inline(always)]
    pub(crate) const fn from_cell(number: NonZeroU32) -> Self {
        Self(number)
    }

    /// The number, for an event that says which task was waited for.
    #[inline(always)]
    pub const fn number(self) -> u32 {
        self.0.get()
    }
}

/// What a session holds of the task that runs in it: the lease of its number, if it started from outside every query, or the task of the
/// session it is opened inside, whose lease is held by that one.
pub(crate) trait Holds {
    fn task(&self) -> Task;
}

impl Holds for Task {
    #[inline(always)]
    fn task(&self) -> Task {
        *self
    }
}

impl Holds for Lease<'_> {
    #[inline(always)]
    fn task(&self) -> Task {
        self.task
    }
}

/// The numbers of the tasks of a storage that are in use: one bit each, a word at a time, so that a number is taken and given back without a lock.
#[derive(Default)]
pub(crate) struct Tasks {
    words: boxcar::Vec<AtomicU64>,
}

impl Tasks {
    /// The least number that is free, taken until the lease is dropped.
    pub(crate) fn lease(&self) -> Lease<'_> {
        let mut at = 0;
        loop {
            let Some(word) = self.words.get(at) else {
                // Every word there is was full: another is added, which is found by the next look, whoever adds it.
                self.words.push(AtomicU64::new(0));
                continue;
            };
            let mut taken = word.load(Ordering::Relaxed);
            while taken != u64::MAX {
                let bit = (!taken).trailing_zeros();
                match word.compare_exchange_weak(
                    taken,
                    taken | (1 << bit),
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => return self.leased(at, bit),
                    Err(now) => taken = now,
                }
            }
            at += 1;
        }
    }

    fn leased(&self, word: usize, bit: u32) -> Lease<'_> {
        let number = u32::try_from(word)
            .ok()
            .and_then(|word| word.checked_mul(64))
            .and_then(|first| first.checked_add(bit + 1))
            .and_then(NonZeroU32::new)
            .unwrap_or_else(|| too_many_tasks());
        Lease {
            tasks: self,
            task: Task(number),
        }
    }
}

/// A number that a session holds for as long as it runs, given back when it ends, however it ends.
pub(crate) struct Lease<'t> {
    tasks: &'t Tasks,
    task: Task,
}

impl Drop for Lease<'_> {
    fn drop(&mut self) {
        let index = (self.task.0.get() - 1) as usize;
        if let Some(word) = self.tasks.words.get(index / 64) {
            word.fetch_and(!(1 << (index % 64)), Ordering::Release);
        }
    }
}

/// A number is a position in words that were added one by one, so it is more than a number holds only where 2^32 tasks run at once, which no
/// system allows.
#[cold]
#[inline(never)]
fn too_many_tasks() -> ! {
    panic!("more tasks run at once than a task number can name")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_free_number_is_given_and_is_given_again_when_it_is_free() {
        let tasks = Tasks::default();
        let (a, b, c) = (tasks.lease(), tasks.lease(), tasks.lease());
        assert_eq!(
            [a.task.number(), b.task.number(), c.task.number()],
            [1, 2, 3]
        );
        drop(b);
        assert_eq!(tasks.lease().task.number(), 2);
        drop(a);
        assert_eq!(tasks.lease().task.number(), 1);
    }

    #[test]
    fn more_tasks_than_a_word_hold_are_named() {
        let tasks = Tasks::default();
        let leases: Vec<_> = (0..200).map(|_| tasks.lease()).collect();
        let numbers: std::collections::BTreeSet<_> =
            leases.iter().map(|lease| lease.task.number()).collect();
        assert_eq!(numbers.len(), 200);
        assert_eq!(numbers.last(), Some(&200));
    }

    #[test]
    fn tasks_that_start_and_end_on_many_threads_never_share_a_number_while_they_run() {
        let tasks = Tasks::default();
        let held = std::sync::Mutex::new(std::collections::BTreeSet::new());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..2000 {
                        let lease = tasks.lease();
                        assert!(held.lock().unwrap().insert(lease.task.number()));
                        assert!(held.lock().unwrap().remove(&lease.task.number()));
                    }
                });
            }
        });
    }
}
