//! A read gives its value or `Stopped`. A query's own failure is part of its value, published as any value is. Nothing computed
//! without a value that was asked for is published, and why it was not given is asked of the session. A panic unwinds.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use salsa::{Branded, Database, Query, Reason, Setter, Stopped};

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
struct MyInput {
    #[returns(copy)]
    field: u32,
}

/// An error of the queries' own.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Odd(u32);

/// How many times the body of each has run.
static HALVED: AtomicUsize = AtomicUsize::new(0);
static SWALLOWED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy))]
fn halve<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<Result<u32, Odd>, Stopped> {
    HALVED.fetch_add(1, Ordering::SeqCst);
    let n = MyInput::field_in(query.slotted(input), query);
    Ok(match n.is_multiple_of(2) {
        true => Ok(n / 2),
        false => Err(Odd(n)),
    })
}

/// Passes the query's own error up, and `Stopped` if that is what it is given.
#[salsa::tracked(returns(copy))]
fn halve_and_double<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<Result<u32, Odd>, Stopped> {
    let half = *halve::in_query(query, input)?;
    Ok(half.map(|half| half * 2))
}

#[salsa::tracked(returns(copy))]
fn reads_itself<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, Stopped> {
    Ok(*reads_itself::in_query(query)?)
}

/// Carries on without what it could not read.
#[salsa::tracked(returns(copy))]
fn zero_if_it_cannot<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, Stopped> {
    SWALLOWED.fetch_add(1, Ordering::SeqCst);
    Ok(reads_itself::in_query(query).map_or(0, |value| *value))
}

/// Reads [`second`] when the input is not zero, which reads this: a cycle that comes and goes with the input.
#[salsa::tracked(returns(copy))]
fn first<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Stopped> {
    match MyInput::field_in(query.slotted(input), query) {
        0 => Ok(1),
        _ => Ok(*second::in_query(query, input)?),
    }
}

#[salsa::tracked(returns(copy))]
fn second<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    input: Branded<'db, 'b, MyInput>,
) -> Result<u32, Stopped> {
    Ok(*first::in_query(query, input)?)
}

/// Set for [`climbs`] to read a cycle that nothing recovers from, once.
static CUT_SHORT: AtomicBool = AtomicBool::new(false);
/// What [`climbs`] read of itself, run by run.
static CLIMBED: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Climbs to five by fixpoint.
#[salsa::tracked(returns(copy), cycle_initial = |_, _, _| 0)]
fn climbs<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, Stopped> {
    let below = *climbs::in_query(query)?;
    CLIMBED.lock().unwrap().push(below);
    if below == 2 && CUT_SHORT.swap(false, Ordering::SeqCst) {
        reads_itself::in_query(query)?;
    }
    Ok((below + 1).min(5))
}

#[salsa::tracked(returns(copy))]
fn explodes<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>) -> Result<u32, Stopped> {
    let _ = query;
    panic!("a bug")
}

fn input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    field: u32,
) -> salsa::Detached<MyInput, TestDb> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

/// What a query gives a session, or, where it is stopped, why.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| {
                $query::in_session(session)
                    .map_err(|stopped| session.why(stopped).expect("why it stopped"))
            })
            .unwrap()
    };
    ($outside:expr, $db:expr, $query:ident, $input:expr) => {
        $outside
            .session($db, |session| {
                $query::in_session(session, session.attach($input).unwrap())
                    .map_err(|stopped| session.why(stopped).expect("why it stopped"))
            })
            .unwrap()
    };
}

fn is_cycle(asked: Result<u32, salsa::Failed>) -> bool {
    matches!(asked, Err(failed) if matches!(failed.reason(), Reason::Cycle(_)))
}

#[test]
fn an_error_of_a_query_is_part_of_its_value_and_is_published() {
    let (mut db, mut outside) = TestDb::open();
    let n = input(&mut outside, &db, 3);

    assert_eq!(ask!(outside, &db, halve, n), Ok(Err(Odd(3))));
    assert_eq!(ask!(outside, &db, halve_and_double, n), Ok(Err(Odd(3))));
    // Nothing it read has changed, so it is not run again in another revision either.
    db.synthetic_write(&mut outside, salsa::Changeable::LOW);
    assert_eq!(ask!(outside, &db, halve, n), Ok(Err(Odd(3))));
    assert_eq!(HALVED.load(Ordering::SeqCst), 1);

    MyInput::set_field(&mut outside, n, &mut db).unwrap().to(4);
    assert_eq!(ask!(outside, &db, halve_and_double, n), Ok(Ok(4)));
}

#[test]
fn a_cycle_stops_the_read_and_is_not_published() {
    let (db, mut outside) = TestDb::open();
    let failed = ask!(outside, &db, reads_itself).unwrap_err();
    assert!(failed.to_string().starts_with("dependency graph cycle"));
    assert!(is_cycle(ask!(outside, &db, reads_itself)));
}

#[test]
fn a_query_that_carries_on_without_a_value_publishes_nothing() {
    let (db, mut outside) = TestDb::open();
    assert!(is_cycle(ask!(outside, &db, zero_if_it_cannot)));
    assert!(is_cycle(ask!(outside, &db, zero_if_it_cannot)));
    assert_eq!(SWALLOWED.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cycle_that_appears_when_a_memo_is_verified_stops_the_read() {
    let (mut db, mut outside) = TestDb::open();
    let n = input(&mut outside, &db, 0);
    assert_eq!(ask!(outside, &db, second, n), Ok(1));

    MyInput::set_field(&mut outside, n, &mut db).unwrap().to(1);
    assert!(is_cycle(ask!(outside, &db, second, n)));
    assert!(is_cycle(ask!(outside, &db, first, n)));

    MyInput::set_field(&mut outside, n, &mut db).unwrap().to(0);
    assert_eq!(ask!(outside, &db, second, n), Ok(1));
}

#[test]
fn a_fixpoint_iteration_that_is_given_no_value_leaves_none_behind() {
    let (db, mut outside) = TestDb::open();
    CUT_SHORT.store(true, Ordering::SeqCst);
    assert!(is_cycle(ask!(outside, &db, climbs)));
    assert_eq!(std::mem::take(&mut *CLIMBED.lock().unwrap()), [0, 1, 2]);

    // In the same revision: it starts over, and not from the value it had reached.
    assert_eq!(ask!(outside, &db, climbs), Ok(5));
    assert_eq!(*CLIMBED.lock().unwrap(), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn a_panic_unwinds() {
    let (db, mut outside) = TestDb::open();
    let asked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        ask!(outside, &db, explodes)
    }));
    assert!(asked.is_err());
}
