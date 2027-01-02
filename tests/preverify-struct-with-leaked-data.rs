//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.

use std::cell::Cell;

use common::LogDatabase;
use expect_test::expect;
mod common;
use salsa::Setter;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = EventLoggerDatabase>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<function>
    + salsa::Has<counter_field>
{
}

common::event_logger_database!(jars(MyInput, MyTracked<'static>, function, counter_field));

impl Needs for EventLoggerDatabase {}

thread_local! {
    static COUNTER: Cell<usize> = const { Cell::new(0) };
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field1: u32,
    #[returns(copy)]
    field2: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[tracked]
    #[returns(copy)]
    counter: usize,
}

#[salsa::tracked(returns(copy))]
fn function<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(usize, usize), salsa::Stopped> {
    let input = query.slotted(input);

    // Read input 1
    let _field1 = MyInput::field1_in(input, query);

    // **BAD:** Leak in the value of the counter non-deterministically
    let counter = COUNTER.with(|c| c.get());

    // Create the tracked struct, which (from salsa's POV), only depends on field1;
    // but which actually depends on the leaked value.
    let tracked = MyTracked::new_in(query, counter);

    // Read the tracked field
    let result = *counter_field::in_query(query, tracked.slotted().key())?;

    // Read input 2. This will cause us to re-execute on revision 2.
    let _field2 = MyInput::field2_in(input, query);

    Ok((result, MyTracked::counter_in(tracked.slotted(), query)))
}

#[salsa::tracked(returns(copy))]
fn counter_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(MyTracked::counter_in(query.slotted(tracked), query))
}

#[test]
fn test_leaked_inputs_ignored() {
    let (mut db, mut outside) = EventLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 10, 20).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &EventLoggerDatabase| {
        outside
            .session(db, |session| {
                function::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };

    let result_in_rev_1 = run(&mut outside, &db);
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: counter_field(Id(80)) }",
        ]"#]]);
    assert_eq!(result_in_rev_1, (0, 0));

    // Modify field2 so that `function` is seen to have changed --
    // but only *after* the tracked struct is created.
    MyInput::set_field2(&mut outside, input, &mut db)
        .unwrap()
        .to(30);

    // Also modify the thread-local counter
    COUNTER.with(|c| c.set(100));

    let result_in_rev_2 = run(&mut outside, &db);
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "DidValidateMemoizedValue { database_key: counter_field(Id(80)) }",
            "WillExecute { database_key: function(Id(0)) }",
            "WillCheckCancellation",
        ]"#]]);

    // Because salsa does not see any way for the tracked
    // struct to have changed, it will re-use the cached return value
    // from `counter_field` (`0`). This in turn "locks" the cached
    // struct so that the new value of 100 is ignored.
    //
    // Contrast with preverify-struct-with-leaked-data-2.rs.
    assert_eq!(result_in_rev_2, (0, 0));
}
