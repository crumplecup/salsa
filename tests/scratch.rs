//! A handle's scratch is kept while nothing reaches the database mutably, and is made anew after.

use salsa::{Database, Durability, ScratchExt};

trait Needs: salsa::Database + salsa::HasScratch<Counter> + salsa::HasScratch<Other> {}

#[salsa::db(jars(), scratch(Counter, Other))]
#[derive(Clone)]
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

struct Counter;

struct Other;

impl salsa::Scratch for Other {
    type At<'db> = u32;
}

impl salsa::Scratch for Counter {
    type At<'db> = Vec<&'db str>;
}

fn pushes(db: &impl Needs, what: &'static str) -> usize {
    db.with_scratch::<Counter, _>(|seen| {
        seen.push(what);
        seen.len()
    })
}

#[test]
fn kept_while_the_database_is_not_reached_mutably() {
    let (db, _outside) = TestDb::open();
    assert_eq!(pushes(&db, "a"), 1);
    assert_eq!(pushes(&db, "b"), 2);
}

#[test]
fn made_anew_in_a_new_revision() {
    let (mut db, mut outside) = TestDb::open();
    assert_eq!(pushes(&db, "a"), 1);
    db.synthetic_write(&mut outside, Durability::LOW);
    assert_eq!(pushes(&db, "b"), 1);
}

#[test]
fn made_anew_when_the_database_is_exclusive() {
    let (mut db, mut outside) = TestDb::open();
    assert_eq!(pushes(&db, "a"), 1);
    let _ = db.exclusive(&mut outside);
    assert_eq!(pushes(&db, "b"), 1);
}

#[test]
fn another_kind_can_be_used_inside() {
    let (db, _outside) = TestDb::open();
    let db = &db;
    let n = db.with_scratch::<Counter, _>(|seen| {
        seen.push("outer");
        db.with_scratch::<Other, _>(|n| {
            *n += 1;
            *n
        })
    });
    assert_eq!(n, 1);
}

#[test]
#[should_panic(expected = "already in use")]
fn the_same_kind_cannot_be_used_inside_itself() {
    let (db, _outside) = TestDb::open();
    let db = &db;
    db.with_scratch::<Counter, _>(|_| {
        db.with_scratch::<Counter, _>(|_| ());
    });
}

#[test]
fn usable_again_after_a_panic_inside() {
    let (db, _outside) = TestDb::open();
    let db = &db;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.with_scratch::<Counter, _>(|_| panic!("inside"));
    }));
    assert!(caught.is_err());
    assert_eq!(pushes(db, "a"), 1);
}
