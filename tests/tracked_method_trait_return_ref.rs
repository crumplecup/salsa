trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<Input_Trait_test> {}

#[salsa::db(jars(Input, Input_Trait_test))]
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

pub trait Trait {}

#[salsa::tracked]
impl Trait for Input {
    #[salsa::tracked(returns(ref))]
    fn test<'db, 'b>(
        query: &salsa::Query<'db, 'b, impl Needs>,
        this: salsa::Branded<'db, 'b, Input>,
    ) -> Result<Vec<String>, salsa::Stopped> {
        Ok((0..Input::number_in(query.slotted(this), query))
            .map(|i| format!("test {i}"))
            .collect())
    }
}

#[test]
fn invoke() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = Input::new_in(session, 3);
            let x: &Vec<String> = Input_Trait_test::in_session(session, input.key()).unwrap();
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
