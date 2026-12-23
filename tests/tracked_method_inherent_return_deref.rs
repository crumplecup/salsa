use salsa::Database;

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<Input_test> {}

#[salsa::db(jars(Input, Input_test))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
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
    fn test(self, db: &impl Needs) -> Vec<String> {
        (0..self.number(db)).map(|i| format!("test {i}")).collect()
    }
}

#[test]
fn invoke() {
    use salsa::plumbing::KeyedFn;
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let input = Input::new_in(session, 3);
        let x: &[String] = Input_test::handle().fetch(session, input.key());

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
