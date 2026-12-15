//! A handle's scratch is kept while nothing reaches the database mutably, and is made anew after.

use salsa::{Database, DatabaseImpl, Durability};

struct Counter;

impl salsa::Scratch for Counter {
    type At<'db> = Vec<&'db str>;
}

fn pushes(db: &dyn Database, what: &'static str) -> usize {
    db.with_scratch::<Counter, _>(|seen| {
        seen.push(what);
        seen.len()
    })
}

#[test]
fn kept_while_the_database_is_not_reached_mutably() {
    let db = DatabaseImpl::new();
    assert_eq!(pushes(&db, "a"), 1);
    assert_eq!(pushes(&db, "b"), 2);
}

#[test]
fn made_anew_in_a_new_revision() {
    let mut db = DatabaseImpl::new();
    assert_eq!(pushes(&db, "a"), 1);
    db.synthetic_write(Durability::LOW);
    assert_eq!(pushes(&db, "b"), 1);
}

#[test]
fn made_anew_when_the_database_is_exclusive() {
    let mut db = DatabaseImpl::new();
    assert_eq!(pushes(&db, "a"), 1);
    let _ = db.exclusive();
    assert_eq!(pushes(&db, "b"), 1);
}

#[test]
fn another_kind_can_be_used_inside() {
    struct Other;
    impl salsa::Scratch for Other {
        type At<'db> = u32;
    }
    let db = DatabaseImpl::new();
    let db: &dyn Database = &db;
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
    let db = DatabaseImpl::new();
    let db: &dyn Database = &db;
    db.with_scratch::<Counter, _>(|_| {
        db.with_scratch::<Counter, _>(|_| ());
    });
}

#[test]
fn usable_again_after_a_panic_inside() {
    let db = DatabaseImpl::new();
    let db: &dyn Database = &db;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        db.with_scratch::<Counter, _>(|_| panic!("inside"));
    }));
    assert!(caught.is_err());
    assert_eq!(pushes(db, "a"), 1);
}
