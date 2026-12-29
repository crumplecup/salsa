//! A query's own failure is its `Err`, published as any result is. A read that gives no value returns why, and nothing computed
//! without it is published. A panic is neither: it is a bug, and unwinds.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use salsa::{Branded, Database, Durability, Failed, Query, Setter};

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<halve>
    + salsa::Has<halve_and_double>
    + salsa::Has<reads_itself>
    + salsa::Has<zero_if_it_cannot>
    + salsa::Has<first>
    + salsa::Has<second>
    + salsa::Has<climbs>
    + salsa::Has<explodes>
{
}

#[salsa::db(jars(
    MyInput,
    halve,
    halve_and_double,
    reads_itself,
    zero_if_it_cannot,
    first,
    second,
    climbs,
    explodes
))]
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

#[derive(Clone, Debug, PartialEq)]
enum Why {
    Odd(u32),
    Read(Failed),
}

impl From<Failed> for Why {
    fn from(failed: Failed) -> Self {
        Why::Read(failed)
    }
}

/// How many times the body of each has run.
static HALVED: AtomicUsize = AtomicUsize::new(0);
static SWALLOWED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(clone))]
fn halve<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Why> {
    HALVED.fetch_add(1, Ordering::SeqCst);
    let n = MyInput::field_in(query.slotted(input), query);
    match n.is_multiple_of(2) {
        true => Ok(n / 2),
        false => Err(Why::Odd(n)),
    }
}

/// Passes the failure up with `?`.
#[salsa::tracked(returns(clone))]
fn halve_and_double<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Why> {
    let half = *halve::in_query(query, input)?;
    Ok(half * 2)
}

#[salsa::tracked(returns(clone))]
fn reads_itself<'db, 'b>(query: &Query<'db, 'b, impl Needs>) -> Result<u32, Failed> {
    Ok(*reads_itself::in_query(query)?)
}

/// Carries on without what it could not read.
#[salsa::tracked(returns(copy))]
fn zero_if_it_cannot<'db, 'b>(query: &Query<'db, 'b, impl Needs>) -> Result<u32, Failed> {
    SWALLOWED.fetch_add(1, Ordering::SeqCst);
    Ok(reads_itself::in_query(query).map_or(0, |value| *value))
}

/// Reads [`second`] when the input is not zero, which reads this: a cycle that comes and goes with the input.
#[salsa::tracked(returns(copy))]
fn first<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Failed> {
    match MyInput::field_in(query.slotted(input), query) {
        0 => Ok(1),
        _ => Ok(*second::in_query(query, input)?),
    }
}

#[salsa::tracked(returns(copy))]
fn second<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Failed> {
    Ok(*first::in_query(query, input)?)
}

/// Set for [`climbs`] to read a cycle that nothing recovers from, once.
static CUT_SHORT: AtomicBool = AtomicBool::new(false);
/// What [`climbs`] read of itself, run by run.
static CLIMBED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Climbs to five by fixpoint.
#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| Ok(0))]
fn climbs<'db, 'b>(query: &Query<'db, 'b, impl Needs>) -> Result<u32, Failed> {
    let below = *climbs::in_query(query)?;
    CLIMBED.lock().unwrap().push(below);
    if below == 2 && CUT_SHORT.swap(false, Ordering::SeqCst) {
        reads_itself::in_query(query)?;
    }
    Ok((below + 1).min(5))
}

#[salsa::tracked(returns(copy))]
fn explodes<'db, 'b>(query: &Query<'db, 'b, impl Needs>) -> Result<u32, Failed> {
    let _ = query;
    panic!("a bug")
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
    ($db:expr, $query:ident) => {
        salsa::with_session($db, |session| $query::in_session(session)).unwrap()
    };
    ($db:expr, $query:ident, $input:expr) => {
        salsa::with_session($db, |session| {
            $query::in_session(session, session.adopt($input).unwrap())
        })
        .unwrap()
    };
}

#[test]
fn an_error_of_a_query_is_its_result_and_is_published() {
    let mut db = TestDb::default();
    let n = input(&db, 3);

    assert_eq!(ask!(&db, halve, n), Err(Why::Odd(3)));
    assert_eq!(ask!(&db, halve_and_double, n), Err(Why::Odd(3)));
    // Nothing it read has changed, so it is not run again in another revision either.
    db.synthetic_write(Durability::LOW);
    assert_eq!(ask!(&db, halve, n), Err(Why::Odd(3)));
    assert_eq!(HALVED.load(Ordering::SeqCst), 1);

    n.set_field(&mut db).to(4);
    assert_eq!(ask!(&db, halve_and_double, n), Ok(4));
}

#[test]
fn a_cycle_is_returned_and_not_published() {
    let db = TestDb::default();
    let Err(Failed::Cycle(found)) = ask!(&db, reads_itself) else {
        panic!("a query that reads itself has no value");
    };
    assert!(
        Failed::Cycle(found)
            .to_string()
            .starts_with("dependency graph cycle")
    );
    assert!(ask!(&db, reads_itself).is_err());
}

#[test]
fn a_query_that_carries_on_without_a_value_publishes_nothing() {
    let db = TestDb::default();
    assert!(ask!(&db, zero_if_it_cannot).is_err());
    assert!(ask!(&db, zero_if_it_cannot).is_err());
    assert_eq!(SWALLOWED.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cycle_that_appears_when_a_memo_is_verified_is_returned() {
    let mut db = TestDb::default();
    let n = input(&db, 0);
    assert_eq!(ask!(&db, second, n), Ok(1));

    n.set_field(&mut db).to(1);
    assert!(matches!(ask!(&db, second, n), Err(Failed::Cycle(_))));
    assert!(matches!(ask!(&db, first, n), Err(Failed::Cycle(_))));

    n.set_field(&mut db).to(0);
    assert_eq!(ask!(&db, second, n), Ok(1));
}

#[test]
fn a_fixpoint_iteration_that_is_given_no_value_leaves_none_behind() {
    let db = TestDb::default();
    CUT_SHORT.store(true, Ordering::SeqCst);
    assert!(matches!(ask!(&db, climbs), Err(Failed::Cycle(_))));
    assert_eq!(std::mem::take(&mut *CLIMBED.lock().unwrap()), [0, 1, 2]);

    // In the same revision: it starts over, and not from the value it had reached.
    assert_eq!(ask!(&db, climbs), Ok(5));
    assert_eq!(*CLIMBED.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn a_panic_unwinds() {
    let db = TestDb::default();
    let asked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask!(&db, explodes)));
    assert!(asked.is_err());
}
