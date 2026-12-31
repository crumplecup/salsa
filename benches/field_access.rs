//! Reading the fields of structs, many times.
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument, and its number, where it has one, the second.
//! The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.

use std::hint::black_box;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<WarmupInput>
    + salsa::Has<InputValue>
    + salsa::Has<InternedValue<'static>>
    + salsa::Has<TrackedInput>
    + salsa::Has<TrackedValue<'static>>
    + salsa::Has<warmup_query>
    + salsa::Has<read_input_field>
    + salsa::Has<read_interned_field>
    + salsa::Has<make_tracked_values>
    + salsa::Has<read_tracked_field>
    + salsa::Has<read_untracked_field>
{
}

#[salsa::db(jars(WarmupInput, InputValue, InternedValue<'static>, TrackedInput, TrackedValue<'static>, warmup_query, read_input_field, read_interned_field, make_tracked_values, read_tracked_field, read_untracked_field))]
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

/// Reads one input field per query across many values.
fn input_field_read_many() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs = outside
            .session(&db, |session| {
                (0..MANY)
                    .map(|value| {
                        let made = InputValue::new_in(session, black_box(value)).key();
                        session.detach(made)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap();
        (db, outside, inputs)
    };
    let (db, outside, inputs) = &mut state;
    timed(|| {
        let sum = outside
            .session(black_box(&*db), |session| {
                let mut sum = 0;
                for input in inputs.iter().copied() {
                    let input = session.attach::<InputValue>(black_box(input)).unwrap();
                    sum += read_input_field::in_session(session, input).unwrap();
                }
                sum
            })
            .unwrap();

        assert_eq!(black_box(sum), expected_sum(MANY));
    });
}

/// Reads one interned field per query across many values.
fn interned_field_read_many() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let interned_values = outside
            .session(&db, |session| {
                (0..MANY)
                    .map(|value| {
                        let made = InternedValue::new_in(session, black_box(value)).key();
                        session.detach(made)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap();
        (db, outside, interned_values)
    };
    let (db, outside, interned_values) = &mut state;
    timed(|| {
        let sum = outside
            .session(black_box(&*db), |session| {
                let mut sum = 0;
                for interned in interned_values.iter().copied() {
                    let interned = session
                        .attach::<InternedValue<'static>>(black_box(interned))
                        .unwrap();
                    sum += read_interned_field::in_session(session, interned).unwrap();
                }
                sum
            })
            .unwrap();

        assert_eq!(black_box(sum), expected_sum(MANY));
    });
}

/// Reads one tracked field per query across many values.
fn tracked_field_read_many() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let tracked_values = outside
            .session(&db, |session| {
                let input = TrackedInput::new_in(session, black_box(MANY)).key();
                make_tracked_values::in_session(session, input)
                    .unwrap()
                    .clone()
            })
            .unwrap();
        (db, outside, tracked_values)
    };
    let (db, outside, tracked_values) = &mut state;
    timed(|| {
        let sum = outside
            .session(black_box(&*db), |session| {
                let mut sum = 0;
                for tracked in tracked_values.iter().copied() {
                    let tracked = session
                        .attach::<TrackedValue<'static>>(black_box(tracked))
                        .unwrap();
                    sum += read_tracked_field::in_session(session, tracked).unwrap();
                }
                sum
            })
            .unwrap();

        assert_eq!(black_box(sum), expected_sum(MANY));
    });
}

/// Reads one untracked field per query across many tracked values.
fn untracked_field_read_many() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let tracked_values = outside
            .session(&db, |session| {
                let input = TrackedInput::new_in(session, black_box(MANY)).key();
                make_tracked_values::in_session(session, input)
                    .unwrap()
                    .clone()
            })
            .unwrap();
        (db, outside, tracked_values)
    };
    let (db, outside, tracked_values) = &mut state;
    timed(|| {
        let sum = outside
            .session(black_box(&*db), |session| {
                let mut sum = 0;
                for tracked in tracked_values.iter().copied() {
                    let tracked = session
                        .attach::<TrackedValue<'static>>(black_box(tracked))
                        .unwrap();
                    sum += read_untracked_field::in_session(session, tracked).unwrap();
                }
                sum
            })
            .unwrap();

        assert_eq!(black_box(sum), expected_sum(MANY));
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

fn expected_sum(count: usize) -> usize {
    (0..count).sum()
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

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_input_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, InputValue>,
) -> Result<usize, salsa::Stopped> {
    Ok(InputValue::value_in(query.slotted(input), query))
}

#[salsa::interned]
struct InternedValue<'db> {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_interned_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    interned: salsa::Branded<'db, 'b, InternedValue<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(InternedValue::value_in(query.slotted(interned), query))
}

#[salsa::input]
struct TrackedInput {
    #[returns(copy)]
    count: usize,
}

#[salsa::tracked]
struct TrackedValue<'db> {
    index: usize,
    #[tracked]
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(ref))]
#[inline(never)]
fn make_tracked_values<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, TrackedInput>,
) -> Result<Vec<salsa::Detached<TrackedValue<'static>, TestDb>>, salsa::Stopped> {
    let count = TrackedInput::count_in(query.slotted(input), query);

    Ok((0..count)
        .map(|value| {
            let made = TrackedValue::new_in(query, value, value).key();
            query.detach(made)
        })
        .collect())
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_tracked_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, TrackedValue<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(TrackedValue::value_in(query.slotted(tracked), query))
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn read_untracked_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, TrackedValue<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(*TrackedValue::index_in(query.slotted(tracked), query))
}

/// What is counted of a case: its setup is not.
#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

/// One case to a process, as one storage is: the first argument is the case, and the second, where it has one, a number.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str).expect("a case") {
        "input_field_read_many" => input_field_read_many(),
        "interned_field_read_many" => interned_field_read_many(),
        "tracked_field_read_many" => tracked_field_read_many(),
        "untracked_field_read_many" => untracked_field_read_many(),
        other => panic!("unknown case {other}"),
    }
}
