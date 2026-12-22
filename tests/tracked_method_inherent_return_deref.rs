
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
    TestDb::default().attach(|db| {
        let input = Input::new(db, 3);
        let x: &[String] = input.test(db);

        assert_eq!(
            x,
            &[
                "test 0".to_string(),
                "test 1".to_string(),
                "test 2".to_string()
            ]
        );
    })
}
