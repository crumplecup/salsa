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
fn abs_float<'db, 'b>(query: &Query<'db, 'b, impl Needs>, input: Branded<'db, 'b, Input>) -> f32 {
    let number = Input::number_in(query.slotted(input), query);
    query.db().push_log(format!("abs_float({number})"));
    number.abs() as f32
}

#[salsa::tracked(returns(copy))]
fn derived<'db, 'b>(query: &Query<'db, 'b, impl Needs>, input: Branded<'db, 'b, Input>) -> u32 {
    let x = *abs_float::in_query(query, input);
    query.db().push_log("derived".to_string());
    x as u32
}

fn run(db: &LoggerDatabase, input: Input) -> u32 {
    salsa::with_session(db, |session| {
        derived::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap()
}

#[test]
fn invoke() {
    let mut db = LoggerDatabase::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Input::new_in(session, 5).key())
    })
    .unwrap()
    .to_db(&db)
    .unwrap();
    let x = run(&db, input);
    assert_eq!(x, 5);

    input.set_number(&mut db).to(-5);

    // Derived should re-execute even the result of `abs_float` is the same.
    let x = run(&db, input);
    assert_eq!(x, 5);

    db.assert_logs(expect![[r#"
        [
            "abs_float(5)",
            "derived",
            "abs_float(-5)",
            "derived",
        ]"#]]);
}
