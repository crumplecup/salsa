//! Test that a constant `tracked` fn (has no inputs)
//! compiles and executes successfully.
#![allow(warnings)]

use crate::common::LogDatabase;

mod common;

trait Needs:
    salsa::Database + LogDatabase + salsa::Has<tracked_fn> + salsa::Has<tracked_custom_db>
{
}

common::logger_database!(jars(tracked_fn, tracked_custom_db));

impl Needs for LoggerDatabase {}

#[salsa::tracked(returns(copy))]
fn tracked_fn(db: &impl Needs) -> u32 {
    44
}

#[salsa::tracked(returns(copy))]
fn tracked_custom_db(db: &impl Needs) -> u32 {
    44
}

#[test]
fn execute() {
    let mut db = LoggerDatabase::default();
    assert_eq!(tracked_fn(&db), 44);
}

#[test]
fn execute_custom() {
    let mut db = LoggerDatabase::default();
    assert_eq!(tracked_custom_db(&db), 44);
}
