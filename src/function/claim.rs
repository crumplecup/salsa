//! A claim of a query together with the slot it is of, which is what publishing a result takes.
//!
//! The key, the cell of its claim and the slot its memo goes to come from one opening of the key, so a claim cannot be of one key
//! and publish to another. A claim ends published ([`Claim::publish`], which takes it) or dropped, which releases it.
//!
//! A slot takes a memo only with a [`MayPublish`], which is made here alone: by a [`Claim`], and by an [`InCycle`], which is what
//! trying to claim a key that is already claimed further down gives.

use crate::function::custody::Cycled;
use crate::function::execute::Converged;
use crate::function::maybe_changed_after::settle_members;
use crate::function::memo::{Memo, Valued};
use crate::function::sync::{ClaimGuard, ClaimResult, Denied, Reentrancy};
use crate::function::{Configuration, Current, Fetched, IngredientImpl, Inputs};
use crate::ingredient_cache::Bound;
use crate::round::Reusable;
use crate::table::memo::TypedSlot;
use crate::zalsa_local::{Walking, Walks};
use crate::{Id, Stopped};

/// The right to publish a memo to a slot. Only this module makes one.
pub(crate) struct MayPublish(());

/// The right to put a memo in a round: the memo of an iteration of a cycle that has not converged, of the key that the right names. Only
/// this module makes one, from the proof of the run that made the memo and the key it ran for, or from the claim that the key is on the
/// path, so a memo is put under the key of its run and no other.
pub(crate) struct MayPut<C: Inputs> {
    tag: Id<C::StructShape>,
}

impl<C: Inputs> MayPut<C> {
    /// The struct that the memo is of: the one key that the right is for.
    #[inline(always)]
    pub(crate) fn tag(&self) -> Id<C::StructShape> {
        self.tag
    }
}

/// The memo of an iteration of a cycle that has not converged, made by a run that handed in a value and lost no claim, and not yet in
/// its round. Its owner is the head's loop, which carries it from the end of one lap to the start of the next by value: between two laps
/// the round is the owner's alone and nothing of it is borrowed, and the memo is put there when the lap that reads it starts. Only
/// [`Keyed::carry`] makes one, and it spends the proof of the run that made the memo.
pub(crate) struct Carried<C: Inputs> {
    memo: Valued<C>,
    right: MayPut<C>,
}

impl<C: Inputs> Carried<C> {
    /// Puts the memo in the round of the lap that starts: it is the memo of the lap before that the lap reads.
    #[inline(always)]
    pub(super) fn put_in<'r>(
        self,
        round: &'r crate::round::Round<'_, C::DbView>,
    ) -> Reusable<'r, C> {
        round.put_own::<C>(self.right, self.memo)
    }
}

// The one test that needs it is not run under shuttle.
#[cfg(all(test, not(shuttle)))]
impl MayPublish {
    /// For a test of the table, which has no query to claim.
    pub(crate) fn for_test() -> Self {
        Self(())
    }
}

/// The head of a converged cycle is in its slot and final, and its claim, which the claims of its members go with, is borrowed
/// still. Only [`Ending::publish`] makes one, after putting the head there: what judges members takes it, so members are neither
/// judged against a provisional head nor once their claims are gone.
pub struct Published<'g, 'db, Db: crate::Database, T: crate::zalsa_local::Top<Db>> {
    /// The state of the claim that published the head, lent for as long as its members are settled: what they are settled with is
    /// dealt from it.
    local: crate::zalsa_local::Asking<'g, 'db, Db, T>,
    zalsa: &'db crate::zalsa::Zalsa<Db>,
    /// What the cycle made and has not settled: its members, with what the head's rounds made on the way.
    round: crate::round::Round<'db, Db>,
}

impl<'g, 'db, Db: crate::Database, T: crate::zalsa_local::Top<Db>> Published<'g, 'db, Db, T> {
    pub(super) fn zalsa(&self) -> &'db crate::zalsa::Zalsa<Db> {
        self.zalsa
    }

    /// The state that the members are settled with, to deal from.
    pub(crate) fn local_mut(&mut self) -> &mut crate::zalsa_local::Asking<'g, 'db, Db, T> {
        &mut self.local
    }

    /// What the cycle made and has not settled.
    pub(crate) fn round(&self) -> &crate::round::Round<'db, Db> {
        &self.round
    }

    /// What the cycle made and has not settled, to take from: settling it moves what is final into its slot.
    pub(crate) fn round_mut(&mut self) -> &mut crate::round::Round<'db, Db> {
        &mut self.round
    }

    /// The right to publish what the cycle's last round reached to its slot: the head is in its own, final, and its task holds the claims
    /// of the members.
    pub(crate) fn right(&self) -> MayPublish {
        MayPublish(())
    }
}

/// What a run headed, which says how its memo is published. That a query which cannot recover heads nothing is in its type, so it
/// has none of a cycle's publishing in it.
pub trait Ending<'db, C: Configuration> {
    fn publish<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        claim: Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        unlost: Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Valued<C>,
    ) -> Result<Fetched<'db, C>, crate::Stopped>
    where
        C: Inputs;
}

/// The proof that what a run made is not final: it read a value that a cycle's iteration has not settled, so it is the cycle's, and goes
/// in the round that the query runs under, where nothing but what runs under the round can read it. Only a completion that sets the
/// cycle heads of its memo makes one.
pub struct Unfinished<'db, Db: crate::Database> {
    round: &'db crate::round::Round<'db, Db>,
    /// What drove the run, which goes in the round with what it made: what reads it is driven by that.
    driver: crate::round::Driven<Db>,
}

/// Where a run is placed, which is established once, as it starts, and is what its end is made from: under a round, which is where
/// what it reads that is unsettled puts it, or under none. The reads of a run look for what is unsettled in the round that the run's
/// `Local` is under, so a run under none reads nothing unsettled, and what it made is final.
pub enum Placed<'db, Db: crate::Database> {
    Under(&'db crate::round::Round<'db, Db>),
    Outside,
}

impl<'db, Db: crate::Database> Clone for Placed<'db, Db> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<'db, Db: crate::Database> Copy for Placed<'db, Db> {}

impl<'db, Db: crate::Database> Placed<'db, Db> {
    /// The placement of a run that is given `local`.
    #[inline(always)]
    pub(super) fn of(round: Option<&'db crate::round::Round<'db, Db>>) -> Self {
        round.map_or(Self::Outside, Self::Under)
    }

    /// What a run that heads no cycle made, given what it read of what rounds hold.
    #[inline(always)]
    pub(super) fn alone(self, caught: Option<crate::round::Caught<Db>>) -> Alone<'db, Db> {
        match self {
            Self::Under(round) => match caught {
                None => Alone::Final,
                // Only what its own round holds was read: the memo is put in that round, driven by its owner, which the fact says.
                Some(
                    crate::round::Caught::Head(driven)
                    | crate::round::Caught::Participant(driven)
                    | crate::round::Caught::HeadDriven(driven),
                ) => Alone::Unfinished(Unfinished {
                    round,
                    driver: driven,
                }),
            },
            Self::Outside => Alone::Final,
        }
    }
}

/// The proof that the cycle a run is in is driven by a head that is iterating below it: what the run made is not final, and goes in
/// the round it runs under, which the head's round is in. Only the rounds the run is under make one.
pub struct Outer<'db, Db: crate::Database> {
    head: crate::cycle::FunctionKey,
    member: Unfinished<'db, Db>,
}

impl<'db, Db: crate::Database> Outer<'db, Db> {
    /// The head that drives the cycle that a run is in, which is the proof that a read of the run gave (`driven`), and the round that
    /// the run is under, which the head's round is in: no round is looked for by what its query is called. A run under no round is
    /// driven by nothing, and has none to be given.
    pub(super) fn of(
        round: &'db crate::round::Round<'db, Db>,
        driven: crate::round::Driven<Db>,
    ) -> Self {
        Self {
            head: driven.head(),
            member: Unfinished {
                round,
                driver: driven,
            },
        }
    }

    /// The query that drives the cycle.
    pub(super) fn head(&self) -> crate::cycle::FunctionKey {
        self.head
    }

    /// What the run made is the cycle's still.
    pub(super) fn into_unfinished(self) -> Unfinished<'db, Db> {
        self.member
    }
}

/// What a run that heads no cycle made: a result, or a result that is a cycle's because it read what the cycle has not settled.
pub enum Alone<'db, Db: crate::Database> {
    Final,
    Unfinished(Unfinished<'db, Db>),
}

impl<'db, C: Configuration> Ending<'db, C> for Alone<'db, C::DbView> {
    #[inline(always)]
    fn publish<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        claim: Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        unlost: Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Valued<C>,
    ) -> Result<Fetched<'db, C>, crate::Stopped>
    where
        C: Inputs,
    {
        Ok(match self {
            Alone::Final => claim.publish(unlost, ingredient, memo.into_memo())?.into(),
            Alone::Unfinished(unfinished) => claim.hand_up(unlost, unfinished, memo).into(),
        })
    }
}

/// What a run that may head a cycle made: a result, the cycle's, or the head that converged, which says so.
pub enum Ended<'db, Db: crate::Database> {
    Final,
    Unfinished(Unfinished<'db, Db>),
    Converged(Converged<'db, Db>),
}

impl<'db, C: Configuration> Ending<'db, C> for Ended<'db, C::DbView> {
    #[inline(always)]
    fn publish<T: crate::zalsa_local::Top<C::DbView>>(
        self,
        claim: Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        unlost: Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Valued<C>,
    ) -> Result<Fetched<'db, C>, crate::Stopped>
    where
        C: Inputs,
    {
        Ok(match self {
            Ended::Final => claim.publish(unlost, ingredient, memo.into_memo())?.into(),
            Ended::Unfinished(unfinished) => claim.hand_up(unlost, unfinished, memo).into(),
            Ended::Converged(converged) => claim
                .publish_cycle(unlost, converged, ingredient, memo.into_memo())?
                .into(),
        })
    }
}

/// The proof that the holder of a claim still has it: what publishing takes.
///
/// A claim is lost only where its holder waits, and the read it waited in gives [`Stopped`] up to the frame that claimed. So a run
/// that handed in a value, with no read refused, has lost nothing, and that is one way to have this. The other is to look
/// ([`Claim::unlost`]), for the holder that waited with no run to speak for it: after verifying a memo.
pub struct Unlost(());

impl Unlost {
    /// What this is the proof of, as the right to publish: the run handed in a value, no read of it was refused, and the claim is held. The
    /// proof is spent in making it, so one run's proof is one publication's right.
    #[inline(always)]
    fn right(self) -> MayPublish {
        MayPublish(())
    }

    /// The right to put what the run made, which is of the key `tag`, in a round, when what it made is not final.
    #[inline(always)]
    fn into_put<C: Inputs>(self, tag: Id<C::StructShape>) -> MayPut<C> {
        MayPut { tag }
    }

    /// Of a run of a query: what it handed in, if it did and no read of it was refused, which a body may have gone on from.
    #[inline(always)]
    pub(super) fn after_run<V, Db: crate::Database, T: crate::zalsa_local::Top<Db>>(
        handed_in: Result<V, Stopped>,
        mut zalsa_local: crate::zalsa_local::Asking<'_, '_, Db, T>,
    ) -> Result<(V, Unlost), Stopped> {
        let refused = zalsa_local.take_stopped();
        match handed_in {
            Ok(value) if !refused => Ok((value, Unlost(()))),
            _ => Err(Stopped::new()),
        }
    }
}

/// What claiming a key comes to: the claim or the cycle it is in, or why it was not given.
pub(super) type Attempt<'s, 'db, C, W, T> =
    Result<Tried<'s, 'db, C, W, T>, Denied<'s, 'db, <C as Configuration>::DbView, W, T>>;

/// What trying to claim a key comes to.
pub(super) enum Tried<'s, 'db, C: Configuration, W: Walks, T: crate::zalsa_local::Top<C::DbView>> {
    Claimed(Claim<'s, 'db, C, W, T>),
    /// It is claimed further down the path, which is a cycle. The state that was given to claim with is given back.
    Cycle(InCycle<'db, C>, Walking<'s, 'db, C::DbView, W, T>),
}

/// A key that was found claimed further down, which is a cycle: the claim is held, and not by this frame.
pub struct InCycle<'db, C: Configuration> {
    at: Keyed<'db, C>,
    cycled: Cycled,
}

impl<'db, C: Configuration> InCycle<'db, C> {
    #[inline(always)]
    pub(super) fn tag(&self) -> Id<C::StructShape> {
        self.at.tag
    }
}

impl<'db, C: Inputs> InCycle<'db, C> {
    /// Puts the value a cycle starts from in the round of the key that was found claimed: it is the head's, and in no slot. What proves
    /// that the key is the head's is that it was found claimed further down this path, which is what makes an `InCycle`.
    pub(super) fn put_initial<'r>(
        &self,
        iterating: Iterating<'r, C>,
        memo: Valued<C>,
    ) -> Reusable<'r, C> {
        // What reads the head's initial value is driven by the head's round, which is where the reader sees it to be.
        iterating
            .round
            .put_own::<C>(MayPut { tag: self.at.tag }, memo)
            .seen_from(iterating.at)
    }

    /// The round of the key, if it is computed further down this handle's path and recovers from cycles: the round that was made under
    /// the claim that the key is found to be on the path under. A key that is not on this path, or that does not recover, has none.
    #[inline(always)]
    pub(super) fn iterating<'r, T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        zalsa_local: &crate::zalsa_local::Asking<'_, 'r, C::DbView, T>,
    ) -> Option<Iterating<'r, C>> {
        let Cycled::OnPath(claim) = self.cycled else {
            return None;
        };
        zalsa_local.round_under(claim).map(|(at, round)| Iterating {
            round,
            at,
            key: std::marker::PhantomData,
        })
    }
}

/// The round of a key that is computed further down this handle's path, which is where the initial value of the key is put. Only
/// [`InCycle::iterating`] makes one, from the claim that the key was found under.
pub struct Iterating<'r, C: Inputs> {
    round: &'r crate::round::Round<'r, C::DbView>,
    /// Where the round is, counted in the rounds between it and the round that the reader runs under.
    at: crate::round::Depth,
    key: std::marker::PhantomData<fn() -> C>,
}

impl<'r, C: Inputs> Iterating<'r, C> {
    /// The round, to look in.
    #[inline(always)]
    pub(super) fn round(&self) -> &'r crate::round::Round<'r, C::DbView> {
        self.round
    }

    /// Where the round is, seen from the round that the reader runs under.
    #[inline(always)]
    pub(super) fn at(&self) -> crate::round::Depth {
        self.at
    }
}

/// The slot of a query for one struct, with the key it is the slot of. Only opening a key makes one.
pub struct Keyed<'db, C: Configuration> {
    tag: Id<C::StructShape>,
    slot: TypedSlot<'db, Memo<C>, C::StructShape>,
}

impl<C: Configuration> Clone for Keyed<'_, C> {
    #[inline(always)]
    fn clone(&self) -> Self {
        *self
    }
}

impl<C: Configuration> Copy for Keyed<'_, C> {}

impl<'db, C: Inputs> Keyed<'db, C> {
    /// Of a key that the caller holds a handle of.
    #[inline(always)]
    pub(super) fn live(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Self {
        Self {
            tag,
            slot: TypedSlot::of_live(ingredient, tag),
        }
    }

    /// Of the struct that the running query made, whose slot it read-locked: the slot is live, which its guard says, so there is no key
    /// that may be stale to look for.
    pub(super) fn made(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        tag: Id<C::StructShape>,
        guard: crate::table::column::SlotGuard<'db, C::StructShape>,
    ) -> Self {
        Self {
            tag,
            slot: TypedSlot::at(ingredient, guard),
        }
    }

    /// Of a key that may be stale.
    pub(super) fn open(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        tag: Id<C::StructShape>,
    ) -> Result<Self, crate::Gone> {
        Ok(Self {
            tag,
            slot: TypedSlot::open(ingredient, tag)?,
        })
    }

    /// Of a number that nothing says the struct of.
    pub(super) fn find(
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        id: Id,
    ) -> Result<Self, crate::Gone> {
        let (tag, slot) = ingredient
            .ingredient()
            .memo_slot_tagged(ingredient.zalsa(), id)?;
        Ok(Self { tag, slot })
    }

    #[inline(always)]
    pub(super) fn tag(&self) -> Id<C::StructShape> {
        self.tag
    }

    #[inline(always)]
    pub(super) fn slot(&self) -> &TypedSlot<'db, Memo<C>, C::StructShape> {
        &self.slot
    }

    /// The memo of an iteration of a cycle of this key, kept to be put in its round when the next iteration starts. Spends the proof of its
    /// run, as putting does.
    #[inline(always)]
    pub(super) fn carry(&self, unlost: Unlost, memo: Valued<C>) -> Carried<C> {
        Carried {
            memo,
            right: unlost.into_put(self.tag),
        }
    }

    /// Puts the memo of an iteration of a cycle of this key in its round: see [`Claim::put`].
    #[inline(always)]
    pub(super) fn put<'r>(
        &self,
        unlost: Unlost,
        round: &'r crate::round::Round<'_, C::DbView>,
        driver: crate::round::Driven<C::DbView>,
        memo: Valued<C>,
    ) -> Reusable<'r, C> {
        round.put::<C>(unlost.into_put(self.tag), driver, memo)
    }

    /// Claims the query of this key if it can be had without waiting: `None` if another task has it.
    pub(super) fn try_claim<'s, W: Walks, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        zalsa_local: Walking<'s, 'db, C::DbView, W, T>,
        reentrant: Reentrancy,
    ) -> Option<Tried<'s, 'db, C, W, T>> {
        let claimed = ingredient.ingredient().sync_table.try_claim(
            ingredient.zalsa(),
            zalsa_local,
            self.tag.many(),
            self.slot.claim_cell(),
            reentrant,
        )?;
        Some(self.tried(claimed))
    }

    /// Claims the query of this key, waiting while another task has it.
    #[inline(always)]
    pub(super) fn claim<'s, W: Walks, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        zalsa_local: Walking<'s, 'db, C::DbView, W, T>,
        reentrant: Reentrancy,
    ) -> Attempt<'s, 'db, C, W, T> {
        let claimed = ingredient.ingredient().sync_table.claim(
            ingredient.zalsa(),
            zalsa_local,
            self.tag.many(),
            self.slot.claim_cell(),
            reentrant,
        )?;
        Ok(self.tried(claimed))
    }

    #[inline(always)]
    fn tried<'s, W: Walks, T: crate::zalsa_local::Top<C::DbView>>(
        self,
        claimed: ClaimResult<'s, 'db, C::DbView, W, T>,
    ) -> Tried<'s, 'db, C, W, T> {
        match claimed {
            ClaimResult::Claimed(guard) => Tried::Claimed(Claim { guard, at: self }),
            ClaimResult::Cycle(cycled, local) => Tried::Cycle(InCycle { at: self, cycled }, local),
        }
    }
}

/// The claim of a query, held, with the slot it is of.
pub struct Claim<'s, 'db, C: Configuration, W: Walks, T: crate::zalsa_local::Top<C::DbView>> {
    guard: ClaimGuard<'s, 'db, C::DbView, W, T>,
    at: Keyed<'db, C>,
}

impl<'s, 'db, C: Configuration, W: Walks, T: crate::zalsa_local::Top<C::DbView>>
    Claim<'s, 'db, C, W, T>
{
    #[inline(always)]
    pub(super) fn guard(&self) -> &ClaimGuard<'s, 'db, C::DbView, W, T> {
        &self.guard
    }

    #[inline(always)]
    pub(super) fn guard_mut(&mut self) -> &mut ClaimGuard<'s, 'db, C::DbView, W, T> {
        &mut self.guard
    }

    #[inline(always)]
    pub(super) fn tag(&self) -> Id<C::StructShape> {
        self.at.tag
    }

    #[inline(always)]
    pub(super) fn slot(&self) -> &TypedSlot<'db, Memo<C>, C::StructShape> {
        &self.at.slot
    }

    /// The guard, which lends the state the claim holds, and the slot, which is what the claim is of: they are borrowed apart.
    #[inline(always)]
    pub(super) fn split(&mut self) -> (&mut ClaimGuard<'s, 'db, C::DbView, W, T>, &Keyed<'db, C>) {
        (&mut self.guard, &self.at)
    }
}

impl<'s, 'db, C: Inputs, T: crate::zalsa_local::Top<C::DbView>>
    Claim<'s, 'db, C, crate::zalsa_local::Runs, T>
{
    /// Looks whether the claim is still held: see [`Unlost`].
    #[inline]
    pub(super) fn unlost(&self) -> Option<Unlost> {
        self.guard.holds().then_some(Unlost(()))
    }

    /// Publishes the result of the query and is done with the claim: given up, which wakes whoever waits on it after the memo
    /// is there, or left for the head of its cycle.
    ///
    /// A pool that has no room for the memo (`Full`) refuses it: the query is stopped, as it is where a run has no room for what it made, and
    /// the claim is given up as a stopped one is.
    #[inline(always)]
    pub(super) fn publish(
        mut self,
        unlost: Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> Result<Current<'db, C>, crate::Stopped> {
        let published = self.insert(unlost.right(), ingredient, memo)?;
        self.guard.done();
        Ok(published)
    }

    /// Publishes the head of a cycle that converged, and with it every member: each is made final here, under the claim that the
    /// head's task still holds of it, and not by whoever next reads it, which may be nobody.
    fn publish_cycle(
        mut self,
        unlost: Unlost,
        converged: Converged<'db, C::DbView>,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> Result<Current<'db, C>, crate::Stopped>
    where
        C: Inputs,
    {
        let mut round = converged.into_round();
        // What the head made on its way is superseded by the memo it publishes.
        round.forget::<C>(self.at.tag);
        let head = self.insert(unlost.right(), ingredient, memo)?;
        let zalsa = self.guard.zalsa();
        settle_members(&mut Published {
            local: self.guard.zalsa_local(),
            zalsa,
            round,
        });
        self.guard.done();
        Ok(head)
    }

    /// Hands up what a run made that is a cycle's: it is put in the round the query runs under, and the claim is left for the head to give
    /// up with its own. Spends the proof of the run, as publishing does.
    fn hand_up(
        self,
        unlost: Unlost,
        unfinished: Unfinished<'db, C::DbView>,
        memo: Valued<C>,
    ) -> Reusable<'db, C> {
        let put = self.put(unlost, unfinished.round, unfinished.driver, memo);
        self.guard.leave_for_head();
        put
    }

    /// Puts the memo of an iteration of a cycle in its round, which is where it is until the cycle converges: in no slot, so that nothing
    /// reads it but what runs under the round. Spends the proof of its run, as publishing does.
    #[inline(always)]
    pub(super) fn put<'r>(
        &self,
        unlost: Unlost,
        round: &'r crate::round::Round<'_, C::DbView>,
        driver: crate::round::Driven<C::DbView>,
        memo: Valued<C>,
    ) -> Reusable<'r, C>
    where
        C: Inputs,
    {
        self.at.put(unlost, round, driver, memo)
    }

    /// Publishes a memo and keeps the claim: a kept result, whose claim its holder drops.
    #[cfg(feature = "persistence")]
    #[inline(always)]
    pub(super) fn publish_and_keep(
        &mut self,
        unlost: Unlost,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> Result<Current<'db, C>, crate::wishing_tree::Full> {
        self.put_in_slot(unlost.right(), ingredient, memo)
    }

    /// Puts the memo in the slot of the claim: the pool has no room for it when it is full.
    #[inline(always)]
    fn put_in_slot(
        &mut self,
        right: MayPublish,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> Result<Current<'db, C>, crate::wishing_tree::Full> {
        let key = self.guard.database_key_index();
        let mut local = self.guard.zalsa_local();
        let lane = C::lane_mut(&mut local.ingredient_lanes);
        #[cfg(feature = "persistence")]
        return ingredient.insert_memo_at(key, memo, &self.at.slot, right, lane);
        #[cfg(not(feature = "persistence"))]
        ingredient.insert_memo(key.slot(), memo, &self.at.slot, right, lane)
    }

    /// [`Self::put_in_slot`], where a pool that is full stops the query.
    #[inline(always)]
    fn insert(
        &mut self,
        right: MayPublish,
        ingredient: Bound<'db, IngredientImpl<C>, C::DbView>,
        memo: Memo<C>,
    ) -> Result<Current<'db, C>, crate::Stopped> {
        self.put_in_slot(right, ingredient, memo)
            .map_err(|full| self.guard.zalsa_local().exhausted(full))
    }
}
