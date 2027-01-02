//! Fetching queries: cached, verified, and run.
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument, and its number, where it has one, the second.
//! The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the timed part alone.

use std::hint::black_box;

use salsa::{Database, Durability, Setter};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<WarmupInput>
    + salsa::Has<QueryInput>
    + salsa::Has<OtherQueryInput>
    + salsa::Has<warmup_query>
    + salsa::Has<supertype_root>
    + salsa::Has<root>
    + salsa::Has<branch_a>
    + salsa::Has<branch_b>
    + salsa::Has<leaf_a1>
    + salsa::Has<leaf_a2>
    + salsa::Has<leaf_b1>
    + salsa::Has<leaf_b2>
{
}

#[salsa::db(jars(
    WarmupInput,
    QueryInput,
    OtherQueryInput,
    warmup_query,
    supertype_root,
    root,
    branch_a,
    branch_b,
    leaf_a1,
    leaf_a2,
    leaf_b1,
    leaf_b2
))]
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

// Use many independent root query keys so each benchmark measures a batch of the same path
// instead of a single tiny query fetch dominated by loop and harness noise.
const ROOTS: usize = 256;

/// Fetches cached query results in the same revision (fetch_hot)
fn cached_same_revision() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs = inputs(&mut outside, &db, Durability::LOW);
        let expected = compute_roots(&mut outside, &db, &inputs);

        (db, outside, inputs, expected)
    };
    let (db, outside, inputs, expected) = &mut state;
    timed(|| {
        let sum = compute_roots(outside, db, inputs);
        assert_eq!(black_box(sum), *expected);
    });
}

/// Fetches cached results whose memo slot depends on the concrete input type.
fn cached_same_revision_supertype() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs: Vec<_> = (0..ROOTS)
            .map(|value| {
                outside
                    .session(&db, |session| {
                        if value % 2 == 0 {
                            {
                                let made = QueryInput::new_in(session, value).key();
                                session.detach(made)
                            }
                            .widen::<SupertypeInput>()
                            .any()
                        } else {
                            {
                                let made = OtherQueryInput::new_in(session, value).key();
                                session.detach(made)
                            }
                            .widen::<SupertypeInput>()
                            .any()
                        }
                    })
                    .unwrap()
            })
            .collect();
        // Populate the memo for every key of both variants before timing.
        let expected = compute_supertype_roots(&mut outside, &db, &inputs);

        (db, outside, inputs, expected)
    };
    let (db, outside, inputs, expected) = &mut state;
    timed(|| {
        let sum = compute_supertype_roots(outside, db, inputs);
        assert_eq!(black_box(sum), *expected);
    });
}

/// Executes a cold query without a cached value.
fn cold_execute() {
    let mut state = {
        let (db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs = inputs(&mut outside, &db, Durability::LOW);
        let expected = expected_sum();

        (db, outside, inputs, expected)
    };
    let (db, outside, inputs, expected) = &mut state;
    timed(|| {
        let sum = compute_roots(outside, db, inputs);
        assert_eq!(black_box(sum), *expected);
    });
}

/// Deeply verifies cached memos after an unrelated same-durability revision.
fn deep_verify_memo() {
    let mut state = {
        let (mut db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs = inputs(&mut outside, &db, Durability::LOW);
        let expected = compute_roots(&mut outside, &db, &inputs);
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);

        (db, outside, inputs, expected)
    };
    let (db, outside, inputs, expected) = &mut state;
    timed(|| {
        let sum = compute_roots(outside, db, inputs);
        assert_eq!(black_box(sum), *expected);
    });
}

/// Deeply verifies cached memos, finds changed inputs, and re-executes the query tree.
fn deep_verify_then_execute() {
    let mut state = {
        let (mut db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs = inputs(&mut outside, &db, Durability::LOW);
        let old_expected = compute_roots(&mut outside, &db, &inputs);
        assert_eq!(black_box(old_expected), expected_sum());

        for (value, input) in inputs.iter().copied().enumerate() {
            QueryInput::set_value(&mut outside, input, black_box(&mut db))
                .unwrap()
                .to(black_box(value * 2));
        }

        (db, outside, inputs, expected_sum_doubled_values())
    };
    let (db, outside, inputs, expected) = &mut state;
    timed(|| {
        let sum = compute_roots(outside, db, inputs);
        assert_eq!(black_box(sum), *expected);
    });
}

/// Fetches cached query trees whose inputs outlive a lower-durability revision.
fn validate_high_durability() {
    let mut state = {
        let (mut db, mut outside) = TestDb::open();
        warm_db(&mut outside, &db);
        let inputs = inputs(&mut outside, &db, Durability::HIGH);
        let expected = compute_roots(&mut outside, &db, &inputs);
        db.synthetic_write(&mut outside, salsa::Changeable::LOW);

        (db, outside, inputs, expected)
    };
    let (db, outside, inputs, expected) = &mut state;
    timed(|| {
        let sum = compute_roots(outside, db, inputs);
        assert_eq!(black_box(sum), *expected);
    });
}

fn inputs(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    durability: Durability,
) -> Vec<salsa::Detached<QueryInput, TestDb>> {
    outside
        .session(db, |session| {
            (0..ROOTS)
                .map(|value| {
                    let made = QueryInput::builder(value)
                        .durability(durability)
                        .new_in(session)
                        .key();
                    session.detach(made)
                })
                .collect()
        })
        .unwrap()
}

fn compute_roots(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    inputs: &[salsa::Detached<QueryInput, TestDb>],
) -> usize {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0;

            for input in inputs.iter().copied() {
                sum +=
                    root::in_session(session, session.attach(black_box(input)).unwrap()).unwrap();
            }

            sum
        })
        .unwrap()
}

fn compute_supertype_roots(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    inputs: &[salsa::Detached<SupertypeInput, TestDb>],
) -> usize {
    outside
        .session(black_box(db), |session| {
            let mut sum = 0;

            for input in inputs.iter().copied() {
                sum +=
                    supertype_root::in_session(session, session.attach(black_box(input)).unwrap())
                        .unwrap();
            }

            sum
        })
        .unwrap()
}

fn expected_sum() -> usize {
    (0..ROOTS).map(expected_root).sum()
}

fn expected_sum_doubled_values() -> usize {
    (0..ROOTS).map(|value| expected_root(value * 2)).sum()
}

fn expected_root(value: usize) -> usize {
    4 * value + 10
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
struct QueryInput {
    #[returns(copy)]
    value: usize,
}

/// Only `supertype_root` has a memo slot on this input.
#[salsa::input]
struct OtherQueryInput {
    #[returns(copy)]
    value: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, salsa::Supertype)]
enum SupertypeInput {
    A(QueryInput),
    B(OtherQueryInput),
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn supertype_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, SupertypeInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(match SupertypeInput::split(input, query) {
        SupertypeInputSplit::A(input) => QueryInput::value_in(query.slotted(input), query),
        SupertypeInputSplit::B(input) => OtherQueryInput::value_in(query.slotted(input), query),
    })
}

/// Root of a 7-query tree with 10 dependency edges per input:
/// root -> 2 branches -> 4 leaves -> 4 input field reads.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(*branch_a::in_query(query, input)? + *branch_b::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn branch_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(*leaf_a1::in_query(query, input)? + *leaf_a2::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn branch_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(*leaf_b1::in_query(query, input)? + *leaf_b2::in_query(query, input)?)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_a1<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(QueryInput::value_in(query.slotted(input), query) + 1)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_a2<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(QueryInput::value_in(query.slotted(input), query) + 2)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_b1<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(QueryInput::value_in(query.slotted(input), query) + 3)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_b2<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> Result<usize, salsa::Stopped> {
    Ok(QueryInput::value_in(query.slotted(input), query) + 4)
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
        "cached_same_revision" => cached_same_revision(),
        "cached_same_revision_supertype" => cached_same_revision_supertype(),
        "cold_execute" => cold_execute(),
        "deep_verify_memo" => deep_verify_memo(),
        "deep_verify_then_execute" => deep_verify_then_execute(),
        "validate_high_durability" => validate_high_durability(),
        other => panic!("unknown case {other}"),
    }
}
