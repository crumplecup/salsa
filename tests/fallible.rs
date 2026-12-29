//! A query's panic is its result: published as a value is, and an error that whoever asks has to say what it does about.

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Branded, Database, Durability, Failed, Query, Setter};

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<halve>
    + salsa::Has<halve_and_double>
    + salsa::Has<half_or_zero>
    + salsa::Has<reads_itself>
{
}

#[salsa::db(jars(MyInput, halve, halve_and_double, half_or_zero, reads_itself))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}
impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

/// How many times the body of [`halve`] has run.
static HALVED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(clone))]
fn halve<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Failed> {
    HALVED.fetch_add(1, Ordering::SeqCst);
    let n = MyInput::field_in(query.slotted(input), query);
    assert!(n.is_multiple_of(2), "{n} is odd");
    Ok(n / 2)
}

/// Passes the failure up with `?`.
#[salsa::tracked(returns(clone))]
fn halve_and_double<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Failed> {
    let half = *halve::in_query(query, input)?;
    Ok(half * 2)
}

/// Carries on without it.
#[salsa::tracked(returns(copy))]
fn half_or_zero<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Failed> {
    Ok(halve::in_query(query, input).map_or(0, |half| *half))
}

#[salsa::tracked(returns(clone))]
fn reads_itself<'db, 'b>(query: &Query<'db, 'b, impl Needs>) -> Result<u32, Failed> {
    Ok(*reads_itself::in_query(query)?)
}

fn input(db: &TestDb, field: u32) -> MyInput {
    salsa::with_session(db, |session| {
        session
            .detach(MyInput::new_in(session, field).key())
            .to_db(db)
    })
    .unwrap()
}

macro_rules! ask {
    ($db:expr, $query:ident, $input:expr) => {
        salsa::with_session($db, |session| {
            $query::in_session(session, session.adopt($input).unwrap())
        })
        .unwrap()
    };
}

#[test]
fn a_panic_is_a_typed_error_that_readers_are_given_without_running_again() {
    let db = TestDb::default();
    let three = input(&db, 3);

    let failed = ask!(&db, halve, three).unwrap_err();
    assert_eq!(failed.message(), "3 is odd");

    assert_eq!(ask!(&db, halve, three), Err(failed.clone()));
    assert_eq!(ask!(&db, halve_and_double, three), Err(failed));
    assert_eq!(ask!(&db, half_or_zero, three), Ok(0));
    assert_eq!(HALVED.load(Ordering::SeqCst), 1);
}

#[test]
fn a_failure_and_what_read_it_are_made_again_when_the_input_changes() {
    let mut db = TestDb::default();
    let n = input(&db, 3);
    assert!(ask!(&db, halve_and_double, n).is_err());
    assert_eq!(ask!(&db, half_or_zero, n), Ok(0));

    n.set_field(&mut db).to(4);
    assert_eq!(ask!(&db, halve, n), Ok(2));
    assert_eq!(ask!(&db, halve_and_double, n), Ok(4));
    assert_eq!(ask!(&db, half_or_zero, n), Ok(2));
}

#[test]
fn a_failure_is_not_kept_into_the_next_revision() {
    let mut db = TestDb::default();
    let three = input(&db, 3);
    assert!(ask!(&db, halve, three).is_err());

    // Nothing it read has changed, and it is run again all the same.
    db.synthetic_write(Durability::LOW);
    assert!(ask!(&db, halve, three).is_err());
    assert_eq!(HALVED.load(Ordering::SeqCst), 2);
}

/// A cycle that nothing recovers from is not one query's failure: which query it would be said of depends on which was asked.
#[test]
#[should_panic(expected = "dependency graph cycle")]
fn a_cycle_still_unwinds() {
    let db = TestDb::default();
    let _ = salsa::with_session(&db, |session| reads_itself::in_session(session));
}
