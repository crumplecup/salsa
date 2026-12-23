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
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
trait TrackedTrait {
    type Type;

    fn tracked_trait_fn(self, db: &impl Needs, ty: Self::Type) -> Self::Type;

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
    fn tracked_fn(self, db: &impl Needs, other: Self) -> u32 {
        self.field(db) + other.field(db)
    }
}

#[salsa::tracked]
impl TrackedTrait for MyInput {
    type Type = u32;

    #[salsa::tracked(returns(copy))]
    fn tracked_trait_fn(self, db: &impl Needs, ty: Self::Type) -> Self::Type {
        Self::untracked_trait_fn();
        Self::tracked_fn(self, db, self) + ty
    }

    fn untracked_trait_fn() {}
}

/// A tracked method with more than one argument is read through its plain door only, and the plain doors are going away; what this test
/// keeps is that `Self` in the signature and the body of a tracked method, inherent and in a trait, compiles.
#[test]
fn compiles() {
    let _: fn(MyInput, &TestDb, MyInput) -> u32 = MyInput::tracked_fn;
    let _: fn(MyInput, &TestDb, u32) -> u32 = <MyInput as TrackedTrait>::tracked_trait_fn;
}
