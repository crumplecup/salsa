//! Calling back into the same cycle from your cycle initial function will trigger another cycle.

trait Needs: salsa::Database + salsa::Has<initial_value> + salsa::Has<query> {}

#[salsa::db(jars(initial_value, query))]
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
#[salsa::tracked(returns(copy))]
fn initial_value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    self::query::in_query(query).map(|value| *value)
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    let val = *self::query::in_query(query)?;
    Ok(if val < 5 { val + 1 } else { val })
}

fn cycle_initial(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
) -> u32 {
    { initial_value::in_query(query).map(|value| *value) }
        // A callback has no way to pass `Stopped` on: what it gives here is discarded with the run that was stopped.
        .unwrap_or(0)
}

#[test_log::test]
#[should_panic(expected = "dependency graph cycle")]
fn the_test() {
    let (db, mut outside) = TestDb::open();

    outside
        .session(&db, |session| {
            if let Err(stopped) = query::in_session(session) {
                panic!("{}", session.why(stopped).expect("why it stopped"));
            }
        })
        .unwrap();
}
