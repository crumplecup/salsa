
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
    #[salsa::tracked(returns(ref))]
    fn test(self, db: &impl Needs) -> Vec<String> {
        (0..self.number(db)).map(|i| format!("test {i}")).collect()
    }
}

#[test]
fn invoke() {
    TestDb::default().attach(|db| {
        let input = Input::new(db, 3);
        let x: &Vec<String> = input.test(db);
        expect_test::expect![[r#"
            [
                "test 0",
                "test 1",
                "test 2",
            ]
        "#]]
        .assert_debug_eq(x);
    })
}
