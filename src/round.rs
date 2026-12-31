//! What a computation that has not converged holds: the memos that a cycle's iteration has made and not settled. They are in no
//! slot, so no other task can read them, and they are gone with the round, however it ends.
//!
//! A memo is lent from where it was put for as long as the round is borrowed, which is no longer than the query body that reads
//! it runs. Between two bodies the round is its owner's alone, which is when a memo can be taken out, to be moved into its slot.

use std::cell::OnceCell;

use crate::Id;
use crate::function::Configuration;
use crate::function::Valued;
use crate::storage_layout::{HasJars, Jars};

/// What a round keeps of the ingredients of `Db`.
pub type Cells<Db> = <<Db as HasJars>::Jars as Jars<Db>>::Unfinished;

/// What a round keeps of the query of `C`: the memos it made, each with the key it is of.
pub type Made<C> = Unfinished<(Id<<C as Configuration>::StructShape>, Lap, Valued<C>)>;

/// In which lap of its round the query that iterates there was read by a query that found it claimed, which is a cycle: the lap, or
/// never. Only the round writes it, for the reader that holds the memo of the query ([`Round::mark_hit`]), and the head asks for it
/// ([`Round::hit`]).
pub struct Read(crate::sync::atomic::AtomicU32);

impl Read {
    fn never() -> Self {
        Self(crate::sync::atomic::AtomicU32::new(0))
    }

    fn mark(&self, lap: Lap) {
        self.0
            .store(lap.0 + 1, crate::sync::atomic::Ordering::Relaxed);
    }

    fn is(&self, lap: Lap) -> bool {
        self.0.load(crate::sync::atomic::Ordering::Relaxed) == lap.0 + 1
    }
}

/// Which of the head's iterations a round is at: what was put in it is of the lap it was put in. The head's round goes round again when
/// the head does, and what was not put in the lap that the cycle converged in was not reached by it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lap(u32);

/// A memo that a cycle's iteration made and has not settled. Only a round makes one, by putting a memo in it or by finding one there,
/// so holding one is the proof that the memo is the cycle's and no slot's: a reader that is given one reads what is unsettled, and is
/// itself the cycle's until the cycle settles.
pub struct Unsettled<'a, C: crate::function::Inputs> {
    memo: &'a Valued<C>,
    round: std::marker::PhantomData<&'a Round<'a, C::DbView>>,
}

/// An unsettled memo that was put in the lap that its round is at: it read what the head's memo holds now, and is the only kind that a
/// reader may be given. It is made by putting a memo in the round, and by finding in the round one that was put in this lap, and by
/// nothing else, so a read of an unsettled memo of an earlier lap cannot be written: it has no type.
pub struct Reusable<'a, C: crate::function::Inputs>(Unsettled<'a, C>);

/// What a round holds of a key, as the lap it was put in says: a memo of this lap, which a reader may be given, or one of an earlier lap,
/// whose value is what the iteration that follows starts from and is nothing a reader is given.
pub enum Held<'a, C: crate::function::Inputs> {
    Reusable(Reusable<'a, C>),
    Earlier(Unsettled<'a, C>),
}

impl<C: crate::function::Inputs> Clone for Reusable<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: crate::function::Inputs> Copy for Reusable<'_, C> {}

impl<C: crate::function::Inputs> Clone for Held<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: crate::function::Inputs> Copy for Held<'_, C> {}

impl<'a, C: crate::function::Inputs> Reusable<'a, C> {
    /// The memo, which is the round's, as what holds it says and not as of which lap.
    #[inline(always)]
    pub(crate) fn unsettled(self) -> Unsettled<'a, C> {
        self.0
    }

    #[inline(always)]
    pub(crate) fn header(self) -> &'a crate::function::MemoHeader<C::DbView> {
        self.0.header()
    }

    #[inline(always)]
    pub(crate) fn provisional(self) -> Provisional<'a, C::Output> {
        self.0.provisional()
    }
}

impl<'a, C: crate::function::Inputs> Held<'a, C> {
    /// The memo, which is the round's, of whichever lap.
    #[inline(always)]
    pub(crate) fn unsettled(self) -> Unsettled<'a, C> {
        match self {
            Self::Reusable(reusable) => reusable.0,
            Self::Earlier(earlier) => earlier,
        }
    }
}

/// The proof that the query that heads a cycle was read by what runs under it in the lap its round is at, with the memo that was read
/// (which is in its own round, or in the round it runs under, when a lap before it was nested): the head is the head of a cycle that
/// this lap of its iteration went round, and it is a head of nothing else. Only the round makes one, from what a reader marked.
pub struct Hit<'a, C: crate::function::Inputs> {
    unsettled: Unsettled<'a, C>,
}

impl<'a, C: crate::function::Inputs> Hit<'a, C> {
    /// The memo that was read.
    #[inline(always)]
    pub(crate) fn unsettled(self) -> Unsettled<'a, C> {
        self.unsettled
    }
}

impl<C: crate::function::Inputs> Clone for Unsettled<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: crate::function::Inputs> Copy for Unsettled<'_, C> {}

impl<'a, C: crate::function::Inputs> Unsettled<'a, C> {
    #[inline(always)]
    pub(crate) fn header(self) -> &'a crate::function::MemoHeader<C::DbView> {
        self.memo.header()
    }

    /// The value it holds, which is provisional: the memo is unsettled. It holds one, as every memo that is put in a round does.
    #[inline(always)]
    pub(crate) fn provisional(self) -> Provisional<'a, C::Output> {
        Provisional(self.memo.value())
    }
}

/// The value of an iteration of a cycle that has not converged, which is what the functions that recover from the cycle are given of the
/// iteration before: a value that is not any query's result, and is not to be taken for one. Only an [`Unsettled`] makes one, so it
/// is given by the round that holds the memo, for as long as the round is borrowed; and to have the value as a plain reference is to say
/// so ([`value`](Self::value)). What a caller builds on these functions can tell by the type that what it was given is provisional.
pub struct Provisional<'a, V>(&'a V);

impl<V> Clone for Provisional<'_, V> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<V> Copy for Provisional<'_, V> {}

impl<V: std::fmt::Debug> std::fmt::Debug for Provisional<'_, V> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Provisional").field(self.0).finish()
    }
}

impl<'a, V> Provisional<'a, V> {
    /// The value, as a reference: it is provisional still, and what is made of it is the caller's to say is not.
    #[inline(always)]
    pub fn value(self) -> &'a V {
        self.0
    }
}

/// What the lap `last` of an iteration reached, of the query of `C`: the newest memo of each key, if it was put in that lap, in the order
/// the keys were first put. What an earlier lap put and the last did not was not reached by what the iteration ran in, and is gone with
/// the rest that `cells` held. It is the one place that says what an iteration came to, for the round that takes it up and for the
/// slots that it is settled in.
pub(crate) fn reached<C>(
    cells: &mut Cells<C::DbView>,
    last: Lap,
) -> Vec<(Id<C::StructShape>, Valued<C>)>
where
    C: crate::function::Inputs,
{
    let mut seen = crate::hash::FxHashSet::default();
    let made: Vec<_> = C::unfinished_mut(cells).drain().collect();
    let mut newest: Vec<_> = made
        .into_iter()
        .rev()
        .filter(|(tag, _, _)| seen.insert(*tag))
        .filter(|(_, lap, _)| *lap == last)
        .map(|(tag, _, memo)| (tag, memo))
        .collect();
    newest.reverse();
    newest
}

/// A round that drove a head in the lap before, which is lent for as long as the head runs under it. The head is at the iteration that
/// the owner is at, and it cannot be at another: the owner changes it only where it has the round to itself, which is not while anything
/// holds a `Driver`.
pub struct Driver<'a, 'p, Db: HasJars> {
    round: &'a Round<'p, Db>,
}

impl<Db: HasJars> Driver<'_, '_, Db> {
    /// The iteration the owner is at.
    pub(crate) fn iteration(&self) -> crate::cycle::IterationStamp {
        self.round.iteration()
    }
}

/// The round of a query that can recover from a cycle: what it, and what runs under it, have made and not settled. The query that
/// iterates owns it, in its frame, and lends it to what runs under it (see [`Local`](crate::zalsa_local::Local)). Nothing is made of
/// it until something is put in it, which only a cycle does.
pub struct Round<'p, Db: HasJars> {
    /// The query whose iteration this is.
    owner: crate::cycle::FunctionKey,
    /// The round of the query that this one runs under, if it runs under one.
    parent: Option<&'p Round<'p, Db>>,
    cells: OnceCell<Box<Cells<Db>>>,
    /// The lap the head's iteration is at.
    lap: Lap,
    /// The iteration that the owner is at in this lap, which the heads that it drove in the lap before run at: see [`Driver`].
    iteration: crate::cycle::IterationStamp,
    /// The heads that the owner found it drives, when it went round again: they depended on it, and they are at its iteration in the
    /// lap that follows. Written only by the owner, between two laps.
    driving: Vec<crate::cycle::FunctionKey>,
    /// The lap the query that iterates here was last read in, by one that found it claimed.
    read: Read,
    /// Where in the database each query that put a memo is, once, in the order it first put one: what settling goes through. It is what
    /// the query says of itself (`Inputs::slot`) when it puts, so no number is looked up to find the ingredient again.
    slots: Unfinished<crate::storage_layout::SlotOf<Db>>,
}

impl<'p, Db: HasJars> Round<'p, Db> {
    /// The round of `owner`, which runs under `parent`.
    pub(crate) fn of(
        owner: crate::cycle::FunctionKey,
        parent: Option<&'p Round<'p, Db>>,
        iteration: crate::cycle::IterationStamp,
    ) -> Self {
        Self {
            owner,
            parent,
            cells: OnceCell::new(),
            lap: Lap(0),
            iteration,
            driving: Vec::new(),
            read: Read::never(),
            slots: Unfinished::default(),
        }
    }

    /// The lap the head's iteration is at.
    pub(crate) fn lap(&self) -> Lap {
        self.lap
    }

    /// The head goes round again: what was put so far is not of the lap that follows.
    ///
    /// The owner has the round to itself here, and says what iteration the lap that follows is at and which heads it found that it drives:
    /// that is the one place either is written, so what a head is lent is what the owner said at the turn, and no later.
    pub(crate) fn next_lap(
        &mut self,
        iteration: crate::cycle::IterationStamp,
        driving: Vec<crate::cycle::FunctionKey>,
    ) {
        self.lap = Lap(self.lap.0 + 1);
        self.iteration = iteration;
        self.driving = driving;
    }

    /// The query whose iteration this is.
    pub(crate) fn owner(&self) -> crate::cycle::FunctionKey {
        self.owner
    }

    /// The iteration that the owner is at in this lap.
    pub(crate) fn iteration(&self) -> crate::cycle::IterationStamp {
        self.iteration
    }

    /// The round that drove `head` in the lap before, if one did: the innermost of this round and those it runs under that found it
    /// depends on its owner when it went round again. What a head runs at is what that round is at.
    pub(crate) fn driver_of(&self, head: crate::cycle::FunctionKey) -> Option<Driver<'_, 'p, Db>> {
        self.chain()
            .find(|round| round.driving.contains(&head))
            .map(|round| Driver { round })
    }

    /// The round of `owner`, if its query is iterating: this round, or one it runs under. A query that is the owner of a round is a head
    /// that is running, and what it depended on in the lap before is not what anything that runs under it depends on of it.
    pub(crate) fn iterating(&self, owner: crate::cycle::FunctionKey) -> Option<&Round<'p, Db>> {
        self.chain().find(|round| round.owner() == owner)
    }

    /// This round and those it runs under, innermost first.
    pub(crate) fn chain(&self) -> impl Iterator<Item = &Round<'p, Db>> {
        std::iter::successors(Some(self), |round| round.parent)
    }

    /// Puts a memo that is made and not settled: `key` is of the struct `tag` tags, which the claim of the query that made it says.
    pub(crate) fn put<C>(
        &self,
        _right: crate::function::MayPut,
        tag: Id<C::StructShape>,
        memo: Valued<C>,
    ) -> Reusable<'_, C>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        self.note::<C>();
        let cells = self.cells.get_or_init(Default::default);
        Reusable(Unsettled {
            memo: &C::unfinished(cells).push((tag, self.lap, memo)).2,
            round: std::marker::PhantomData,
        })
    }

    /// A query read `unsettled`, a memo of the query of this round, because that query was found claimed: it is read in the lap this
    /// round is at. Holding the memo is the proof that there is one to have read.
    pub(crate) fn mark_hit<C>(&self, _unsettled: Unsettled<'_, C>)
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        self.read.mark(self.lap);
    }

    /// The memo of the struct `tag` that was read in this lap, if the query that iterates here was: what it is the head of. It is found
    /// where the reader found it, in the rounds this one runs under.
    pub(crate) fn hit<C>(&self, tag: Id<C::StructShape>) -> Option<Hit<'_, C>>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        if !self.read.is(self.lap) {
            return None;
        }
        self.chain()
            .find_map(|round| round.newest::<C>(tag))
            .map(|held| Hit {
                unsettled: held.unsettled(),
            })
    }

    /// Takes what was put in `from`, of the query of `C`, and puts it here: the round it ran under takes what a query that ended without
    /// converging made, in the order it was made. Which round holds what is the owners' business: whoever holds both has them.
    pub(crate) fn absorb<C>(&self, from: &mut Cells<Db>, from_lap: Lap)
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        let cells = self.cells.get_or_init(Default::default);
        for (tag, memo) in reached::<C>(from, from_lap) {
            self.note::<C>();
            C::unfinished(cells).push((tag, self.lap, memo));
        }
    }

    /// Takes out what was put in it of the query of `C` and of the struct `tag` tags: what the converged head of the cycle supersedes with
    /// the memo it publishes.
    pub(crate) fn forget<C>(&mut self, tag: Id<C::StructShape>)
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        let Some(cells) = self.cells.get_mut() else {
            return;
        };
        let made = C::unfinished_mut(cells);
        let kept: Vec<_> = made.drain().filter(|(at, _, _)| *at != tag).collect();
        for entry in kept {
            made.push(entry);
        }
    }

    /// The latest memo of the struct `tag` that was put in this round.
    pub(crate) fn newest<C>(&self, tag: Id<C::StructShape>) -> Option<Held<'_, C>>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        let cells = self.cells.get()?;
        C::unfinished(cells)
            .iter()
            .filter(|(at, _, _)| *at == tag)
            .last()
            .map(|(_, lap, memo)| {
                let unsettled = Unsettled {
                    memo,
                    round: std::marker::PhantomData,
                };
                if *lap == self.lap {
                    Held::Reusable(Reusable(unsettled))
                } else {
                    Held::Earlier(unsettled)
                }
            })
    }

    /// Where each query that put something in it is, once, in the order it first put something.
    pub(crate) fn slots(&self) -> impl Iterator<Item = crate::storage_layout::SlotOf<Db>> + '_ {
        self.slots.iter().copied()
    }

    /// That the query of `C` put something in it: its slot is kept once.
    fn note<C>(&self)
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        let slot = C::slot();
        let index = <Db::Jars as Jars<Db>>::index_of(slot);
        if !self
            .slots
            .iter()
            .any(|noted| <Db::Jars as Jars<Db>>::index_of(*noted) == index)
        {
            self.slots.push(slot);
        }
    }

    /// What was put in it, to take from, which only its owner does.
    pub(crate) fn cells_mut(&mut self) -> Option<&mut Cells<Db>> {
        self.cells.get_mut().map(|cells| &mut **cells)
    }
}

impl<Db: crate::Database> Round<'_, Db> {
    /// Gives what was put in it to the round it ran under, which is what a round does when its query ended without converging: what it made
    /// is the cycle's still, and the head that drives the cycle settles it. With no round to give it to, it is dropped.
    pub(crate) fn hand_to_parent(mut self, zalsa: &crate::zalsa::Zalsa<Db>) {
        let Some(parent) = self.parent else {
            return;
        };
        let slots: Vec<_> = self.slots.drain().collect();
        let lap = self.lap;
        let Some(cells) = self.cells.get_mut() else {
            return;
        };
        for slot in slots {
            crate::at_slot::absorb(zalsa, slot, cells, lap, parent);
        }
    }
}

/// What one kind of query has made in a round, in the order it was made: each written once, and the latest of a key counts.
pub struct Unfinished<T>(OnceCell<Box<Link<T>>>);

struct Link<T> {
    made: T,
    next: Unfinished<T>,
}

impl<T> Default for Unfinished<T> {
    fn default() -> Self {
        Self(OnceCell::new())
    }
}

impl<T> Unfinished<T> {
    /// Puts `made` after what is here, and lends it back.
    pub(crate) fn push(&self, made: T) -> &T {
        let mut end = self;
        while let Some(link) = end.0.get() {
            end = &link.next;
        }
        &end.0
            .get_or_init(|| {
                Box::new(Link {
                    made,
                    next: Self::default(),
                })
            })
            .made
    }

    /// What is here, in the order it was put.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        std::iter::successors(self.0.get(), |link| link.next.0.get()).map(|link| &link.made)
    }

    /// Takes out everything, in the order it was put.
    pub(crate) fn drain(&mut self) -> impl Iterator<Item = T> + '_ {
        let mut link = self.0.take();
        std::iter::from_fn(move || {
            let mut taken = link.take()?;
            link = taken.next.0.take();
            Some(taken.made)
        })
    }
}

/// A chain is taken apart a link at a time: one dropped by its own drop would recurse as deep as it is long.
impl<T> Drop for Unfinished<T> {
    fn drop(&mut self) {
        self.drain().for_each(drop);
    }
}

#[cfg(test)]
mod tests {
    use super::Unfinished;

    #[test]
    fn what_was_put_is_lent_while_more_is_put_and_taken_in_order() {
        let mut made = Unfinished::default();
        let first = made.push(1);
        let second = made.push(2);
        assert_eq!((*first, *second), (1, 2));
        assert_eq!(made.iter().copied().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(made.drain().collect::<Vec<_>>(), [1, 2]);
        assert_eq!(made.iter().count(), 0);
    }

    #[test]
    fn a_long_chain_is_dropped_without_recursion() {
        let mut made = Unfinished::default();
        let mut end = &made;
        // Put at the end that is kept, so that building it is not quadratic.
        for at in 0..100_000u32 {
            end.push(at);
            end = &end.0.get().expect("just put").next;
        }
        assert_eq!(made.iter().count(), 100_000);
        made.drain().for_each(drop);
    }
}
