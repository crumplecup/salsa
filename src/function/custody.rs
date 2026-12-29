//! Claims that move by age, so that no circle of waiting can form and none has to be looked for.
//!
//! A key has one word: empty, or the age of the task that has claimed it. A task that finds a word taken waits for it, or, when it
//! is the elder of the two and the owner is waiting, takes it, with what the owner claimed after it. The owner is told when it
//! wakes that it has lost claims, and goes back to where it took them. An elder never waits for a task that is waiting, so ages
//! fall along any chain of waits and the chain ends.
//!
//! A task has its claims as a list of its own, which it hands to the others only for as long as it waits: a task that runs has
//! nothing that could be taken from it, and claiming a free word takes no lock.
//!
//! Not yet what a query claims with: see `docs/planning/cycle-build.md`.
#![forbid(unsafe_code)]

use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Condvar, Mutex, MutexGuard};

/// Set on a word that a task waits for, so that giving it up wakes. The rest of the word is the owner's age.
const WAITED: u64 = 1 << 63;

/// How old a task is: the smaller number is the elder. It does not change while the task lives.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Age(u64);

/// The claim word of one key.
#[derive(Default)]
pub(super) struct Word(AtomicU64);

/// The owner that a word's bits say.
fn owner_in(bits: u64) -> Option<Age> {
    match bits & !WAITED {
        0 => None,
        age => Some(Age(age)),
    }
}

impl Word {
    fn owner(&self) -> Option<Age> {
        owner_in(self.0.load(Ordering::Acquire))
    }

    /// Makes `age` the owner of a word that is held still: by a task that is here, or one that waits, under the lock.
    fn hand_to(&self, age: Age) {
        let waited = self.0.load(Ordering::Relaxed) & WAITED;
        self.0.store(age.0 | waited, Ordering::Release);
    }
}

/// One claim in a task's list, and which taking of it this is.
struct Held<'w> {
    word: &'w Word,
    taking: u64,
}

/// A task that waits, with the claims it left where others can reach them.
struct Parked<'w> {
    age: Age,
    on: &'w Word,
    held: Vec<Held<'w>>,
    /// The task's count of takings, which what is handed to it is numbered by.
    takings: u64,
    lost: bool,
}

/// Where the tasks of one database meet: the ones that wait, and the count that ages are taken from.
#[derive(Default)]
pub(super) struct Custody<'w> {
    parked: Mutex<Vec<Parked<'w>>>,
    changed: Condvar,
    born: AtomicU64,
}

/// The proof of one claim: what publishing the key and giving it up takes. A task that loses claims is left with marks that
/// hold nothing, which [`Task::holds`] says.
pub(super) struct Mark {
    taking: u64,
}

/// The task lost claims while it waited: what it computed with them is to be dropped, back to the frame that took the first.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Lost;

/// A line of computation that claims keys: one handle of the database, for one revision.
pub(super) struct Task<'c, 'w> {
    custody: &'c Custody<'w>,
    age: Age,
    held: Vec<Held<'w>>,
    takings: u64,
}

impl<'w> Custody<'w> {
    /// A new task, younger than every one before it.
    pub(super) fn task(&self) -> Task<'_, 'w> {
        // Sixty-three bits of ages: a task born every nanosecond would take three centuries to use them.
        let age = Age(self.born.fetch_add(1, Ordering::Relaxed) + 1);
        Task {
            custody: self,
            age,
            held: Vec::new(),
            takings: 0,
        }
    }
}

impl<'w> Task<'_, 'w> {
    /// Claims `word`, waiting for it if it must.
    ///
    /// A word that the task holds already, as it may after taking from another, is claimed again on top of the others. That a
    /// key is on the task's own path, and so in a cycle, is for the path to say and not for its claim.
    #[inline]
    pub(super) fn claim(&mut self, word: &'w Word) -> Result<Mark, Lost> {
        if word
            .0
            .compare_exchange(0, self.age.0, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return Ok(self.push(word));
        }
        self.contend(word)
    }

    /// Whether what `mark` was made for is still the task's. Claims are lost only while a task waits, in [`Self::claim`], so
    /// this answer stands until the next claim.
    pub(super) fn holds(&self, mark: &Mark) -> bool {
        self.depth_of(mark).is_some()
    }

    fn depth_of(&self, mark: &Mark) -> Option<usize> {
        self.held
            .iter()
            .rposition(|held| held.taking == mark.taking)
    }

    /// Gives up the claim of `mark` and every claim taken after it, which are those of the keys it was computed with and not
    /// yet given up: the members of a cycle it heads. Nothing is given up, and this says so, if the claim was lost.
    pub(super) fn release(&mut self, mark: Mark) -> bool {
        let depth = self.depth_of(&mark);
        if let Some(depth) = depth {
            self.release_from(depth);
        }
        depth.is_some()
    }

    fn push(&mut self, word: &'w Word) -> Mark {
        self.takings += 1;
        self.held.push(Held {
            word,
            taking: self.takings,
        });
        Mark {
            taking: self.takings,
        }
    }

    fn release_from(&mut self, depth: usize) {
        let mut waited = false;
        for held in self.held.drain(depth..).rev() {
            waited |= held.word.0.swap(0, Ordering::Release) & WAITED != 0;
        }
        if waited {
            // A waiter marks the word and parks without letting go of the lock between, so once the lock is had it hears this.
            drop(self.custody.parked.lock());
            self.custody.changed.notify_all();
        }
    }

    /// The word was not free.
    #[cold]
    fn contend(&mut self, word: &'w Word) -> Result<Mark, Lost> {
        let custody = self.custody;
        let mut parked = custody.parked.lock();
        loop {
            let seen = word.0.load(Ordering::Acquire);
            let Some(owner) = owner_in(seen) else {
                if word
                    .0
                    .compare_exchange(seen, self.age.0, Ordering::Acquire, Ordering::Relaxed)
                    .is_ok()
                {
                    return Ok(self.push(word));
                }
                continue;
            };
            if owner == self.age {
                self.held.retain(|held| !std::ptr::eq(held.word, word));
                return Ok(self.push(word));
            }
            if self.age < owner
                && let Some(mark) = self.take(&mut parked, owner, word)
            {
                custody.changed.notify_all();
                return Ok(mark);
            }
            // To wait is all that is left, and a task that waits keeps nothing that an elder is waiting for.
            if self.give(&mut parked) {
                custody.changed.notify_all();
                return Err(Lost);
            }
            if word
                .0
                .compare_exchange(seen, seen | WAITED, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                // It was given up in the meantime.
                continue;
            }
            let (again, woken) = self.park(parked, word, owner);
            parked = again;
            if let Some(woken) = woken {
                return woken;
            }
        }
    }

    /// Takes `word`, and what was claimed after it, from the task of age `owner`, if that task waits.
    fn take(&mut self, parked: &mut [Parked<'w>], owner: Age, word: &'w Word) -> Option<Mark> {
        let loser = parked.iter_mut().find(|parked| parked.age == owner)?;
        let at = loser
            .held
            .iter()
            .position(|held| std::ptr::eq(held.word, word))?;
        let mut first = None;
        for held in loser.held.split_off(at) {
            held.word.hand_to(self.age);
            let mark = self.push(held.word);
            first.get_or_insert(mark);
        }
        loser.lost = true;
        first
    }

    /// Hands to each elder that waits for one of this task's claims that claim and those after it. True if anything went.
    fn give(&mut self, parked: &mut [Parked<'w>]) -> bool {
        let mut gave = false;
        loop {
            let eldest = parked
                .iter_mut()
                .filter(|waiter| waiter.age < self.age)
                .filter_map(|waiter| {
                    let at = self
                        .held
                        .iter()
                        .position(|held| std::ptr::eq(held.word, waiter.on))?;
                    Some((waiter, at))
                })
                .min_by_key(|(waiter, _)| waiter.age);
            let Some((waiter, at)) = eldest else {
                return gave;
            };
            for held in self.held.split_off(at) {
                held.word.hand_to(waiter.age);
                waiter.takings += 1;
                waiter.held.push(Held {
                    word: held.word,
                    taking: waiter.takings,
                });
            }
            gave = true;
        }
    }

    /// Waits until something about `word` or about this task's claims is different. `None` if the word is to be looked at again.
    fn park<'l>(
        &mut self,
        mut parked: MutexGuard<'l, Vec<Parked<'w>>>,
        word: &'w Word,
        owner: Age,
    ) -> (MutexGuard<'l, Vec<Parked<'w>>>, Option<Result<Mark, Lost>>)
    where
        'w: 'l,
    {
        let custody = self.custody;
        parked.push(Parked {
            age: self.age,
            on: word,
            held: std::mem::take(&mut self.held),
            takings: self.takings,
            lost: false,
        });
        loop {
            parked = custody.changed.wait(parked);
            let Some(at) = parked.iter().position(|parked| parked.age == self.age) else {
                // Only the task itself takes its entry out, so it is there.
                return (parked, Some(Err(Lost)));
            };
            // It sleeps on only while a release would still wake it: the same owner, and the word still marked. The owner alone
            // does not say that, as the word may have been given up and claimed again by the same task since.
            if !parked[at].lost && word.0.load(Ordering::Acquire) == (owner.0 | WAITED) {
                continue;
            }
            let woken = parked.swap_remove(at);
            self.held = woken.held;
            self.takings = woken.takings;
            if woken.lost {
                return (parked, Some(Err(Lost)));
            }
            // Handed here, it is in the list with what came after it. Otherwise it is free, or another's, and is looked at again.
            let given = self
                .held
                .iter()
                .find(|held| std::ptr::eq(held.word, word))
                .map(|held| {
                    Ok(Mark {
                        taking: held.taking,
                    })
                });
            return (parked, given);
        }
    }
}

impl Drop for Task<'_, '_> {
    /// A task that goes away, however it does, gives up what it has.
    fn drop(&mut self) {
        self.release_from(0);
    }
}

/// Every claim that a task has is its own, and no two are numbered alike.
#[cfg(test)]
fn audit(task: &Task<'_, '_>) {
    for (at, held) in task.held.iter().enumerate() {
        assert_eq!(held.word.owner(), Some(task.age));
        assert!(held.taking <= task.takings);
        assert!(
            task.held[..at]
                .iter()
                .all(|earlier| earlier.taking != held.taking)
        );
    }
}

#[cfg(all(test, not(shuttle)))]
mod tests {
    use super::*;
    use crate::sync::thread;

    /// Waits until `tasks` tasks wait.
    fn until_waiting(custody: &Custody<'_>, tasks: usize) {
        while custody.parked.lock().len() < tasks {
            thread::yield_now();
        }
    }

    #[test]
    fn a_free_word_is_claimed_and_given_up() {
        let (a, custody) = (Word::default(), Custody::default());
        let mut task = custody.task();
        let mark = task.claim(&a).unwrap();
        assert_eq!(a.owner(), Some(task.age));
        assert!(task.release(mark));
        assert_eq!(a.owner(), None);
    }

    #[test]
    fn a_word_that_is_held_is_claimed_again_on_top() {
        let (a, b) = (Word::default(), Word::default());
        let custody = Custody::default();
        let mut task = custody.task();
        let first = task.claim(&a).unwrap();
        let second = task.claim(&b).unwrap();
        let again = task.claim(&a).unwrap();
        assert!(!task.holds(&first));
        assert!(task.release(again));
        assert_eq!(a.owner(), None);
        assert_eq!(b.owner(), Some(task.age));
        assert!(task.release(second));
    }

    #[test]
    fn a_release_gives_up_what_was_claimed_after() {
        let (a, b) = (Word::default(), Word::default());
        let custody = Custody::default();
        let mut task = custody.task();
        let head = task.claim(&a).unwrap();
        let member = task.claim(&b).unwrap();
        assert!(task.release(head));
        assert_eq!((a.owner(), b.owner()), (None, None));
        assert!(!task.release(member));
    }

    #[test]
    fn a_younger_task_waits_for_a_running_elder() {
        let (a, custody) = (Word::default(), Custody::default());
        let mut elder = custody.task();
        let mut younger = custody.task();
        let mark = elder.claim(&a).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let claimed = younger.claim(&a).is_ok();
                audit(&younger);
                claimed
            });
            until_waiting(&custody, 1);
            assert!(elder.release(mark));
            assert!(waiter.join().unwrap());
        });
    }

    #[test]
    fn an_elder_takes_from_a_waiting_younger_what_was_claimed_after() {
        let (a, b, c) = (Word::default(), Word::default(), Word::default());
        let custody = Custody::default();
        let mut third = custody.task();
        let mut elder = custody.task();
        let mut younger = custody.task();
        let held_by_third = third.claim(&c).unwrap();
        let of_a = younger.claim(&a).unwrap();
        let of_b = younger.claim(&b).unwrap();
        thread::scope(|scope| {
            let loser = scope.spawn(|| (younger.claim(&c).err(), younger));
            until_waiting(&custody, 1);
            let taken = elder.claim(&a).unwrap();
            audit(&elder);
            assert_eq!((a.owner(), b.owner()), (Some(elder.age), Some(elder.age)));

            let (lost, mut younger) = loser.join().unwrap();
            assert_eq!(lost, Some(Lost));
            assert!(!younger.holds(&of_a) && !younger.holds(&of_b));
            assert!(!younger.release(of_a));
            assert!(elder.release(taken));
            assert_eq!((a.owner(), b.owner()), (None, None));
        });
        assert!(third.release(held_by_third));
    }

    #[test]
    fn a_task_about_to_wait_gives_what_an_elder_waits_for() {
        let (a, b) = (Word::default(), Word::default());
        let custody = Custody::default();
        let mut elder = custody.task();
        let mut younger = custody.task();
        let of_a = younger.claim(&a).unwrap();
        elder.claim(&b).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let claimed = elder.claim(&a).is_ok();
                audit(&elder);
                (claimed, elder)
            });
            // The younger one runs, so the elder waits.
            until_waiting(&custody, 1);
            assert_eq!(younger.claim(&b).err(), Some(Lost));
            assert!(!younger.holds(&of_a));
            let (claimed, _elder) = waiter.join().unwrap();
            assert!(claimed);
        });
    }

    /// A word can be given up and claimed again by the same task before its waiter has looked: the owner is as it was, and the
    /// mark that would wake the waiter is gone. That is set up here by hand, which the threads alone do only by chance.
    #[test]
    fn a_waiter_marks_a_word_that_has_come_back_to_the_same_owner() {
        let (a, custody) = (Word::default(), Custody::default());
        let mut elder = custody.task();
        let mut younger = custody.task();
        let mark = elder.claim(&a).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| younger.claim(&a).is_ok());
            until_waiting(&custody, 1);
            {
                let _parked = custody.parked.lock();
                a.0.store(elder.age.0, Ordering::Release);
                custody.changed.notify_all();
            }
            // The waiter marks it again. Without that the release below would wake no one.
            for _ in 0..1_000_000 {
                if a.0.load(Ordering::Acquire) & WAITED != 0 {
                    break;
                }
                thread::yield_now();
            }
            assert!(elder.release(mark));
            assert!(waiter.join().unwrap());
        });
    }

    #[test]
    fn a_task_that_goes_away_gives_up_what_it_has() {
        let (a, custody) = (Word::default(), Custody::default());
        let mut elder = custody.task();
        let mut younger = custody.task();
        elder.claim(&a).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| younger.claim(&a).is_ok());
            until_waiting(&custody, 1);
            drop(elder);
            assert!(waiter.join().unwrap());
        });
    }

    /// Threads that claim the same few words in every order, going back to the start when they lose: that they all finish says
    /// that none waits in a circle and that no claim is left behind.
    #[test]
    fn many_tasks_in_every_order_all_finish() {
        const THREADS: u64 = 6;
        const ROUNDS: usize = if cfg!(miri) { 3 } else { 3000 };
        let words: [Word; 4] = Default::default();
        let custody = Custody::default();
        thread::scope(|scope| {
            for seed in 1..=THREADS {
                let (words, custody) = (&words, &custody);
                scope.spawn(move || {
                    let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    for _ in 0..ROUNDS {
                        let mut task = custody.task();
                        let wanted: [usize; 3] = std::array::from_fn(|_| {
                            random ^= random << 13;
                            random ^= random >> 7;
                            random ^= random << 17;
                            (random >> 5) as usize % words.len()
                        });
                        'again: loop {
                            for &at in &wanted {
                                if task.claim(&words[at]).is_err() {
                                    continue 'again;
                                }
                                audit(&task);
                                thread::yield_now();
                            }
                            break;
                        }
                    }
                });
            }
        });
        assert!(words.iter().all(|word| word.owner().is_none()));
    }
}

/// The interleavings that threads show by chance, searched for. Shuttle says so itself when every thread is stuck.
#[cfg(all(test, shuttle))]
mod shuttle_tests {
    use super::*;
    use crate::sync::thread;

    /// Words and a custody for the threads of one execution, which are not scoped: they are never freed.
    fn world<const N: usize>() -> (&'static [Word; N], &'static Custody<'static>) {
        (
            Box::leak(Box::new(std::array::from_fn(|_| Word::default()))),
            Box::leak(Box::default()),
        )
    }

    /// Many schedules drawn at random, and many of the kind that finds an order of a few steps.
    fn search(scenario: fn()) {
        shuttle::check_random(scenario, 20_000);
        shuttle::check_pct(scenario, 20_000, 3);
    }

    /// A thread for each list, the first the eldest, which claims its words in order, goes back to the first when it loses,
    /// and gives them up by going away.
    fn each_claims(wanted: &[&'static [usize]]) {
        let (words, custody) = world::<3>();
        let threads: Vec<_> = wanted
            .iter()
            .map(|&wanted| {
                let mut task = custody.task();
                thread::spawn(move || {
                    'again: loop {
                        for &at in wanted {
                            if task.claim(&words[at]).is_err() {
                                continue 'again;
                            }
                            audit(&task);
                        }
                        break;
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(words.iter().all(|word| word.owner().is_none()));
    }

    #[test]
    fn two_that_cross() {
        search(|| each_claims(&[&[0, 1], &[1, 0]]));
    }

    #[test]
    fn three_in_a_ring() {
        search(|| each_claims(&[&[0, 1], &[1, 2], &[2, 0]]));
    }

    #[test]
    fn three_over_three_words() {
        search(|| each_claims(&[&[0, 1, 2], &[2, 1, 0], &[1, 0, 2]]));
    }

    /// The elder gives a word up and claims it again while the younger waits for it.
    #[test]
    fn a_word_that_comes_back_to_the_task_that_gave_it_up() {
        search(|| {
            let (words, custody) = world::<1>();
            let mut elder = custody.task();
            let mut younger = custody.task();
            let first = thread::spawn(move || {
                for _ in 0..2 {
                    // The eldest loses nothing: what it claims it holds until it gives it up.
                    let mark = elder.claim(&words[0]).unwrap();
                    assert!(elder.holds(&mark));
                    assert!(elder.release(mark));
                }
            });
            let second = thread::spawn(move || {
                let mark = younger.claim(&words[0]).unwrap();
                assert!(younger.release(mark));
            });
            first.join().unwrap();
            second.join().unwrap();
        });
    }
}
