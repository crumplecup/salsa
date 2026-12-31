//! The heads that a running query depends on, with what is known of how each came to be.
//!
//! A cycle head is named by a [`HeadKey`], and what is known of it is a fact that goes up with the memos: a head that completed in a
//! cycle that something else drives says how ([`Completion`](crate::cycle::Completion)), and what reads its memo collects that. A head
//! that was read while it ran, and completed after, is known to the frames that were running when it completed, which are lent down to
//! what runs after. So what a query depends on of its heads is read from its own set and from the sets of the frames below it, and no
//! memo is looked up by a name: [`Anchored::resolve`] finds each head's completion where the facts are, and says which heads it could
//! not: those named that are neither running below the query nor completed under a frame that it runs under. What that means is the
//! role of the query to say. A head that another drives does not decide whether the cycle converged, so what is unknown to it is
//! the outermost head's to classify; the outermost head decides it, and a head that none of the facts that reached it account for
//! could be one that has not converged.

use crate::Database;
use crate::cycle::{CycleHeads, FunctionKey, HeadKey, IterationStamp};
use crate::hash::FxIndexMap;
use crate::zalsa::Zalsa;

/// A head that completed, and whether it converged.
struct Anchor<Db: Database> {
    head: HeadKey<Db>,
    converged: bool,
}

/// Every head that a query depends on but itself and the heads that are running below it, each with how it completed, as the frames that
/// the query runs under knew when it last read what makes it depend on them.
pub(crate) struct Anchored<Db: Database> {
    anchors: Vec<Anchor<Db>>,
    /// The heads that are named and that no fact accounts for: not running below the query, and not known to have completed.
    unknown: Vec<FunctionKey>,
}

impl<Db: Database> Anchored<Db> {
    /// Finds how each head in `heads` completed, and those of the heads that those depend on, which `heads` is extended with: a query
    /// depends on a head of a head. Gives them with the greatest iteration that any completed at, which `iteration` is the least of.
    ///
    /// ```txt
    /// E -> C -> D -> B -> A -> B (cycle)
    ///                     -- A completes, heads = [B]
    /// E -> C -> D -> B -> C (cycle)
    ///                  -> D (cycle)
    ///                -- B completes, heads = [B, C, D]
    /// E -> C -> D -> E (cycle)
    ///           -- D completes, heads = [E, B, C, D]
    /// E -> C
    ///      -- C completes, heads = [E, B, C, D]
    /// E -> X -> A
    ///      -- X completes, heads = [B]
    /// ```
    ///
    /// `X` only depends on `A`, so it does not know that it is part of the outer cycle `E`: resolving the heads one level is not enough,
    /// because `X` would then complete with `[B, C, D]`, which are no longer on the stack when `X` completes, the real outermost cycle. So
    /// the heads that the heads depend on are resolved as well, and `X` completes with `[B, C, D, E]`.
    ///
    /// A head that is iterating below the query is a head of it and of what it depends on of that head: nothing more. A head that is not
    /// is known to have completed by the set of the query, or by the set of a frame below it that read its completion, or it is not known
    /// to have, and is said to be unknown: the memo that names it was made while it ran, and nothing that reached the query says how it
    /// ended.
    pub(crate) fn resolve(
        round: Option<&crate::round::Round<'_, Db>>,
        local: &crate::zalsa_local::Local<'_, '_, Db>,
        heads: &mut CycleHeads<Db>,
        me: FunctionKey,
        iteration: IterationStamp,
    ) -> (Self, IterationStamp) {
        let mut anchors: FxIndexMap<FunctionKey, Anchor<Db>> = FxIndexMap::default();
        let mut max_iteration = iteration;
        let mut unknown = Vec::new();
        let mut pending: Vec<FunctionKey> = heads.iter().map(|head| head.key()).collect();
        while let Some(key) = pending.pop() {
            if key == me || anchors.contains_key(&key) {
                continue;
            }
            // A head that is running depends on itself, as what runs under it sees it: what it depended on in the lap before is not
            // what the query depends on of it.
            if round.is_some_and(|round| round.iterating(key).is_some()) {
                continue;
            }
            let known = heads
                .get(&key)
                .filter(|head| head.completion().is_some())
                .cloned()
                .or_else(|| {
                    local
                        .running()
                        .flat_map(|frame| [&frame.waiting.known, &frame.waiting.cycle_heads])
                        .filter_map(|heads| heads.get(&key))
                        .find(|head| head.completion().is_some())
                        .cloned()
                });
            let Some(known) = known else {
                unknown.push(key);
                continue;
            };
            heads.learn(&known);
            let Some(completion) = known.completion() else {
                continue;
            };
            max_iteration = max_iteration.max(completion.iteration());
            for dep in completion.deps() {
                heads.insert(*dep);
                pending.push(dep.key());
            }
            anchors.insert(
                key,
                Anchor {
                    head: known.head(),
                    converged: completion.converged(),
                },
            );
        }

        (
            Self {
                anchors: anchors.into_values().collect(),
                unknown,
            },
            max_iteration,
        )
    }

    /// Whether every one of them has converged.
    pub(crate) fn all_converged(&self, zalsa: &Zalsa<Db>) -> bool {
        self.anchors.iter().all(|anchor| {
            if !anchor.converged {
                tracing::debug!(
                    "inner cycle {:?} has not converged",
                    anchor.head.key().named(zalsa)
                );
            }
            anchor.converged
        })
    }

    /// The heads that are named and that no fact accounts for.
    pub(crate) fn unknown(&self) -> &[FunctionKey] {
        &self.unknown
    }

    /// The heads that the query depends on but itself: what the round of the head that drives them lends the iteration to.
    pub(crate) fn keys(&self) -> Vec<FunctionKey> {
        self.anchors
            .iter()
            .map(|anchor| anchor.head.key())
            .collect()
    }
}
