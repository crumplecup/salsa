use crate::Database;
use crate::active_query::CompletedQuery;
use crate::function::memo::MemoHeader;
use crate::hash::FxIndexSet;
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryOriginRef, output_edges};
use crate::{DatabaseKeyIndex, Event, EventKind};

impl<Db: crate::Database> MemoHeader<Db> {
    /// Compute the old and new outputs and report each output that
    /// was generated before but is not generated now, and delete the tracked structs among them.
    pub(super) fn diff_outputs(
        &self,
        zalsa: &Zalsa<Db>,
        key: DatabaseKeyIndex,
        completed_query: &CompletedQuery<Db>,
    ) {
        let (QueryOriginRef::Derived(edges) | QueryOriginRef::DerivedUntracked(edges)) =
            self.origin(zalsa.reading())
        else {
            return;
        };

        // Note that tracked structs are not stored as direct query outputs, but they are still outputs
        // that need to be reported as stale.
        for (identity, id) in &completed_query.stale_tracked_structs {
            let output = DatabaseKeyIndex::new(identity.ingredient_index(), *id);
            report_stale_output(zalsa, key, output);
            output.delete_stale_struct(zalsa, key);
        }

        // Even collecting an empty `FxIndexSet` initializes the set on the stack.
        // Peek first to skip that work for queries with no previous direct outputs.
        let mut old_outputs = output_edges(edges).peekable();
        if old_outputs.peek().is_none() {
            return;
        }
        let mut stale_outputs = old_outputs.collect::<FxIndexSet<_>>();

        // Preserve any outputs that were recreated in the current revision.
        for new_output in completed_query.revisions.origin(zalsa.reading()).outputs() {
            stale_outputs.swap_remove(&new_output);
        }

        // Any outputs that were created in a previous revision but not the current one are stale.
        for output in stale_outputs {
            report_stale_output(zalsa, key, output);
        }
    }
}

fn report_stale_output<Db: Database>(
    zalsa: &Zalsa<Db>,
    key: DatabaseKeyIndex,
    output: DatabaseKeyIndex,
) {
    zalsa.event(|| {
        Event::new(EventKind::WillDiscardStaleOutput {
            execute_key: key,
            output_key: output,
        })
    });

    // A value that was specified is left, stale, and is dirty if it is read: there is nothing to remove. (A tracked struct is
    // deleted by the caller that has one.)
}
