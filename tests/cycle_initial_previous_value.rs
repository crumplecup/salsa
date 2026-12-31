#[path = "common/process.rs"]
mod process;

trait Needs:
    salsa::Database + salsa::Has<outer> + salsa::Has<successor> + salsa::Has<conditional>
{
}

#[salsa::db(jars(outer, successor, conditional))]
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

// A participant becomes a head when a provisional result exposes a new dependency.
// Resetting that participant to zero would make this graph oscillate indefinitely.
// Regression test for https://github.com/salsa-rs/salsa/issues/1349.
#[salsa::tracked(returns(copy), cycle_initial = |_, _, previous: Option<salsa::Provisional<'_, u8>>| previous.map(salsa::Provisional::value).cloned().unwrap_or(0))]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    Ok((*conditional::in_query(query)?)
        .min(1)
        .max(*successor::in_query(query)?))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, previous: Option<salsa::Provisional<'_, u8>>| previous.map(salsa::Provisional::value).cloned().unwrap_or(0))]
fn successor<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    Ok((*conditional::in_query(query)? + 1).min(2))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, previous: Option<salsa::Provisional<'_, u8>>| previous.map(salsa::Provisional::value).cloned().unwrap_or(0))]
fn conditional<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u8, salsa::Stopped> {
    let value = *outer::in_query(query)?;
    Ok(if value >= 2 {
        value.max(*successor::in_query(query)?)
    } else {
        value
    })
}

#[test]
fn every_entry_query_converges() {
    // Each entry is asked of a storage of its own: what is asked first is what the cycle starts from.
    process::each("every_entry_query_converges", &[0, 1, 2], |&entry| {
        let (db, mut outside) = TestDb::open();
        outside
            .session(&db, |session| {
                let entry = match entry {
                    0 => outer::in_session(session).unwrap(),
                    1 => successor::in_session(session).unwrap(),
                    _ => conditional::in_session(session).unwrap(),
                };
                assert_eq!(entry, 2);
                assert_eq!(outer::in_session(session).unwrap(), 2);
                assert_eq!(successor::in_session(session).unwrap(), 2);
                assert_eq!(conditional::in_session(session).unwrap(), 2);
            })
            .unwrap();
    });
}
