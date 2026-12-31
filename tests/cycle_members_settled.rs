//! A cycle is published as a whole: when its head converges, every member it reached is final, whether anything reads it again or
//! not. A member left provisional would be computed again in the next revision, where a final one is only verified.

mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::{Database, Durability};

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<head> + salsa::Has<member> {}

common::execute_validate_logger_database!(jars(Input, head, member));

impl Needs for ExecuteValidateLoggerDatabase {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    most: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn head<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let most = Input::most_in(query.slotted(input), query);
    Ok((*member::in_query(query, input)? + 1).min(most))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn member<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*head::in_query(query, input)?)
}

#[test]
fn a_member_that_nothing_read_again_is_verified_and_not_run() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 2).key();
            session.detach(made)
        })
        .unwrap();

    let ask_head = |outside: &mut salsa::Outside<ExecuteValidateLoggerDatabase>,
                    db: &ExecuteValidateLoggerDatabase| {
        outside
            .session(db, |session| {
                head::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    let ask_member = |outside: &mut salsa::Outside<ExecuteValidateLoggerDatabase>,
                      db: &ExecuteValidateLoggerDatabase| {
        outside
            .session(db, |session| {
                member::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    assert_eq!(ask_head(&mut outside, &db), 2);
    db.clear_logs();

    // Nothing that the cycle reads changes.
    db.synthetic_write(&mut outside, Durability::LOW);
    assert_eq!(ask_member(&mut outside, &db), 2);

    db.assert_logs(expect![[r#"
        [
            "salsa_event(DidValidateMemoizedValue { database_key: member(Id(0)) })",
        ]"#]]);
}
