//! An immediate fallback discards the previous participant value and its dependencies.

mod common;

use common::LogDatabase;
use salsa::Setter;

trait Needs:
    salsa::Database + LogDatabase + salsa::Has<Input> + salsa::Has<choose> + salsa::Has<value>
{
}

common::logger_database!(jars(Input, choose, value));

impl Needs for LoggerDatabase {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    initial: u32,
    #[returns(copy)]
    payload: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = |db, _, _, input: Input| Ok(salsa::with_query(db, |query| Input::initial_in(query.slotted(query.adopt(input).unwrap()), query)).unwrap()))]
fn choose<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    if *choose::in_query(query, input)? == 0 {
        value::in_query(query, input)?;
    }
    Ok(1)
}

#[salsa::tracked(returns(copy), cycle_result = |_, _, _: Input| Ok(0))]
fn value<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Failed> {
    query.db().push_log("value".to_owned());
    Ok(if *choose::in_query(query, input)? == 0 {
        Input::payload_in(query.slotted(input), query)
    } else {
        *value::in_query(query, input)?
    })
}

#[test]
fn fallback_discards_previous_result_dependencies() {
    let mut db = LoggerDatabase::default();
    let input = salsa::with_session(&db, |session| {
        session
            .detach(Input::new_in(session, 0, 666).key())
            .to_db(&db)
    })
    .unwrap();
    let run = |db: &LoggerDatabase| {
        salsa::with_session(db, |session| {
            let input = session.adopt(input).unwrap();
            (
                choose::in_session(session, input).unwrap(),
                value::in_session(session, input).unwrap(),
            )
        })
        .unwrap()
    };

    assert_eq!(run(&db), (1, 0));
    db.clear_logs();

    input.set_initial(&mut db).to(1);
    input.set_payload(&mut db).to(444);

    // `choose` is backdated. The fallback must not retain the `payload` read
    // from the earlier participant value and unnecessarily execute `value`.
    assert_eq!(run(&db), (1, 0));
    db.assert_logs_len(0);
}
