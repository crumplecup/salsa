//! Test that if field X of a tracked struct changes but not field Y,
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
    + salsa::Identity<Is = LoggerDatabase>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<final_result_depends_on_x>
    + salsa::Has<final_result_depends_on_y>
    + salsa::Has<intermediate_result>
{
}

common::logger_database!(
    jars(
        MyInput,
        MyTracked<'static>,
        final_result_depends_on_x,
        final_result_depends_on_y,
        intermediate_result,
    )
);

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn final_result_depends_on_x<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("final_result_depends_on_x({:?})", input.id()));
    let tracked = *intermediate_result::in_query(query, input)?;
    let made = query.attach::<MyTracked<'static>>(tracked).unwrap();
    let tracked = query.slotted(made);
    Ok(MyTracked::x_in(tracked, query) * 2)
}

#[salsa::tracked(returns(copy))]
fn final_result_depends_on_y<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("final_result_depends_on_y({:?})", input.id()));
    let tracked = *intermediate_result::in_query(query, input)?;
    let made = query.attach::<MyTracked<'static>>(tracked).unwrap();
    let tracked = query.slotted(made);
    Ok(MyTracked::y_in(tracked, query) * 2)
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[tracked]
    #[returns(copy)]
    x: u32,
    #[tracked]
    #[returns(copy)]
    y: u32,
}

#[salsa::tracked(returns(copy))]
fn intermediate_result<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, LoggerDatabase>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, field.div_ceil(2), field / 2)
            .slotted()
            .key();
        query.detach(made)
    })
}

#[test]
fn execute() {
    // x = (input.field + 1) / 2
    // y = input.field / 2
    // final_result_depends_on_x = x * 2 = (input.field + 1) / 2 * 2
    // final_result_depends_on_y = y * 2 = input.field / 2 * 2

    let (mut db, mut outside) = LoggerDatabase::open();

    // intermediate results:
    // x = (22 + 1) / 2 = 11
    // y = 22 / 2 = 11
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 22).key();
            session.detach(made)
        })
        .unwrap();
    let x = |outside: &mut salsa::Outside<LoggerDatabase>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    final_result_depends_on_x::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };
    let y = |outside: &mut salsa::Outside<LoggerDatabase>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    final_result_depends_on_y::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    assert_eq!(x(&mut outside, &db), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result_depends_on_x(Id(0))",
        ]"#]]);

    assert_eq!(y(&mut outside, &db), 22);
    db.assert_logs(expect![[r#"
        [
            "final_result_depends_on_y(Id(0))",
        ]"#]]);

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(23);

    // x = (23 + 1) / 2 = 12
    // Intermediate result x changes, so final result depends on x
    // needs to be recomputed;
    assert_eq!(x(&mut outside, &db), 24);
    db.assert_logs(expect![[r#"
        [
            "final_result_depends_on_x(Id(0))",
        ]"#]]);

    // y = 23 / 2 = 11
    // Intermediate result y is the same, so final result depends on y
    // does not need to be recomputed;
    assert_eq!(y(&mut outside, &db), 22);
    db.assert_logs(expect!["[]"]);
}
