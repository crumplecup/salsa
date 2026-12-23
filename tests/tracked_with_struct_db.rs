//! Test that a setting a field on a `#[salsa::input]`
//! overwrites and returns the old value.

use salsa::Database;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<create_tracked_list>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, create_tracked_list))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input(debug)]
struct MyInput {
    field: String,
}

#[salsa::tracked(debug)]
struct MyTracked<'db> {
    #[tracked]
    #[returns(copy)]
    data: MyInput,
    #[tracked]
    next: MyList,
}

#[derive(PartialEq, Eq, Clone, Debug)]
enum MyList {
    None,
    Next(salsa::Detached<MyTracked<'static>, TestDb>),
}

#[salsa::tracked(returns(copy))]
fn create_tracked_list(db: &impl Needs, input: MyInput) -> salsa::Detached<MyTracked<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let t0 = MyTracked::new(db, input, MyList::None);
                    MyTracked::new(
                        db,
                        input,
                        MyList::Next(query.detach(query.adopt(t0).unwrap())),
                    )
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn execute() {
    TestDb::default().attach(|db| {
        let input = MyInput::new(db, "foo".to_string());
        let t0: MyTracked = create_tracked_list(db, input).to_db(db);
        let t1 = create_tracked_list(db, input);
        expect_test::expect![[r#"
            MyTracked {
                [salsa id]: Id(81),
            }
        "#]]
        .assert_debug_eq(&t0);
        assert_eq!(t0, t1.to_db(db));
    })
}
