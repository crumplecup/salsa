
use salsa::{Database, Setter};

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<has_cycle> {}

#[salsa::db(jars(Input, has_cycle))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: i32,
}

#[salsa::tracked(returns(copy), cycle_result=cycle_result)]
fn has_cycle(db: &impl Needs, input: Input) -> i32 {
    has_cycle(db, input)
}

fn cycle_result(db: &impl Needs, _id: salsa::Id, input: Input) -> i32 {
    input.value(db)
}

#[test]
fn cycle_result_dependencies_are_recorded() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 123);
    assert_eq!(has_cycle(&db, input), 123);

    input.set_value(&mut db).to(456);
    assert_eq!(has_cycle(&db, input), 456);
}
