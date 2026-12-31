//! Test that a `tracked` fn with `Self` in its signature or body on a `salsa::input`
//! compiles and executes successfully.
#![allow(warnings)]

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MyInput_tracked_fn>
    + salsa::Has<MyInput_TrackedTrait_tracked_trait_fn>
{
}

#[salsa::db(jars(MyInput, MyInput_tracked_fn, MyInput_TrackedTrait_tracked_trait_fn))]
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
trait TrackedTrait {
    type Type;
    fn untracked_trait_fn();
}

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
        this: salsa::Branded<'db, 'b, Self>,
        other: salsa::Branded<'db, 'b, Self>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(
            Self::field_in(query.slotted(this), query)
                + Self::field_in(query.slotted(other), query),
        )
    }
}

#[salsa::tracked]
impl TrackedTrait for MyInput {
    type Type = u32;

    #[salsa::tracked(returns(copy))]
    fn tracked_trait_fn<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Self>,
        ty: Self::Type,
    ) -> Result<Self::Type, salsa::Stopped> {
        Self::untracked_trait_fn();
        Ok(*MyInput_tracked_fn::in_query(query, this, this)? + ty)
    }

    fn untracked_trait_fn() {}
}

#[test]
fn execute() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let object = MyInput::new_in(session, 10).key();
            assert_eq!(
                MyInput_TrackedTrait_tracked_trait_fn::in_session(session, object, 1).unwrap(),
                21
            );
        })
        .unwrap();
}
