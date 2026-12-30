//! Utility for tests that lets us log when notable events happen.

#![allow(dead_code, unused_imports, unused_macros)]

use std::sync::{Arc, Mutex};

use salsa::{Database, Storage};

/// Logging userdata: provides [`LogDatabase`][] trait.
///
/// If you wish to use it along with other userdata,
/// you can also embed it in another struct and implement [`HasLogger`][] for that struct.
#[derive(Clone, Default)]
pub struct Logger {
    logs: Arc<Mutex<Vec<String>>>,
}

impl Logger {
    pub fn push_log(&self, string: String) {
        self.logs.lock().unwrap().push(string);
    }
}

/// The sink of a database that logs every salsa event.
pub struct LogEvents(pub Logger);

impl<Db> salsa::EventSink<Db> for LogEvents {
    fn event(&self, zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        self.0.push_log(format!("{:?}", event.kind.debug(zalsa)));
    }
}

/// The sink of a database that logs the discards of stale outputs.
pub struct LogDiscards(pub Logger);

impl<Db> salsa::EventSink<Db> for LogDiscards {
    fn event(&self, zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        if let salsa::EventKind::WillDiscardStaleOutput { .. }
        | salsa::EventKind::DidDiscard { .. } = event.kind
        {
            self.0
                .push_log(format!("salsa_event({:?})", event.kind.debug(zalsa)));
        }
    }
}

/// The sink of a database that logs executions and validations.
pub struct LogExecutions(pub Logger);

impl<Db> salsa::EventSink<Db> for LogExecutions {
    fn event(&self, zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: Database,
    {
        if let salsa::EventKind::WillExecute { .. }
        | salsa::EventKind::WillIterateCycle { .. }
        | salsa::EventKind::DidFinalizeCycle { .. }
        | salsa::EventKind::DidValidateInternedValue { .. }
        | salsa::EventKind::DidValidateMemoizedValue { .. } = event.kind
        {
            self.0
                .push_log(format!("salsa_event({:?})", event.kind.debug(zalsa)));
        }
    }
}

/// Trait implemented by databases that lets them log events.
pub trait HasLogger {
    /// Return a reference to the logger from the database.
    fn logger(&self) -> &Logger;
}

pub trait LogDatabase: HasLogger + Database {
    /// Log an event from inside a tracked function.
    fn push_log(&self, string: String) {
        self.logger().logs.lock().unwrap().push(string);
    }

    fn clear_logs(&self) {
        std::mem::take(&mut *self.logger().logs.lock().unwrap());
    }

    /// Asserts what the (formatted) logs should look like,
    /// clearing the logged events. This takes `&mut self` because
    /// it is meant to be run from outside any tracked functions.
    #[track_caller]
    fn assert_logs(&self, expected: expect_test::Expect) {
        let logs = std::mem::take(&mut *self.logger().logs.lock().unwrap());
        expected.assert_eq(&format!("{logs:#?}"));
    }

    /// Asserts the length of the logs,
    /// clearing the logged events. This takes `&mut self` because
    /// it is meant to be run from outside any tracked functions.
    #[track_caller]
    fn assert_logs_len(&self, expected: usize) {
        let logs = std::mem::take(&mut *self.logger().logs.lock().unwrap());
        assert_eq!(logs.len(), expected, "Actual logs: {logs:#?}");
    }
}

impl<Db: HasLogger + Database> LogDatabase for Db {}

/// The databases that this module provides are each a macro that is given the jars of the test: a test names what it uses, so each is made in
/// the test that uses it.
macro_rules! logger_database {
    (jars($($jars:tt)*)) => {
    /// Database that provides logging but does not log salsa event.
    #[salsa::db(jars($($jars)*))]
    #[derive(Clone)]
    pub(crate) struct LoggerDatabase {
        storage: salsa::Storage<Self>,
        logger: $crate::common::Logger,
    }

    impl LoggerDatabase {
        pub(crate) fn open() -> (Self, salsa::Outside<Self>) {
            let logger = $crate::common::Logger::default();
            let (storage, outside) = salsa::Storage::open();
            (Self { storage, logger }, outside)
        }
    }

    impl Default for LoggerDatabase {
        fn default() -> Self {
            Self::open().0
        }
    }

    impl $crate::common::HasLogger for LoggerDatabase {
        fn logger(&self) -> &$crate::common::Logger {
            &self.logger
        }
    }

    impl salsa::Database for LoggerDatabase {}
    };
}
pub(crate) use logger_database;

macro_rules! event_logger_database {
    (jars($($jars:tt)*)) => {
    /// Database that provides logging and logs salsa events.
    #[salsa::db(jars($($jars)*), events($crate::common::LogEvents))]
    #[derive(Clone)]
    pub(crate) struct EventLoggerDatabase {
        storage: salsa::Storage<Self>,
        logger: $crate::common::Logger,
    }

    impl EventLoggerDatabase {
        pub(crate) fn open() -> (Self, salsa::Outside<Self>) {
            let logger = $crate::common::Logger::default();
            let (storage, outside) = salsa::Storage::open_with($crate::common::LogEvents(logger.clone()));
            (Self { storage, logger }, outside)
        }
    }

    impl Default for EventLoggerDatabase {
        fn default() -> Self {
            Self::open().0
        }
    }

    impl salsa::Database for EventLoggerDatabase {}

    impl $crate::common::HasLogger for EventLoggerDatabase {
        fn logger(&self) -> &$crate::common::Logger {
            &self.logger
        }
    }
    };
}
pub(crate) use event_logger_database;

macro_rules! discard_logger_database {
    (jars($($jars:tt)*)) => {
    #[salsa::db(jars($($jars)*), events($crate::common::LogDiscards))]
    #[derive(Clone)]
    pub(crate) struct DiscardLoggerDatabase {
        storage: salsa::Storage<Self>,
        logger: $crate::common::Logger,
    }

    impl DiscardLoggerDatabase {
        pub(crate) fn open() -> (Self, salsa::Outside<Self>) {
            let logger = $crate::common::Logger::default();
            let (storage, outside) = salsa::Storage::open_with($crate::common::LogDiscards(logger.clone()));
            (Self { storage, logger }, outside)
        }
    }

    impl Default for DiscardLoggerDatabase {
        fn default() -> Self {
            Self::open().0
        }
    }

    impl salsa::Database for DiscardLoggerDatabase {}

    impl $crate::common::HasLogger for DiscardLoggerDatabase {
        fn logger(&self) -> &$crate::common::Logger {
            &self.logger
        }
    }
    };
}
pub(crate) use discard_logger_database;

macro_rules! execute_validate_logger_database {
    (jars($($jars:tt)*)) => {
    #[salsa::db(jars($($jars)*), events($crate::common::LogExecutions))]
    #[derive(Clone)]
    pub(crate) struct ExecuteValidateLoggerDatabase {
        storage: salsa::Storage<Self>,
        logger: $crate::common::Logger,
    }

    impl ExecuteValidateLoggerDatabase {
        pub(crate) fn open() -> (Self, salsa::Outside<Self>) {
            let logger = $crate::common::Logger::default();
            let (storage, outside) = salsa::Storage::open_with($crate::common::LogExecutions(logger.clone()));
            (Self { storage, logger }, outside)
        }
    }

    impl Default for ExecuteValidateLoggerDatabase {
        fn default() -> Self {
            Self::open().0
        }
    }

    impl salsa::Database for ExecuteValidateLoggerDatabase {}

    impl $crate::common::HasLogger for ExecuteValidateLoggerDatabase {
        fn logger(&self) -> &$crate::common::Logger {
            &self.logger
        }
    }
    };
}
pub(crate) use execute_validate_logger_database;

/// Trait implemented by databases that lets them provide a fixed u32 value.
pub trait HasValue {
    fn get_value(&self) -> u32;
}

pub trait ValueDatabase: HasValue + Database {}

impl<Db: HasValue + Database> ValueDatabase for Db {}

macro_rules! value_database {
    (jars($($jars:tt)*)) => {
    #[salsa::db(jars($($jars)*))]
    #[derive(Clone)]
    pub(crate) struct DatabaseWithValue {
        storage: salsa::Storage<Self>,
        value: u32,
    }

    impl $crate::common::HasValue for DatabaseWithValue {
        fn get_value(&self) -> u32 {
            self.value
        }
    }

    impl salsa::Database for DatabaseWithValue {}

    impl DatabaseWithValue {
        pub(crate) fn open(value: u32) -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage, value }, outside)
        }

        pub fn new(value: u32) -> Self {
            Self::open(value).0
        }
    }

    impl Default for DatabaseWithValue {
        fn default() -> Self {
            Self::new(0)
        }
    }

    };
}
pub(crate) use value_database;

/// The spill store of the databases of a test binary that are given a store at run time: every database names `spill(common::GlobalSpill)`
/// and all of them read the one that [`set_spill_store`] last set, which is how these tests are written (they run one at a time).
#[derive(Clone, Copy, Default, Debug)]
pub struct GlobalSpill;

static GLOBAL_SPILL: std::sync::RwLock<Option<Arc<dyn salsa::SpillStore>>> =
    std::sync::RwLock::new(None);

/// Use `store` for the values spilled from now on (and read back) by the databases that name [`GlobalSpill`], or none.
pub fn set_spill_store(store: Option<Arc<dyn salsa::SpillStore>>) {
    *GLOBAL_SPILL.write().unwrap_or_else(|p| p.into_inner()) = store;
}

fn current_spill() -> Option<Arc<dyn salsa::SpillStore>> {
    GLOBAL_SPILL
        .read()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
}

fn unset() -> Box<dyn std::error::Error + Send + Sync> {
    "the spill store was unset".into()
}

impl salsa::SpillStore for GlobalSpill {
    fn available(&self) -> bool {
        current_spill().is_some()
    }

    fn put(&self, key: salsa::SpillKey, bytes: &[u8]) {
        if let Some(store) = current_spill() {
            store.put(key, bytes);
        }
    }

    fn try_put(
        &self,
        key: salsa::SpillKey,
        bytes: &[u8],
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        current_spill().ok_or_else(unset)?.try_put(key, bytes)
    }

    fn get(&self, key: salsa::SpillKey) -> Option<Vec<u8>> {
        current_spill()?.get(key)
    }

    fn try_get(
        &self,
        key: salsa::SpillKey,
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        current_spill().ok_or_else(unset)?.try_get(key)
    }

    fn flush(&self) {
        if let Some(store) = current_spill() {
            store.flush();
        }
    }

    fn try_flush(&self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        current_spill().ok_or_else(unset)?.try_flush()
    }
}
