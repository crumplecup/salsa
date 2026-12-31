use expect_test::expect;
mod common;
use common::LogDatabase;
use salsa::Database;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_fn>
    + salsa::Has<tracked_fn_specify_twice>
    + salsa::Has<tracked_fn_extra>
{
}

common::logger_database!(
    jars(MyInput, MyTracked<'static>, tracked_fn, tracked_fn_specify_twice, tracked_fn_extra)
);

impl Needs for LoggerDatabase {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(debug)]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let slot = query.slotted(input);
    query.db().push_log(format!("tracked_fn({:?})", slot.id()));
    let t = {
        let arg = MyInput::field_in(slot, query) * 2;
        MyTracked::new_in(query, arg)
    };
    tracked_fn_extra::specify_in(query, t, 2222);
    Ok(*tracked_fn_extra::in_query(query, t.slotted().key())?)
}

#[salsa::tracked(returns(copy))]
fn tracked_fn_specify_twice<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    let t = {
        let arg = MyInput::field_in(query.slotted(input), query) * 2;
        MyTracked::new_in(query, arg)
    };
    tracked_fn_extra::specify_in(query, t, 1111);
    tracked_fn_extra::specify_in(query, t, 2222);
    Ok(())
}

#[salsa::tracked(returns(copy), specify)]
fn tracked_fn_extra<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("tracked_fn_extra({:?})", input.id()));
    Ok(0)
}

fn new_input(
    outside: &mut salsa::Outside<LoggerDatabase>,
    db: &LoggerDatabase,
    field: u32,
) -> salsa::Detached<MyInput, LoggerDatabase> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

#[test]
fn execute() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = new_input(&mut outside, &db, 22);
    let run = |outside: &mut salsa::Outside<_>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    tracked_fn::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), 2222);
    db.assert_logs(expect![[r#"
        [
            "tracked_fn(Id(0))",
        ]"#]]);

    // A "synthetic write" causes the system to act *as though* some
    // input of durability `durability` has changed.
    db.synthetic_write(&mut outside, salsa::Durability::LOW);

    // Re-run the query on the original input. Nothing re-executes!
    assert_eq!(run(&mut outside, &db), 2222);
    db.assert_logs(expect!["[]"]);
}

#[test]
#[should_panic(expected = "cannot call `specify` twice for the same key in one query execution")]
fn specify_twice_panics() {
    let (db, mut outside) = LoggerDatabase::open();
    let input = new_input(&mut outside, &db, 22);
    outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                tracked_fn_specify_twice::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();
}
