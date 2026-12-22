
//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

use common::LogDatabase as _;
use expect_test::expect;

mod common;

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyInput_tracked_fn> + salsa::Has<MyInput_tracked_fn_ref> + salsa::Has<MyInput_tracked_unit> + salsa::Has<MyInput_TrackedTrait_tracked_trait_fn> {}

#[salsa::db(jars(MyInput, MyInput_tracked_fn, MyInput_tracked_fn_ref, MyInput_tracked_unit, MyInput_TrackedTrait_tracked_trait_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

common::databases!(jars(MyInput, MyInput_tracked_fn, MyInput_tracked_fn_ref, MyInput_tracked_unit, MyInput_TrackedTrait_tracked_trait_fn));

impl Needs for LoggerDatabase {}

impl Needs for EventLoggerDatabase {}

impl Needs for DiscardLoggerDatabase {}

impl Needs for ExecuteValidateLoggerDatabase {}

impl Needs for TestDb {}

trait TrackedTrait {
    fn tracked_trait_fn(self, db: &impl Needs) -> &u32;
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
impl MyInput {
    #[salsa::tracked]
    fn tracked_fn(self, db: &impl Needs) -> u32 {
        self.field(db) * 2
    }

    #[salsa::tracked(returns(ref))]
    fn tracked_fn_ref(self, db: &impl Needs) -> u32 {
        self.field(db) * 3
    }

    #[salsa::tracked]
    fn tracked_unit(self, _db: &impl Needs) {}
}

#[salsa::tracked]
impl TrackedTrait for MyInput {
    #[salsa::tracked]
    fn tracked_trait_fn(self, db: &impl Needs) -> u32 {
        self.field(db) * 4
    }
}

#[test]
fn execute() {
    let mut db = TestDb::default();
    let object = MyInput::new(&mut db, 22);
    assert_eq!(*object.tracked_fn(&db), 44);
    assert_eq!(*object.tracked_fn_ref(&db), 66);
    assert_eq!(*object.tracked_trait_fn(&db), 88);
    let _: &() = object.tracked_unit(&db);
}

#[test]
fn debug_name() {
    let mut db = ExecuteValidateLoggerDatabase::default();
    let object = MyInput::new(&mut db, 22);

    assert_eq!(*object.tracked_trait_fn(&db), 88);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: MyInput::tracked_trait_fn_(Id(0)) })",
        ]"#]]);
}
