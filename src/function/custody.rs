//! Claims that move by age, so that no circle of waiting can form and none has to be looked for.
//!
//! A key has one word: empty, or the number of the task that has claimed it. A task's number is its age, the smaller the elder,
//! and a task is a thread: two handles of one thread are one task. A task that finds a word taken waits for it, or, when it is the
//! elder of the two and the owner is waiting, takes it, with what the owner claimed after it. A task about to wait first gives
//! what an elder is waiting for. The one that lost claims is told when it wakes, and goes back to where it took them. An elder so
//! never waits for a task that is waiting: ages fall along any chain of waits, and the chain ends.
//!
//! A handle has its claims as a list of its own ([`Claims`]), which it moves to where the others meet only for as long as it
//! waits: a task that runs has nothing that could be taken from it, and claiming a free word takes no lock.
//!
//! A claim is listed by its key. Its word is what the claimer has at hand, and is looked up (`word_of`) only for a key that
//! someone else claimed: by a thief, a giver, and whoever gives up more than its own claim.
#![forbid(unsafe_code)]

use std::num::NonZeroU32;

use crate::sync::atomic::{AtomicU64, Ordering};
use crate::sync::{Mutex, MutexGuard};

use self::sleeping::Bed;

/// Sleeping on a word, which can be done only by one who has just seen that it will be woken.
mod sleeping {
    use super::WAITED;
    use crate::sync::atomic::{AtomicU64, Ordering};
    use crate::sync::{Condvar, MutexGuard};
    use std::num::NonZeroU32;

    /// The lock, held, with the word seen under it to be `holder`'s still and marked: a release will wake. It is the guard
    /// itself, so the sight cannot be kept without what keeps it true, and one sleep uses it up.
    ///
    /// The owner alone would not say it: a word can be given up, which wakes and takes the mark off, and claimed again by the
    /// same task before the waiter looks.
    pub(super) struct Marked<'a, T>(MutexGuard<'a, T>);

    impl<'a, T> Marked<'a, T> {
        /// The guard back, where there is nothing to sleep on.
        pub(super) fn see(
            guard: MutexGuard<'a, T>,
            word: &AtomicU64,
            holder: NonZeroU32,
        ) -> Result<Self, MutexGuard<'a, T>> {
            match word.load(Ordering::Acquire) == (u64::from(holder.get()) | WAITED) {
                true => Ok(Self(guard)),
                false => Err(guard),
            }
        }
    }

    /// What tasks sleep on. Nothing else reaches it.
    #[derive(Default)]
    pub(super) struct Bed(Condvar);

    impl Bed {
        pub(super) fn sleep<'a, T>(&self, marked: Marked<'a, T>) -> MutexGuard<'a, T> {
            self.0.wait(marked.0)
        }

        pub(super) fn wake_all(&self) {
            self.0.notify_all();
        }
    }
}

/// Set on a word that a task waits for, so that giving it up wakes. The rest of the word is the owner's number.
const WAITED: u64 = 1 << 63;

/// The number of the task that a word's bits say has it.
fn owner_in(bits: u64) -> Option<NonZeroU32> {
    NonZeroU32::new((bits & !WAITED) as u32)
}

/// The number of the task that has the claim of `word`, if one has.
pub(crate) fn owner(word: &AtomicU64) -> Option<NonZeroU32> {
    owner_in(word.load(Ordering::Acquire))
}

/// Makes `task` the owner of a word that is held still: by a task that is here, or one that waits, under the lock.
fn hand_to(word: &AtomicU64, task: NonZeroU32) {
    let waited = word.load(Ordering::Relaxed) & WAITED;
    word.store(u64::from(task.get()) | waited, Ordering::Release);
}

/// How a claim is in a handle's list, when no computation below it on the path is waiting for it to be given up.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kept {
    /// On the path: what claimed it is still running.
    No,
    /// A member of a cycle, whose claim lasts until the head of the cycle gives up its own.
    Member,
    /// Taken or given with another claim: whoever computes the key takes it up, and gives it up when it has.
    Inherited,
}

/// One claim in a handle's list, and which taking of it this is.
struct Held<K> {
    key: K,
    taking: u64,
    kept: Kept,
}

/// The words that a handle gives up together, and then those who wait for them woken.
///
/// Where the handle panicked, whoever waits is told before the word is free, so it is the lock they look under that is held
/// meanwhile: a waiter cannot find the word free and not yet have been told why.
struct Freeing<'c, K> {
    custody: &'c Custody<K>,
    telling: Option<MutexGuard<'c, Vec<Parked<K>>>>,
    waited: bool,
}

impl<'c, K: Copy + PartialEq> Freeing<'c, K> {
    fn begin(custody: &'c Custody<K>, panicked: bool) -> Self {
        Self {
            custody,
            telling: panicked.then(|| custody.parked.lock()),
            waited: false,
        }
    }

    fn free(&mut self, key: K, word: &AtomicU64) {
        if let Some(parked) = &mut self.telling {
            for waiter in parked.iter_mut() {
                waiter.panicked |= waiter.on == key;
            }
        }
        self.waited |= word.swap(0, Ordering::Release) & WAITED != 0;
    }
}

impl<K> Drop for Freeing<'_, K> {
    fn drop(&mut self) {
        // The lock is let go before it is taken again to wake.
        self.telling = None;
        if self.waited {
            self.custody.wake();
        }
    }
}

/// The claims of one handle, in the order they were taken.
pub(crate) struct Claims<K> {
    held: Vec<Held<K>>,
    takings: u64,
    /// The claim from which some were lost, until the handle has gone back that far.
    lost_from: Option<usize>,
}

impl<K> Default for Claims<K> {
    fn default() -> Self {
        Self {
            held: Vec::new(),
            takings: 0,
            lost_from: None,
        }
    }
}

/// The proof of one claim: what publishing the key and giving it up takes. A handle that loses claims is left with marks that
/// hold nothing, which [`Claims::holds`] says.
pub(crate) struct Mark {
    taking: u64,
    /// The claim is taken up where it stood in the list, and is given up alone: what was claimed after it is not its own.
    alone: bool,
}

impl Mark {
    /// Which claim of the handle this is of: the number it was taken under.
    pub(crate) fn taking(&self) -> Taking {
        Taking(self.taking)
    }
}

/// Which claim of a handle: the number that the handle's own counter gave it when it was taken (or taken up again). A handle's numbers
/// are never given twice, so two claims of one handle are never the same, and what is made under a claim can say whose it is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Taking(u64);

/// Why reading a key that the task has claimed is a cycle: three states that the claim's own list tells apart.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Cycled {
    /// This handle is computing it, further down its path: the claim is in its list, and what runs under that claim runs above the reader.
    OnPath(Taking),
    /// A member of a cycle, kept for its head, which may not be entered again where the reader asked not to.
    Kept,
    /// The task has it, and this handle does not: another handle of the same thread claimed it, so nothing of what that handle runs is
    /// above this reader.
    Elsewhere,
}

/// What claiming comes to, when it does not cost the handle what it had.
pub(crate) enum Claimed {
    Taken(Mark),
    /// A member of a cycle, taken up again: it is kept for the head when this computation is done with it.
    Again(Mark),
    /// The key is being computed by the task already: reading it is a cycle.
    Cycle(Cycled),
}

/// A key that a task asks for, with what it has at hand of it.
#[derive(Clone, Copy)]
pub(crate) struct Want<'a, K> {
    pub(crate) key: K,
    pub(crate) word: &'a AtomicU64,
    /// Whether a member of a cycle may be entered again.
    pub(crate) again: bool,
}

/// What a wait comes to: `None` if the word is to be looked at again.
type Woken = Option<Result<Claimed, Stop>>;

/// Why a claim was not had.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    /// Claims were lost while waiting: what was computed with them is to be dropped, back to the read that took the first.
    Lost,
    /// The task that had the key panicked.
    OwnerPanicked,
}

/// A task that waits, with the claims it left where others can reach them.
struct Parked<K> {
    task: NonZeroU32,
    on: K,
    claims: Claims<K>,
    /// Claims were taken from the task in this wait. A loss from before, not yet acted on, is in the claims and not here.
    robbed: bool,
    panicked: bool,
}

/// Where the tasks of one storage meet: the ones that wait.
pub(crate) struct Custody<K> {
    parked: Mutex<Vec<Parked<K>>>,
    changed: Bed,
}

impl<K> Custody<K> {
    #[cold]
    fn wake(&self) {
        // A waiter marks the word and parks without letting go of the lock between, so once the lock is had it hears this.
        drop(self.parked.lock());
        self.changed.wake_all();
    }
}

impl<K> Default for Custody<K> {
    fn default() -> Self {
        Self {
            parked: Mutex::new(Vec::new()),
            changed: Bed::default(),
        }
    }
}

/// That claims were lost, and none below the reader that is told: a reason to go back to the start. Only [`Claims::lost_above`] makes one.
#[derive(Clone, Copy)]
pub(crate) struct Lost(());

impl<K: Copy + PartialEq> Claims<K> {
    /// How many claims the handle holds: what a read that has lost claims is measured against.
    #[inline]
    pub(crate) fn depth(&self) -> usize {
        self.held.len()
    }

    /// The proof that claims were lost and none from below `depth`, which the reader that had that many may then ask for again, if
    /// they were. It is given once, and stands until it is: the frames that unwind to the reader give up what they still hold on the way.
    pub(crate) fn lost_above(&mut self, depth: usize) -> Option<Lost> {
        match self.lost_from {
            Some(from) if from >= depth => {
                self.lost_from = None;
                Some(Lost(()))
            }
            _ => None,
        }
    }

    /// Whether what `mark` was made for is still the handle's. Claims are lost only while a task waits, so this answer stands
    /// until the next claim.
    #[inline]
    pub(crate) fn holds(&self, mark: &Mark) -> bool {
        // A claim is lost only with a loss recorded, and the record stands until whatever held a lost claim has unwound.
        self.lost_from.is_none() || self.at(mark).is_some()
    }

    /// Whether the key is claimed by a computation that is on the path.
    pub(crate) fn is_on_path(&self, key: K) -> bool {
        self.held
            .iter()
            .any(|held| held.key == key && held.kept == Kept::No)
    }

    /// Leaves the claim of `mark` for the head of its cycle to give up, with its own.
    pub(crate) fn keep(&mut self, mark: Mark) {
        if let Some(at) = self.at(&mark) {
            self.held[at].kept = Kept::Member;
        }
    }

    #[inline]
    fn at(&self, mark: &Mark) -> Option<usize> {
        // The claim asked about is nearly always the last one taken.
        match self.held.last() {
            Some(last) if last.taking == mark.taking => Some(self.held.len() - 1),
            _ => self
                .held
                .iter()
                .rposition(|held| held.taking == mark.taking),
        }
    }

    fn push(&mut self, key: K, kept: Kept) -> Mark {
        self.takings += 1;
        self.held.push(Held {
            key,
            taking: self.takings,
            kept,
        });
        Mark {
            taking: self.takings,
            alone: false,
        }
    }

    /// Takes up a claim that the handle holds and that no computation on the path has: why not, if the key is on the path, or is
    /// another handle's, or is a member of a cycle that may not be entered again.
    fn take_up(&mut self, key: K, again: bool) -> Result<Claimed, Cycled> {
        let at = self
            .held
            .iter()
            .rposition(|held| held.key == key)
            .ok_or(Cycled::Elsewhere)?;
        let kept = self.held[at].kept;
        if kept == Kept::No {
            return Err(Cycled::OnPath(Taking(self.held[at].taking)));
        }
        if kept == Kept::Member && !again {
            return Err(Cycled::Kept);
        }
        self.takings += 1;
        let held = &mut self.held[at];
        held.taking = self.takings;
        held.kept = Kept::No;
        let mark = Mark {
            taking: self.takings,
            alone: true,
        };
        Ok(match kept {
            Kept::Member => Claimed::Again(mark),
            _ => Claimed::Taken(mark),
        })
    }
}

impl<K: Copy + PartialEq> Custody<K> {
    /// Claims what `task` wants if it can be had without waiting.
    #[inline]
    pub(crate) fn try_claim(
        &self,
        claims: &mut Claims<K>,
        task: NonZeroU32,
        want: Want<'_, K>,
    ) -> Option<Claimed> {
        let Want { key, word, again } = want;
        let free = u64::from(task.get());
        match word.compare_exchange(0, free, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => Some(Claimed::Taken(claims.push(key, Kept::No))),
            Err(bits) if owner_in(bits) == Some(task) => {
                Some(claims.take_up(key, again).unwrap_or_else(Claimed::Cycle))
            }
            Err(_) => None,
        }
    }

    /// Claims what `task` wants, waiting for it if it must. `waiting` is told whom it is about to wait for.
    #[inline]
    pub(crate) fn claim<'w>(
        &self,
        claims: &mut Claims<K>,
        task: NonZeroU32,
        want: Want<'_, K>,
        word_of: impl Fn(K) -> Option<&'w AtomicU64>,
        waiting: impl FnOnce(NonZeroU32),
    ) -> Result<Claimed, Stop> {
        match self.try_claim(claims, task, want) {
            Some(claimed) => Ok(claimed),
            None => self.contend(claims, task, want, word_of, waiting),
        }
    }

    /// The word was another's.
    #[cold]
    fn contend<'w>(
        &self,
        claims: &mut Claims<K>,
        task: NonZeroU32,
        want: Want<'_, K>,
        word_of: impl Fn(K) -> Option<&'w AtomicU64>,
        waiting: impl FnOnce(NonZeroU32),
    ) -> Result<Claimed, Stop> {
        let Want { key, word, .. } = want;
        let mut waiting = Some(waiting);
        let mut parked = self.parked.lock();
        loop {
            if let Some(claimed) = self.try_claim(claims, task, want) {
                return Ok(claimed);
            }
            let seen = word.load(Ordering::Acquire);
            let Some(holder) = owner_in(seen) else {
                continue;
            };
            if task < holder
                && let Some(mark) = Self::take(claims, task, &mut parked, holder, key, &word_of)
            {
                self.changed.wake_all();
                return Ok(Claimed::Taken(mark));
            }
            // To wait is all that is left, and a task that waits keeps nothing that an elder is waiting for.
            if Self::give(claims, task, &mut parked, &word_of) {
                self.changed.wake_all();
                return Err(Stop::Lost);
            }
            if word
                .compare_exchange(seen, seen | WAITED, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
            {
                // It was given up in the meantime.
                continue;
            }
            if let Some(waiting) = waiting.take() {
                waiting(holder);
            }
            let (again, woken) = self.park(claims, task, parked, want, holder);
            parked = again;
            if let Some(woken) = woken {
                // The handle unwinds now, and what it was only given nothing below will give up.
                if let Err(Stop::OwnerPanicked) = woken {
                    claims.held.retain(|held| {
                        let given = held.kept == Kept::Inherited;
                        if given && let Some(word) = word_of(held.key) {
                            word.swap(0, Ordering::Release);
                        }
                        !given
                    });
                    self.changed.wake_all();
                }
                return woken;
            }
        }
    }

    /// Takes `key`, and what was claimed after it, from the task `holder`, if that task waits.
    fn take<'w>(
        claims: &mut Claims<K>,
        task: NonZeroU32,
        parked: &mut [Parked<K>],
        holder: NonZeroU32,
        key: K,
        word_of: &impl Fn(K) -> Option<&'w AtomicU64>,
    ) -> Option<Mark> {
        let loser = parked.iter_mut().find(|parked| parked.task == holder)?;
        let at = loser.claims.held.iter().position(|held| held.key == key)?;
        let mut first = None;
        for held in loser.claims.held.split_off(at) {
            let Some(word) = word_of(held.key) else {
                continue;
            };
            hand_to(word, task);
            // What was asked for is claimed; what came with it waits to be computed.
            let kept = match first {
                None => Kept::No,
                Some(_) => Kept::Inherited,
            };
            let mark = claims.push(held.key, kept);
            first.get_or_insert(mark);
        }
        loser.claims.lost_from = Some(loser.claims.lost_from.map_or(at, |from| from.min(at)));
        loser.robbed = true;
        first
    }

    /// Hands to each elder that waits for one of these claims that claim and those after it. True if anything went.
    fn give<'w>(
        claims: &mut Claims<K>,
        task: NonZeroU32,
        parked: &mut [Parked<K>],
        word_of: &impl Fn(K) -> Option<&'w AtomicU64>,
    ) -> bool {
        let mut gave = false;
        loop {
            let eldest = parked
                .iter_mut()
                .filter(|waiter| waiter.task < task)
                .filter_map(|waiter| {
                    let at = claims.held.iter().position(|held| held.key == waiter.on)?;
                    Some((waiter, at))
                })
                .min_by_key(|(waiter, _)| waiter.task);
            let Some((waiter, at)) = eldest else {
                return gave;
            };
            for held in claims.held.split_off(at) {
                let Some(word) = word_of(held.key) else {
                    continue;
                };
                hand_to(word, waiter.task);
                waiter.claims.push(held.key, Kept::Inherited);
            }
            claims.lost_from = Some(claims.lost_from.map_or(at, |from| from.min(at)));
            gave = true;
        }
    }

    /// Waits until something about `word` or about these claims is different. `None` if the word is to be looked at again.
    fn park<'l>(
        &self,
        claims: &mut Claims<K>,
        task: NonZeroU32,
        mut parked: MutexGuard<'l, Vec<Parked<K>>>,
        want: Want<'_, K>,
        holder: NonZeroU32,
    ) -> (MutexGuard<'l, Vec<Parked<K>>>, Woken) {
        let Want { key, word, .. } = want;
        parked.push(Parked {
            task,
            on: key,
            claims: std::mem::take(claims),
            robbed: false,
            panicked: false,
        });
        loop {
            let Some(at) = parked.iter().position(|parked| parked.task == task) else {
                // Only the task itself takes its entry out, so it is there.
                return (parked, Some(Err(Stop::Lost)));
            };
            let lost = parked[at].robbed;
            if !lost && !parked[at].panicked {
                match sleeping::Marked::see(parked, word, holder) {
                    Ok(marked) => {
                        parked = self.changed.sleep(marked);
                        continue;
                    }
                    Err(unmarked) => parked = unmarked,
                }
            }
            let woken = parked.swap_remove(at);
            *claims = woken.claims;
            if woken.panicked {
                return (parked, Some(Err(Stop::OwnerPanicked)));
            }
            if lost {
                return (parked, Some(Err(Stop::Lost)));
            }
            // Handed here, it is in the list with what came after it, which is given up with it. Otherwise it is free, or another's,
            // and is looked at again.
            let given = (owner(word) == Some(task))
                .then(|| claims.take_up(key, false))
                .and_then(Result::ok)
                .map(|claimed| match claimed {
                    Claimed::Taken(mark) | Claimed::Again(mark) => Ok(Claimed::Taken(Mark {
                        alone: false,
                        ..mark
                    })),
                    Claimed::Cycle(cycled) => Ok(Claimed::Cycle(cycled)),
                });
            return (parked, given);
        }
    }

    /// Gives up the claim of `mark`, whose word is `word`, and unless it stands alone every claim taken after it, which are those
    /// of the keys it was computed with and not yet given up: the members of a cycle it heads. Nothing is given up, and this says
    /// so, if the claim was lost. `panicked` tells those who wait that no result is coming.
    #[inline(always)]
    pub(crate) fn release<'w>(
        &self,
        claims: &mut Claims<K>,
        mark: Mark,
        word: &AtomicU64,
        panicked: bool,
        word_of: impl Fn(K) -> Option<&'w AtomicU64>,
    ) -> bool {
        // What a handle has most often: the claim it is giving up is the last it took, and nothing is to be said of a panic.
        if !panicked
            && claims
                .held
                .last()
                .is_some_and(|last| last.taking == mark.taking)
        {
            claims.held.pop();
            if word.swap(0, Ordering::Release) & WAITED != 0 {
                self.wake();
            }
            return true;
        }
        self.release_under(claims, mark, word, panicked, word_of)
    }

    /// [`Self::release`] where more goes than the last claim, or nothing does.
    #[cold]
    #[inline(never)]
    fn release_under<'w>(
        &self,
        claims: &mut Claims<K>,
        mark: Mark,
        word: &AtomicU64,
        panicked: bool,
        word_of: impl Fn(K) -> Option<&'w AtomicU64>,
    ) -> bool {
        let Some(at) = claims.at(&mark) else {
            return false;
        };
        let own = claims.held[at].key;
        let mut freeing = Freeing::begin(self, panicked);
        let count = if mark.alone {
            1
        } else {
            claims.held.len() - at
        };
        for held in claims.held.drain(at..at + count).rev() {
            let word = match held.key == own {
                true => Some(word),
                false => word_of(held.key),
            };
            if let Some(word) = word {
                freeing.free(held.key, word);
            }
        }
        true
    }

    /// Gives up everything: what a handle that has finished reading has no more use for.
    pub(crate) fn release_all<'w>(
        &self,
        claims: &mut Claims<K>,
        panicked: bool,
        word_of: impl Fn(K) -> Option<&'w AtomicU64>,
    ) {
        let mut freeing = Freeing::begin(self, panicked);
        for held in claims.held.drain(..).rev() {
            if let Some(word) = word_of(held.key) {
                freeing.free(held.key, word);
            }
        }
    }
}

/// What the tests claim with: keys that are places in a list of words, and ages given out as numbers.
#[cfg(test)]
mod test_support {
    use super::*;

    pub(super) type Words = [AtomicU64];

    /// A handle with its age, which is a thread's number outside the tests.
    pub(super) struct Task<'c> {
        pub(super) custody: &'c Custody<usize>,
        pub(super) words: &'c Words,
        pub(super) age: NonZeroU32,
        pub(super) claims: Claims<usize>,
    }

    impl<'c> Task<'c> {
        pub(super) fn new(custody: &'c Custody<usize>, words: &'c Words, age: u32) -> Self {
            Self {
                custody,
                words,
                age: NonZeroU32::new(age).unwrap(),
                claims: Claims::default(),
            }
        }

        pub(super) fn claim_again(&mut self, key: usize, again: bool) -> Result<Claimed, Stop> {
            let words = self.words;
            self.custody.claim(
                &mut self.claims,
                self.age,
                Want {
                    key,
                    word: &words[key],
                    again,
                },
                |other| words.get(other),
                |_| {},
            )
        }

        /// Claims a key that is not on the task's path.
        pub(super) fn claim(&mut self, key: usize) -> Result<Mark, Stop> {
            self.claim_again(key, true).map(|claimed| match claimed {
                Claimed::Taken(mark) | Claimed::Again(mark) => mark,
                Claimed::Cycle(cycled) => panic!("key {key} is on the path: {cycled:?}"),
            })
        }

        pub(super) fn holds(&self, mark: &Mark) -> bool {
            self.claims.holds(mark)
        }

        pub(super) fn release(&mut self, key: usize, mark: Mark) -> bool {
            let words = self.words;
            self.custody
                .release(&mut self.claims, mark, &words[key], false, |other| {
                    words.get(other)
                })
        }

        /// Every claim that the task has is its own, and no two are numbered alike.
        pub(super) fn audit(&self) {
            let held = &self.claims.held;
            for (at, claim) in held.iter().enumerate() {
                assert_eq!(owner(&self.words[claim.key]), Some(self.age));
                assert!(claim.taking <= self.claims.takings);
                assert!(
                    held[..at]
                        .iter()
                        .all(|earlier| earlier.taking != claim.taking && earlier.key != claim.key)
                );
            }
        }
    }

    impl Drop for Task<'_> {
        fn drop(&mut self) {
            let words = self.words;
            self.custody
                .release_all(&mut self.claims, false, |key| words.get(key));
        }
    }

    pub(super) fn words<const N: usize>() -> [AtomicU64; N] {
        std::array::from_fn(|_| AtomicU64::new(0))
    }
}

#[cfg(all(test, not(shuttle)))]
mod tests {
    use super::test_support::{Task, words};
    use super::*;
    use crate::sync::thread;

    /// Waits until `tasks` tasks wait.
    fn until_waiting(custody: &Custody<usize>, tasks: usize) {
        while custody.parked.lock().len() < tasks {
            thread::yield_now();
        }
    }

    fn held_by(word: &AtomicU64) -> u32 {
        owner(word).map_or(0, NonZeroU32::get)
    }

    #[test]
    fn a_free_word_is_claimed_and_given_up() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut task = Task::new(&custody, &w, 1);
        let mark = task.claim(0).unwrap();
        assert_eq!(held_by(&w[0]), 1);
        assert!(task.release(0, mark));
        assert_eq!(held_by(&w[0]), 0);
    }

    #[test]
    fn a_key_on_the_path_is_said_to_be_there() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut task = Task::new(&custody, &w, 1);
        let mark = task.claim(0).unwrap();
        assert!(matches!(
            task.claim_again(0, true),
            Ok(Claimed::Cycle(Cycled::OnPath(_)))
        ));
        // So is one that another handle of the same thread has.
        let mut other = Task::new(&custody, &w, 1);
        assert!(matches!(
            other.claim_again(0, true),
            Ok(Claimed::Cycle(Cycled::Elsewhere))
        ));
        assert!(task.release(0, mark));
    }

    #[test]
    fn a_member_of_a_cycle_is_kept_for_its_head() {
        let (w, custody) = (words::<3>(), Custody::default());
        let mut task = Task::new(&custody, &w, 1);
        let head = task.claim(0).unwrap();
        let member = task.claim(1).unwrap();
        task.claims.keep(member);
        // It may be entered again where that is allowed, and is kept again afterwards.
        assert!(matches!(
            task.claim_again(1, false),
            Ok(Claimed::Cycle(Cycled::Kept))
        ));
        let Ok(Claimed::Again(again)) = task.claim_again(1, true) else {
            panic!("the member is taken up again");
        };
        let beyond = task.claim(2).unwrap();
        task.claims.keep(beyond);
        task.claims.keep(again);
        assert_eq!((held_by(&w[1]), held_by(&w[2])), (1, 1));
        // The head gives up all of them.
        assert!(task.release(0, head));
        assert_eq!((held_by(&w[0]), held_by(&w[1]), held_by(&w[2])), (0, 0, 0));
    }

    #[test]
    fn a_younger_task_waits_for_a_running_elder() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut elder = Task::new(&custody, &w, 1);
        let mut younger = Task::new(&custody, &w, 2);
        let mark = elder.claim(0).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let claimed = younger.claim(0).is_ok();
                younger.audit();
                claimed
            });
            until_waiting(&custody, 1);
            assert!(elder.release(0, mark));
            assert!(waiter.join().unwrap());
        });
    }

    #[test]
    fn an_elder_takes_from_a_waiting_younger_what_was_claimed_after() {
        let (w, custody) = (words::<3>(), Custody::default());
        let mut third = Task::new(&custody, &w, 1);
        let mut elder = Task::new(&custody, &w, 2);
        let mut younger = Task::new(&custody, &w, 3);
        let held_by_third = third.claim(2).unwrap();
        let of_a = younger.claim(0).unwrap();
        let of_b = younger.claim(1).unwrap();
        let depth = younger.claims.depth();
        thread::scope(|scope| {
            let loser = scope.spawn(|| (younger.claim(2).err(), younger));
            until_waiting(&custody, 1);
            let taken = elder.claim(0).unwrap();
            elder.audit();
            assert_eq!((held_by(&w[0]), held_by(&w[1])), (2, 2));

            let (lost, mut younger) = loser.join().unwrap();
            assert_eq!(lost, Some(Stop::Lost));
            assert!(!younger.holds(&of_a) && !younger.holds(&of_b));
            // It lost from the bottom: a reader that had those two claims has lost them, and one that had none may ask again.
            assert!(younger.claims.lost_above(depth).is_none());
            assert!(younger.claims.lost_above(0).is_some());
            assert!(!younger.release(0, of_a));
            // What came with the key asked for is given up with it.
            assert!(elder.release(0, taken));
            assert_eq!((held_by(&w[0]), held_by(&w[1])), (0, 0));
        });
        assert!(third.release(2, held_by_third));
    }

    #[test]
    fn a_task_about_to_wait_gives_what_an_elder_waits_for() {
        let (w, custody) = (words::<2>(), Custody::default());
        let mut elder = Task::new(&custody, &w, 1);
        let mut younger = Task::new(&custody, &w, 2);
        let of_a = younger.claim(0).unwrap();
        elder.claim(1).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let claimed = elder.claim(0).is_ok();
                elder.audit();
                (claimed, elder)
            });
            // The younger one runs, so the elder waits.
            until_waiting(&custody, 1);
            assert_eq!(younger.claim(1).err(), Some(Stop::Lost));
            assert!(!younger.holds(&of_a));
            let (claimed, _elder) = waiter.join().unwrap();
            assert!(claimed);
        });
    }

    /// The frames between the one that lost claims and the one that asks again give up what they still hold on the way, which
    /// can leave the task with none: the loss is still to be said.
    #[test]
    fn a_loss_is_said_after_the_claims_below_it_are_given_up() {
        let (w, custody) = (words::<3>(), Custody::default());
        let mut third = Task::new(&custody, &w, 1);
        let mut elder = Task::new(&custody, &w, 2);
        let mut younger = Task::new(&custody, &w, 3);
        third.claim(2).unwrap();
        let below = younger.claim(0).unwrap();
        younger.claim(1).unwrap();
        thread::scope(|scope| {
            let loser = scope.spawn(|| (younger.claim(2).err(), younger));
            until_waiting(&custody, 1);
            let taken = elder.claim(1).unwrap();
            let (lost, mut younger) = loser.join().unwrap();
            assert_eq!(lost, Some(Stop::Lost));
            assert!(younger.release(0, below));
            assert_eq!(younger.claims.depth(), 0);
            assert!(younger.claims.lost_above(0).is_some());
            assert!(elder.release(1, taken));
        });
    }

    /// A loss is on record until the read that acts on it, and a wait in between is not cut short by it.
    #[test]
    fn a_loss_not_yet_acted_on_does_not_end_the_next_wait() {
        let (w, custody) = (words::<3>(), Custody::default());
        let mut third = Task::new(&custody, &w, 1);
        let mut elder = Task::new(&custody, &w, 2);
        let mut younger = Task::new(&custody, &w, 3);
        let held_by_third = third.claim(2).unwrap();
        younger.claim(0).unwrap();
        thread::scope(|scope| {
            let loser = scope.spawn(|| (younger.claim(2).err(), younger));
            until_waiting(&custody, 1);
            let taken = elder.claim(0).unwrap();
            let (lost, mut younger) = loser.join().unwrap();
            assert_eq!(lost, Some(Stop::Lost));
            // The record stands, and it waits for the elder's word all the same.
            let waiter = scope.spawn(move || younger.claim(0).is_ok());
            until_waiting(&custody, 1);
            assert!(elder.release(0, taken));
            assert!(waiter.join().unwrap());
        });
        assert!(third.release(2, held_by_third));
    }

    /// A waiter looks under the lock, so a word that a panic frees must not come free while the lock is held elsewhere:
    /// it could be found free by a waiter that has not been told.
    #[test]
    fn a_panic_frees_no_word_before_those_who_wait_can_be_told() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut task = Task::new(&custody, &w, 1);
        let mark = task.claim(0).unwrap();
        thread::scope(|scope| {
            let parked = custody.parked.lock();
            let releaser = scope
                .spawn(|| custody.release(&mut task.claims, mark, &w[0], true, |key| w.get(key)));
            for _ in 0..10_000 {
                thread::yield_now();
            }
            assert_eq!(held_by(&w[0]), 1);
            drop(parked);
            assert!(releaser.join().unwrap());
        });
        assert_eq!(held_by(&w[0]), 0);
    }

    #[test]
    fn a_task_that_panics_tells_who_waits() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut elder = Task::new(&custody, &w, 1);
        let mut younger = Task::new(&custody, &w, 2);
        let mark = elder.claim(0).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| younger.claim(0).err());
            until_waiting(&custody, 1);
            custody.release(&mut elder.claims, mark, &w[0], true, |key| w.get(key));
            assert_eq!(waiter.join().unwrap(), Some(Stop::OwnerPanicked));
        });
    }

    #[test]
    fn a_task_that_goes_away_gives_up_what_it_has() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut elder = Task::new(&custody, &w, 1);
        let mut younger = Task::new(&custody, &w, 2);
        elder.claim(0).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| younger.claim(0).is_ok());
            until_waiting(&custody, 1);
            drop(elder);
            assert!(waiter.join().unwrap());
        });
    }

    /// A word can be given up and claimed again by the same task before its waiter has looked: the owner is as it was, and the
    /// mark that would wake the waiter is gone. That is set up here by hand, which the threads alone do only by chance.
    #[test]
    fn a_waiter_marks_a_word_that_has_come_back_to_the_same_owner() {
        let (w, custody) = (words::<1>(), Custody::default());
        let mut elder = Task::new(&custody, &w, 1);
        let mut younger = Task::new(&custody, &w, 2);
        let mark = elder.claim(0).unwrap();
        thread::scope(|scope| {
            let waiter = scope.spawn(|| younger.claim(0).is_ok());
            until_waiting(&custody, 1);
            {
                let _parked = custody.parked.lock();
                w[0].store(u64::from(elder.age.get()), Ordering::Release);
                custody.changed.wake_all();
            }
            // The waiter marks it again. Without that the release below would wake no one.
            for _ in 0..1_000_000 {
                if w[0].load(Ordering::Acquire) & WAITED != 0 {
                    break;
                }
                thread::yield_now();
            }
            assert!(elder.release(0, mark));
            assert!(waiter.join().unwrap());
        });
    }

    /// Threads that claim the same few words in every order, going back to the start when they lose: that they all finish says
    /// that none waits in a circle and that no claim is left behind.
    #[test]
    fn many_tasks_in_every_order_all_finish() {
        const THREADS: u32 = 6;
        const ROUNDS: usize = if cfg!(miri) { 3 } else { 3000 };
        let (w, custody) = (words::<4>(), Custody::default());
        thread::scope(|scope| {
            for age in 1..=THREADS {
                let (w, custody) = (&w, &custody);
                scope.spawn(move || {
                    let mut random = u64::from(age).wrapping_mul(0x9e37_79b9_7f4a_7c15);
                    for _ in 0..ROUNDS {
                        let mut task = Task::new(custody, w, age);
                        let wanted: [usize; 3] = std::array::from_fn(|_| {
                            random ^= random << 13;
                            random ^= random >> 7;
                            random ^= random << 17;
                            (random >> 5) as usize % 4
                        });
                        'again: loop {
                            for &key in &wanted {
                                // A key the task has on its path already is one it need not ask for.
                                if !task.claims.is_on_path(key) && task.claim(key).is_err() {
                                    continue 'again;
                                }
                                task.audit();
                                thread::yield_now();
                            }
                            break;
                        }
                    }
                });
            }
        });
        assert!(w.iter().all(|word| owner(word).is_none()));
    }
}

/// The interleavings that threads show by chance, searched for. Shuttle says so itself when every thread is stuck.
#[cfg(all(test, shuttle))]
mod shuttle_tests {
    use super::test_support::{Task, words};
    use super::*;
    use crate::sync::thread;

    /// Words and a custody for the threads of one execution, which are not scoped: they are never freed.
    fn world() -> (&'static [AtomicU64; 3], &'static Custody<usize>) {
        (Box::leak(Box::new(words())), Box::leak(Box::default()))
    }

    /// Many schedules drawn at random, and many of the kind that finds an order of a few steps.
    fn search(scenario: fn()) {
        shuttle::check_random(scenario, 20_000);
        shuttle::check_pct(scenario, 20_000, 3);
    }

    /// A thread for each list, the first the eldest, which claims its words in order, goes back to the first when it loses,
    /// and gives them up by going away.
    fn each_claims(wanted: &[&'static [usize]]) {
        let (w, custody) = world();
        let threads: Vec<_> = wanted
            .iter()
            .zip(1..)
            .map(|(&wanted, age)| {
                let mut task = Task::new(custody, w, age);
                thread::spawn(move || {
                    'again: loop {
                        for &key in wanted {
                            // A key the task kept through a loss is on its path still, and is not asked for again.
                            if !task.claims.is_on_path(key) && task.claim(key).is_err() {
                                continue 'again;
                            }
                            task.audit();
                        }
                        break;
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert!(w.iter().all(|word| owner(word).is_none()));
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
            let (w, custody) = world();
            let mut elder = Task::new(custody, w, 1);
            let mut younger = Task::new(custody, w, 2);
            let first = thread::spawn(move || {
                for _ in 0..2 {
                    // The eldest loses nothing: what it claims it holds until it gives it up.
                    let mark = elder.claim(0).unwrap();
                    assert!(elder.holds(&mark));
                    assert!(elder.release(0, mark));
                }
            });
            let second = thread::spawn(move || {
                let mark = younger.claim(0).unwrap();
                assert!(younger.release(0, mark));
            });
            first.join().unwrap();
            second.join().unwrap();
        });
    }
}
