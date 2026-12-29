//! Test a nested-cycle scenario across three threads:
//!
//! ```text
//! Thread T1          Thread T2         Thread T3
//! ---------          ---------         ---------
//!    |                  |                  |
//!    v                  |                  |
//! query_a()             |                  |
//!  ^  |                 v                  |
//!  |  +------------> query_b()             |
//!  |                  ^   |                v
//!  |                  |   +------------> query_c()
//!  |                  |                    |
//!  +------------------+--------------------+
//! ```
//!
//! Specifically, the maybe_changed_after flow.

use crate::sync;
use crate::sync::thread;

use salsa::Setter as _;

trait Needs:
    salsa::Database
    + salsa::Has<Input>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
{
}

#[salsa::db(jars(Input, query_a, query_b, query_c))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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

// Signal 1: T1 has entered `query_a`
// Signal 2: T2 has entered `query_b`
// Signal 3: T3 has entered `query_c`

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_a<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Failed> {
    Ok(*query_b::in_query(query, input)?)
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_b<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Failed> {
    let c_value = *query_c::in_query(query, input)?;
    Ok(CycleValue(c_value.0 + Input::value_in(query.slotted(input), query)).min(MAX))
}

#[salsa::tracked(returns(copy), cycle_initial=initial)]
fn query_c<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<CycleValue, salsa::Failed> {
    let a_value = *query_a::in_query(query, input)?;
    let b_value = *query_b::in_query(query, input)?;
    Ok(CycleValue(a_value.0.max(b_value.0)))
}

fn initial(
    _db: &impl Needs,
    _id: salsa::Id,
    _last_provisional_value: Option<&Result<CycleValue, salsa::Failed>>,
    _input: Input,
) -> Result<CycleValue, salsa::Failed> {
    Ok(MIN)
}

#[test_log::test]
fn the_test() {
    crate::sync::check(move || {
        // This is a bit silly but it works around https://github.com/awslabs/shuttle/issues/192
        static INITIALIZE: sync::Mutex<Option<(TestDb, Input)>> = sync::Mutex::new(None);

        fn get_db(f: impl FnOnce(&TestDb, Input)) -> (TestDb, Input) {
            let mut shared = INITIALIZE.lock().unwrap();

            if let Some((db, input)) = shared.as_ref() {
                return (db.clone(), *input);
            }

            let mut db = TestDb::default();

            let input = make!(&db, Input, 1);

            f(&db, input);

            input.set_value(&mut db).to(2);

            *shared = Some((db.clone(), input));

            (db, input)
        }

        let t1 = thread::spawn(|| {
            let (db, input) = get_db(|db, input| {
                ask!(db, query_a, input);
            });

            ask!(&db, query_a, input)
        });
        let t2 = thread::spawn(|| {
            let (db, input) = get_db(|db, input| {
                ask!(db, query_b, input);
            });
            ask!(&db, query_b, input)
        });
        let t3 = thread::spawn(|| {
            let (db, input) = get_db(|db, input| {
                ask!(db, query_c, input);
            });
            ask!(&db, query_c, input)
        });

        let r_t1 = t1.join().unwrap();
        let r_t2 = t2.join().unwrap();
        let r_t3 = t3.join().unwrap();

        assert_eq!((r_t1, r_t2, r_t3), (MAX, MAX, MAX));
    });
}
