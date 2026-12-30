#[cfg(test)]
use std::sync::{Arc, Mutex};

// ANCHOR: db_struct
/// The events of the database in tests: they are printed, and the executions are logged when logging is on.
#[cfg(test)]
#[derive(Default)]
pub struct Events(Arc<Mutex<Option<Vec<String>>>>);

#[cfg(test)]
impl<Db> salsa::EventSink<Db> for Events {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: salsa::Database,
    {
        eprintln!("Event: {event:?}");
        // Log interesting events, if logging is enabled
        if let Some(logs) = &mut *self.0.lock().unwrap() {
            // only log interesting events
            if let salsa::EventKind::WillExecute { .. } = event.kind {
                logs.push(format!("Event: {event:?}"));
            }
        }
    }
}

#[cfg(not(test))]
type Events = salsa::NoEvents;

#[salsa::db(jars(crate::ir::SourceProgram, crate::ir::VariableId<'static>, crate::ir::FunctionId<'static>, crate::ir::Program<'static>, crate::ir::Function<'static>, crate::ir::Span<'static>, crate::ir::Diagnostic, crate::compile::compile, crate::parser::parse_statements, crate::type_check::type_check_program, crate::type_check::type_check_function, crate::type_check::find_function), events(Events))]
#[derive(Clone)]
pub struct CalcDatabaseImpl {
    storage: salsa::Storage<Self>,

    // The logs are only used for testing and demonstrating reuse:
    #[cfg(test)]
    logs: Arc<Mutex<Option<Vec<String>>>>,
}

// ANCHOR_END: db_struct

impl CalcDatabaseImpl {
    /// A new database, and the token that opens sessions on it.
    #[cfg(not(test))]
    pub fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }

    /// A new database, and the token that opens sessions on it.
    #[cfg(test)]
    pub fn open() -> (Self, salsa::Outside<Self>) {
        let logs = <Arc<Mutex<Option<Vec<String>>>>>::default();
        let (storage, outside) = salsa::Storage::open_with(Events(logs.clone()));
        (Self { storage, logs }, outside)
    }

    /// Enable logging of each salsa event.
    #[cfg(test)]
    pub fn enable_logging(&self) {
        let mut logs = self.logs.lock().unwrap();
        if logs.is_none() {
            *logs = Some(vec![]);
        }
    }

    #[cfg(test)]
    #[allow(unused)]
    pub fn take_logs(&self) -> Vec<String> {
        let mut logs = self.logs.lock().unwrap();
        if let Some(logs) = &mut *logs {
            std::mem::take(logs)
        } else {
            vec![]
        }
    }
}

// ANCHOR: db_impl
impl salsa::Database for CalcDatabaseImpl {}
// ANCHOR_END: db_impl
