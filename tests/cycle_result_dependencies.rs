use salsa::Setter;

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<has_cycle> {}

#[salsa::db(jars(Input, has_cycle))]
#[derive(Clone)]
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
    value: i32,
}

#[salsa::tracked(returns(copy), cycle_result=cycle_result)]
fn has_cycle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<i32, salsa::Stopped> {
    Ok(*has_cycle::in_query(query, input)?)
}

fn cycle_result(
    query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    input: Input,
) -> i32 {
    Input::value_in(query.slotted(query.adopt(input).unwrap()), query)
}

#[test]
fn cycle_result_dependencies_are_recorded() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 123).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                has_cycle::in_session(session, session.attach(input).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(run(&mut outside, &db), 123);

    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(456);
    assert_eq!(run(&mut outside, &db), 456);
}
