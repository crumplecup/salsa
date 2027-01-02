//! Basic deletion test:
//!
//! * entities not created in a revision are deleted, as is any memoized data keyed on them.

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
{
}

common::discard_logger_database!(
    jars(
        MyInput,
        MyTracked<'static>,
        final_result,
        create_tracked_structs,
        contribution_from_struct,
    )
);

impl Needs for DiscardLoggerDatabase {}

#[salsa::input(debug)]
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
    Ok(MyTracked::field_in(query.slotted(tracked), query) * 2)
}

#[test]
fn basic() {
    let (mut db, mut outside) = DiscardLoggerDatabase::open();

    // Creates 3 tracked structs
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 3).key();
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
    // Expect to see 3 DidDiscard events--
    //
    // * the struct itself
    // * the struct's field
    // * the `contribution_from_struct` result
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
            "final_result(Id(0))",
        ]"#]]);
}
