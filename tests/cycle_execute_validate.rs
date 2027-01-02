//! Test cases for fixpoint iteration cycle resolution that check which queries execute and which are validated.
//!
//! These use the same generic query setup as `cycle.rs`, cut down to the two query kinds they build graphs of
//! (`min_iterate` and `min_panic`), on a database that logs the executions and validations that salsa reports.
mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = ExecuteValidateLoggerDatabase>
    + salsa::Has<Inputs>
    + salsa::Has<min_iterate>
    + salsa::Has<min_panic>
{
}

common::execute_validate_logger_database!(jars(Inputs, min_iterate, min_panic));

impl Needs for ExecuteValidateLoggerDatabase {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    N(u8),
    OutOfBounds,
    TooManyIterations,
}

impl Value {
    fn to_value(self) -> Option<u8> {
        if let Self::N(val) = self {
            Some(val)
        } else {
            None
        }
    }
}

/// A vector of inputs a query can evaluate to get an iterator of values to operate on.
#[salsa::input]
struct Inputs {
    #[returns(ref)]
    inputs: Vec<Input>,
}

/// A new `Inputs`, as the database holds it.
macro_rules! make_inputs {
    ($outside:ident, $db:expr, $inputs:expr) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                let made = Inputs::new_in(session, $inputs).key();
                session.detach(made)
            })
            .unwrap()
    }};
}

/// The values of the inputs, as a query reads them.
fn values<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
    inputs: salsa::Branded<'db, 'b, Inputs>,
) -> Result<Vec<Value>, salsa::Stopped> {
    Inputs::inputs_in(query.slotted(inputs), query)
        .iter()
        .map(|input| input.eval_in(query))
        .collect()
}

/// A single input, evaluating to a single [`Value`].
#[derive(Clone)]
enum Input {
    /// a simple value
    Value(Value),

    /// minimum of the given inputs, with fixpoint iteration on cycles
    MinIterate(salsa::Detached<Inputs, ExecuteValidateLoggerDatabase>),

    /// minimum of the given inputs, panicking on cycles
    MinPanic(salsa::Detached<Inputs, ExecuteValidateLoggerDatabase>),
}

impl Input {
    /// The value, as a query body gets it.
    fn eval_in<'db, 'b>(
        &self,
        query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
    ) -> Result<Value, salsa::Stopped> {
        Ok(match *self {
            Self::Value(value) => value,
            Self::MinIterate(inputs) => *{
                let arg = query.attach(inputs).unwrap();
                min_iterate::in_query(query, arg)
            }?,
            Self::MinPanic(inputs) => *{
                let arg = query.attach(inputs).unwrap();
                min_panic::in_query(query, arg)
            }?,
        })
    }

    /// The value, asked of the database. A query that is stopped is a panic of the test's, outside every query, which says why.
    fn eval(
        &self,
        outside: &mut salsa::Outside<ExecuteValidateLoggerDatabase>,
        db: &ExecuteValidateLoggerDatabase,
    ) -> Value {
        outside
            .session(db, |session| {
                self.eval_of(session)
                    .map_err(|stopped| session.why(stopped).expect("why it stopped"))
            })
            .unwrap()
            .unwrap_or_else(|why| panic!("{why}"))
    }

    fn eval_of(
        &self,
        session: &mut salsa::Session<'_, '_, '_, ExecuteValidateLoggerDatabase, salsa::Outer>,
    ) -> Result<Value, salsa::Stopped> {
        Ok(match *self {
            Self::Value(value) => value,
            Self::MinIterate(inputs) => {
                let arg = session.attach(inputs).unwrap();
                min_iterate::in_session(session, arg)
            }?,
            Self::MinPanic(inputs) => {
                let arg = session.attach(inputs).unwrap();
                min_panic::in_session(session, arg)
            }?,
        })
    }

    #[track_caller]
    fn assert_value(
        &self,
        outside: &mut salsa::Outside<ExecuteValidateLoggerDatabase>,
        db: &ExecuteValidateLoggerDatabase,
        expected: u8,
    ) {
        assert_eq!(self.eval(outside, db), Value::N(expected))
    }
}

const MIN_VALUE: u8 = 10;
const MAX_VALUE: u8 = 245;
const MAX_ITERATIONS: u32 = 3;

/// Recover from a cycle by falling back to `Value::OutOfBounds` if the value is out of bounds,
/// `Value::TooManyIterations` if we've iterated more than `MAX_ITERATIONS` times, or else
/// returning the computed value to continue iterating.
fn cycle_recover(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    cycle: &salsa::Cycle,
    last_provisional_value: salsa::Provisional<'_, Value>,
    value: Value,
    _inputs: Inputs,
) -> Value {
    if &value == last_provisional_value.value() {
        value
    } else if value
        .to_value()
        .is_some_and(|val| val <= MIN_VALUE || val >= MAX_VALUE)
    {
        Value::OutOfBounds
    } else if cycle.iteration() > MAX_ITERATIONS {
        Value::TooManyIterations
    } else {
        value
    }
}

/// Fold an iterator of `Value` into a `Value`, given some binary operator to apply to two `u8`.
/// `Value::TooManyIterations` and `Value::OutOfBounds` will always propagate, with
/// `Value::TooManyIterations` taking precedence.
fn fold_values<F>(values: impl IntoIterator<Item = Value>, op: F) -> Value
where
    F: Fn(u8, u8) -> u8,
{
    values
        .into_iter()
        .fold(None, |accum, elem| {
            let Some(accum) = accum else {
                return Some(elem);
            };
            match (accum, elem) {
                (Value::TooManyIterations, _) | (_, Value::TooManyIterations) => {
                    Some(Value::TooManyIterations)
                }
                (Value::OutOfBounds, _) | (_, Value::OutOfBounds) => Some(Value::OutOfBounds),
                (Value::N(val1), Value::N(val2)) => Some(Value::N(op(val1, val2))),
            }
        })
        .expect("inputs should not be empty")
}

/// Query minimum value of inputs, with cycle recovery.
#[salsa::tracked(returns(copy), cycle_fn=cycle_recover, cycle_initial=min_initial)]
fn min_iterate<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    inputs: salsa::Branded<'db, 'b, Inputs>,
) -> Result<Value, salsa::Stopped> {
    Ok(fold_values(values(query, inputs)?, u8::min))
}

fn min_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Value>>,
    _inputs: Inputs,
) -> Value {
    Value::N(255)
}

/// Query minimum value of inputs, without cycle recovery.
#[salsa::tracked(returns(copy))]
fn min_panic<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, Inputs>,
) -> Result<Value, salsa::Stopped> {
    Ok(fold_values(values(query, inputs)?, u8::min))
}

fn value(num: u8) -> Input {
    Input::Value(Value::N(num))
}

/// a:Np(v59, b) -> b:Ni(v60, c) -> c:Np(b)
///                 ^                     |
///                 +---------------------+
///
/// If nothing in a cycle changed in the new revision, no part of the cycle should re-execute.
#[test]
fn cycle_unchanged() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let a_in = make_inputs!(outside, &db, vec![]);
    let b_in = make_inputs!(outside, &db, vec![]);
    let c_in = make_inputs!(outside, &db, vec![]);
    let a = Input::MinPanic(a_in);
    let b = Input::MinIterate(b_in);
    let c = Input::MinPanic(c_in);
    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![value(59), b.clone()]);
    Inputs::set_inputs(&mut outside, b_in, &mut db)
        .unwrap()
        .to(vec![value(60), c]);
    Inputs::set_inputs(&mut outside, c_in, &mut db)
        .unwrap()
        .to(vec![b.clone()]);

    a.assert_value(&mut outside, &db, 59);
    b.assert_value(&mut outside, &db, 60);

    db.assert_logs_len(6);

    // next revision, we change only A, which is not part of the cycle and the cycle does not
    // depend on.
    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![value(45), b.clone()]);
    b.assert_value(&mut outside, &db, 60);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateMemoizedValue { database_key: min_iterate(Id(1)) })",
        ]"#]]);

    a.assert_value(&mut outside, &db, 45);
}

/// a:Np(v59, b) -> b:Ni(v60, c) -> c:Np(d) -> d:Ni(v61, b, e) -> e:Np(d)
///                 ^                          |   ^              |
///                 +--------------------------+   +--------------+
///
/// If nothing in a nested cycle changed in the new revision, no part of the cycle should
/// re-execute.
#[test_log::test]
fn cycle_unchanged_nested() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let a_in = make_inputs!(outside, &db, vec![]);
    let b_in = make_inputs!(outside, &db, vec![]);
    let c_in = make_inputs!(outside, &db, vec![]);
    let d_in = make_inputs!(outside, &db, vec![]);
    let e_in = make_inputs!(outside, &db, vec![]);
    let a = Input::MinPanic(a_in);
    let b = Input::MinIterate(b_in);
    let c = Input::MinPanic(c_in);
    let d = Input::MinIterate(d_in);
    let e = Input::MinPanic(e_in);
    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![value(59), b.clone()]);
    Inputs::set_inputs(&mut outside, b_in, &mut db)
        .unwrap()
        .to(vec![value(60), c.clone()]);
    Inputs::set_inputs(&mut outside, c_in, &mut db)
        .unwrap()
        .to(vec![d.clone()]);
    Inputs::set_inputs(&mut outside, d_in, &mut db)
        .unwrap()
        .to(vec![value(61), b.clone(), e.clone()]);
    Inputs::set_inputs(&mut outside, e_in, &mut db)
        .unwrap()
        .to(vec![d.clone()]);

    a.assert_value(&mut outside, &db, 59);
    b.assert_value(&mut outside, &db, 60);

    db.assert_logs_len(14);

    // next revision, we change only A, which is not part of the cycle and the cycle does not
    // depend on.
    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![value(45), b.clone()]);
    b.assert_value(&mut outside, &db, 60);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateMemoizedValue { database_key: min_iterate(Id(1)) })",
        ]"#]]);

    a.assert_value(&mut outside, &db, 45);
}

///                                 +--------------------------------+
///                                 |                                v
/// a:Np(v59, b) -> b:Ni(v60, c) -> c:Np(d, e) -> d:Ni(v61, b, e) -> e:Ni(d)
///                 ^                             |   ^              |
///                 +-----------------------------+   +--------------+
///
/// If nothing in a nested cycle changed in the new revision, no part of the cycle should
/// re-execute.
#[test_log::test]
fn cycle_unchanged_nested_intertwined() {
    // We run this test twice in order to catch some subtly different cases; see below.
    for i in 0..1 {
        let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
        let a_in = make_inputs!(outside, &db, vec![]);
        let b_in = make_inputs!(outside, &db, vec![]);
        let c_in = make_inputs!(outside, &db, vec![]);
        let d_in = make_inputs!(outside, &db, vec![]);
        let e_in = make_inputs!(outside, &db, vec![]);
        let a = Input::MinPanic(a_in);
        let b = Input::MinIterate(b_in);
        let c = Input::MinPanic(c_in);
        let d = Input::MinIterate(d_in);
        let e = Input::MinIterate(e_in);
        Inputs::set_inputs(&mut outside, a_in, &mut db)
            .unwrap()
            .to(vec![value(59), b.clone()]);
        Inputs::set_inputs(&mut outside, b_in, &mut db)
            .unwrap()
            .to(vec![value(60), c.clone()]);
        Inputs::set_inputs(&mut outside, c_in, &mut db)
            .unwrap()
            .to(vec![d.clone(), e.clone()]);
        Inputs::set_inputs(&mut outside, d_in, &mut db)
            .unwrap()
            .to(vec![value(61), b.clone(), e.clone()]);
        Inputs::set_inputs(&mut outside, e_in, &mut db)
            .unwrap()
            .to(vec![d.clone()]);

        a.assert_value(&mut outside, &db, 59);
        b.assert_value(&mut outside, &db, 60);

        // First time we run this test, don't fetch c/d/e here; this means they won't get marked
        // `verified_final` in R6 (this revision), which will leave us in the next revision (R7)
        // with a chain of could-be-provisional memos from the previous revision which should be
        // final but were never confirmed as such; this triggers the case in `deep_verify_memo`
        // where we need to double-check `validate_provisional` after traversing dependencies.
        //
        // Second time we run this test, fetch everything in R6, to check the behavior of
        // `maybe_changed_after` with all validated-final memos.
        if i == 1 {
            c.assert_value(&mut outside, &db, 60);
            d.assert_value(&mut outside, &db, 60);
            e.assert_value(&mut outside, &db, 60);
        }

        db.assert_logs_len(14 + i);

        // next revision, we change only A, which is not part of the cycle and the cycle does not
        // depend on.
        Inputs::set_inputs(&mut outside, a_in, &mut db)
            .unwrap()
            .to(vec![value(45), b.clone()]);
        b.assert_value(&mut outside, &db, 60);

        db.assert_logs(expect![[r#"
            [
                "salsa_event(DidValidateMemoizedValue { database_key: min_iterate(Id(1)) })",
            ]"#]]);

        a.assert_value(&mut outside, &db, 45);
    }
}

/// Test that cycle heads from one dependency don't interfere with sibling verification.
///
/// a:Ni(b, c, d) -> b:Ni(a)        [cycle with a, unchanged]
///               \-> c:Np(v100)    [no cycle, unchanged]
///                \-> d:Np(v200->v201) [no cycle, changes]
///
/// When verifying a in a new revision:
/// 1. b goes through deep verification (detects b->a cycle, adds cycle heads, returns unchanged)
/// 2. c gets verified (should not be affected by b's cycle heads with the fix)
/// 3. d returns changed, causing a to re-execute
///
/// Without the fix: cycle heads from b's verification remain in shared context and interfere with c
/// With the fix: c gets fresh cycle head context and verifies cleanly
#[test]
fn cycle_sibling_interference() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let a_in = make_inputs!(outside, &db, vec![]); // a = min_iterate(Id(0))
    let b_in = make_inputs!(outside, &db, vec![]); // b = min_iterate(Id(1))
    let c_in = make_inputs!(outside, &db, vec![]); // c = min_panic(Id(2))
    let d_in = make_inputs!(outside, &db, vec![]); // d = min_panic(Id(3))
    let a = Input::MinIterate(a_in);
    let b = Input::MinIterate(b_in);
    let c = Input::MinPanic(c_in);
    let d = Input::MinPanic(d_in);

    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![b.clone(), c.clone(), d.clone()]); // a depends on b, c, d (in that order)
    Inputs::set_inputs(&mut outside, b_in, &mut db)
        .unwrap()
        .to(vec![a.clone()]); // b depends on a (forming a->b->a cycle)
    Inputs::set_inputs(&mut outside, c_in, &mut db)
        .unwrap()
        .to(vec![value(100)]); // c is independent, no cycles
    Inputs::set_inputs(&mut outside, d_in, &mut db)
        .unwrap()
        .to(vec![value(200)]); // d is independent, no cycles

    // First execution - this will establish the cycle and memos
    // The cycle: a depends on b, b depends on a
    // During fixpoint iteration, initial values are 255
    // a computes min(255, 100, 200) = 100
    // b computes min(100) = 100
    // Next iteration: a computes min(100, 100, 200) = 100 (converged)
    a.assert_value(&mut outside, &db, 100);
    b.assert_value(&mut outside, &db, 100);
    c.assert_value(&mut outside, &db, 100);
    d.assert_value(&mut outside, &db, 200);

    // Clear logs to prepare for the next revision
    db.clear_logs();

    // Change d's input to trigger a new revision
    // This forces verification of all dependencies in the new revision
    Inputs::set_inputs(&mut outside, d_in, &mut db)
        .unwrap()
        .to(vec![value(201)]);

    // Verify a - this should trigger:
    // 1. b: deep verification (cycle detected, cycle heads added to context, but b unchanged)
    // 2. c: verification (should be clean without cycle head interference)
    // 3. d: changed, causing a to re-execute
    a.assert_value(&mut outside, &db, 100); // min(255, 100, 201) = 100

    // Query mapping: a=min_iterate(Id(0)), b=min_iterate(Id(1)), c=min_panic(Id(2)), d=min_panic(Id(3))
    // - c gets validated cleanly during verification of `a`. The fact that `a` and `b` form a cycle shouldn't prevent that
    // - a re-executes (due to d changing)
    // - b re-executes (as part of a-b cycle)
    // - d re-executes (input changed)
    // - cycle iteration continues
    // - b re-executes again during cycle iteration
    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateMemoizedValue { database_key: min_panic(Id(2)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(3)) })",
            "salsa_event(WillExecute { database_key: min_iterate(Id(0)) })",
            "salsa_event(WillExecute { database_key: min_iterate(Id(1)) })",
            "salsa_event(WillIterateCycle { database_key: min_iterate(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: min_iterate(Id(1)) })",
            "salsa_event(DidFinalizeCycle { database_key: min_iterate(Id(0)), iteration: 1 })",
        ]"#]]);
}

/// Provisional query results in a cycle should still be cached within a single iteration.
///
/// a:Ni(v59, b) -> b:Np(v60, c, c, c) -> c:Np(a)
/// ^                                          |
/// +------------------------------------------+
#[test]
fn repeat_provisional_query() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let a_in = make_inputs!(outside, &db, vec![]);
    let b_in = make_inputs!(outside, &db, vec![]);
    let c_in = make_inputs!(outside, &db, vec![]);
    let a = Input::MinIterate(a_in);
    let b = Input::MinPanic(b_in);
    let c = Input::MinPanic(c_in);
    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![value(59), b.clone()]);
    Inputs::set_inputs(&mut outside, b_in, &mut db)
        .unwrap()
        .to(vec![value(60), c.clone(), c.clone(), c]);
    Inputs::set_inputs(&mut outside, c_in, &mut db)
        .unwrap()
        .to(vec![a.clone()]);

    a.assert_value(&mut outside, &db, 59);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: min_iterate(Id(0)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(1)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(2)) })",
            "salsa_event(WillIterateCycle { database_key: min_iterate(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: min_panic(Id(1)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(2)) })",
            "salsa_event(DidFinalizeCycle { database_key: min_iterate(Id(0)), iteration: 1 })",
        ]"#]]);
}

#[test]
fn repeat_provisional_query_incremental() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let a_in = make_inputs!(outside, &db, vec![]);
    let b_in = make_inputs!(outside, &db, vec![]);
    let c_in = make_inputs!(outside, &db, vec![]);
    let a = Input::MinIterate(a_in);
    let b = Input::MinPanic(b_in);
    let c = Input::MinPanic(c_in);
    Inputs::set_inputs(&mut outside, a_in, &mut db)
        .unwrap()
        .to(vec![value(59), b.clone()]);
    Inputs::set_inputs(&mut outside, b_in, &mut db)
        .unwrap()
        .to(vec![value(60), c.clone(), c.clone(), c]);
    Inputs::set_inputs(&mut outside, c_in, &mut db)
        .unwrap()
        .to(vec![a.clone()]);

    a.assert_value(&mut outside, &db, 59);

    db.clear_logs();

    Inputs::set_inputs(&mut outside, c_in, &mut db)
        .unwrap()
        .to(vec![a.clone()]);

    a.assert_value(&mut outside, &db, 59);

    // `min_panic(Id(2)) should only run twice:
    // * Once before iterating
    // * Once as part of iterating
    //
    // If it runs more than once before iterating, than this suggests that
    // `validate_same_iteration` incorrectly returns `false`.
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: min_iterate(Id(0)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(1)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(2)) })",
            "salsa_event(WillIterateCycle { database_key: min_iterate(Id(0)), iteration: 1 })",
            "salsa_event(WillExecute { database_key: min_panic(Id(1)) })",
            "salsa_event(WillExecute { database_key: min_panic(Id(2)) })",
            "salsa_event(DidFinalizeCycle { database_key: min_iterate(Id(0)), iteration: 1 })",
        ]"#]]);
}
