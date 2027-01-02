//! Test tracked struct output from a query in a cycle.
mod common;
use common::{HasLogger, LogDatabase, Logger};
use expect_test::expect;
use salsa::{Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Database>
    + Db
    + salsa::Has<Output<'static>>
    + salsa::Has<InputValue>
    + salsa::Has<StableInput>
    + salsa::Has<read_value>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
{
}

impl Needs for Database {}

#[salsa::tracked]
struct Output<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::input]
struct InputValue {
    #[returns(copy)]
    value: u32,
}

#[salsa::input(singleton)]
struct StableInput {
    #[returns(copy)]
    value: (),
}

#[salsa::tracked(returns(copy))]
fn read_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    output: salsa::Branded<'db, 'b, Output<'db>>,
) -> Result<u32, salsa::Stopped> {
    StableInput::value_in(StableInput::get_in(query).unwrap(), query);
    Ok(Output::value_in(query.slotted(output), query))
}

#[salsa::tracked(returns(copy))]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, InputValue>,
) -> Result<u32, salsa::Stopped> {
    let val = *query_b::in_query(query, input)?;
    let output = Output::new_in(query, val);
    let read = *read_value::in_query(query, output.key())?;
    assert_eq!(read, val);
    query_d::in_query(query)?;
    Ok(if val > 2 {
        val
    } else {
        val + InputValue::value_in(query.slotted(input), query)
    })
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, InputValue>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query_a::in_query(query, input)?)
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
    _input: InputValue,
) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, InputValue>,
) -> Result<u32, salsa::Stopped> {
    Ok(InputValue::value_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy))]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    StableInput::value_in(StableInput::get_in(query).unwrap(), query);
    Ok(query
        .db()
        .get_input()
        .map(|input| {
            InputValue::value_in(
                {
                    let made = query.attach(input).unwrap();
                    query.slotted(made)
                },
                query,
            )
        })
        .unwrap_or(0))
}

trait HasOptionInput {
    fn get_input(&self) -> Option<salsa::Detached<InputValue, Database>>;
    fn set_input(&mut self, input: salsa::Detached<InputValue, Database>);
}

trait Db: HasOptionInput + salsa::Database {}

#[salsa::db(jars(Output<'static>, InputValue, StableInput, read_value, query_a, query_b, query_c, query_d), events(Logs))]
#[derive(Clone)]
struct Database {
    storage: salsa::Storage<Self>,
    logger: Logger,
    input: Option<salsa::Detached<InputValue, Database>>,
}

impl HasLogger for Database {
    fn logger(&self) -> &Logger {
        &self.logger
    }
}

/// Logs every event but the check for cancellation.
struct Logs(Logger);

impl<Db> salsa::EventSink<Db> for Logs {
    fn event(&self, zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: salsa::Database,
    {
        if !matches!(event.kind, salsa::EventKind::WillCheckCancellation) {
            self.0
                .push_log(format!("salsa_event({:?})", event.kind.debug(zalsa)));
        }
    }
}

impl Database {
    fn open() -> (Self, salsa::Outside<Self>) {
        let logger = Logger::default();
        let (storage, outside) = Storage::open_with(Logs(logger.clone()));
        (
            Self {
                storage,
                logger,
                input: Default::default(),
            },
            outside,
        )
    }
}

impl HasOptionInput for Database {
    fn get_input(&self) -> Option<salsa::Detached<InputValue, Database>> {
        self.input
    }

    fn set_input(&mut self, input: salsa::Detached<InputValue, Database>) {
        self.input.replace(input);
    }
}

impl salsa::Database for Database {}

impl Db for Database {}

fn stable_input(outside: &mut salsa::Outside<Database>, db: &Database) {
    outside
        .session(db, |session| {
            StableInput::builder(())
                .durability(salsa::Durability::HIGH)
                .new_in(session)
                .unwrap();
        })
        .unwrap();
}

fn new_input(
    outside: &mut salsa::Outside<Database>,
    db: &Database,
    value: u32,
) -> salsa::Detached<InputValue, Database> {
    outside
        .session(db, |session| {
            let made = InputValue::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

fn run_b(
    outside: &mut salsa::Outside<Database>,
    db: &Database,
    input: salsa::Detached<InputValue, Database>,
) -> u32 {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(input).unwrap();
                query_b::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

fn run_c(
    outside: &mut salsa::Outside<Database>,
    db: &Database,
    input: salsa::Detached<InputValue, Database>,
) -> u32 {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(input).unwrap();
                query_c::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

#[test_log::test]
fn single_revision() {
    let (db, mut outside) = Database::open();
    stable_input(&mut outside, &db);
    let input = new_input(&mut outside, &db, 1);

    assert_eq!(run_b(&mut outside, &db, input), 3);
}

#[test_log::test]
fn revalidate_no_changes() {
    let (mut db, mut outside) = Database::open();
    stable_input(&mut outside, &db);

    let ab_input = new_input(&mut outside, &db, 1);
    let c_input = new_input(&mut outside, &db, 10);
    assert_eq!(run_c(&mut outside, &db, c_input), 10);
    assert_eq!(run_b(&mut outside, &db, ab_input), 3);

    db.assert_logs_len(16);

    // trigger a new revision, but one that doesn't touch the query_a/query_b cycle
    InputValue::set_value(&mut outside, c_input, &mut db)
        .unwrap()
        .to(20);

    assert_eq!(run_b(&mut outside, &db, ab_input), 3);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidSetCancellationFlag)",
            "salsa_event(DidValidateMemoizedValue { database_key: read_value(Id(100)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_d(Id(180)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: read_value(Id(101)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: read_value(Id(102)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: read_value(Id(103)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: query_b(Id(80)) })",
        ]"#]]);
}

#[test_log::test]
fn revalidate_with_change_after_output_read() {
    let (mut db, mut outside) = Database::open();
    stable_input(&mut outside, &db);

    let ab_input = new_input(&mut outside, &db, 1);
    let d_input = new_input(&mut outside, &db, 10);
    db.set_input(d_input);

    assert_eq!(run_b(&mut outside, &db, ab_input), 3);

    db.assert_logs_len(15);

    // trigger a new revision that changes the output of query_d
    InputValue::set_value(&mut outside, d_input, &mut db)
        .unwrap()
        .to(20);

    assert_eq!(run_b(&mut outside, &db, ab_input), 3);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidSetCancellationFlag)",
            "salsa_event(DidValidateMemoizedValue { database_key: read_value(Id(100)) })",
            "salsa_event(WillExecute { database_key: query_d(Id(180)) })",
            "salsa_event(WillExecute { database_key: query_b(Id(80)) })",
            "salsa_event(WillExecute { database_key: query_a(Id(80)) })",
            "salsa_event(DidValidateInternedValue { key: query_d::interned_arguments(Id(180)), revision: R2 })",
            "salsa_event(WillDiscardStaleOutput { execute_key: query_a(Id(80)), output_key: Output(Id(101)) })",
            "salsa_event(DidDiscard { key: Output(Id(101)) })",
            "salsa_event(DidDiscard { key: read_value(Id(101)) })",
            "salsa_event(WillDiscardStaleOutput { execute_key: query_a(Id(80)), output_key: Output(Id(102)) })",
            "salsa_event(DidDiscard { key: Output(Id(102)) })",
            "salsa_event(DidDiscard { key: read_value(Id(102)) })",
            "salsa_event(WillDiscardStaleOutput { execute_key: query_a(Id(80)), output_key: Output(Id(103)) })",
            "salsa_event(DidDiscard { key: Output(Id(103)) })",
            "salsa_event(DidDiscard { key: read_value(Id(103)) })",
            "salsa_event(WillIterateCycle { database_key: query_b(Id(80)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: query_a(Id(80)) })",
            "salsa_event(WillExecute { database_key: read_value(Id(101g1)) })",
            "salsa_event(WillIterateCycle { database_key: query_b(Id(80)), iteration: 2 })",
            "salsa_event(WillExecute { database_key: query_a(Id(80)) })",
            "salsa_event(WillExecute { database_key: read_value(Id(102g1)) })",
            "salsa_event(WillIterateCycle { database_key: query_b(Id(80)), iteration: 3 })",
            "salsa_event(WillExecute { database_key: query_a(Id(80)) })",
            "salsa_event(WillExecute { database_key: read_value(Id(103g1)) })",
            "salsa_event(DidFinalizeCycle { database_key: query_b(Id(80)), iteration: 3 })",
        ]"#]]);
}
