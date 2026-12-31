//! Initializers can depend on provisional results from an already established cycle.
//!
//! This pattern is strongly discouraged, but occurs in real-world code, including ty's annotation
//! inference. This test preserves support for that existing usage.
//!
//! `outer` calls itself first, installing an initial value read from `input.value`, then calls
//! `inner`. `inner` also calls itself; its initializer reads the provisional value of `outer`.
//! This records a dependency inside an initializer while the outer query is still running.
//!
//! That dependency must be flattened to `outer`'s underlying inputs. Otherwise, later cycle
//! completion copies the unflattened dependency on `outer` back into `outer`'s own dependencies.
//! Validation in the next revision then encounters a cycle and reexecutes both query bodies.
//!
//! A synthetic write advances the revision without changing the input. With flattened
//! dependencies, validation can reuse both results and the log stays empty. Without flattening,
//! the returned value is still `42`, but the log contains `outer` and `inner`, failing the assertion.

use salsa::{Database, Durability};

use crate::common::LogDatabase;

mod common;

trait Needs:
    salsa::Database + LogDatabase + salsa::Has<Input> + salsa::Has<outer> + salsa::Has<inner>
{
}

common::logger_database!(jars(Input, outer, inner));

impl Needs for LoggerDatabase {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = |query: &mut salsa::Query<'_, '_, '_, _, salsa::Anyone, salsa::Owns>, _, _, input: Input| Input::value_in(query.slotted(query.adopt(input).unwrap()), query))]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    query.db().push_log("outer".to_owned());
    // Establish a provisional value before entering the inner cycle.
    outer::in_query(query, input)?;
    Ok(*inner::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial = |query: &mut salsa::Query<'_, '_, '_, _, salsa::Anyone, salsa::Owns>, _, _, input: Input| *outer::in_query(query, query.adopt(input).unwrap()).unwrap())]
fn inner<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    query.db().push_log("inner".to_owned());
    Ok(*inner::in_query(query, input)?)
}

#[test]
fn initializer_can_read_an_existing_provisional_value() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 42).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                outer::in_session(session, session.attach::<Input>(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(run(&mut outside, &db), 42);
    db.clear_logs();
    db.synthetic_write(&mut outside, Durability::LOW);
    assert_eq!(run(&mut outside, &db), 42);
    db.assert_logs(expect_test::expect![[r"[]"]]);
}
