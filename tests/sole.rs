//! `Exclusive::sole` is the proof that a database is the only one in the process, which a process that makes one storage and refuses a
//! second always has.

use salsa::Database;

#[salsa::db(jars())]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

#[test]
fn sole_is_given_to_the_one_database() {
    let mut db = TestDb::default();
    let exclusive = db.exclusive();
    let _sole = exclusive.sole();
}

/// What makes the proof true: a second database is refused, whatever its type, so the one there is is the only one.
#[test]
#[should_panic(expected = "a second storage was made in this process")]
fn a_second_database_is_refused() {
    #[salsa::db(jars())]
    #[derive(Default, Clone)]
    struct OtherDb {
        storage: salsa::Storage<Self>,
    }
    impl salsa::Database for OtherDb {}

    let _db = TestDb::default();
    let _other = OtherDb::default();
}
