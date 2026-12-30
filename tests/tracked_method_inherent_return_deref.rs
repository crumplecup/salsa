trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<Input_test> {}

#[salsa::db(jars(Input, Input_test))]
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

#[salsa::tracked]
impl Input {
    #[salsa::tracked(returns(deref))]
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
            let x: &[String] = Input_test::in_session(session, input.key()).unwrap();

            assert_eq!(
                x,
                &[
                    "test 0".to_string(),
                    "test 1".to_string(),
                    "test 2".to_string()
                ]
            );
        })
        .unwrap();
}
