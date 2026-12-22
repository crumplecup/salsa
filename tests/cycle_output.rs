//! Test tracked struct output from a query in a cycle.
mod common;
use common::{HasLogger, LogDatabase, Logger};
use expect_test::expect;
use salsa::{Setter, Storage};

trait Needs:
    salsa::Database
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
fn read_value<'db>(db: &'db impl Needs, output: Output<'db>) -> u32 {
    StableInput::get(db).value(db);
    output.value(db)
}

#[salsa::tracked(returns(copy))]
fn query_a(db: &impl Needs, input: InputValue) -> u32 {
    let val = query_b(db, input);
    let output = Output::new(db, val);
    let read = read_value(db, output);
    assert_eq!(read, val);
    query_d(db);
    if val > 2 { val } else { val + input.value(db) }
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_b(db: &impl Needs, input: InputValue) -> u32 {
    query_a(db, input)
}

fn cycle_initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&u32>,
    _input: InputValue,
) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn query_c(db: &impl Needs, input: InputValue) -> u32 {
    input.value(db)
}

#[salsa::tracked(returns(copy))]
fn query_d(db: &impl Needs) -> u32 {
    StableInput::get(db).value(db);
    db.get_input().map(|input| input.value(db)).unwrap_or(0)
}

trait HasOptionInput {
    fn get_input(&self) -> Option<InputValue>;
    fn set_input(&mut self, input: InputValue);
}

trait Db: HasOptionInput + salsa::Database {}

#[salsa::db(jars(Output<'static>, InputValue, StableInput, read_value, query_a, query_b, query_c, query_d))]
#[derive(Clone)]
struct Database {
    storage: salsa::Storage<Self>,
    logger: Logger,
    input: Option<InputValue>,
}

impl HasLogger for Database {
    fn logger(&self) -> &Logger {
        &self.logger
    }
}

impl Default for Database {
    fn default() -> Self {
        let logger = Logger::default();
        Self {
            storage: Storage::new(Some(Box::new({
                let logger = logger.clone();
                move |_zalsa, event| match event.kind {
                    salsa::EventKind::WillExecute { .. }
                    | salsa::EventKind::DidValidateMemoizedValue { .. } => {
                        logger.push_log(format!("salsa_event({:?})", event.kind));
                    }
                    salsa::EventKind::WillCheckCancellation => {}
                    _ => {
                        logger.push_log(format!("salsa_event({:?})", event.kind));
                    }
                }
            }))),
            logger,
            input: Default::default(),
        }
    }
}

impl HasOptionInput for Database {
    fn get_input(&self) -> Option<InputValue> {
        self.input
    }

    fn set_input(&mut self, input: InputValue) {
        self.input.replace(input);
    }
}

impl salsa::Database for Database {}

impl Db for Database {}

#[test_log::test]
fn single_revision() {
    let db = Database::default();
    let _ = StableInput::builder(())
        .durability(salsa::Durability::HIGH)
        .new(&db);
    let input = InputValue::new(&db, 1);

    assert_eq!(query_b(&db, input), 3);
}

#[test_log::test]
fn revalidate_no_changes() {
    let mut db = Database::default();
    let _ = StableInput::builder(())
        .durability(salsa::Durability::HIGH)
        .new(&db);

    let ab_input = InputValue::new(&db, 1);
    let c_input = InputValue::new(&db, 10);
    assert_eq!(query_c(&db, c_input), 10);
    assert_eq!(query_b(&db, ab_input), 3);

    db.assert_logs_len(16);

    // trigger a new revision, but one that doesn't touch the query_a/query_b cycle
    c_input.set_value(&mut db).to(20);

    assert_eq!(query_b(&db, ab_input), 3);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidSetCancellationFlag)",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(100)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(11), Id(180)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(101)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(102)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(103)) })",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(9), Id(80)) })",
        ]"#]]);
}

#[test_log::test]
fn revalidate_with_change_after_output_read() {
    let mut db = Database::default();
    let _ = StableInput::builder(())
        .durability(salsa::Durability::HIGH)
        .new(&db);

    let ab_input = InputValue::new(&db, 1);
    let d_input = InputValue::new(&db, 10);
    db.set_input(d_input);

    assert_eq!(query_b(&db, ab_input), 3);

    db.assert_logs_len(15);

    // trigger a new revision that changes the output of query_d
    d_input.set_value(&mut db).to(20);

    assert_eq!(query_b(&db, ab_input), 3);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidSetCancellationFlag)",
            "salsa_event(DidValidateMemoizedValue { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(100)) })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(11), Id(180)) })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(9), Id(80)) })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)) })",
            "salsa_event(DidValidateInternedValue { key: DatabaseKeyIndex(IngredientIndex(12), Id(180)), revision: R2 })",
            "salsa_event(WillDiscardStaleOutput { execute_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)), output_key: DatabaseKeyIndex(IngredientIndex(2), Id(101)) })",
            "salsa_event(DidDiscard { key: DatabaseKeyIndex(IngredientIndex(2), Id(101)) })",
            "salsa_event(DidDiscard { key: DatabaseKeyIndex(IngredientIndex(7), Id(101)) })",
            "salsa_event(WillDiscardStaleOutput { execute_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)), output_key: DatabaseKeyIndex(IngredientIndex(2), Id(102)) })",
            "salsa_event(DidDiscard { key: DatabaseKeyIndex(IngredientIndex(2), Id(102)) })",
            "salsa_event(DidDiscard { key: DatabaseKeyIndex(IngredientIndex(7), Id(102)) })",
            "salsa_event(WillDiscardStaleOutput { execute_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)), output_key: DatabaseKeyIndex(IngredientIndex(2), Id(103)) })",
            "salsa_event(DidDiscard { key: DatabaseKeyIndex(IngredientIndex(2), Id(103)) })",
            "salsa_event(DidDiscard { key: DatabaseKeyIndex(IngredientIndex(7), Id(103)) })",
            "salsa_event(WillIterateCycle { database_key: DatabaseKeyIndex(IngredientIndex(9), Id(80)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)) })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(101g1)) })",
            "salsa_event(WillIterateCycle { database_key: DatabaseKeyIndex(IngredientIndex(9), Id(80)), iteration: 2 })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)) })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(102g1)) })",
            "salsa_event(WillIterateCycle { database_key: DatabaseKeyIndex(IngredientIndex(9), Id(80)), iteration: 3 })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(8), Id(80)) })",
            "salsa_event(WillExecute { database_key: DatabaseKeyIndex(IngredientIndex(7), Id(103g1)) })",
            "salsa_event(DidFinalizeCycle { database_key: DatabaseKeyIndex(IngredientIndex(9), Id(80)), iteration: 3 })",
        ]"#]]);
}
