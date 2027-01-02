//! Test that if field X of an input changes but not field Y,
//! functions that depend on X re-execute, but those depending only on Y do not
//! compiles and executes successfully.
#![allow(dead_code)]

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::Setter;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<result_depends_on_x>
    + salsa::Has<result_depends_on_y>
{
}

common::logger_database!(jars(MyInput, result_depends_on_x, result_depends_on_y));

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    x: u32,
    #[returns(copy)]
    y: u32,
}

#[salsa::tracked(returns(copy))]
fn result_depends_on_x<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("result_depends_on_x({:?})", input.id()));
    Ok(MyInput::x_in(query.slotted(input), query) + 1)
}

#[salsa::tracked(returns(copy))]
fn result_depends_on_y<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("result_depends_on_y({:?})", input.id()));
    Ok(MyInput::y_in(query.slotted(input), query) - 1)
}

#[test]
fn execute() {
    // result_depends_on_x = x + 1
    // result_depends_on_y = y - 1

    let (mut db, mut outside) = LoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 22, 33).key();
            session.detach(made)
        })
        .unwrap();
    let x = |outside: &mut salsa::Outside<LoggerDatabase>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                result_depends_on_x::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    let y = |outside: &mut salsa::Outside<LoggerDatabase>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                result_depends_on_y::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    assert_eq!(x(&mut outside, &db), 23);
    db.assert_logs(expect![[r#"
        [
            "result_depends_on_x(Id(0))",
        ]"#]]);

    assert_eq!(y(&mut outside, &db), 32);
    db.assert_logs(expect![[r#"
        [
            "result_depends_on_y(Id(0))",
        ]"#]]);

    MyInput::set_x(&mut outside, input, &mut db).unwrap().to(23);

    // input x changes, so result depends on x needs to be recomputed;
    assert_eq!(x(&mut outside, &db), 24);
    db.assert_logs(expect![[r#"
        [
            "result_depends_on_x(Id(0))",
        ]"#]]);

    // input y is the same, so result depends on y
    // does not need to be recomputed;
    assert_eq!(y(&mut outside, &db), 32);
    db.assert_logs(expect!["[]"]);
}
