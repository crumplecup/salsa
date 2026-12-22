//! `Exclusive::sole` is the proof that a database is the only one in the process.
//!
//! One test, in a process of its own: other tests would make databases of their own meanwhile.

use salsa::Database;

trait Needs: salsa::Database {}

#[salsa::db(jars())]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[test]
fn sole_is_given_only_to_the_one_database() {
    let mut db = TestDb::default();
    {
        let exclusive = db.exclusive();
        assert!(exclusive.sole().is_some(), "the only database is sole");
    }

    let other = TestDb::default();
    {
        let exclusive = db.exclusive();
        assert!(exclusive.sole().is_none(), "another database exists");
    }

    drop(other);
    {
        let exclusive = db.exclusive();
        let sole = exclusive.sole().expect("the other database is gone");
        // While it is held, a database cannot be made: do it from another thread and see that it waits.
        let (sender, receiver) = std::sync::mpsc::channel();
        let maker = std::thread::spawn(move || {
            let made = TestDb::default();
            sender.send(()).unwrap();
            drop(made);
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "a database was made while a sole proof was held"
        );
        drop(sole);
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the database is made once the proof is gone");
        maker.join().unwrap();
    }
}
