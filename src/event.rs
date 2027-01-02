use crate::Revision;
use crate::key::DatabaseKeyIndex;
use crate::sync::thread::ThreadId;

/// The `Event` struct identifies various notable things that can
/// occur during salsa execution. Instances of this struct are given
/// to `salsa_event`.
#[derive(Debug)]
pub struct Event {
    /// The id of the thread that triggered the event.
    pub thread_id: ThreadId,

    /// What sort of event was it.
    pub kind: EventKind,
}

impl Event {
    pub fn new(kind: EventKind) -> Self {
        Self {
            thread_id: crate::sync::thread::current().id(),
            kind,
        }
    }
}

/// An enum identifying the various kinds of events that can occur.
#[derive(Debug)]
pub enum EventKind {
    /// Occurs when we found that all inputs to a memoized value are
    /// up-to-date and hence the value can be re-used without
    /// executing the closure.
    ///
    /// Executes before the "re-used" value is returned.
    DidValidateMemoizedValue {
        /// The database-key for the affected value. Implements `Debug`.
        database_key: DatabaseKeyIndex,
    },

    /// Indicates that another task (with number `other_task`) is processing the
    /// given query (`database_key`), so we will block until they
    /// finish.
    ///
    /// Executes after we have registered with the other thread but
    /// before they have answered us.
    WillBlockOn {
        /// The number of the task we will block on: the one a session was given for as long as it runs.
        other_task: u32,

        /// The database-key for the affected value. Implements `Debug`.
        database_key: DatabaseKeyIndex,
    },

    /// Indicates that the function for this query will be executed.
    /// This is either because it has never executed before or because
    /// its inputs may be out of date.
    WillExecute {
        /// The database-key for the affected value. Implements `Debug`.
        database_key: DatabaseKeyIndex,
    },

    /// Salsa starts a new fixpoint iteration for the cycle with `database_key` as its
    /// outermost cycle.
    WillIterateCycle {
        /// The database-key for the cycle head. Implements `Debug`.
        database_key: DatabaseKeyIndex,
        iteration: u8,
    },

    /// Salsa completed a fixpoint iteration for the cycle with `database_key` as its
    /// outermost cycle.
    DidFinalizeCycle {
        database_key: DatabaseKeyIndex,
        iteration: u8,
    },

    /// Indicates that `unwind_if_cancelled` was called and salsa will check if
    /// the current revision has been cancelled.
    WillCheckCancellation,

    /// Indicates that one [`StorageHandle`](`crate::StorageHandle`) has set the cancellation flag.
    /// When other active handles execute salsa methods, they will observe this flag
    /// and panic with a sentinel value of type [`Cancelled`](`crate::Cancelled`).
    DidSetCancellationFlag,

    /// Discovered that a query used to output a given output but no longer does.
    WillDiscardStaleOutput {
        /// Key for the query that is executing and which no longer outputs the given value.
        execute_key: DatabaseKeyIndex,

        /// Key for the query that is no longer output
        output_key: DatabaseKeyIndex,
    },

    /// Tracked structs or memoized data were discarded (freed).
    DidDiscard {
        /// Value being discarded.
        key: DatabaseKeyIndex,
    },

    /// Discarded accumulated data from a given fn
    DidDiscardAccumulated {
        /// The key of the fn that accumulated results
        executor_key: DatabaseKeyIndex,

        /// Accumulator that was accumulated into
        accumulator: DatabaseKeyIndex,
    },

    /// Indicates that a value was newly interned.
    DidInternValue {
        // The key of the interned value.
        key: DatabaseKeyIndex,

        // The revision the value was interned in.
        revision: Revision,
    },

    /// Indicates that a value was interned by reusing an existing slot.
    DidReuseInternedValue {
        // The key of the interned value.
        key: DatabaseKeyIndex,

        // The revision the value was interned in.
        revision: Revision,
    },

    /// Indicates that a previously interned value was read in a new revision.
    DidValidateInternedValue {
        // The key of the interned value.
        key: DatabaseKeyIndex,

        // The revision the value was interned in.
        revision: Revision,
    },
}

impl EventKind {
    /// The kind of event for printing with the names the database knows its ingredients by: a key reads `query(Id(0))` instead of an index.
    pub fn debug<'a, Db: crate::Database>(
        &'a self,
        zalsa: &'a crate::zalsa::Zalsa<Db>,
    ) -> EventKindDebug<'a, Db> {
        EventKindDebug { kind: self, zalsa }
    }
}

/// An [`EventKind`] printed with the names of the database ([`EventKind::debug`]).
pub struct EventKindDebug<'a, Db: crate::Database> {
    kind: &'a EventKind,
    zalsa: &'a crate::zalsa::Zalsa<Db>,
}

/// A key printed as the name of its ingredient and the id.
pub(crate) struct Named<'a, Db: crate::Database>(
    pub(crate) &'a crate::zalsa::Zalsa<Db>,
    pub(crate) DatabaseKeyIndex,
);

impl<Db: crate::Database> std::fmt::Debug for Named<'_, Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = self
            .0
            .ingredient_at(self.1.ingredient_index().erase())
            .debug_name();
        write!(f, "{name}({:?})", self.1.key_index())
    }
}

impl<Db: crate::Database> std::fmt::Debug for EventKindDebug<'_, Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let zalsa = self.zalsa;
        let key = |key: &DatabaseKeyIndex| Named(zalsa, *key);
        match self.kind {
            EventKind::DidValidateMemoizedValue { database_key } => f
                .debug_struct("DidValidateMemoizedValue")
                .field("database_key", &key(database_key))
                .finish(),
            EventKind::WillBlockOn {
                other_task,
                database_key,
            } => f
                .debug_struct("WillBlockOn")
                .field("other_task", other_task)
                .field("database_key", &key(database_key))
                .finish(),
            EventKind::WillExecute { database_key } => f
                .debug_struct("WillExecute")
                .field("database_key", &key(database_key))
                .finish(),
            EventKind::WillIterateCycle {
                database_key,
                iteration,
            } => f
                .debug_struct("WillIterateCycle")
                .field("database_key", &key(database_key))
                .field("iteration", iteration)
                .finish(),
            EventKind::DidFinalizeCycle {
                database_key,
                iteration,
            } => f
                .debug_struct("DidFinalizeCycle")
                .field("database_key", &key(database_key))
                .field("iteration", iteration)
                .finish(),
            EventKind::WillCheckCancellation => f.write_str("WillCheckCancellation"),
            EventKind::DidSetCancellationFlag => f.write_str("DidSetCancellationFlag"),
            EventKind::WillDiscardStaleOutput {
                execute_key,
                output_key,
            } => f
                .debug_struct("WillDiscardStaleOutput")
                .field("execute_key", &key(execute_key))
                .field("output_key", &key(output_key))
                .finish(),
            EventKind::DidDiscard { key: discarded } => f
                .debug_struct("DidDiscard")
                .field("key", &key(discarded))
                .finish(),
            EventKind::DidDiscardAccumulated {
                executor_key,
                accumulator,
            } => f
                .debug_struct("DidDiscardAccumulated")
                .field("executor_key", &key(executor_key))
                .field("accumulator", &key(accumulator))
                .finish(),
            EventKind::DidInternValue {
                key: interned,
                revision,
            } => f
                .debug_struct("DidInternValue")
                .field("key", &key(interned))
                .field("revision", revision)
                .finish(),
            EventKind::DidReuseInternedValue {
                key: interned,
                revision,
            } => f
                .debug_struct("DidReuseInternedValue")
                .field("key", &key(interned))
                .field("revision", revision)
                .finish(),
            EventKind::DidValidateInternedValue {
                key: interned,
                revision,
            } => f
                .debug_struct("DidValidateInternedValue")
                .field("key", &key(interned))
                .field("revision", revision)
                .finish(),
        }
    }
}

/// What a database does with the events of its storage: the type is named on the database (`#[salsa::db(.., events(Sink))]`), a handle
/// is made with a value of it, and the storage calls it. A database that names none has [`NoEvents`], which is never called, so the code
/// that says what happened is not run.
pub trait EventSink<Db>: Send + Sync + 'static {
    /// Whether the sink is called. A sink that is not is never asked, and the events that would be made for it are not.
    const ENABLED: bool = true;

    /// Takes an event of `zalsa`, the state of the storage that made it.
    fn event(&self, zalsa: &crate::zalsa::Zalsa<Db>, event: Event)
    where
        Db: crate::Database;
}

/// The sink of a database that takes no events.
#[derive(Default, Clone, Copy, Debug)]
pub struct NoEvents;

impl<Db> EventSink<Db> for NoEvents {
    const ENABLED: bool = false;

    fn event(&self, _zalsa: &crate::zalsa::Zalsa<Db>, _event: Event)
    where
        Db: crate::Database,
    {
    }
}

/// The sink of [`DatabaseImpl`](crate::DatabaseImpl): the events are traced at `DEBUG` when the `detailed-trace` feature is on.
#[derive(Default, Clone, Copy, Debug)]
pub struct TraceEvents;

impl<Db> EventSink<Db> for TraceEvents {
    const ENABLED: bool = cfg!(feature = "detailed-trace");

    fn event(&self, zalsa: &crate::zalsa::Zalsa<Db>, event: Event)
    where
        Db: crate::Database,
    {
        if cfg!(feature = "detailed-trace") && tracing::enabled!(tracing::Level::DEBUG) {
            crate::tracing::debug!("salsa_event({:?})", event.kind.debug(zalsa));
        }
    }
}
