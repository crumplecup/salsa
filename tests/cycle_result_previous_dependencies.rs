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

#[salsa::tracked(returns(copy), cycle_initial = |query: &mut salsa::Query<'_, '_, '_, _, salsa::Anyone, salsa::Owns>, _, _, input: Input| Input::initial_in(query.slotted(query.adopt(input).unwrap()), query))]
fn choose<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    if *choose::in_query(query, input)? == 0 {
        value::in_query(query, input)?;
    }
    Ok(1)
}

#[salsa::tracked(returns(copy), cycle_result = |_, _, _: Input| 0)]
fn value<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    query.db().push_log("value".to_owned());
    Ok(if *choose::in_query(query, input)? == 0 {
        Input::payload_in(query.slotted(input), query)
    } else {
        *value::in_query(query, input)?
    })
}

#[test]
fn fallback_discards_previous_result_dependencies() {
    let (mut db, mut outside) = LoggerDatabase::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 0, 666).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &LoggerDatabase| {
        outside
            .session(db, |session| {
                let input = session.attach(input).unwrap();
                (
                    choose::in_session(session, input).unwrap(),
                    value::in_session(session, input).unwrap(),
                )
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), (1, 0));
    db.clear_logs();

    Input::set_initial(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    Input::set_payload(&mut outside, input, &mut db)
        .unwrap()
        .to(444);

    // `choose` is backdated. The fallback must not retain the `payload` read
    // from the earlier participant value and unnecessarily execute `value`.
    assert_eq!(run(&mut outside, &db), (1, 0));
    db.assert_logs_len(0);
}
