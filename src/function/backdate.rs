use crate::Backtrace;
use crate::DatabaseKeyIndex;
use crate::function::IngredientImpl;
use crate::function::memo::{MemoHeader, Previous};
use std::fmt;

impl<C> IngredientImpl<C>
where
    C: super::Inputs,
{
    /// If the value/durability of this memo is equal to what is found in `revisions`/`value`,
    /// then update `revisions.changed_at` to match `self.revisions.changed_at`. This is invoked
    /// on an old memo when a new memo has been produced to check whether there have been changed.
    pub(super) fn backdate_if_appropriate<T: crate::zalsa_local::Top<C::DbView>>(
        &self,
        zalsa: &crate::zalsa::Zalsa<C::DbView>,
        zalsa_local: crate::zalsa_local::Asking<'_, '_, C::DbView, T>,
        previous: Previous<'_, C>,
        index: DatabaseKeyIndex,
        revisions: &mut crate::zalsa_local::Building<C::DbView>,
        value: &C::Output,
    ) {
        // Said as an event, so that whatever re-ran and was not found to be what it was is told by reading: a value the
        // old memo does not hold in memory cannot be compared, and a query that cannot be backdated never is.
        let old_header = previous.header();
        // What an iteration of a cycle left is not backdated to: it is not a result.
        let verdict = if previous.old().unsettled().is_some() || !old_header.can_backdate(revisions)
        {
            "not backdated: in a cycle, provisional, or less durable than before"
        } else {
            match previous.value(zalsa) {
                None if previous.holds_value() => {
                    "not backdated: the old value is in the spill store, not in memory"
                }
                None => "not backdated: the old memo holds no value",
                Some(old_value) if C::values_equal(old_value, value) => {
                    old_header.backdate(zalsa, zalsa_local, index, revisions);
                    "backdated: the value is equal"
                }
                Some(_) => "not backdated: the value is different",
            }
        };
        crate::tracing::diag!(DEBUG, target: "salsa::backdate",
            query = C::DEBUG_NAME,
            key = index.key_index().as_bits(),
            verdict,
            "a query that ran again is compared with its old value"
        );
    }
}

impl<Db: crate::Database> MemoHeader<Db> {
    fn can_backdate(&self, revisions: &crate::zalsa_local::Building<Db>) -> bool {
        // We've seen issues where queries weren't re-validated when backdating provisional values
        // in ty. This is more of a bandaid because we're close to a release and don't have the time to prove
        // right now whether backdating could be made safe for queries participating in queries.
        // TODO: Write a test that demonstrates that backdating queries participating in a cycle isn't safe
        // OR write many tests showing that it is (and fixing the case where it didn't correctly account for today).
        revisions.cycle_heads().is_empty()
            // Careful: if the value became less durable than it
            // used to be, that is a "breaking change" that our
            // consumers must be aware of. Becoming *more* durable
            // is not. See the test `durable_to_less_durable`.
            && revisions.durability() >= self.revisions.durability
    }

    fn backdate<T: crate::zalsa_local::Top<Db>>(
        &self,
        zalsa: &crate::zalsa::Zalsa<Db>,
        zalsa_local: crate::zalsa_local::Asking<'_, '_, Db, T>,
        index: DatabaseKeyIndex,
        revisions: &mut crate::zalsa_local::Building<Db>,
    ) {
        crate::tracing::debug!(
            "{index:?} value is equal, back-dating to {:?}",
            self.revisions.changed_at,
        );

        if self.revisions.changed_at > revisions.changed_at() {
            report_backdate_violation(
                zalsa,
                zalsa_local,
                index,
                self.revisions.changed_at,
                revisions.changed_at(),
            );
        }

        revisions.set_changed_at(self.revisions.changed_at);
    }
}

#[cold]
#[inline(never)]
fn report_backdate_violation<Db: crate::Database, T: crate::zalsa_local::Top<Db>>(
    zalsa: &crate::zalsa::Zalsa<Db>,
    zalsa_local: crate::zalsa_local::Asking<'_, '_, Db, T>,
    index: DatabaseKeyIndex,
    old_changed_at: crate::Revision,
    new_changed_at: crate::Revision,
) {
    if cfg!(debug_assertions) {
        let message = BackdateViolation {
            index,
            old_changed_at,
            new_changed_at,
            backtrace: None,
        };
        panic!("{message}");
    } else {
        let message = BackdateViolation {
            index,
            old_changed_at,
            new_changed_at,
            backtrace: Some(Backtrace::capture(zalsa, &zalsa_local)),
        };
        crate::tracing::warn!("{message}");
    }
}

struct BackdateViolation {
    index: DatabaseKeyIndex,
    old_changed_at: crate::Revision,
    new_changed_at: crate::Revision,
    backtrace: Option<Backtrace>,
}

impl fmt::Display for BackdateViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "query {:?} returned the same value, but the previous execution changed at {:?} and \
             the new execution changed at {:?}. This usually means the query re-executed because \
             an input changed, but then branched on untracked state (for example, a global \
             variable, a non-salsa field on the database, or filesystem state read outside salsa) \
             and no longer read that input. This is usually a bug in the query implementation. \
             Queries that branch on untracked state can also produce stale results. If the query \
             has no untracked reads, please open a Salsa issue.",
            self.index, self.old_changed_at, self.new_changed_at,
        )?;

        if let Some(backtrace) = &self.backtrace {
            write!(f, "\n{backtrace}")?;
        }

        Ok(())
    }
}
