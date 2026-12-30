use salsa::{Branded, Query};

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<test> {}

#[salsa::db(jars(Input, test))]
#[derive(Default, Clone)]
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

#[salsa::input]
struct Input {
    #[returns(copy)]
    number: usize,
}

#[salsa::tracked(returns(ref))]
fn test<'db, 'b>(
    query: &Query<'db, 'b, impl Needs>,
    input: Branded<'db, 'b, Input>,
) -> Result<Vec<String>, salsa::Stopped> {
    Ok((0..Input::number_in(query.slotted(input), query))
        .map(|i| format!("test {i}"))
        .collect())
}

#[test]
fn invoke() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = Input::new_in(session, 3);
            let x: &Vec<String> = test::in_session(session, input.key()).unwrap();
            expect_test::expect![[r#"
            [
                "test 0",
                "test 1",
                "test 2",
            ]
        "#]]
            .assert_debug_eq(x);
        })
        .unwrap();
}
