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

#[salsa::tracked(returns(copy))]
fn a(db: &impl Needs, input: MyInput) -> u32 {
    BARRIER.wait();
    BARRIER2.wait();
    b(db, input)
}
#[salsa::tracked(returns(copy))]
fn b(db: &impl Needs, input: MyInput) -> u32 {
    input.field(db)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn panicking_cycle_query(_db: &impl Needs) -> u32 {
    panic!("boom")
}

#[salsa::tracked(returns(copy))]
fn uncancelled_query(_db: &impl Needs) -> u32 {
    1
}

#[salsa::tracked(returns(copy))]
fn cancel_after_cycle_panic(db: &impl Needs) -> u32 {
    assert!(catch_unwind(AssertUnwindSafe(|| panicking_cycle_query(db))).is_err());
    db.cancellation_token().cancel();
    uncancelled_query(db)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn cancel_before_nested_cycle_panic(db: &impl Needs) -> u32 {
    db.cancellation_token().cancel();
    let panic = catch_unwind(AssertUnwindSafe(|| panicking_cycle_query(db))).unwrap_err();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"boom"));
    uncancelled_query(db)
}

static BARRIER: Barrier = Barrier::new(2);
static BARRIER2: Barrier = Barrier::new(2);

#[test]
fn cancellation_token() {
    let db = EventLoggerDatabase::default();
    let token = db.cancellation_token();
    let input = MyInput::new(&db, 22);
    let res = Cancelled::catch(|| {
        thread::scope(|s| {
            s.spawn(|| {
                BARRIER.wait();
                token.cancel();
                BARRIER2.wait();
            });
            a(&db, input)
        })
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
    a(&db, input);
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
    uncancelled_query(&outer.inner);
    salsa::attach(&outer, || uncancelled_query(&outer.inner));
}

#[test]
fn cancelled_switch_restores_the_outer_query_handle() {
    let outer = LoggerDatabase::default();
    let inner = outer.clone();

    salsa::attach(&outer, || {
        let result = Cancelled::catch(|| {
            salsa::attach_allow_change(&inner, || {
                inner.cancellation_token().cancel();
                uncancelled_query(&inner)
            })
        });
        assert!(matches!(result, Err(Cancelled::Local)));
        assert!(!inner.cancellation_token().is_cancelled());
        assert_eq!(uncancelled_query(&outer), 1);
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
    let result = Cancelled::catch(|| cancel_after_cycle_panic(&db));
    assert!(matches!(result, Err(Cancelled::Local)), "{result:?}");
}

#[test]
fn nested_cycle_panic_defers_cancellation_until_outer_query_returns() {
    let db = LoggerDatabase::default();
    salsa::attach(&db, || {
        assert_eq!(cancel_before_nested_cycle_panic(&db), 1);
        let result = Cancelled::catch(|| uncancelled_query(&db));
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
