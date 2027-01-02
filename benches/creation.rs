//! Creating inputs, interned values and tracked structs.
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument, and its number, where it has one, the second.
//! The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.

use std::hint::black_box;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<WarmupInput>
    + salsa::Has<InputValue>
    + salsa::Has<InternInput>
    + salsa::Has<InternedValue<'static>>
    + salsa::Has<TrackedInput>
    + salsa::Has<TrackedValue<'static>>
    + salsa::Has<warmup_query>
    + salsa::Has<create_tracked>
    + salsa::Has<create_repeated>
    + salsa::Has<intern_distinct_values>
    + salsa::Has<intern_same_value>
{
}

#[salsa::db(jars(WarmupInput, InputValue, InternInput, InternedValue<'static>, TrackedInput, TrackedValue<'static>, warmup_query, create_tracked, create_repeated, intern_distinct_values, intern_same_value))]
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

const MANY: usize = 256;
const TRACKED_FEW: usize = 32;

/// Creates many input values directly.
fn input_create_many(inputs: usize) {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        (db, outside)
    };
    let (db, outside) = &mut state;
    timed(|| {
        outside
            .session(black_box(&*db), |session| {
                for value in 0..inputs {
                    let input = InputValue::new_in(session, black_box(value));
                    black_box(input);
                }
            })
            .unwrap();
    });
}

/// Interns many distinct values inside a query.
fn intern_distinct_many() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let input = new_intern_input(&mut outside, &db);
        (db, outside, input)
    };
    let (db, outside, input) = &mut state;
    timed(|| {
        let sum = run_intern_distinct_values(outside, black_box(db), black_box(*input));
        assert_eq!(black_box(sum), MANY);
    });
}

/// Interns the same value many times inside a query.
fn intern_same_many() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let warm_input = new_intern_input(&mut outside, &db);
        let sum = run_intern_same_value(&mut outside, black_box(&db), black_box(warm_input));

        assert_eq!(black_box(sum), MANY);
        // Create a new input, so that we get a fresh `intern_same_value` query key.
        let input = new_intern_input(&mut outside, &db);
        (db, outside, input)
    };
    let (db, outside, input) = &mut state;
    timed(|| {
        let sum = run_intern_same_value(outside, black_box(db), black_box(*input));
        assert_eq!(black_box(sum), MANY);
    });
}

/// Creates many tracked structs inside a query.
fn tracked_create_many() {
    bench_tracked_create(run_create_tracked);
}

/// Creates tracked structs that all have the same identity fields.
fn tracked_create_repeated() {
    bench_tracked_create(run_create_repeated);
}

fn bench_tracked_create(create: CreateFn) {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let input = new_tracked_input(&mut outside, &db);
        (db, outside, input)
    };
    let (db, outside, input) = &mut state;
    timed(|| {
        let sum = create(outside, black_box(db), black_box(*input));
        assert_eq!(black_box(sum), MANY);
    });
}

/// Recreates many tracked structs and reuses their identities.
fn tracked_reuse_many() {
    bench_tracked_reuse(run_create_tracked);
}

/// Reuses tracked structs that differ only in their disambiguator.
fn tracked_reuse_repeated() {
    bench_tracked_reuse(run_create_repeated);
}

fn bench_tracked_reuse(create: CreateFn) {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let input = new_tracked_input(&mut outside, &db);
        let sum = create(&mut outside, black_box(&db), black_box(input));
        assert_eq!(black_box(sum), MANY);
        (db, outside, input)
    };
    let (db, outside, input) = &mut state;
    timed(|| {
        TrackedInput::set_value(outside, *input, black_box(db))
            .unwrap()
            .to(black_box(2));
        let sum = create(outside, black_box(db), black_box(*input));
        assert_eq!(black_box(sum), 2 * MANY);
    });
}

/// Recreates a small prefix of previously-created tracked structs.
fn tracked_reuse_few() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let input = new_tracked_input(&mut outside, &db);
        let sum = run_create_tracked(&mut outside, black_box(&db), black_box(input));
        assert_eq!(black_box(sum), MANY);
        (db, outside, input)
    };
    let (db, outside, input) = &mut state;
    timed(|| {
        // Recreate only a small prefix of the original outputs. This measures the case where
        // some identities are reused and the rest become stale outputs.
        TrackedInput::set_count(outside, *input, black_box(db))
            .unwrap()
            .to(black_box(TRACKED_FEW));
        let sum = run_create_tracked(outside, black_box(db), black_box(*input));
        assert_eq!(black_box(sum), TRACKED_FEW);
    });
}

fn warm_db(outside: &mut salsa::Outside<TestDb>, db: &TestDb) {
    let value = outside
        .session(black_box(db), |session| {
            let input = WarmupInput::new_in(session, black_box(13)).key();
            warmup_query::in_session(session, input).unwrap()
        })
        .unwrap();
    assert_eq!(black_box(value), 13);
}

/// The plain handle of an intern input that counts `MANY` and holds 1.
fn new_intern_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
) -> salsa::Detached<InternInput, TestDb> {
    outside
        .session(black_box(db), |session| {
            let made = InternInput::new_in(session, black_box(MANY), black_box(1)).key();
            session.detach(made)
        })
        .unwrap()
}

/// The plain handle of a tracked input that counts `MANY` and holds 1.
fn new_tracked_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
) -> salsa::Detached<TrackedInput, TestDb> {
    outside
        .session(black_box(db), |session| {
            let made = TrackedInput::new_in(session, black_box(MANY), black_box(1)).key();
            session.detach(made)
        })
        .unwrap()
}

fn run_create_tracked(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<TrackedInput, TestDb>,
) -> usize {
    outside
        .session(db, |session| {
            create_tracked::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn run_create_repeated(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<TrackedInput, TestDb>,
) -> usize {
    outside
        .session(db, |session| {
            create_repeated::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn run_intern_distinct_values(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<InternInput, TestDb>,
) -> usize {
    outside
        .session(db, |session| {
            intern_distinct_values::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn run_intern_same_value(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<InternInput, TestDb>,
) -> usize {
    outside
        .session(db, |session| {
            intern_same_value::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[salsa::input]
struct WarmupInput {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn warmup_query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, WarmupInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(WarmupInput::value_in(query.slotted(input), query))
}

#[salsa::input]
struct InputValue {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct InternInput {
    #[returns(copy)]
    count: usize,
    #[returns(copy)]
    value: usize,
}

#[salsa::interned]
struct InternedValue<'db> {
    #[returns(copy)]
    value: usize,
}

#[salsa::input]
struct TrackedInput {
    #[returns(copy)]
    count: usize,
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked]
struct TrackedValue<'db> {
    #[returns(copy)]
    index: usize,
    #[tracked]
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn create_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, TrackedInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(create_tracked_with(query, input, |index| index))
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn create_repeated<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, TrackedInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(create_tracked_with(query, input, |_| 0))
}

fn create_tracked_with<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, TrackedInput>,
    key: impl Fn(usize) -> usize,
) -> usize {
    let input = query.slotted(input);
    let count = TrackedInput::count_in(input, query);
    let value = TrackedInput::value_in(input, query);
    let mut sum = 0;

    for index in 0..count {
        let tracked = TrackedValue::new_in(query, key(index), value);
        black_box(tracked);
        sum += value;
    }

    sum
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn intern_distinct_values<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, InternInput>,
) -> Result<usize, salsa::Stopped> {
    let input = query.slotted(input);
    let count = InternInput::count_in(input, query);
    let value = InternInput::value_in(input, query);
    let mut sum = 0;

    for offset in 0..count {
        let interned = InternedValue::new_in(query, value + offset);
        black_box(interned);
        sum += value;
    }

    Ok(sum)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn intern_same_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, InternInput>,
) -> Result<usize, salsa::Stopped> {
    let input = query.slotted(input);
    let count = InternInput::count_in(input, query);
    let value = InternInput::value_in(input, query);
    let mut sum = 0;

    for _ in 0..count {
        let interned = InternedValue::new_in(query, value);
        black_box(interned);
        sum += value;
    }

    Ok(sum)
}

/// What is counted of a case: its setup is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

/// One case to a process, as one storage is: the first argument is the case, and the second, where it has one, a number.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let number = |at: usize| -> usize {
        args.get(at)
            .unwrap_or_else(|| panic!("argument {at} is missing"))
            .parse()
            .unwrap_or_else(|_| panic!("argument {at} is not a number"))
    };
    match args.first().map(String::as_str).expect("a case") {
        "input_create_many" => input_create_many(number(1)),
        "intern_distinct_many" => intern_distinct_many(),
        "intern_same_many" => intern_same_many(),
        "tracked_create_many" => tracked_create_many(),
        "tracked_create_repeated" => tracked_create_repeated(),
        "tracked_reuse_many" => tracked_reuse_many(),
        "tracked_reuse_repeated" => tracked_reuse_repeated(),
        "tracked_reuse_few" => tracked_reuse_few(),
        other => panic!("unknown case {other}"),
    }
}

/// What makes the structs of a case.
type CreateFn =
    fn(&mut salsa::Outside<TestDb>, &TestDb, salsa::Detached<TrackedInput, TestDb>) -> usize;
