mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::{Branded, Query, Setter as _};

trait Needs:
    salsa::Database + LogDatabase + salsa::Has<Input> + salsa::Has<abs_float> + salsa::Has<derived>
{
}

common::logger_database!(jars(Input, abs_float, derived));

impl Needs for LoggerDatabase {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    number: i16,
}

#[salsa::tracked(returns(copy), no_eq)]
fn abs_float<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, Input>,
) -> Result<f32, salsa::Stopped> {
    let number = Input::number_in(query.slotted(input), query);
    query.db().push_log(format!("abs_float({number})"));
    Ok(number.abs() as f32)
}

#[salsa::tracked(returns(copy))]
fn derived<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let x = *abs_float::in_query(query, input)?;
    query.db().push_log("derived".to_string());
    Ok(x as u32)
}

fn run(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    input: salsa::Detached<Input, LoggerDatabase>,
) -> u32 {
    outside
        .session(db, |session| {
            derived::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn invoke() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 5).key();
            session.detach(made)
        })
        .unwrap();
    let x = run(&mut outside, &db, input);
    assert_eq!(x, 5);

    Input::set_number(&mut outside, input, &mut db)
        .unwrap()
        .to(-5);

    // Derived should re-execute even the result of `abs_float` is the same.
    let x = run(&mut outside, &db, input);
    assert_eq!(x, 5);

    db.assert_logs(expect![[r#"
        [
            "abs_float(5)",
            "derived",
            "abs_float(-5)",
            "derived",
        ]"#]]);
}
