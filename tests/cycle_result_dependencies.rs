use salsa::Setter;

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
fn has_cycle<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<i32, salsa::Failed> {
    Ok(*has_cycle::in_query(query, input)?)
}

fn cycle_result(db: &impl Needs, _id: salsa::Id, input: Input) -> Result<i32, salsa::Failed> {
    Ok(salsa::with_query(db, |query| {
        Input::value_in(query.slotted(query.adopt(input).unwrap()), query)
    })
    .unwrap())
}

#[test]
fn cycle_result_dependencies_are_recorded() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Input::new_in(session, 123).key())
    })
    .unwrap()
    .to_db(&db);
    let run = |db: &TestDb| {
        salsa::with_session(db, |session| {
            has_cycle::in_session(session, session.adopt(input).unwrap()).unwrap()
        })
        .unwrap()
    };
    assert_eq!(run(&db), 123);

    input.set_value(&mut db).to(456);
    assert_eq!(run(&db), 456);
}
