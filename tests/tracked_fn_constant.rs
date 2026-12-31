//! A constant `tracked` fn (it has no inputs) is written for a query and run from a session.

use salsa::Query;

use crate::common::LogDatabase;

mod common;

trait Needs: salsa::Database + LogDatabase + salsa::Has<tracked_fn> {}

common::logger_database!(jars(tracked_fn));

impl Needs for LoggerDatabase {}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(_query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    Ok(44)
}

#[test]
fn execute() {
    let (db, mut outside) = LoggerDatabase::open();
    let out = outside
        .session(&db, |session| tracked_fn::in_session(session).unwrap())
        .unwrap();
    assert_eq!(out, 44);
}
