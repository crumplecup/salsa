//! A database that went through revisions answers as a fresh one does, when a query was a participant in a cycle and is later a head.
//!
//! `value` first reads `payload` as a participant in `choose`'s cycle. The last round of that cycle does not reach it (`choose` has
//! stopped reading it), so what it made then is not the cycle's result and is not kept: when `value` becomes a cycle head, `cycle_initial`
//! is given no previous result, and starts from `0`. (It used to be given the result of the round that did not count, `666`, with its
//! dependencies, which had to be kept as well.)
//!
//! In the next revision, `choose` stops reading `value` but still returns `1`, and `value` must still be `0`, as it is in a fresh database.

use salsa::Setter;

#[path = "common/process.rs"]
mod process;

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<choose> + salsa::Has<value> {}

#[salsa::db(jars(Input, choose, value))]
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
struct Input {
    #[returns(copy)]
    initial: u32,
    #[returns(copy)]
    payload: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = |query, _, _, input: Input| initial_of(query, input))]
fn choose<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    if *choose::in_query(query, input)? == 0 {
        value::in_query(query, input)?;
    }
    Ok(1)
}

#[salsa::tracked(returns(copy), cycle_initial = initial_value)]
fn value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(if *choose::in_query(query, input)? == 0 {
        Input::payload_in(query.slotted(input), query)
    } else {
        *value::in_query(query, input)?
    })
}

/// What a cycle callback reads of a key that it is given plain.
fn initial_of(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
    input: Input,
) -> u32 {
    Input::initial_in(query.slotted(query.adopt(input).unwrap()), query)
}

fn initial_value(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    previous: Option<salsa::Provisional<'_, u32>>,
    _input: Input,
) -> u32 {
    previous
        .map(salsa::Provisional::value)
        .cloned()
        .unwrap_or(0)
}

/// What `value` is, asked in a database that went through the revisions, and in one that never saw the first: which are the same.
#[test]
fn initial_value_retains_previous_result_dependencies() {
    let [incremental, fresh] = process::each(
        "initial_value_retains_previous_result_dependencies",
        &[false, true],
        |&fresh| {
            if fresh {
                let (db, mut outside) = TestDb::open();
                let input = new_input(&mut outside, &db, 1, 444);
                return run_value(&mut outside, &db, input);
            }
            let (mut db, mut outside) = TestDb::open();
            let input = new_input(&mut outside, &db, 0, 666);

            // `value` first participates in `choose`'s cycle and reads `payload`.
            // It then becomes its own cycle head, retaining that participant result.
            assert_eq!(run_choose(&mut outside, &db, input), 1);
            assert_eq!(run_value(&mut outside, &db, input), 0);

            Input::set_initial(&mut outside, input, &mut db)
                .unwrap()
                .to(1);
            Input::set_payload(&mut outside, input, &mut db)
                .unwrap()
                .to(444);

            // `choose` drops its read of `value`, but still returns 1. Backdating it
            // must not hide changes to inputs used by `value`'s previous result.
            assert_eq!(run_choose(&mut outside, &db, input), 1);
            run_value(&mut outside, &db, input)
        },
    )[..] else {
        unreachable!("two cases")
    };
    assert_eq!(fresh, 0);
    assert_eq!(incremental, fresh);
}

fn new_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    initial: u32,
    payload: u32,
) -> salsa::Detached<Input, TestDb> {
    outside
        .session(db, |session| {
            let made = Input::new_in(session, initial, payload).key();
            session.detach(made)
        })
        .unwrap()
}

fn run_choose(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<Input, TestDb>,
) -> u32 {
    outside
        .session(db, |session| {
            choose::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn run_value(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<Input, TestDb>,
) -> u32 {
    outside
        .session(db, |session| {
            value::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}
