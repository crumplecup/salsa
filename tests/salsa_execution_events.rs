#![cfg(feature = "persistence")]

//! A query that runs says how long it took on its own, which query asked for it, and how many queries it
//! started that ran. These are what a report of where the time of a program went is made of.

use salsa::Setter;

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<inner> + salsa::Has<outer> {}

#[salsa::db(jars(Cell, inner, outer))]
#[derive(Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked]
fn inner<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query) + 1)
}

#[salsa::tracked]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*inner::in_query(query, cell)? + 1)
}

/// A new cell, as the database holds it.
fn new_cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Said {
    ingredient: String,
    asked_by: String,
    children_run: u64,
    edges: u64,
    again: u64,
    nanos: u64,
    children_nanos: u64,
}

impl tracing::field::Visit for Said {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "ingredient" => self.ingredient = format!("{value:?}").trim_matches('"').into(),
            "asked_by" => self.asked_by = format!("{value:?}").trim_matches('"').into(),
            _ => {}
        }
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        match field.name() {
            "ingredient" => self.ingredient = value.into(),
            "asked_by" => self.asked_by = value.into(),
            _ => {}
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        match field.name() {
            "children_run" => self.children_run = value,
            "edges" => self.edges = value,
            "again" => self.again = value,
            "nanos" => self.nanos = value,
            "children_nanos" => self.children_nanos = value,
            _ => {}
        }
    }
}

#[derive(Clone, Default)]
struct Executions(std::sync::Arc<std::sync::Mutex<Vec<Said>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Executions {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != "salsa::execution" {
            return;
        }
        let mut said = Said::default();
        event.record(&mut said);
        self.0.lock().unwrap().push(said);
    }
}

fn said_by_running(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    cell: salsa::Detached<Cell, TestDb>,
) -> Vec<Said> {
    use tracing_subscriber::layer::SubscriberExt;
    let executions = Executions::default();
    let subscriber = tracing_subscriber::registry().with(executions.clone());
    tracing::subscriber::with_default(subscriber, || {
        outside
            .session(db, |session| {
                outer::in_session(session, session.attach(cell).unwrap()).unwrap();
            })
            .unwrap();
    });
    executions.0.lock().unwrap().clone()
}

#[test]
fn a_query_says_who_asked_for_it_and_what_it_started() {
    let (mut db, mut outside) = TestDb::open();
    let cell = new_cell(&mut outside, &db, 1);

    let said = said_by_running(&mut outside, &db, cell);
    // The one that was started says it first, as it is the first to end.
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(
        (said[0].ingredient.as_str(), said[0].asked_by.as_str()),
        ("inner", "outer")
    );
    assert_eq!(said[0].children_run, 0, "{said:?}");
    assert_eq!(
        (said[1].ingredient.as_str(), said[1].asked_by.as_str()),
        ("outer", "none")
    );
    assert_eq!(said[1].children_run, 1, "{said:?}");
    assert_eq!(said[1].edges, 1, "{said:?}");
    assert_eq!(said[1].again, 0);
    // What `outer` took on its own is what it ran less what `inner` took, which is in `children_nanos`.
    assert!(said[1].children_nanos > 0, "{said:?}");

    // Nothing ran again: nothing is said.
    assert!(said_by_running(&mut outside, &db, cell).is_empty());

    // The input changes, and both run again. Verifying `outer` runs `inner` first, on its own, so neither
    // started the other this time, and both say that they ran again.
    Cell::set_value(&mut outside, cell, &mut db).unwrap().to(2);
    let said = said_by_running(&mut outside, &db, cell);
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(
        (said[0].ingredient.as_str(), said[0].asked_by.as_str()),
        ("inner", "none")
    );
    assert_eq!(
        (said[1].ingredient.as_str(), said[1].asked_by.as_str()),
        ("outer", "none")
    );
    assert_eq!((said[0].again, said[1].again), (1, 1), "{said:?}");
    assert_eq!(
        (said[0].children_run, said[1].children_run),
        (0, 0),
        "{said:?}"
    );
}

#[test]
fn the_totals_of_a_thread_are_its_own_after_each_query() {
    let (db, mut outside) = TestDb::open();
    // Two separate asks that each run a query add nothing to each other.
    let first = {
        let __hoisted = new_cell(&mut outside, &db, 10);
        said_by_running(&mut outside, &db, __hoisted)
    };
    let second = {
        let __hoisted = new_cell(&mut outside, &db, 20);
        said_by_running(&mut outside, &db, __hoisted)
    };
    assert_eq!(first.len(), 2);
    assert_eq!(second.len(), 2);
    assert_eq!(first[1].children_run, second[1].children_run);
}
