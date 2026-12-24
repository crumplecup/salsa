#[path = "common/process.rs"]
mod process;

trait Needs:
    salsa::Database + salsa::Has<outer> + salsa::Has<successor> + salsa::Has<conditional>
{
}

#[salsa::db(jars(outer, successor, conditional))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

// A participant becomes a head when a provisional result exposes a new dependency.
// Resetting that participant to zero would make this graph oscillate indefinitely.
// Regression test for https://github.com/salsa-rs/salsa/issues/1349.
#[salsa::tracked(returns(copy), cycle_initial = |_, _, previous: Option<&u8>| previous.copied().unwrap_or(0))]
fn outer<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u8 {
    (*conditional::in_query(query))
        .min(1)
        .max(*successor::in_query(query))
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, previous: Option<&u8>| previous.copied().unwrap_or(0))]
fn successor<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u8 {
    (*conditional::in_query(query) + 1).min(2)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, previous: Option<&u8>| previous.copied().unwrap_or(0))]
fn conditional<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u8 {
    let value = *outer::in_query(query);
    if value >= 2 {
        value.max(*successor::in_query(query))
    } else {
        value
    }
}

#[test]
fn every_entry_query_converges() {
    // Each entry is asked of a storage of its own: what is asked first is what the cycle starts from.
    process::each("every_entry_query_converges", &[0, 1, 2], |&entry| {
        let db = TestDb::default();
        salsa::with_session(&db, |session| {
            let entry = match entry {
                0 => outer::in_session(session),
                1 => successor::in_session(session),
                _ => conditional::in_session(session),
            };
            assert_eq!(entry, 2);
            assert_eq!(outer::in_session(session), 2);
            assert_eq!(successor::in_session(session), 2);
            assert_eq!(conditional::in_session(session), 2);
        })
        .unwrap();
    });
}
