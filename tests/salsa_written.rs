//! A write says what it did: the setter gives back what the write raised, and a field that never changes is refused where the setter is
//! asked for, so that a write to one is not something that can be written.

use salsa::{Changeable, Database, Durability, NeverChanges, Setter};
use test_log::test;

trait Needs: salsa::Database + salsa::Has<N> + salsa::Has<double> {}

#[salsa::db(jars(N, double))]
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

#[salsa::input]
struct N {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    n: salsa::Branded<'db, 'b, N>,
) -> Result<u32, salsa::Stopped> {
    Ok(N::value_in(query.slotted(n), query) * 2)
}

fn make(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
    durability: Durability,
) -> salsa::Detached<N, TestDb> {
    outside
        .session(db, |session| {
            let input = N::builder(value)
                .value_durability(durability)
                .new_in(session);
            session.detach(input.key())
        })
        .unwrap()
}

fn read(outside: &mut salsa::Outside<TestDb>, db: &TestDb, n: salsa::Detached<N, TestDb>) -> u32 {
    outside
        .session(db, |session| {
            double::in_session(session, session.attach(n).unwrap()).unwrap()
        })
        .unwrap()
}

#[test]
fn a_write_gives_back_the_value_it_replaced_and_the_revision_it_took_effect_at() {
    let (mut db, mut outside) = TestDb::open();
    let n = make(&mut outside, &db, 10, Durability::LOW);
    assert_eq!(read(&mut outside, &db, n), 20);

    let written = N::set_value(&mut outside, n, &mut db).unwrap().to(11);

    assert_eq!(*written.previous(), 10);
    assert_eq!(
        written.revision(),
        salsa::plumbing::current_revision(&db),
        "the write took effect at the revision that the storage is at"
    );
    assert_eq!(written.durability(), Durability::LOW);
    assert_eq!(written.into_previous(), 10);
    assert_eq!(read(&mut outside, &db, n), 22);
}

#[test]
fn a_write_says_which_levels_of_durability_it_raised() {
    let (mut db, mut outside) = TestDb::open();
    let high = make(&mut outside, &db, 1, Durability::HIGH);
    let low = make(&mut outside, &db, 1, Durability::LOW);

    // What a write raises is what the value it replaces could have been depended on at, not what it is set to.
    let written = N::set_value(&mut outside, high, &mut db)
        .unwrap()
        .with_durability(Durability::LOW)
        .to(2);
    assert_eq!(written.raised().through(), Durability::HIGH);
    assert_eq!(written.raised().revision(), written.revision());
    assert_eq!(written.durability(), Durability::LOW);

    // It is a low value now, so the next write raises only the lowest level, which every write does.
    let written = N::set_value(&mut outside, high, &mut db).unwrap().to(3);
    assert_eq!(written.raised().through(), Durability::LOW);

    let written = N::set_value(&mut outside, low, &mut db).unwrap().to(2);
    assert_eq!(written.raised().through(), Durability::LOW);
}

#[test]
fn a_field_that_never_changes_is_refused_when_the_setter_is_asked_for() {
    let (mut db, mut outside) = TestDb::open();
    let n = make(&mut outside, &db, 10, Durability::LOW);

    // Freezing is a write, and the last one.
    let written = N::set_value(&mut outside, n, &mut db)
        .unwrap()
        .with_durability(Durability::NEVER_CHANGE)
        .to(12);
    assert_eq!(written.durability(), Durability::NEVER_CHANGE);
    assert_eq!(read(&mut outside, &db, n), 24);

    let refused = N::set_value(&mut outside, n, &mut db).err().unwrap();
    assert_eq!(refused, NeverChanges);
    assert_eq!(
        refused.to_string(),
        "a field that never changes cannot be written"
    );
    assert_eq!(read(&mut outside, &db, n), 24);
}

#[test]
fn a_synthetic_write_says_what_it_raised() {
    let (mut db, mut outside) = TestDb::open();
    let raised = db.synthetic_write(&mut outside, Changeable::HIGH);
    assert_eq!(raised.through(), Durability::HIGH);
    assert_eq!(raised.revision(), salsa::plumbing::current_revision(&db));

    // A durability is a `Changeable` if it can change, and is refused as `NeverChanges` if it cannot.
    assert_eq!(Durability::MEDIUM.changeable(), Ok(Changeable::MEDIUM));
    assert_eq!(Durability::NEVER_CHANGE.changeable(), Err(NeverChanges));
    assert_eq!(Changeable::LOW.durability(), Durability::LOW);
}
