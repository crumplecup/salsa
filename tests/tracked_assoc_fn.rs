//! Test that a `tracked` fn on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

use common::LogDatabase as _;
use expect_test::expect;

mod common;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Self>
    + salsa::Has<MyInput>
    + salsa::Has<MyOutput<'static>>
    + salsa::Has<MyInput_tracked_fn>
    + salsa::Has<MyInput_tracked_fn_ref>
    + salsa::Has<MyOutput_TrackedTrait_tracked_trait_fn>
    + salsa::Has<UntrackedHelper_TrackedTrait_tracked_trait_fn>
{
}

#[salsa::db(jars(MyInput, MyOutput<'static>, MyInput_tracked_fn, MyInput_tracked_fn_ref, MyOutput_TrackedTrait_tracked_trait_fn, UntrackedHelper_TrackedTrait_tracked_trait_fn))]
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

common::execute_validate_logger_database!(
    jars(
        MyInput,
        MyOutput<'static>,
        MyInput_tracked_fn,
        MyInput_tracked_fn_ref,
        MyOutput_TrackedTrait_tracked_trait_fn,
        UntrackedHelper_TrackedTrait_tracked_trait_fn,
    )
);

impl Needs for ExecuteValidateLoggerDatabase {}

impl Needs for TestDb {}

trait TrackedTrait<'db> {
    type Output;
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
struct MyOutput<'db> {
    #[returns(copy)]
    field: u32,
}

// A method written for the proof is a function of the module, named after the type, so that a database names its jar. It declares its own
// lifetimes (nothing of the impl is in scope in it), and `Self` in an expression is the type written out.
#[salsa::tracked]
impl MyInput {
    #[salsa::tracked(returns(copy))]
    fn tracked_fn<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(2 * MyInput::field_in(query.slotted(input), query))
    }

    #[salsa::tracked(returns(ref))]
    fn tracked_fn_ref<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(3 * MyInput::field_in(query.slotted(input), query))
    }
}

#[salsa::tracked]
impl<'db> TrackedTrait<'db> for MyOutput<'db> {
    type Output = u32;

    #[salsa::tracked(returns(copy))]
    fn tracked_trait_fn<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        let made = {
            let arg = 4 * MyInput::field_in(query.slotted(input), query);
            MyOutput::new_in(query, arg)
        };
        Ok(MyOutput::field_in(made.slotted(), query))
    }
}

// The self-type of a tracked impl doesn't have to be tracked itself:
struct UntrackedHelper;

#[salsa::tracked]
impl<'db> TrackedTrait<'db> for UntrackedHelper {
    type Output = u32;

    #[salsa::tracked(returns(copy))]
    fn tracked_trait_fn<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, MyInput>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*MyOutput_TrackedTrait_tracked_trait_fn::in_query(
            query, input,
        )?)
    }
}

fn new_input<Db>(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    field: u32,
) -> salsa::Detached<MyInput, Db>
where
    Db: salsa::Database + salsa::Identity<Is = Db> + salsa::Has<MyInput>,
{
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, field).key();
            session.detach(made)
        })
        .unwrap()
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    let input = new_input(&mut outside, &db, 22);

    outside
        .session(&db, |session| {
            let input = session.attach(input).unwrap();
            assert_eq!(MyInput_tracked_fn::in_session(session, input).unwrap(), 44);
            assert_eq!(
                *MyInput_tracked_fn_ref::in_session(session, input).unwrap(),
                66
            );
            assert_eq!(
                MyOutput_TrackedTrait_tracked_trait_fn::in_session(session, input).unwrap(),
                88
            );
            assert_eq!(
                UntrackedHelper_TrackedTrait_tracked_trait_fn::in_session(session, input).unwrap(),
                88
            );
        })
        .unwrap();
}

#[test]
fn debug_name() {
    let (mut db, mut outside) = ExecuteValidateLoggerDatabase::open();
    let input = new_input(&mut outside, &db, 22);

    let output = outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                MyOutput_TrackedTrait_tracked_trait_fn::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap();
    assert_eq!(output, 88);
    db.assert_logs(expect![[r#"
        [
            "salsa_event(WillExecute { database_key: MyOutput_TrackedTrait_tracked_trait_fn(Id(0)) })",
        ]"#]]);
}
