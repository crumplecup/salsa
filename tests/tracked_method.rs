//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

use common::LogDatabase as _;
use expect_test::expect;

mod common;

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MyInput_tracked_fn>
    + salsa::Has<MyInput_tracked_fn_ref>
    + salsa::Has<MyInput_tracked_unit>
    + salsa::Has<MyInput_TrackedTrait_tracked_trait_fn>
{
}

#[salsa::db(jars(
    MyInput,
    MyInput_tracked_fn,
    MyInput_tracked_fn_ref,
    MyInput_tracked_unit,
    MyInput_TrackedTrait_tracked_trait_fn
))]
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

common::execute_validate_logger_database!(jars(
    MyInput,
    MyInput_tracked_fn,
    MyInput_tracked_fn_ref,
    MyInput_tracked_unit,
    MyInput_TrackedTrait_tracked_trait_fn
));

impl Needs for ExecuteValidateLoggerDatabase {}

impl Needs for TestDb {}

pub trait TrackedTrait {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
impl MyInput {
    #[salsa::tracked(returns(copy))]
    fn tracked_fn<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(MyInput::field_in(query.slotted(this), query) * 2)
    }

    #[salsa::tracked(returns(ref))]
    fn tracked_fn_ref<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(MyInput::field_in(query.slotted(this), query) * 3)
    }

    #[salsa::tracked(returns(copy))]
    fn tracked_unit<'db, 'b>(
        _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        _this: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<(), salsa::Stopped> {
        Ok(())
    }
}

#[salsa::tracked]
impl TrackedTrait for MyInput {
    #[salsa::tracked(returns(copy))]
    fn tracked_trait_fn<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(MyInput::field_in(query.slotted(this), query) * 4)
    }
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let object = MyInput::new_in(session, 22).key();
            assert_eq!(MyInput_tracked_fn::in_session(session, object).unwrap(), 44);
            assert_eq!(
                *MyInput_tracked_fn_ref::in_session(session, object).unwrap(),
                66
            );
            assert_eq!(
                MyInput_TrackedTrait_tracked_trait_fn::in_session(session, object).unwrap(),
                88
            );
            let _: () = MyInput_tracked_unit::in_session(session, object).unwrap();
        })
        .unwrap();
}

#[test]
fn debug_name() {
    let (db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let output = outside
        .session(&db, |session| {
            let object = MyInput::new_in(session, 22).key();
            MyInput_TrackedTrait_tracked_trait_fn::in_session(session, object).unwrap()
        })
        .unwrap();
    assert_eq!(output, 88);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: MyInput_TrackedTrait_tracked_trait_fn(Id(0)) })",
        ]"#]]);
}
