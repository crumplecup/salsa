use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

trait Needs: salsa::Database + salsa::Has<Key> + salsa::Has<first> + salsa::Has<second> {}

#[salsa::db(jars(Key, first, second))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl TestDb {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Key {}

static DROPS: AtomicUsize = AtomicUsize::new(0);

#[derive(PartialEq)]
struct Value;

impl Drop for Value {
    fn drop(&mut self) {
        if DROPS.fetch_add(1, Ordering::Relaxed) == 0 {
            panic!("dropping a query result");
        }
    }
}

#[salsa::tracked(returns(ref))]
fn first(_db: &impl Needs, _key: Key) -> Result<Value, salsa::Stopped> {
    Ok(Value)
}

#[salsa::tracked(returns(ref))]
fn second(_db: &impl Needs, _key: Key) -> Result<Value, salsa::Stopped> {
    Ok(Value)
}

#[test]
fn database_drop_cleans_up_memos_on_unwind() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let key = Key::new_in(session).key();
            first::in_session(session, key).unwrap();
            second::in_session(session, key).unwrap();
        })
        .unwrap();

    // Whichever result drops first panics. The other must still drop,
    // and Miri checks that the pointer array is freed as well.
    assert!(catch_unwind(AssertUnwindSafe(|| drop(db))).is_err());
    assert_eq!(DROPS.load(Ordering::Relaxed), 2);
}
