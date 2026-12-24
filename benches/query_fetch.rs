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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

// Use many independent root query keys so each benchmark measures a batch of the same path
// instead of a single tiny query fetch dominated by loop and harness noise.
const ROOTS: usize = 256;

fn main() {
    divan::main();
}

/// Fetches cached query results in the same revision (fetch_hot)
#[divan::bench]
fn cached_same_revision(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let inputs = inputs(&db, Durability::LOW);
            let expected = compute_roots(&db, &inputs);

            (db, inputs, expected)
        })
        .bench_local_refs(|(db, inputs, expected)| {
            let sum = compute_roots(db, inputs);
            assert_eq!(black_box(sum), *expected);
        });
}

/// Fetches cached results whose memo slot depends on the concrete input type.
#[divan::bench]
fn cached_same_revision_supertype(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let inputs: Vec<_> = (0..ROOTS)
                .map(|value| {
                    salsa::with_session(&db, |session| {
                        if value % 2 == 0 {
                            SupertypeInput::A(
                                session
                                    .detach(QueryInput::new_in(session, value).key())
                                    .to_db(&db)
                                    .unwrap(),
                            )
                        } else {
                            SupertypeInput::B(
                                session
                                    .detach(OtherQueryInput::new_in(session, value).key())
                                    .to_db(&db)
                                    .unwrap(),
                            )
                        }
                    })
                    .unwrap()
                })
                .collect();
            // Populate the memo for every key of both variants before timing.
            let expected = compute_supertype_roots(&db, &inputs);

            (db, inputs, expected)
        })
        .bench_local_refs(|(db, inputs, expected)| {
            let sum = compute_supertype_roots(db, inputs);
            assert_eq!(black_box(sum), *expected);
        });
}

/// Executes a cold query without a cached value.
#[divan::bench]
fn cold_execute(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let db = TestDb::default();
            warm_db(&db);
            let inputs = inputs(&db, Durability::LOW);
            let expected = expected_sum();

            (db, inputs, expected)
        })
        .bench_local_refs(|(db, inputs, expected)| {
            let sum = compute_roots(db, inputs);
            assert_eq!(black_box(sum), *expected);
        });
}

/// Deeply verifies cached memos after an unrelated same-durability revision.
#[divan::bench]
fn deep_verify_memo(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            warm_db(&db);
            let inputs = inputs(&db, Durability::LOW);
            let expected = compute_roots(&db, &inputs);
            db.synthetic_write(Durability::LOW);

            (db, inputs, expected)
        })
        .bench_local_refs(|(db, inputs, expected)| {
            let sum = compute_roots(db, inputs);
            assert_eq!(black_box(sum), *expected);
        });
}

/// Deeply verifies cached memos, finds changed inputs, and re-executes the query tree.
#[divan::bench]
fn deep_verify_then_execute(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            warm_db(&db);
            let inputs = inputs(&db, Durability::LOW);
            let old_expected = compute_roots(&db, &inputs);
            assert_eq!(black_box(old_expected), expected_sum());

            for (value, input) in inputs.iter().copied().enumerate() {
                input.set_value(black_box(&mut db)).to(black_box(value * 2));
            }

            (db, inputs, expected_sum_doubled_values())
        })
        .bench_local_refs(|(db, inputs, expected)| {
            let sum = compute_roots(db, inputs);
            assert_eq!(black_box(sum), *expected);
        });
}

/// Fetches cached query trees whose inputs outlive a lower-durability revision.
#[divan::bench]
fn validate_high_durability(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let mut db = TestDb::default();
            warm_db(&db);
            let inputs = inputs(&db, Durability::HIGH);
            let expected = compute_roots(&db, &inputs);
            db.synthetic_write(Durability::LOW);

            (db, inputs, expected)
        })
        .bench_local_refs(|(db, inputs, expected)| {
            let sum = compute_roots(db, inputs);
            assert_eq!(black_box(sum), *expected);
        });
}

fn inputs(db: &TestDb, durability: Durability) -> Vec<QueryInput> {
    salsa::with_session(db, |session| {
        (0..ROOTS)
            .map(|value| {
                session
                    .detach(
                        QueryInput::builder(value)
                            .durability(durability)
                            .new_in(session)
                            .key(),
                    )
                    .to_db(db)
                    .unwrap()
            })
            .collect()
    })
    .unwrap()
}

fn compute_roots(db: &TestDb, inputs: &[QueryInput]) -> usize {
    salsa::with_session(black_box(db), |session| {
        let mut sum = 0;

        for input in inputs.iter().copied() {
            sum += root::in_session(session, session.adopt(black_box(input)).unwrap());
        }

        sum
    })
    .unwrap()
}

fn compute_supertype_roots(db: &TestDb, inputs: &[SupertypeInput]) -> usize {
    salsa::with_session(black_box(db), |session| {
        let mut sum = 0;

        for input in inputs.iter().copied() {
            sum += supertype_root::in_session(session, session.adopt(black_box(input)).unwrap());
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

fn warm_db(db: &TestDb) {
    let value = salsa::with_session(black_box(db), |session| {
        let input = WarmupInput::new_in(session, black_box(13)).key();
        warmup_query::in_session(session, input)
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, WarmupInput>,
) -> usize {
    WarmupInput::value_in(query.slotted(input), query)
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
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, SupertypeInput>,
) -> usize {
    match SupertypeInput::split(input, query) {
        SupertypeInputSplit::A(input) => QueryInput::value_in(query.slotted(input), query),
        SupertypeInputSplit::B(input) => OtherQueryInput::value_in(query.slotted(input), query),
    }
}

/// Root of a 7-query tree with 10 dependency edges per input:
/// root -> 2 branches -> 4 leaves -> 4 input field reads.
#[salsa::tracked(returns(copy))]
#[inline(never)]
fn root<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    *branch_a::in_query(query, input) + *branch_b::in_query(query, input)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn branch_a<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    *leaf_a1::in_query(query, input) + *leaf_a2::in_query(query, input)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn branch_b<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    *leaf_b1::in_query(query, input) + *leaf_b2::in_query(query, input)
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_a1<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    QueryInput::value_in(query.slotted(input), query) + 1
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_a2<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    QueryInput::value_in(query.slotted(input), query) + 2
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_b1<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    QueryInput::value_in(query.slotted(input), query) + 3
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn leaf_b2<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, QueryInput>,
) -> usize {
    QueryInput::value_in(query.slotted(input), query) + 4
}
