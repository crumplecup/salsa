//! A cycle whose value changes every time round is refused when it has gone round as many times as it is let, and the refusal says so: it
//! is a reason the read gives, as any other, and not a panic.

trait Needs: salsa::Database + salsa::Has<climbs> + salsa::Has<reads_climbs> {}

#[salsa::db(jars(climbs, reads_climbs))]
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

fn zero(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
) -> u32 {
    0
}

/// Reads itself and adds one: there is no value that it is equal to.
#[salsa::tracked(returns(copy), cycle_initial=zero)]
fn climbs<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    Ok(*reads_climbs::in_query(query)? + 1)
}

#[salsa::tracked(returns(copy), cycle_initial=zero)]
fn reads_climbs<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    Ok(*climbs::in_query(query)?)
}

#[test]
fn a_cycle_that_does_not_converge_is_refused_with_its_reason() {
    let (db, mut outside) = TestDb::open();

    let failed = outside
        .session(&db, |session| {
            climbs::in_session(session).map(|_| ()).map_err(|stopped| {
                session
                    .why(stopped)
                    .expect("a refusal that was given has its reason")
            })
        })
        .unwrap()
        .expect_err("a cycle whose value climbs every lap does not converge");

    assert!(
        matches!(
            failed.reason(),
            salsa::Reason::Unsupported(unsupported) if unsupported.kind() == salsa::Unmet::NoConvergence
        ),
        "{failed}"
    );
}
