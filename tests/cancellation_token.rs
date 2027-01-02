//! Test that `DeriveWithDb` is correctly derived.

mod common;

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Barrier,
    thread,
};

use expect_test::expect;
use salsa::{Cancelled, Database};

use crate::common::LogDatabase;

trait Needs:
    salsa::Database
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<a>
    + salsa::Has<b>
    + salsa::Has<panicking_cycle_query>
    + salsa::Has<uncancelled_query>
    + salsa::Has<cancel_after_cycle_panic>
    + salsa::Has<cancel_before_nested_cycle_panic>
{
}

common::logger_database!(jars(
    MyInput,
    a,
    b,
    panicking_cycle_query,
    uncancelled_query,
    cancel_after_cycle_panic,
    cancel_before_nested_cycle_panic
));
common::event_logger_database!(jars(
    MyInput,
    a,
    b,
    panicking_cycle_query,
    uncancelled_query,
    cancel_after_cycle_panic,
    cancel_before_nested_cycle_panic
));

impl Needs for LoggerDatabase {}

impl Needs for EventLoggerDatabase {}

#[salsa::input(debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

/// What a query gives, asked of a database that may be cancelled: the cancellation is the error. The keys are structs of the
/// database, which the session admits.
macro_rules! ask_cancellable {
    ($outside:expr, $db:expr, $query:ident $(, $key:expr)*) => {
        // The value is taken once the session says it was not cancelled: a cancelled read gives an error.
        $outside.session($db, |session| {
            $query::in_session(session $(, session.attach($key).unwrap())*)
        })
        .map(|got| got.unwrap())
    };
}

/// What a query gives, asked of a database. A cancellation unwinds as it does in a query.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident $(, $key:expr)*) => {
        match ask_cancellable!($outside, $db, $query $(, $key)*) {
            Ok(value) => value,
            Err(cancelled) => std::panic::resume_unwind(Box::new(cancelled)),
        }
    };
}

#[salsa::tracked(returns(copy))]
fn a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    BARRIER.wait();
    BARRIER2.wait();
    Ok(*b::in_query(query, input)?)
}
#[salsa::tracked(returns(copy))]
fn b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyInput::field_in(query.slotted(input), query))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn panicking_cycle_query<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    panic!("boom")
}

#[salsa::tracked(returns(copy))]
fn uncancelled_query<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(1)
}

#[salsa::tracked(returns(copy))]
fn cancel_after_cycle_panic<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    assert!(
        catch_unwind(AssertUnwindSafe(
            || *panicking_cycle_query::in_query(query).unwrap()
        ))
        .is_err()
    );
    query.db().cancellation_token().cancel();
    Ok(*uncancelled_query::in_query(query)?)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn cancel_before_nested_cycle_panic<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    query.db().cancellation_token().cancel();
    let panic = catch_unwind(AssertUnwindSafe(|| {
        *panicking_cycle_query::in_query(query).unwrap()
    }))
    .unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"boom"));
    Ok(*uncancelled_query::in_query(query)?)
}

static BARRIER: Barrier = Barrier::new(2);
static BARRIER2: Barrier = Barrier::new(2);

#[test]
fn cancellation_token() {
    let (db, mut outside) = EventLoggerDatabase::open();
    let token = db.cancellation_token();
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 22).key();
            session.detach(made)
        })
        .unwrap();
    let res = thread::scope(|s| {
        s.spawn(|| {
            BARRIER.wait();
            token.cancel();
            BARRIER2.wait();
        });
        ask_cancellable!(outside, &db, a, input)
    });
    assert!(matches!(res, Err(Cancelled::Local)), "{res:?}");
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: a(Id(0)) }",
            "WillCheckCancellation",
        ]"#]]);
    thread::spawn(|| {
        BARRIER.wait();
        BARRIER2.wait();
    });
    ask!(outside, &db, a, input);
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: a(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: b(Id(0)) }",
        ]"#]]);
}

#[test]
fn a_request_to_cancel_does_not_outlast_the_session_that_it_was_made_in() {
    let (db, mut outside) = LoggerDatabase::open();
    let token = db.cancellation_token();

    outside
        .session(&db, |_session| {
            token.cancel();
            assert!(token.is_cancelled());
        })
        .unwrap();
    assert!(!token.is_cancelled());
}

#[test]
fn a_session_of_another_handle_opened_in_a_session_is_cancelled_alone() {
    let (outer, mut outside) = LoggerDatabase::open();
    let inner = outer.clone();
    let mut inner_outside = outside.another();

    let got = outside.session(&outer, |_session| {
        inner.cancellation_token().cancel();
        let result = ask_cancellable!(inner_outside, &inner, uncancelled_query);
        assert!(matches!(result, Err(Cancelled::Local)));
        assert!(!inner.cancellation_token().is_cancelled());
    });
    // The session of the other handle was a task of its own: what it raised is not the outer session's.
    assert!(got.is_ok(), "{got:?}");
    assert_eq!(ask!(outside, &outer, uncancelled_query), 1);
}

#[test]
fn cancellation_is_restored_after_cycle_panic() {
    let (db, mut outside) = LoggerDatabase::open();
    let result = ask_cancellable!(outside, &db, cancel_after_cycle_panic);
    assert!(matches!(result, Err(Cancelled::Local)), "{result:?}");
}

#[test]
fn nested_cycle_panic_defers_cancellation_until_outer_query_returns() {
    let (db, mut outside) = LoggerDatabase::open();
    let mut inner = outside.another();
    let got = outside.session(&db, |outer| {
        let first = outer
            .nested(&mut inner, |session| {
                cancel_before_nested_cycle_panic::in_session(session)
            })
            .map(|got| got.unwrap());
        assert_eq!(first, Ok(1));
        let second = outer
            .nested(&mut inner, |session| uncancelled_query::in_session(session))
            .map(|got| got.unwrap());
        assert!(matches!(second, Err(Cancelled::Local)), "{second:?}");
    });
    // What the session inside raised is raised in the one around it.
    assert!(matches!(got, Err(Cancelled::Local)), "{got:?}");
}

#[test]
fn a_nested_session_does_not_end_the_cancellation_of_the_one_around_it() {
    let (db, mut outside) = LoggerDatabase::open();
    let mut inner = outside.another();
    let token = db.cancellation_token();

    outside
        .session(&db, |outer| {
            outer.nested(&mut inner, |_session| token.cancel()).unwrap();
            assert!(token.is_cancelled());
        })
        .unwrap();

    assert!(!token.is_cancelled());
    // Nothing runs any more, so another handle runs a session without a change being asked for.
    let other = db.clone();
    outside.session(&other, |_session| ()).unwrap();
}
