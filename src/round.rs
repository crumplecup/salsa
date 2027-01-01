//! What a computation that has not converged holds: the memos that a cycle's iteration has made and not settled. They are in no
//! slot, so no other task can read them, and they are gone with the round, however it ends.
//!
//! A memo is lent from where it was put for as long as the round is borrowed, which is no longer than the query body that reads
//! it runs. Between two bodies the round is its owner's alone, which is when a memo can be taken out, to be moved into its slot.

use std::cell::OnceCell;

use crate::Id;
use crate::function::Configuration;
use crate::function::Valued;
use crate::function::custody::Taking;
use crate::storage_layout::{HasJars, Jars};

/// What a round keeps of the ingredients of `Db`.
pub type Cells<Db> = <<Db as HasJars>::Jars as Jars<Db>>::Unfinished;

/// What a round keeps of the query of `C`: the memos it made, each with the key it is of.
pub type Made<C> = Unfinished<Entry<C>>;

/// A memo that a round holds, with the key it is of, the lap it was put in, and what drove the query that made it: the proof that came
/// with it when it was put, which whatever reads it is given. A memo of the head of the round itself is driven by the round's owner.
pub struct Entry<C: Configuration> {
    tag: Id<C::StructShape>,
    lap: Lap,
    driver: Driven<C::DbView>,
    memo: Valued<C>,
}

impl<C: Configuration> Entry<C> {
    /// The struct that the memo is of.
    pub(crate) fn tag(&self) -> Id<C::StructShape> {
        self.tag
    }

    /// The memo, taken out of the round.
    pub(crate) fn into_memo(self) -> Valued<C> {
        self.memo
    }
}

/// Which of the head's iterations a round is at: what was put in it is of the lap it was put in. The head's round goes round again when
/// the head does, and what was not put in the lap that the cycle converged in was not reached by it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Lap(u32);

/// A memo that a cycle's iteration made and has not settled. Only a round makes one, by putting a memo in it or by finding one there,
/// so holding one is the proof that the memo is the cycle's and no slot's: a reader that is given one reads what is unsettled, and is
/// itself the cycle's until the cycle settles.
///
/// It is the one reference to what the round holds, and what drove the query that made the memo is read from the entry when a read is
/// told to the frame, so nothing about the driver is carried by what a read returns.
pub struct Unsettled<'a, C: crate::function::Inputs> {
    entry: &'a Entry<C>,
}

/// How many rounds there are between the round that a reader runs under and another round on its chain: what a find reports of where it
/// looked, which is a position and not a name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Depth(u32);

impl Depth {
    /// The round itself.
    pub(crate) const HERE: Self = Self(0);

    #[inline(always)]
    pub(crate) fn of(count: usize) -> Self {
        Self(u32::try_from(count).unwrap_or(u32::MAX))
    }
}

/// Where the head that drives a memo is, as the holder of the memo sees it: its own head, a head that is up the chain, or a head that is
/// no longer on it because it completed and what it made was handed up to the round that is now the holder. It is a position, which is
/// what the chain is, and it is relative to whoever holds it: an entry holds it relative to the round that holds the entry, a reader is
/// told it relative to the round it runs under, and what a reader hands up is relative to the round it hands it to. Each step that
/// changes who is looking changes it by the rounds that the step crosses, so nothing compares the name of a head to say whether it is
/// the round's own.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Up {
    Own,
    Above(std::num::NonZeroU32),
    Below,
}

impl Up {
    #[inline(always)]
    fn at(depth: u32) -> Self {
        std::num::NonZeroU32::new(depth).map_or(Self::Own, Self::Above)
    }

    /// Seen from a round that is `by` rounds further down the chain than the holder.
    #[inline(always)]
    fn seen_from(self, by: Depth) -> Self {
        match self {
            Self::Own => Self::at(by.0),
            Self::Above(count) => Self::at(count.get().saturating_add(by.0)),
            Self::Below => Self::Below,
        }
    }

    /// Seen from the round that the holder's round is handed up to: a head that was its own is now below, and one that was up the chain is
    /// one round nearer.
    #[inline(always)]
    fn handed_up(self) -> Self {
        match self {
            Self::Own | Self::Below => Self::Below,
            Self::Above(count) => Self::at(count.get() - 1),
        }
    }
}

/// The proof that what read a memo of a round runs under a round that is iterating, and is driven by it: what it makes is the cycle's
/// and not final, and the head that drives it is `up` rounds from the round that the proof is held relative to. Only a round makes one,
/// and only from a memo that it holds, so holding one is holding what a round said of its owner.
pub struct Driven<Db: HasJars> {
    head: crate::cycle::HeadKey<Db>,
    up: Up,
}

impl<Db: HasJars> Clone for Driven<Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: HasJars> Copy for Driven<Db> {}

impl<Db: HasJars> std::fmt::Debug for Driven<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Driven").field(&self.head.key()).finish()
    }
}

impl<Db: HasJars> Driven<Db> {
    /// What the head that a read found running says of itself: it drives the reader. It is made from the memo of the head that was found,
    /// which is a memo that a round holds: a head that no round holds a memo of drives nothing. `up` is where the round of the head is,
    /// seen from the round that the reader runs under.
    #[inline(always)]
    pub(crate) fn of<C: crate::function::Inputs<DbView = Db>>(
        _memo: Unsettled<'_, C>,
        head: crate::cycle::HeadKey<Db>,
        at: Depth,
    ) -> Self {
        Self {
            head,
            up: Up::Own.seen_from(at),
        }
    }

    /// The same driver, seen from a round that is `by` rounds further down the chain.
    #[inline(always)]
    fn seen_from(self, by: Depth) -> Self {
        Self {
            head: self.head,
            up: self.up.seen_from(by),
        }
    }

    /// The same driver, seen from the round that what it drove is handed up to.
    #[inline(always)]
    fn handed_up(self) -> Self {
        Self {
            head: self.head,
            up: self.up.handed_up(),
        }
    }

    /// The query that iterates, and that the reader depends on.
    pub(crate) fn head(self) -> crate::cycle::FunctionKey {
        self.head.key()
    }

    /// The head that iterates, as the heads of a query name it: what a query that is driven depends on.
    pub(crate) fn head_key(self) -> crate::cycle::HeadKey<Db> {
        self.head
    }
}

/// What a running query has read of what rounds hold, so far, and the heads that it depends on for it: the two facts that it can be, that it
/// read its own round, which makes it a head of the cycle that the round holds, and that something drives it, which makes it the cycle's of
/// what drives it. The four states are all of them, and the heads are in the states that have any, so a query with heads and no fact of
/// why it has them is not a thing that can be held. The fact that it read its own round holds the `Driven` of the query, which is made
/// only from a memo of it that a round holds (see [`Driven`]), so it is not a fact that can be written with no memo behind it. Reading
/// more can only add a fact, so it is joined and not set. Only the standing of the reader writes it (see [`Standing`]), and what
/// completes the query is a match on it.
#[derive(Default)]
pub enum Reach<Db: HasJars> {
    /// Nothing that a round holds was read.
    #[default]
    Clear,
    /// What its own round holds was read, and nothing that drives it: the query is a head, and the head of nothing outside it.
    Itself(Driven<Db>, crate::cycle::CycleHeads<Db>),
    /// What something drives was read, and not its own round: the query is a participant of the cycle that is driven.
    Driven(Driven<Db>, crate::cycle::CycleHeads<Db>),
    /// Both: the query is a head, and is a participant of a cycle that something outside it drives.
    Both(Driven<Db>, Driven<Db>, crate::cycle::CycleHeads<Db>),
}

/// What a query that read what rounds hold is, without the heads: the part of [`Reach`] that is a fact of the query and not of the cycle.
pub enum Caught<Db: HasJars> {
    /// A head, of nothing outside it, which is driven by itself: the `Driven` says so, and it is what its memo is put with.
    Head(Driven<Db>),
    /// A participant of what the driver drives, and no head.
    Participant(Driven<Db>),
    /// A head that the driver drives.
    HeadDriven(Driven<Db>),
}

impl<Db: HasJars> Clone for Caught<Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: HasJars> Copy for Caught<Db> {}

impl<Db: HasJars> Caught<Db> {
    /// What drives the query from outside, if a round does.
    pub(crate) fn driven(self) -> Option<Driven<Db>> {
        match self {
            Self::Head(_) => None,
            Self::Participant(driven) | Self::HeadDriven(driven) => Some(driven),
        }
    }

    /// Whether the body read the head itself: what makes it the head of a cycle, when it holds the memo that a read of it is given.
    pub(crate) fn is_head(self) -> bool {
        matches!(self, Self::Head(_) | Self::HeadDriven(_))
    }
}

impl<Db: HasJars> Clone for Reach<Db> {
    fn clone(&self) -> Self {
        match self {
            Self::Clear => Self::Clear,
            Self::Itself(me, heads) => Self::Itself(*me, heads.clone()),
            Self::Driven(driven, heads) => Self::Driven(*driven, heads.clone()),
            Self::Both(me, driven, heads) => Self::Both(*me, *driven, heads.clone()),
        }
    }
}

impl<Db: HasJars> std::fmt::Debug for Reach<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Clear => f.write_str("Clear"),
            Self::Itself(me, heads) => f.debug_tuple("Itself").field(me).field(heads).finish(),
            Self::Driven(driven, heads) => {
                f.debug_tuple("Driven").field(driven).field(heads).finish()
            }
            Self::Both(me, driven, heads) => f
                .debug_tuple("Both")
                .field(me)
                .field(driven)
                .field(heads)
                .finish(),
        }
    }
}

impl<Db: HasJars> Reach<Db> {
    /// What the query is, if it read what a round holds.
    pub(crate) fn caught(&self) -> Option<Caught<Db>> {
        match self {
            Self::Clear => None,
            Self::Itself(me, _) => Some(Caught::Head(*me)),
            Self::Driven(driven, _) => Some(Caught::Participant(*driven)),
            Self::Both(_, driven, _) => Some(Caught::HeadDriven(*driven)),
        }
    }

    /// What the query is and the heads that it depends on, if it read what a round holds: nothing else is left of it.
    pub(crate) fn into_caught(self) -> Option<(Caught<Db>, crate::cycle::CycleHeads<Db>)> {
        match self {
            Self::Clear => None,
            Self::Itself(me, heads) => Some((Caught::Head(me), heads)),
            Self::Driven(driven, heads) => Some((Caught::Participant(driven), heads)),
            Self::Both(_, driven, heads) => Some((Caught::HeadDriven(driven), heads)),
        }
    }

    /// The heads, when the query completes: what it read of what rounds hold goes with it.
    pub(crate) fn into_heads(self) -> crate::cycle::CycleHeads<Db> {
        self.into_caught()
            .map(|(_, heads)| heads)
            .unwrap_or_default()
    }

    /// Told that the query read what its own round holds, by a memo that `me` drove and that names `memo_heads`: it is a head, and depends
    /// on itself. `me` is the `Driven` of the query, which is made from a memo of it.
    #[inline(always)]
    pub(crate) fn itself(&mut self, me: Driven<Db>, memo_heads: &crate::cycle::CycleHeads<Db>) {
        let add = |heads: &mut crate::cycle::CycleHeads<Db>| {
            heads.extend(memo_heads);
            heads.insert(me.head_key());
        };
        *self = match std::mem::take(self) {
            Self::Clear => {
                let mut heads = crate::cycle::CycleHeads::default();
                add(&mut heads);
                Self::Itself(me, heads)
            }
            Self::Itself(_, mut heads) => {
                add(&mut heads);
                Self::Itself(me, heads)
            }
            Self::Driven(driven, mut heads) | Self::Both(_, driven, mut heads) => {
                add(&mut heads);
                Self::Both(me, driven, heads)
            }
        };
    }

    /// Told that the query read what `driven` drives, a memo that names `memo_heads`: it depends on that head and those. What drove it last
    /// is what drives it.
    #[inline(always)]
    pub(crate) fn driven_by(
        &mut self,
        driven: Driven<Db>,
        memo_heads: &crate::cycle::CycleHeads<Db>,
    ) {
        let add = |heads: &mut crate::cycle::CycleHeads<Db>| {
            heads.extend(memo_heads);
            heads.insert(driven.head_key());
        };
        *self = match std::mem::take(self) {
            Self::Clear => {
                let mut heads = crate::cycle::CycleHeads::default();
                add(&mut heads);
                Self::Driven(driven, heads)
            }
            Self::Driven(_, mut heads) => {
                add(&mut heads);
                Self::Driven(driven, heads)
            }
            Self::Itself(me, mut heads) | Self::Both(me, _, mut heads) => {
                add(&mut heads);
                Self::Both(me, driven, heads)
            }
        };
    }

    /// The heads that the query depends on, if it depends on any.
    pub(crate) fn heads(&self) -> Option<&crate::cycle::CycleHeads<Db>> {
        match self {
            Self::Clear => None,
            Self::Itself(_, heads) | Self::Driven(_, heads) | Self::Both(_, _, heads) => {
                Some(heads)
            }
        }
    }
}

/// An unsettled memo that was put in the lap that its round is at: it read what the head's memo holds now, and is the only kind that a
/// reader may be given. It is made by putting a memo in the round, and by finding in the round one that was put in this lap, and by
/// nothing else, so a read of an unsettled memo of an earlier lap cannot be written: it has no type.
pub struct Reusable<'a, C: crate::function::Inputs> {
    unsettled: Unsettled<'a, C>,
    /// Where the round that holds it is, seen from the round that the reader runs under.
    at: Depth,
}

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
    /// What drove the query that made the memo, which reads of it are driven by: it was kept with the memo when the memo was put, and is
    /// told as the reader sees it, from the round that it runs under.
    #[inline(always)]
    pub(crate) fn driver(self) -> Driven<C::DbView> {
        self.unsettled.driver().seen_from(self.at)
    }

    /// The same memo, found `by` rounds further up the chain than it was.
    #[inline(always)]
    pub(crate) fn seen_from(self, by: Depth) -> Self {
        Self {
            unsettled: self.unsettled,
            at: Depth(self.at.0.saturating_add(by.0)),
        }
    }

    /// The memo, which is the round's, as what holds it says and not as of which lap.
    #[inline(always)]
    pub(crate) fn unsettled(self) -> Unsettled<'a, C> {
        self.unsettled
    }

    #[inline(always)]
    pub(crate) fn header(self) -> &'a crate::function::MemoHeader<C::DbView> {
        self.unsettled.header()
    }

    #[inline(always)]
    pub(crate) fn provisional(self) -> Provisional<'a, C::Output> {
        self.unsettled.provisional()
    }
}

impl<'a, C: crate::function::Inputs> Held<'a, C> {
    /// The same memo, found `by` rounds further up the chain than it was.
    #[inline(always)]
    fn seen_from(self, by: Depth) -> Self {
        match self {
            Self::Reusable(reusable) => Self::Reusable(reusable.seen_from(by)),
            Self::Earlier(earlier) => Self::Earlier(earlier),
        }
    }

    /// The memo, which is the round's, of whichever lap.
    #[inline(always)]
    pub(crate) fn unsettled(self) -> Unsettled<'a, C> {
        match self {
            Self::Reusable(reusable) => reusable.unsettled,
            Self::Earlier(earlier) => earlier,
        }
    }
}

/// What a lap of a head starts from, which decides who says whether the head is a head. It is what a read of the head in this lap is
/// given as it is, found by the rule that the read asks (`adoptable`): the memo that the head carried from the lap before, or one that an
/// earlier lap of a round above left and that names the head. A head that holds one knows it went round, and the reads of the body say
/// whether it does again. A head that holds none has no cycle until a reader makes one, which is the reader putting the value it starts
/// from in the head's own round: the round says, and what the body says of itself is not asked. What a round above holds of the head, named
/// or not, is what a lap may start from and is not the round saying that this lap made a cycle.
pub enum Last<'a, C: crate::function::Inputs> {
    Adopted(Unsettled<'a, C>),
    Unseeded,
}

/// How a lap of a head starts, which is the one place that says what the lap runs from and what it compares with. The two are not the same
/// memo in the first lap: a run that an earlier lap of a round above left is what the body runs from, and what the reads of the body are
/// given as it is is what they find by the rule that they ask. Nothing else makes either.
pub enum Start<'a, C: crate::function::Inputs> {
    /// The lap after one that did not converge: what it made is the head's own, and the head holds it, so it is both.
    Carried(Unsettled<'a, C>),
    /// The first lap: what a lap of a round above left of the head and the head runs from (`reused`), and what a round above holds of it
    /// that names it (`above`).
    First {
        reused: Option<Unsettled<'a, C>>,
        above: Option<Unsettled<'a, C>>,
    },
}

impl<'a, C: crate::function::Inputs> Start<'a, C> {
    /// What the body runs from, if it runs from a memo of the head that an iteration made.
    #[inline(always)]
    pub(crate) fn runs_from(&self) -> Option<Unsettled<'a, C>> {
        match self {
            Self::Carried(held) => Some(*held),
            Self::First { reused, .. } => *reused,
        }
    }

    /// What the reads of the lap are given of the head as it is, as the completion says of it.
    #[inline(always)]
    pub(crate) fn last(&self) -> Last<'a, C> {
        Last::of(match self {
            Self::Carried(held) => Some(*held),
            Self::First { above, .. } => *above,
        })
    }
}

impl<'a, C: crate::function::Inputs> Last<'a, C> {
    #[inline(always)]
    pub(crate) fn of(held: Option<Unsettled<'a, C>>) -> Self {
        held.map_or(Self::Unseeded, Self::Adopted)
    }

    /// The memo that the head compares what it made with, if it is the head of a cycle: what it holds, if the body read the head again
    /// (`read`), or what a reader put in the head's own round, if it held none. Not a head, otherwise.
    #[inline(always)]
    pub(crate) fn seed<Db: HasJars>(
        self,
        read: bool,
        round: &'a Round<'a, Db>,
        tag: Id<C::StructShape>,
    ) -> Option<Unsettled<'a, C>>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        match self {
            Self::Adopted(held) => read.then_some(held),
            Self::Unseeded => round.newest::<C>(tag).map(Held::unsettled),
        }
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
        self.entry.memo.header()
    }

    /// What drove the query that made it, as it was put: what reads it is driven by that. The memo of the round's own head is driven by
    /// the round's owner, which is what it was put with, so every memo has one.
    #[inline(always)]
    pub(crate) fn driver(self) -> Driven<C::DbView> {
        self.entry.driver
    }

    /// The value it holds, which is provisional: the memo is unsettled. It holds one, as every memo that is put in a round does.
    #[inline(always)]
    pub(crate) fn provisional(self) -> Provisional<'a, C::Output> {
        Provisional(self.entry.memo.value())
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
pub(crate) fn reached<C>(cells: &mut Cells<C::DbView>, last: Lap) -> Vec<Entry<C>>
where
    C: crate::function::Inputs,
{
    let mut seen = crate::hash::FxHashSet::default();
    let made: Vec<_> = C::unfinished_mut(cells).drain().collect();
    let mut newest: Vec<_> = made
        .into_iter()
        .rev()
        .filter(|entry| seen.insert(entry.tag))
        .filter(|entry| entry.lap == last)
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

/// What a running query stands as to the round it runs under, which is a fact of its kind and is not found out: a query that recovers from
/// cycles runs under a round of its own ([`Heading`]), and a query that does not runs under the round of whatever runs it, if that is
/// under one ([`Beneath`]). They are the same reference to a round, said in two types, so that what is done with it is one function for each
/// and is chosen by the compiler; the exchanges between the two are the methods here, which every caller goes through.
pub trait Standing<'r, Db: HasJars>: Copy + standing_sealed::Sealed {
    /// The round that the query runs under, if it runs under one.
    fn round(self) -> Option<&'r Round<'r, Db>>;

    /// What a query that does not recover stands as when this one runs it: beneath the round that this one runs under.
    fn beneath(self) -> Beneath<'r, Db>;

    /// What the frame of a query of this standing is told when it reads a memo that a round holds, which was put with `driver` and names
    /// `heads`: it is the cycle's, and depends on those heads. One row of the table for each standing.
    fn unsettled(
        self,
        reach: &mut Reach<Db>,
        heads: &crate::cycle::CycleHeads<Db>,
        driver: Driven<Db>,
    );

    /// What the frame is told when it reads the memo of a head that is running, which `driven` says drives the reader: it depends on that
    /// head alone.
    fn head(self, reach: &mut Reach<Db>, driven: Driven<Db>);
}

/// The standing of a query that recovers from cycles: it runs under the round that is its own, so it has one, and is the head of the cycle
/// that the round holds. Made by [`Heading::of`], from the round that the iteration of the query makes and nothing else.
pub struct Heading<'r, Db: HasJars>(&'r Round<'r, Db>);

/// The standing of a query that does not recover from cycles: it runs under the round of the head that drives it, if it is in a cycle, or
/// under none, and is never the head of one. Both are what it can be, and which it is, is the run's.
pub struct Beneath<'r, Db: HasJars>(Option<&'r Round<'r, Db>>);

impl<Db: HasJars> Clone for Heading<'_, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: HasJars> Copy for Heading<'_, Db> {}

impl<Db: HasJars> Clone for Beneath<'_, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<Db: HasJars> Copy for Beneath<'_, Db> {}

impl<'r, Db: HasJars> Heading<'r, Db> {
    /// The standing of the query whose iteration `round` is.
    #[inline(always)]
    pub(crate) fn of(round: &'r Round<'r, Db>) -> Self {
        Self(round)
    }
}

impl<'r, Db: HasJars> Beneath<'r, Db> {
    /// The standing of a query that is run from outside every query: it runs under no round.
    #[inline(always)]
    pub(crate) fn outside() -> Self {
        Self(None)
    }
}

impl<'r, Db: HasJars> Standing<'r, Db> for Heading<'r, Db> {
    #[inline(always)]
    fn round(self) -> Option<&'r Round<'r, Db>> {
        Some(self.0)
    }

    #[inline(always)]
    fn beneath(self) -> Beneath<'r, Db> {
        Beneath(Some(self.0))
    }

    /// A head reads itself when what drives the memo is its own iteration. It is driven by another head when that is what drives the
    /// memo. That a memo names the head among its heads is not told here: the completion asks it of the heads that it is given.
    #[inline(always)]
    fn unsettled(
        self,
        reach: &mut Reach<Db>,
        heads: &crate::cycle::CycleHeads<Db>,
        driver: Driven<Db>,
    ) {
        match driver.up {
            Up::Own => reach.itself(driver, heads),
            Up::Above(_) => reach.driven_by(driver.handed_up(), heads),
            Up::Below => reach.driven_by(driver, heads),
        }
    }

    #[inline(always)]
    fn head(self, reach: &mut Reach<Db>, driven: Driven<Db>) {
        let none = crate::cycle::CycleHeads::default();
        match driven.up {
            Up::Own => reach.itself(driven, &none),
            Up::Above(_) => reach.driven_by(driven.handed_up(), &none),
            Up::Below => reach.driven_by(driven, &none),
        }
    }
}

impl<'r, Db: HasJars> Standing<'r, Db> for Beneath<'r, Db> {
    #[inline(always)]
    fn round(self) -> Option<&'r Round<'r, Db>> {
        self.0
    }

    #[inline(always)]
    fn beneath(self) -> Beneath<'r, Db> {
        self
    }

    /// What reads under a round is never the head of it: what drives the memo drives the reader, and the reader has no state in which it
    /// reads its own round.
    #[inline(always)]
    fn unsettled(
        self,
        reach: &mut Reach<Db>,
        heads: &crate::cycle::CycleHeads<Db>,
        driver: Driven<Db>,
    ) {
        reach.driven_by(driver, heads);
    }

    #[inline(always)]
    fn head(self, reach: &mut Reach<Db>, driven: Driven<Db>) {
        reach.driven_by(driven, &crate::cycle::CycleHeads::default());
    }
}

mod standing_sealed {
    pub trait Sealed {}
    impl<Db: crate::storage_layout::HasJars> Sealed for super::Heading<'_, Db> {}
    impl<Db: crate::storage_layout::HasJars> Sealed for super::Beneath<'_, Db> {}
}

/// The round of a query that can recover from a cycle: what it, and what runs under it, have made and not settled. The query that
/// iterates owns it, in its frame, and lends it to what runs under it (see [`Local`](crate::zalsa_local::Local)). Nothing is made of
/// it until something is put in it, which only a cycle does.
pub struct Round<'p, Db: HasJars> {
    /// The query whose iteration this is, as the heads of what it drives name it.
    head: crate::cycle::HeadKey<Db>,
    /// The claim of the handle that the owner runs under: a reader that finds the owner claimed on its path is told which claim it is,
    /// and the round that was made under that claim is this one.
    claim: Taking,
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
    /// Where in the database each query that put a memo is, once, in the order it first put one: what settling goes through. It is what
    /// the query says of itself (`Inputs::slot`) when it puts, so no number is looked up to find the ingredient again.
    slots: Unfinished<crate::storage_layout::SlotOf<Db>>,
}

impl<'p, Db: HasJars> Round<'p, Db> {
    /// The round of the head `owner`, which holds `claim` and runs under `parent`.
    pub(crate) fn of(
        owner: crate::cycle::HeadKey<Db>,
        claim: Taking,
        parent: Option<&'p Round<'p, Db>>,
        iteration: crate::cycle::IterationStamp,
    ) -> Self {
        Self {
            head: owner,
            claim,
            parent,
            cells: OnceCell::new(),
            lap: Lap(0),
            iteration,
            driving: Vec::new(),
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
        self.head.key()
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

    /// The round that was made under `claim`, if it is this round or one it runs under: a query that is computed further down this
    /// handle's path, and runs under no round if it does not recover from cycles.
    pub(crate) fn made_under(&self, claim: Taking) -> Option<(Depth, &Round<'p, Db>)> {
        self.chain()
            .enumerate()
            .find(|(_, round)| round.claim == claim)
            .map(|(count, round)| (Depth::of(count), round))
    }

    /// The newest memo of the struct `tag` that this round or one it runs under holds, found where the chain says: the memo is told to a
    /// reader as it sees it, from this round.
    pub(crate) fn find<C>(&self, tag: Id<C::StructShape>) -> Option<Held<'_, C>>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        self.chain().enumerate().find_map(|(count, round)| {
            round
                .newest::<C>(tag)
                .map(|held| held.seen_from(Depth::of(count)))
        })
    }

    /// This round and those it runs under, innermost first.
    pub(crate) fn chain(&self) -> impl Iterator<Item = &Round<'p, Db>> {
        std::iter::successors(Some(self), |round| round.parent)
    }

    /// Puts the memo of the owner of this round, which the owner drives: what reads it is driven by the owner. It is the one place a
    /// round makes a `Driven` of its owner, and it makes it as it writes the memo that says so.
    pub(crate) fn put_own<C>(
        &self,
        right: crate::function::MayPut<C>,
        memo: Valued<C>,
    ) -> Reusable<'_, C>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        self.put::<C>(
            right,
            Driven {
                head: self.head,
                up: Up::Own,
            },
            memo,
        )
    }

    /// Puts a memo that is made and not settled: `key` is of the struct `tag` tags, which the claim of the query that made it says.
    pub(crate) fn put<C>(
        &self,
        right: crate::function::MayPut<C>,
        driver: Driven<Db>,
        memo: Valued<C>,
    ) -> Reusable<'_, C>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        Reusable {
            unsettled: Unsettled {
                entry: self.push::<C>(right.tag(), driver, memo),
            },
            at: Depth::HERE,
        }
    }

    /// Writes `memo` of the struct `tag` at the end of what the query of `C` has made here, in this lap, and registers the query for
    /// settling: the one place either is done, so a memo is never in the round without its query being known to have put one.
    fn push<C>(&self, tag: Id<C::StructShape>, driver: Driven<Db>, memo: Valued<C>) -> &Entry<C>
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        self.note::<C>();
        let cells = self.cells.get_or_init(Default::default);
        C::unfinished(cells).push(Entry {
            tag,
            lap: self.lap,
            driver,
            memo,
        })
    }

    /// Takes what was put in `from`, of the query of `C`, and puts it here: the round it ran under takes what a query that ended without
    /// converging made, in the order it was made. Which round holds what is the owners' business: whoever holds both has them.
    pub(crate) fn absorb<C>(&self, from: &mut Cells<Db>, from_lap: Lap)
    where
        C: crate::function::Inputs<DbView = Db>,
    {
        for entry in reached::<C>(from, from_lap) {
            self.push::<C>(entry.tag, entry.driver.handed_up(), entry.memo);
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
        let kept: Vec<_> = made.drain().filter(|entry| entry.tag != tag).collect();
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
            .filter(|entry| entry.tag == tag)
            .last()
            .map(|entry| {
                let unsettled = Unsettled { entry };
                if entry.lap == self.lap {
                    Held::Reusable(Reusable {
                        unsettled,
                        at: Depth::HERE,
                    })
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
