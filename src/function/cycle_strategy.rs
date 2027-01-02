//! How a query is in a cycle, as a type of the query.
//!
//! A query that can recover from a cycle has a [`Recovery`]: the functions that make its value for an iteration, and the type of its
//! strategy is [`Recovers`] of it. A query that cannot has [`NoRecovery`], which has no such functions, so there is nothing for the
//! code of a query that cannot recover to call, and no body that says there is nothing to call.

use std::marker::PhantomData;

use crate::Cycle;
use crate::Id;
use crate::cycle::CycleRecoveryStrategy;
use crate::function::Configuration;

/// What a query that recovers from a cycle does at one: the value that a cycle starts from, and the value of an iteration.
pub trait Recovery<C: Configuration>: 'static {
    /// Whether the value of every participant is the initial value (`FallbackImmediate`), and the recovery function is not asked
    /// (`Fixpoint`).
    const IMMEDIATE: bool;

    /// Get the cycle recovery initial value.
    ///
    /// `last_provisional_value` is `Some` when this query was a participant in a broader
    /// cycle and becomes a new cycle head. It contains the query's previous provisional
    /// result. Otherwise, it is `None`.
    fn initial<'db>(
        query: &mut crate::session::Query<
            'db,
            '_,
            '_,
            C::DbView,
            crate::session::Anyone,
            crate::session::Owns,
        >,
        id: Id,
        last_provisional_value: Option<crate::round::Provisional<'_, C::Output>>,
        input: C::Input<'db>,
    ) -> C::Output;

    /// Decide what value to use for this cycle iteration. Takes ownership of the new value
    /// and returns an owned value to use.
    ///
    /// The function is called for every iteration of the cycle head, regardless of whether the cycle
    /// has converged (the values are equal).
    ///
    /// # Id
    ///
    /// The id can be used to uniquely identify the query instance. This can be helpful
    /// if the cycle function has to re-identify a value it returned previously.
    ///
    /// # Values
    ///
    /// The `last_provisional_value` is the value from the previous iteration of this cycle
    /// and `value` is the new value that was computed in the current iteration.
    ///
    /// # Iteration count
    ///
    /// The `iteration` parameter isn't guaranteed to start from zero or to be contiguous:
    ///
    /// * **Initial value**: `iteration` may be non-zero on the first call for a given query if that
    ///   query becomes the outermost cycle head after a nested cycle complete a few iterations. In this case,
    ///   `iteration` continues from the nested cycle's iteration count rather than resetting to zero.
    /// * **Non-contiguous values**: The iteration count can be non-contigious for cycle heads
    ///   that are only conditionally part of a cycle.
    ///
    /// # Return value
    ///
    /// The function should return the value to use for this iteration. This can be the `value`
    /// that was computed, or a different value (e.g., a fallback value). This cycle will continue
    /// iterating until the returned value equals the previous iteration's value.
    fn recover<'db>(
        query: &mut crate::session::Query<
            'db,
            '_,
            '_,
            C::DbView,
            crate::session::Anyone,
            crate::session::Owns,
        >,
        cycle: &Cycle,
        last_provisional_value: crate::round::Provisional<'_, C::Output>,
        value: C::Output,
        input: C::Input<'db>,
    ) -> C::Output;
}

/// The strategy of a query that cannot recover from a cycle: it panics if there is one.
#[doc(hidden)]
pub struct NoRecovery;

/// The strategy of a query that recovers from a cycle in the way that `R` says.
#[doc(hidden)]
pub struct Recovers<R>(PhantomData<fn() -> R>);

/// What a [`Configuration`] says of how its query is in a cycle. Only [`NoRecovery`] and [`Recovers`] are one.
#[doc(hidden)]
pub trait CycleStrategy<C: Configuration>: sealed::Dispatch<C> {
    /// The strategy as a value, for the code that has no more to ask of it.
    const STRATEGY: CycleRecoveryStrategy;
}

impl<C: Configuration<Role = crate::session::Member>> CycleStrategy<C> for NoRecovery {
    const STRATEGY: CycleRecoveryStrategy = CycleRecoveryStrategy::Panic;
}

impl<C: Configuration<Role = crate::session::Owns>, R: Recovery<C>> CycleStrategy<C>
    for Recovers<R>
{
    const STRATEGY: CycleRecoveryStrategy = if R::IMMEDIATE {
        CycleRecoveryStrategy::FallbackImmediate
    } else {
        CycleRecoveryStrategy::Fixpoint
    };
}

pub(crate) mod sealed {
    use super::{NoRecovery, Recovers, Recovery};
    use crate::function::claim::{Alone, Claim, Ended, Ending, InCycle};
    use crate::function::memo::Previous;
    use crate::function::{Configuration, Inputs};
    use crate::ingredient_cache::Bound;

    /// What the code that runs a query does differently by how the query is in a cycle: each is a body of the strategy, and the one
    /// of a query that cannot recover has nothing of recovery in it.
    pub trait Dispatch<C: Configuration> {
        /// What a run of the query may have headed: nothing, for one that cannot recover.
        type Ending<'db>: Ending<'db, C>;

        /// Runs the query: once if it cannot recover, and to a fixpoint (or to its fallback) if it can.
        fn run<'db, T: crate::zalsa_local::Top<C::DbView>>(
            this: Bound<'db, crate::function::IngredientImpl<C>, C::DbView>,
            db: &'db C::DbView,
            opt_old_memo: Option<Previous<'db, C>>,
            claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        ) -> crate::function::execute::RunResult<'db, C, Self::Ending<'db>>
        where
            C: Inputs;

        /// The memo that a read in a cycle is given.
        fn read_in_cycle<'db, T: crate::zalsa_local::Top<C::DbView>>(
            this: Bound<'db, crate::function::IngredientImpl<C>, C::DbView>,
            zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
            db: &'db C::DbView,
            cycle: InCycle<'db, C>,
        ) -> Result<crate::function::Fetched<'db, C>, crate::Stopped>
        where
            C: Inputs;
    }

    impl<C: Configuration<Role = crate::session::Member>> Dispatch<C> for NoRecovery {
        type Ending<'db> = Alone<'db, C::DbView>;

        #[inline(always)]
        fn run<'db, T: crate::zalsa_local::Top<C::DbView>>(
            this: Bound<'db, crate::function::IngredientImpl<C>, C::DbView>,
            db: &'db C::DbView,
            opt_old_memo: Option<Previous<'db, C>>,
            claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        ) -> crate::function::execute::RunResult<'db, C, Self::Ending<'db>>
        where
            C: Inputs,
        {
            this.execute_once(db, opt_old_memo, claim)
        }

        fn read_in_cycle<'db, T: crate::zalsa_local::Top<C::DbView>>(
            this: Bound<'db, crate::function::IngredientImpl<C>, C::DbView>,
            zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
            _db: &'db C::DbView,
            cycle: InCycle<'db, C>,
        ) -> Result<crate::function::Fetched<'db, C>, crate::Stopped>
        where
            C: Inputs,
        {
            let key = this.ingredient().function_key(cycle.tag());
            Err(crate::function::lesson::found(
                this.zalsa(),
                zalsa_local,
                key,
            ))
        }
    }

    impl<C: Configuration<Role = crate::session::Owns>, R: Recovery<C>> Dispatch<C> for Recovers<R> {
        type Ending<'db> = Ended<'db, C::DbView>;

        #[inline(always)]
        fn run<'db, T: crate::zalsa_local::Top<C::DbView>>(
            this: Bound<'db, crate::function::IngredientImpl<C>, C::DbView>,
            db: &'db C::DbView,
            opt_old_memo: Option<Previous<'db, C>>,
            claim: &mut Claim<'_, 'db, C, crate::zalsa_local::Runs, T>,
        ) -> crate::function::execute::RunResult<'db, C, Self::Ending<'db>>
        where
            C: Inputs,
        {
            this.execute_maybe_iterate::<R, _>(db, opt_old_memo, claim)
        }

        fn read_in_cycle<'db, T: crate::zalsa_local::Top<C::DbView>>(
            this: Bound<'db, crate::function::IngredientImpl<C>, C::DbView>,
            zalsa_local: crate::zalsa_local::Asking<'_, 'db, C::DbView, T>,
            db: &'db C::DbView,
            cycle: InCycle<'db, C>,
        ) -> Result<crate::function::Fetched<'db, C>, crate::Stopped>
        where
            C: Inputs,
        {
            this.recover_in_cycle::<R, _>(zalsa_local, db, cycle)
        }
    }
}
