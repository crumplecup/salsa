//! Delete cascade:
//!
//! * when we delete memoized data, also delete outputs from that data

mod common;
use common::LogDatabase;
use expect_test::expect;
use salsa::Setter;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = DiscardLoggerDatabase>
    + LogDatabase
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<final_result>
    + salsa::Has<create_tracked_structs>
    + salsa::Has<contribution_from_struct>
    + salsa::Has<copy_field>
{
}

common::discard_logger_database!(
    jars(
        MyInput,
        MyTracked<'static>,
        final_result,
        create_tracked_structs,
        contribution_from_struct,
        copy_field,
    )
);

impl Needs for DiscardLoggerDatabase {}

#[salsa::input(singleton, debug)]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn final_result<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    query
        .db()
        .push_log(format!("final_result({:?})", input.id()));

    let mut sum = 0;
    for tracked_struct in create_tracked_structs::in_query(query, input)?.iter() {
        let tracked = query.attach::<MyTracked<'static>>(*tracked_struct).unwrap();
        sum += *contribution_from_struct::in_query(query, tracked)?;
    }
    Ok(sum)
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(clone))]
fn create_tracked_structs<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<Vec<salsa::Detached<MyTracked<'static>, DiscardLoggerDatabase>>, salsa::Stopped> {
    query
        .db()
        .push_log(format!("intermediate_result({:?})", input.id()));

    Ok((0..MyInput::field_in(query.slotted(input), query))
        .map(|i| MyTracked::new_in(query, i))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|made| query.detach(made.slotted().key()))
        .collect())
}

#[salsa::tracked(returns(copy))]
fn contribution_from_struct<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    let m = MyTracked::new_in(query, MyTracked::field_in(query.slotted(tracked), query));
    Ok(*copy_field::in_query(query, m.slotted().key())? * 2)
}

#[salsa::tracked(returns(copy))]
fn copy_field<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(MyTracked::field_in(query.slotted(tracked), query))
}

#[test]
fn basic() {
    let (mut db, mut outside) = DiscardLoggerDatabase::open();

    // Creates 3 tracked structs
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 3).unwrap().key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &DiscardLoggerDatabase| {
        outside
            .session(db, |session| {
                final_result::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(run(&mut outside, &db), 2 * 2 + 2);
    db.assert_logs(expect![[r#"
        [
            "final_result(Id(0))",
            "intermediate_result(Id(0))",
        ]"#]]);

    // Creates only 2 tracked structs in this revision, should delete 1
    //
    // Expect to see 6 DidDiscard events. Three from the primary struct:
    //
    // * the struct itself
    // * the struct's field
    // * the `contribution_from_struct` result
    //
    // and then 3 more from the struct created by `contribution_from_struct`:
    //
    // * the struct itself
    // * the struct's field
    // * the `copy_field` result

    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(run(&mut outside, &db), 2);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(Id(0))",
            "salsa_event(WillDiscardStaleOutput { execute_key: create_tracked_structs(Id(0)), output_key: MyTracked(Id(82)) })",
            "salsa_event(DidDiscard { key: MyTracked(Id(82)) })",
            "salsa_event(DidDiscard { key: contribution_from_struct(Id(82)) })",
            "salsa_event(DidDiscard { key: MyTracked(Id(85)) })",
            "salsa_event(DidDiscard { key: copy_field(Id(85)) })",
            "final_result(Id(0))",
        ]"#]]);
}
