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

impl Needs for Outer {}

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
    ($db:expr, $query:ident $(, $key:expr)*) => {
        salsa::with_session($db, |session| {
            $query::in_session(session $(, session.adopt($key).unwrap())*)
        })
    };
}

/// What a query gives, asked of a database. A cancellation unwinds as it does in a query.
macro_rules! ask {
    ($db:expr, $query:ident $(, $key:expr)*) => {
        match ask_cancellable!($db, $query $(, $key)*) {
            Ok(value) => value,
            Err(cancelled) => std::panic::resume_unwind(Box::new(cancelled)),
        }
    };
}

#[salsa::tracked(returns(copy))]
fn a<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> u32 {
    BARRIER.wait();
    BARRIER2.wait();
    *b::in_query(query, input)
}
#[salsa::tracked(returns(copy))]
fn b<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> u32 {
    MyInput::field_in(query.slotted(input), query)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn panicking_cycle_query<'db, 'b>(_query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    panic!("boom")
}

#[salsa::tracked(returns(copy))]
fn uncancelled_query<'db, 'b>(_query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    1
}

#[salsa::tracked(returns(copy))]
fn cancel_after_cycle_panic<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    assert!(catch_unwind(AssertUnwindSafe(|| *panicking_cycle_query::in_query(query))).is_err());
    query.db().cancellation_token().cancel();
    *uncancelled_query::in_query(query)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn cancel_before_nested_cycle_panic<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().cancellation_token().cancel();
    let panic =
        catch_unwind(AssertUnwindSafe(|| *panicking_cycle_query::in_query(query))).unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"boom"));
    *uncancelled_query::in_query(query)
}

static BARRIER: Barrier = Barrier::new(2);
static BARRIER2: Barrier = Barrier::new(2);

#[test]
fn cancellation_token() {
    let db = EventLoggerDatabase::default();
    let token = db.cancellation_token();
    let input = salsa::with_session(&db, |session| {
        session
            .detach(MyInput::new_in(session, 22).key())
            .to_db(&db)
            .unwrap()
    })
    .unwrap();
    let res = thread::scope(|s| {
        s.spawn(|| {
            BARRIER.wait();
            token.cancel();
            BARRIER2.wait();
        });
        ask_cancellable!(&db, a, input)
    });
    assert!(matches!(res, Err(Cancelled::Local)), "{res:?}");
    drop(res);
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
    ask!(&db, a, input);
    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: a(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: b(Id(0)) }",
        ]"#]]);
}

#[test]
fn reattaching_the_same_database_preserves_cancellation() {
    let db = LoggerDatabase::default();
    let token = db.cancellation_token();

    salsa::attach(&db, || {
        salsa::attach_allow_change(&db, || token.cancel());
        assert!(token.is_cancelled());
    });
    assert!(!token.is_cancelled());
}

#[salsa::db(jars(
    MyInput,
    a,
    b,
    panicking_cycle_query,
    uncancelled_query,
    cancel_after_cycle_panic,
    cancel_before_nested_cycle_panic
))]
#[derive(Default)]
#[repr(C)]
struct Outer {
    inner: LoggerDatabase,
    storage: salsa::Storage<Self>,
}

impl Database for Outer {}

impl crate::common::HasLogger for Outer {
    fn logger(&self) -> &crate::common::Logger {
        self.inner.logger()
    }
}

#[test]
#[should_panic(expected = "Cannot change database mid-query")]
fn attach_rejects_a_different_database_at_the_same_address() {
    let outer = Outer::default();
    salsa::attach(&outer, || salsa::attach(&outer.inner, || ()));
}

#[test]
#[should_panic(expected = "Cannot change database mid-query")]
fn memo_hit_rejects_a_different_database_at_the_same_address() {
    let outer = Outer::default();
    ask!(&outer.inner, uncancelled_query);
    salsa::attach(&outer, || ask!(&outer.inner, uncancelled_query));
}

#[test]
fn cancelled_switch_restores_the_outer_query_handle() {
    let outer = LoggerDatabase::default();
    let inner = outer.clone();

    salsa::attach(&outer, || {
        let result = salsa::attach_allow_change(&inner, || {
            inner.cancellation_token().cancel();
            ask_cancellable!(&inner, uncancelled_query)
        });
        assert!(matches!(result, Err(Cancelled::Local)));
        assert!(!inner.cancellation_token().is_cancelled());
        assert_eq!(ask!(&outer, uncancelled_query), 1);
    });
}

#[test]
fn switching_to_a_database_at_the_same_address() {
    let outer = Outer::default();
    let inner = &outer.inner;
    assert!(std::ptr::addr_eq(&outer, inner));

    let nonce = || salsa::with_attached_local(|local| std::ptr::from_ref(local) as usize).unwrap();
    salsa::attach(&outer, || {
        let outer_nonce = nonce();
        outer.cancellation_token().cancel();
        salsa::attach_allow_change(inner, || {
            // What is attached is the other database, though it is at the same address.
            assert!(nonce() != outer_nonce);
            inner.cancellation_token().cancel();
            assert!(inner.cancellation_token().is_cancelled());
        });
        assert!(!inner.cancellation_token().is_cancelled());
        assert!(nonce() == outer_nonce);
        assert!(outer.cancellation_token().is_cancelled());
    });
}

#[test]
fn cancellation_is_restored_after_cycle_panic() {
    let db = LoggerDatabase::default();
    let result = ask_cancellable!(&db, cancel_after_cycle_panic);
    assert!(matches!(result, Err(Cancelled::Local)), "{result:?}");
}

#[test]
fn nested_cycle_panic_defers_cancellation_until_outer_query_returns() {
    let db = LoggerDatabase::default();
    salsa::attach(&db, || {
        assert_eq!(ask!(&db, cancel_before_nested_cycle_panic), 1);
        let result = ask_cancellable!(&db, uncancelled_query);
        assert!(matches!(result, Err(Cancelled::Local)), "{result:?}");
    });
}

#[test]
fn nested_attachment_keeps_cancellation_until_outer_detach() {
    let db = LoggerDatabase::default();
    let view = &db;
    let token = db.cancellation_token();

    salsa::attach(view, || {
        salsa::attach(&db, || {
            salsa::attach_allow_change(view, || token.cancel());
            assert!(token.is_cancelled());
        });
        assert!(token.is_cancelled());
    });

    assert!(!token.is_cancelled());
    assert!(salsa::with_attached_local(|_| ()).is_none());
}

#[test]
#[should_panic(expected = "Cannot change database mid-query")]
fn nested_attachment_rejects_another_database() {
    #[salsa::db]
    #[derive(Default)]
    struct Another {
        storage: salsa::Storage<Self>,
    }

    impl salsa::Database for Another {}

    let db = LoggerDatabase::default();
    let other = Another::default();
    let view = &db;

    salsa::attach(view, || salsa::attach(&other, || ()));
}
