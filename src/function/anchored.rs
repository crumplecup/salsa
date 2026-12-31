//! The heads that a running query depends on, with the memos that the rounds it runs under hold of them.
//!
//! A cycle head is named by a [`HeadKey`], which is all that a memo keeps of it, so that a name can be had where no memo is. What the
//! protocol does with a head (finding what it depends on, asking whether it has converged, saying what iteration it is at) is done with
//! its memo. It used to look the memo up by name where it was wanted, three times, and each said what it was not to find in its own way:
//! one panicked, one took it for converged and one went on. Here the name is exchanged for the memo once, and what is done with a head is
//! done to the [`Anchor`] that the exchange gave, so nothing after it can be without one.

use super::memo::MemoHeader;
use crate::Database;
use crate::cycle::{CycleHeads, FunctionKey, HeadKey, IterationStamp};
use crate::hash::FxIndexMap;
use crate::zalsa::Zalsa;

/// A head, and the memo that the rounds hold of it. The head is the memo's own: it is not kept apart from it, so the two cannot be of
/// different heads.
struct Anchor<'r, Db: Database> {
    head: HeadKey<Db>,
    memo: &'r MemoHeader<Db>,
}

/// Every head that a query depends on but itself, each with its memo, as they were when the query last read what makes it depend on them.
pub(crate) struct Anchored<'r, Db: Database> {
    anchors: Vec<Anchor<'r, Db>>,
}

impl<'r, Db: Database> Anchored<'r, Db> {
    /// Exchanges the names in `heads` for the memos that the rounds under `round` hold, and those of the heads that those depend on, which
    /// `heads` is extended with: a query depends on a head of a head. Gives them with the greatest iteration that any is at, which `iteration`
    /// is the least of.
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
    /// The one place that can fail to find a memo is here, and what it fails with says that salsa's account of a cycle does not hold
    /// together: a head is named only by what read its memo, and its memo is held by the rounds until the cycle settles.
    pub(crate) fn resolve(
        zalsa: &'r Zalsa<Db>,
        round: Option<&'r crate::round::Round<'r, Db>>,
        heads: &mut CycleHeads<Db>,
        me: FunctionKey,
        iteration: IterationStamp,
    ) -> Result<(Self, IterationStamp), crate::Failed> {
        let reading = zalsa.reading();
        let mut anchors: FxIndexMap<FunctionKey, Anchor<'r, Db>> = FxIndexMap::default();
        let mut max_iteration = iteration;
        // The query itself, if the memo of another names it: it is a head of the query still, though the query does not name it.
        let mut named_me: Option<HeadKey<Db>> = None;
        let mut pending: Vec<HeadKey<Db>> = heads.iter().map(|head| head.head()).collect();
        while let Some(head) = pending.pop() {
            let key = head.key();
            if key == me {
                continue;
            }
            if anchors.contains_key(&key) {
                continue;
            }
            let Some(found) = crate::at_slot::memo_in(zalsa, head.slot(), head.id().erase(), round)
            else {
                return Err(crate::Failed::defect(format!(
                    "the memo of the cycle head {key:?} is held by none of the rounds that {me:?} runs under"
                )));
            };
            let memo = found.memo().header();
            max_iteration = max_iteration.max(memo.revisions.iteration(reading));
            // A head that is running depends on itself, as what runs under it sees it: what its memo of the lap before names is not
            // what the query depends on of it. Whether it was read yet in this lap does not change that.
            if round.and_then(|round| round.iterating(key)).is_none() {
                for named in memo.revisions.cycle_heads(reading) {
                    if named.key() == me {
                        named_me = Some(named.head());
                    }
                    pending.push(named.head());
                }
            }
            anchors.insert(key, Anchor { head, memo });
        }

        // What the heads of the query lack of what is anchored, with the iteration that the memo of each says it is at.
        let mut missing: FxIndexMap<FunctionKey, (HeadKey<Db>, IterationStamp)> =
            FxIndexMap::default();
        for (key, anchor) in &anchors {
            if !heads.contains(key) {
                missing.insert(
                    *key,
                    (anchor.head, anchor.memo.revisions.iteration(reading)),
                );
            }
        }
        if let Some(head) = named_me
            && !heads.contains(&me)
        {
            missing.insert(me, (head, iteration));
        }
        heads.extend_missing(missing);

        Ok((
            Self {
                anchors: anchors.into_values().collect(),
            },
            max_iteration,
        ))
    }

    /// Whether every one of them has converged.
    pub(crate) fn all_converged(&self, zalsa: &Zalsa<Db>) -> bool {
        self.anchors.iter().all(|anchor| {
            let converged = anchor.memo.cycle_converged(zalsa.reading());
            if !converged {
                tracing::debug!(
                    "inner cycle {:?} has not converged",
                    anchor.head.key().named(zalsa)
                );
            }
            converged
        })
    }

    /// Tells each of them that the cycle is at `iteration`.
    pub(crate) fn set_iteration(&self, iteration: IterationStamp, zalsa: &Zalsa<Db>) {
        for anchor in &self.anchors {
            anchor
                .memo
                .set_cycle_iteration_count(anchor.head.key(), iteration, zalsa.reading());
        }
    }
}
