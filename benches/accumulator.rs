use std::hint::black_box;

use salsa::Accumulator;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Diagnostic>
    + salsa::Has<Expression<'static>>
    + salsa::Has<root>
    + salsa::Has<infer_expression>
{
}

#[salsa::db(jars(Input, Diagnostic, Expression<'static>, root, infer_expression))]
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

const INPUTS: usize = 128;

fn main() {
    divan::main();
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    expressions: usize,
}

#[allow(dead_code)]
#[salsa::accumulator]
struct Diagnostic(String);

#[salsa::interned]
struct Expression<'db> {
    #[returns(copy)]
    number: usize,
}

#[salsa::tracked(returns(deref))]
#[inline(never)]
fn root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Vec<usize>, salsa::Stopped> {
    (0..Input::expressions_in(query.slotted(input), query))
        .map(|i| {
            {
                let arg = Expression::new_in(query, i).key();
                infer_expression::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .collect::<Result<Vec<_>, salsa::Stopped>>()
}

#[salsa::tracked(returns(copy))]
#[inline(never)]
fn infer_expression<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    expression: salsa::Branded<'db, 'b, Expression<'db>>,
) -> Result<usize, salsa::Stopped> {
    let number = Expression::number_in(query.slotted(expression), query);

    if number.is_multiple_of(10) {
        Diagnostic(format!("Number is {number}")).accumulate_in(query);
    }

    if number != 0 && number.is_multiple_of(2) {
        let sub_expression = Expression::new_in(query, number / 2).key();
        let _ = infer_expression::in_query(query, sub_expression)?;
    }

    Ok(number)
}

/// Collects accumulated diagnostics from cached query results.
#[divan::bench(name = "benches::accumulator::accumulator")]
fn accumulator(bencher: divan::Bencher) {
    bencher
        .with_inputs(|| {
            let (db, mut outside) = TestDb::open();
            let expressions = 1_000;
            let expected_diagnostics = expressions / 10;
            let inputs = outside
                .session(&db, |session| {
                    (0..INPUTS)
                        .map(|_| {
                            let made = Input::new_in(session, black_box(expressions)).key();
                            session.detach(made)
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap();

            // Pre-warm
            for input in inputs.iter().copied() {
                outside
                    .session(black_box(&db), |session| {
                        let result = {
                            let arg = session.attach(black_box(input)).unwrap();
                            root::in_session(session, arg)
                        }
                        .unwrap();
                        assert!(!black_box(result).is_empty());
                    })
                    .unwrap();
            }

            (db, outside, inputs, expected_diagnostics)
        })
        .bench_local_refs(|(db, outside, inputs, expected_diagnostics)| {
            // Measure the cost of collecting accumulators ignoring the cost of running the
            // query itself.
            for input in inputs.iter().copied() {
                outside
                    .session(black_box(&*db), |session| {
                        let input = session.attach(black_box(input)).unwrap();
                        let diagnostics =
                            root::accumulated_in::<Diagnostic, _>(session, input).unwrap();
                        assert_eq!(black_box(diagnostics).len(), *expected_diagnostics);
                    })
                    .unwrap();
            }
        });
}
