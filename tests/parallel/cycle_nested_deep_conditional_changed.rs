//! Test a deeply nested-cycle scenario where cycles have changing query dependencies.
//!
//! The trick is that different threads call into the same cycle from different entry queries and
//! the cycle heads change over different iterations
//!
//! * Thread 1: `a` -> `b` -> `c`
//! * Thread 2: `b`
//! * Thread 3: `d` -> `c`
//! * Thread 4: `e` -> `c`
//!
//! `c` calls:
//! * `d` and `a` in the first few iterations
//! * `d`, `b` and `e` in the last iterations
//!
//! Specifically, the maybe_changed_after flow.
use crate::sync::thread;

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
    + salsa::Has<query_d>
    + salsa::Has<query_e>
{
}

#[salsa::db(jars(Input, query_a, query_b, query_c, query_d, query_e))]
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

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
struct CycleValue(u32);

const MIN: CycleValue = CycleValue(0);
const MAX: CycleValue = CycleValue(3);

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_b::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Stopped> {
    let c_value = *query_c::in_query(query, input)?;
    Ok(CycleValue(c_value.0 + Input::value_in(query.slotted(input), query).max(1)).min(MAX))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Stopped> {
    let d_value = *query_d::in_query(query, input)?;

    Ok(if d_value > CycleValue(0) {
        let e_value = *query_e::in_query(query, input)?;
        let b_value = *query_b::in_query(query, input)?;
        CycleValue(d_value.0.max(e_value.0).max(b_value.0))
    } else {
        let a_value = *query_a::in_query(query, input)?;
        CycleValue(d_value.0.max(a_value.0))
    })
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_d<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_c::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_e<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Stopped> {
    Ok(*query_c::in_query(query, input)?)
}

fn initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, CycleValue>>,
    _input: Input,
) -> CycleValue {
    MIN
}

/// What the threads of the test share: the database, its input, and a token for the first thread.
type Shared = (
    TestDb,
    salsa::Detached<Input, TestDb>,
    salsa::Outside<TestDb>,
);

#[test_log::test]
fn the_test() {
    use crate::sync;
    use salsa::Setter as _;
    sync::check(|| {
        tracing::debug!("Starting new run");

        // This is a bit silly but it works around https://github.com/awslabs/shuttle/issues/192
        static INITIALIZE: sync::Mutex<Option<Shared>> = sync::Mutex::new(None);

        fn get_db(
            f: impl FnOnce(&mut salsa::Outside<TestDb>, &TestDb, salsa::Detached<Input, TestDb>),
        ) -> (
            TestDb,
            salsa::Outside<TestDb>,
            salsa::Detached<Input, TestDb>,
        ) {
            let mut shared = INITIALIZE.lock().unwrap();

            if let Some((db, input, outside)) = shared.as_mut() {
                return (db.clone(), outside.another(), *input);
            }

            let (mut db, mut outside) = TestDb::open();

            let input = make!(outside, &db, Input, 0);

            f(&mut outside, &db, input);

            Input::set_value(&mut outside, input, &mut db)
                .unwrap()
                .to(1);

            let another = outside.another();
            *shared = Some((db.clone(), input, outside));

            (db, another, input)
        }

        let t1 = thread::spawn(move || {
            let _span = tracing::info_span!("t1", thread_id = ?thread::current().id()).entered();
            let (db, mut outside, input) = get_db(|outside, db, input| {
                ask!(outside, db, query_a, input);
            });

            ask!(outside, &db, query_a, input)
        });
        let t2 = thread::spawn(move || {
            let _span = tracing::info_span!("t2", thread_id = ?thread::current().id()).entered();
            let (db, mut outside, input) = get_db(|outside, db, input| {
                ask!(outside, db, query_b, input);
            });

            ask!(outside, &db, query_b, input)
        });
        let t3 = thread::spawn(move || {
            let _span = tracing::info_span!("t3", thread_id = ?thread::current().id()).entered();
            let (db, mut outside, input) = get_db(|outside, db, input| {
                ask!(outside, db, query_d, input);
            });

            ask!(outside, &db, query_d, input)
        });
        let t4 = thread::spawn(move || {
            let _span = tracing::info_span!("t4", thread_id = ?thread::current().id()).entered();

            let (db, mut outside, input) = get_db(|outside, db, input| {
                ask!(outside, db, query_e, input);
            });

            ask!(outside, &db, query_e, input)
        });

        let r_t1 = t1.join().unwrap();
        let r_t2 = t2.join().unwrap();
        let r_t3 = t3.join().unwrap();
        let r_t4 = t4.join().unwrap();

        assert_eq!((r_t1, r_t2, r_t3, r_t4), (MAX, MAX, MAX, MAX));
    });
}
