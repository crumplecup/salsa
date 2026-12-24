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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

const MANY: usize = 256;
const TRACKED_FEW: usize = 32;

fn main() {
    divan::main();
}

/// Creates many input values directly.
#[divan::bench(args = [32, 64, 128, 256, 512, 1024, 10240])]
fn input_create_many(bencher: divan::Bencher, inputs: usize) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            db
        })
        .bench_local_refs(|db| {
            salsa::with_session(black_box(&*db), |session| {
                for value in 0..inputs {
                    let input = InputValue::new_in(session, black_box(value));
                    black_box(input);
                }
            })
            .unwrap();
        });
}

/// Interns many distinct values inside a query.
#[divan::bench]
fn intern_distinct_many(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let input = new_intern_input(&db);
            (db, input)
        })
        .bench_local_refs(|(db, input)| {
            let sum = run_intern_distinct_values(black_box(db), black_box(*input));
            assert_eq!(black_box(sum), MANY);
        });
}

/// Interns the same value many times inside a query.
#[divan::bench]
fn intern_same_many(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let warm_input = new_intern_input(&db);
            let sum = run_intern_same_value(black_box(&db), black_box(warm_input));

            assert_eq!(black_box(sum), MANY);
            // Create a new input, so that we get a fresh `intern_same_value` query key.
            let input = new_intern_input(&db);
            (db, input)
        })
        .bench_local_refs(|(db, input)| {
            let sum = run_intern_same_value(black_box(db), black_box(*input));
            assert_eq!(black_box(sum), MANY);
        });
}

/// Creates many tracked structs inside a query.
#[divan::bench]
fn tracked_create_many(bencher: divan::Bencher) {
    bench_tracked_create(bencher, run_create_tracked);
}

/// Creates tracked structs that all have the same identity fields.
#[divan::bench]
fn tracked_create_repeated(bencher: divan::Bencher) {
    bench_tracked_create(bencher, run_create_repeated);
}

fn bench_tracked_create(bencher: divan::Bencher, create: fn(&TestDb, TrackedInput) -> usize) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let input = new_tracked_input(&db);
            (db, input)
        })
        .bench_local_refs(|(db, input)| {
            let sum = create(black_box(db), black_box(*input));
            assert_eq!(black_box(sum), MANY);
        });
}

/// Recreates many tracked structs and reuses their identities.
#[divan::bench]
fn tracked_reuse_many(bencher: divan::Bencher) {
    bench_tracked_reuse(bencher, run_create_tracked);
}

/// Reuses tracked structs that differ only in their disambiguator.
#[divan::bench]
fn tracked_reuse_repeated(bencher: divan::Bencher) {
    bench_tracked_reuse(bencher, run_create_repeated);
}

fn bench_tracked_reuse(bencher: divan::Bencher, create: fn(&TestDb, TrackedInput) -> usize) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let input = new_tracked_input(&db);
            let sum = create(black_box(&db), black_box(input));
            assert_eq!(black_box(sum), MANY);
            (db, input)
        })
        .bench_local_refs(|(db, input)| {
            input.set_value(black_box(db)).to(black_box(2));
            let sum = create(black_box(db), black_box(*input));
            assert_eq!(black_box(sum), 2 * MANY);
        });
}

/// Recreates a small prefix of previously-created tracked structs.
#[divan::bench]
fn tracked_reuse_few(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let input = new_tracked_input(&db);
            let sum = run_create_tracked(black_box(&db), black_box(input));
            assert_eq!(black_box(sum), MANY);
            (db, input)
        })
        .bench_local_refs(|(db, input)| {
            // Recreate only a small prefix of the original outputs. This measures the case where
            // some identities are reused and the rest become stale outputs.
            input.set_count(black_box(db)).to(black_box(TRACKED_FEW));
            let sum = run_create_tracked(black_box(db), black_box(*input));
            assert_eq!(black_box(sum), TRACKED_FEW);
        });
}

fn warm_db(db: &TestDb) {
    let value = salsa::with_session(black_box(db), |session| {
        let input = WarmupInput::new_in(session, black_box(13)).key();
        warmup_query::in_session(session, input)
    })
    .unwrap();
    assert_eq!(black_box(value), 13);
}

/// The plain handle of an intern input that counts `MANY` and holds 1.
fn new_intern_input(db: &TestDb) -> InternInput {
    salsa::with_session(black_box(db), |session| {
        session
            .detach(InternInput::new_in(session, black_box(MANY), black_box(1)).key())
            .to_db(db)
            .unwrap()
    })
    .unwrap()
}

/// The plain handle of a tracked input that counts `MANY` and holds 1.
fn new_tracked_input(db: &TestDb) -> TrackedInput {
    salsa::with_session(black_box(db), |session| {
        session
            .detach(TrackedInput::new_in(session, black_box(MANY), black_box(1)).key())
            .to_db(db)
            .unwrap()
    })
    .unwrap()
}

fn run_create_tracked(db: &TestDb, input: TrackedInput) -> usize {
    salsa::with_session(db, |session| {
        create_tracked::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap()
}

fn run_create_repeated(db: &TestDb, input: TrackedInput) -> usize {
    salsa::with_session(db, |session| {
        create_repeated::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap()
}

fn run_intern_distinct_values(db: &TestDb, input: InternInput) -> usize {
    salsa::with_session(db, |session| {
        intern_distinct_values::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap()
}

fn run_intern_same_value(db: &TestDb, input: InternInput) -> usize {
    salsa::with_session(db, |session| {
        intern_same_value::in_session(session, session.adopt(input).unwrap())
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, WarmupInput>,
) -> usize {
    WarmupInput::value_in(query.slotted(input), query)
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, TrackedInput>,
) -> usize {
    create_tracked_with(query, input, |index| index)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn create_repeated<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, TrackedInput>,
) -> usize {
    create_tracked_with(query, input, |_| 0)
}

fn create_tracked_with<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, InternInput>,
) -> usize {
    let input = query.slotted(input);
    let count = InternInput::count_in(input, query);
    let value = InternInput::value_in(input, query);
    let mut sum = 0;

    for offset in 0..count {
        let interned = InternedValue::new_in(query, value + offset);
        black_box(interned);
        sum += value;
    }

    sum
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn intern_same_value<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, InternInput>,
) -> usize {
    let input = query.slotted(input);
    let count = InternInput::count_in(input, query);
    let value = InternInput::value_in(input, query);
    let mut sum = 0;

    for _ in 0..count {
        let interned = InternedValue::new_in(query, value);
        black_box(interned);
        sum += value;
    }

    sum
}
