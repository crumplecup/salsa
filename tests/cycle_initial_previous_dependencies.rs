//! Regression test for losing dependencies when `cycle_initial` reuses a previous result.
//!
//! `value` first reads `payload` as a participant in `choose`'s cycle, then becomes a
//! cycle head and keeps that result through `cycle_initial`. Passing the previous
//! result must also preserve its dependencies.
//!
//! In the next revision, `choose` stops reading `value` but still returns `1`.
//! Without the retained `payload` dependency, backdating `choose` lets `value` reuse
//! the stale result `666` instead of recomputing to `0`, as a fresh database does.

use salsa::Setter;

#[path = "common/process.rs"]
mod process;

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<choose> + salsa::Has<value> {}

#[salsa::db(jars(Input, choose, value))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    initial: u32,
    #[returns(copy)]
    payload: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = |db, _, _, input: Input| Ok(initial_of(db, input)))]
fn choose<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    if *choose::in_query(query, input)? == 0 {
        value::in_query(query, input)?;
    }
    Ok(1)
}

#[salsa::tracked(returns(copy), cycle_initial = initial_value)]
fn value<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    Ok(if *choose::in_query(query, input)? == 0 {
        Input::payload_in(query.slotted(input), query)
    } else {
        *value::in_query(query, input)?
    })
}

/// What a cycle callback reads of a key that it is given plain.
fn initial_of(db: &impl Needs, input: Input) -> u32 {
    salsa::with_query(db, |query| {
        Input::initial_in(query.slotted(query.adopt(input).unwrap()), query)
    })
    .unwrap()
}

fn initial_value(
    _db: &impl Needs,
    _id: salsa::Id,
    previous: Option<&Result<u32, salsa::Failed>>,
    _input: Input,
) -> Result<u32, salsa::Failed> {
    previous.cloned().unwrap_or(Ok(0))
}

/// What `value` is, asked in a database that went through the revisions, and in one that never saw the first: which are the same.
#[test]
fn initial_value_retains_previous_result_dependencies() {
    let [incremental, fresh] = process::each(
        "initial_value_retains_previous_result_dependencies",
        &[false, true],
        |&fresh| {
            if fresh {
                let db = TestDb::default();
                let input = new_input(&db, 1, 444);
                return run_value(&db, input);
            }
            let mut db = TestDb::default();
            let input = new_input(&db, 0, 666);

            // `value` first participates in `choose`'s cycle and reads `payload`.
            // It then becomes its own cycle head, retaining that participant result.
            assert_eq!(run_choose(&db, input), 1);
            assert_eq!(run_value(&db, input), 666);

            input.set_initial(&mut db).to(1);
            input.set_payload(&mut db).to(444);

            // `choose` drops its read of `value`, but still returns 1. Backdating it
            // must not hide changes to inputs used by `value`'s previous result.
            assert_eq!(run_choose(&db, input), 1);
            run_value(&db, input)
        },
    )[..] else {
        unreachable!("two cases")
    };
    assert_eq!(fresh, 0);
    assert_eq!(incremental, fresh);
}

fn new_input(db: &TestDb, initial: u32, payload: u32) -> Input {
    salsa::with_session(db, |session| {
        session
            .detach(Input::new_in(session, initial, payload).key())
            .to_db(db)
    })
    .unwrap()
}

fn run_choose(db: &TestDb, input: Input) -> u32 {
    salsa::with_session(db, |session| {
        choose::in_session(session, session.adopt(input).unwrap()).unwrap()
    })
    .unwrap()
}

fn run_value(db: &TestDb, input: Input) -> u32 {
    salsa::with_session(db, |session| {
        value::in_session(session, session.adopt(input).unwrap()).unwrap()
    })
    .unwrap()
}
