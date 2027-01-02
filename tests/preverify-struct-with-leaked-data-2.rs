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
    let slot = query.slotted(input);

    // Read input 1
    let _field1 = MyInput::field1_in(slot, query);

    // **BAD:** Leak in the value of the counter non-deterministically
    let counter = COUNTER.with(|c| c.get());

    // Create the tracked struct, which (from salsa's POV), only depends on field1;
    // but which actually depends on the leaked value.
    let tracked = MyTracked::new_in(query, counter);

    // Read the tracked field
    let kept = query.detach(tracked.slotted().key());
    let result = *counter_field::in_query(query, input, kept)?;

    // Read input 2. This will cause us to re-execute on revision 2.
    let _field2 = MyInput::field2_in(slot, query);

    Ok((result, MyTracked::counter_in(tracked.slotted(), query)))
}

#[salsa::tracked(returns(copy))]
fn counter_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
    tracked: salsa::Detached<MyTracked<'static>, EventLoggerDatabase>,
) -> Result<usize, salsa::Stopped> {
    // Read input 2. This will cause us to re-execute on revision 2.
    let _field2 = MyInput::field2_in(query.slotted(input), query);

    let made = query.attach::<MyTracked<'static>>(tracked).unwrap();
    let tracked = query.slotted(made);
    Ok(MyTracked::counter_in(tracked, query))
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
                {
                    let arg = session.attach(input).unwrap();
                    function::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    let result_in_rev_1 = run(&mut outside, &db);
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: function(Id(0)) }",
            "DidInternValue { key: counter_field::interned_arguments(Id(100)), revision: R1 }",
            "WillCheckCancellation",
            "WillExecute { database_key: counter_field(Id(100)) }",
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
            "DidValidateInternedValue { key: counter_field::interned_arguments(Id(100)), revision: R2 }",
            "WillCheckCancellation",
            "WillExecute { database_key: counter_field(Id(100)) }",
            "WillExecute { database_key: function(Id(0)) }",
            "WillCheckCancellation",
        ]"#]]);

    // Salsa will re-execute `counter_field` before re-executing
    // `function` since, from what it can see, no inputs have changed
    // before `counter_field` is called. This will read the field of
    // the tracked struct which means it will be *fixed* at `0`.
    // When we re-execute `counter_field` later, we ignore the new
    // value of 100 since the struct has already been read during
    // this revision.
    //
    // Contrast with preverify-struct-with-leaked-data.rs.
    assert_eq!(result_in_rev_2, (0, 0));
}
