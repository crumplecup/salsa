trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<Input_Trait_test> {}

#[salsa::db(jars(Input, Input_Trait_test))]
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

trait Trait {
    fn test(self, db: &impl Needs) -> &Vec<String>;
}

#[salsa::tracked]
impl Trait for Input {
    #[salsa::tracked(returns(ref))]
    fn test(self, db: &impl Needs) -> Vec<String> {
        (0..self.number(db)).map(|i| format!("test {i}")).collect()
    }
}

#[test]
fn invoke() {
    use salsa::plumbing::KeyedFn;
    // The trait method has the shape that it was declared with.
    let _: fn(Input, &TestDb) -> &Vec<String> = <Input as Trait>::test;
    let db = TestDb::default();
    salsa::with_session(&db, |session| {
        let input = Input::new_in(session, 3);
        let x: &Vec<String> = Input_Trait_test::handle().fetch(session, input.key());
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
