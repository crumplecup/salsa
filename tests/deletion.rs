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
fn final_result(db: &impl Needs, input: MyInput) -> u32 {
    db.push_log(format!("final_result({input:?})"));
    let mut sum = 0;
    for tracked_struct in create_tracked_structs(db, input) {
        sum += contribution_from_struct(db, tracked_struct.to_db(db));
    }
    sum
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(clone))]
fn create_tracked_structs(
    db: &impl Needs,
    input: MyInput,
) -> Vec<salsa::Detached<MyTracked<'static>, _>> {
    salsa::with_query(db, |query| {
        {
            db.push_log(format!("intermediate_result({input:?})"));
            (0..input.field(db))
                .map(|i| MyTracked::new(db, i))
                .collect::<Vec<_>>()
        }
        .into_iter()
        .map(|made| query.detach(query.adopt(made).unwrap()))
        .collect()
    })
    .unwrap()
}

#[salsa::tracked(returns(copy))]
fn contribution_from_struct<'db>(db: &'db impl Needs, tracked: MyTracked<'db>) -> u32 {
    tracked.field(db) * 2
}

#[test]
fn basic() {
    let mut db = DiscardLoggerDatabase::default();

    // Creates 3 tracked structs
    let input = MyInput::new(&db, 3);
    assert_eq!(final_result(&db, input), 2 * 2 + 2);
    db.assert_logs(expect![[r#"
        [
            "final_result(MyInput { [salsa id]: Id(0) })",
            "intermediate_result(MyInput { [salsa id]: Id(0) })",
        ]"#]]);

    // Creates only 2 tracked structs in this revision, should delete 1
    //
    // Expect to see 3 DidDiscard events--
    //
    // * the struct itself
    // * the struct's field
    // * the `contribution_from_struct` result
    input.set_field(&mut db).to(2);
    assert_eq!(final_result(&db, input), 2);
    db.assert_logs(expect![[r#"
        [
            "intermediate_result(MyInput { [salsa id]: Id(0) })",
            "salsa_event(WillDiscardStaleOutput { execute_key: create_tracked_structs(Id(0)), output_key: MyTracked(Id(82)) })",
            "salsa_event(DidDiscard { key: MyTracked(Id(82)) })",
            "salsa_event(DidDiscard { key: contribution_from_struct(Id(82)) })",
            "final_result(MyInput { [salsa id]: Id(0) })",
        ]"#]]);
}
