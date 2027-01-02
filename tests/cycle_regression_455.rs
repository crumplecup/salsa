use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<memoized>
    + salsa::Has<memoized_a>
    + salsa::Has<memoized_b>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, memoized, memoized_a, memoized_b))]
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

#[salsa::tracked(returns(copy))]
fn memoized<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<u32, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok(*{
        let arg = MyTracked::new_in(query, field).key();
        memoized_a::in_query(query, arg)
    }?)
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn memoized_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    MyTracked::new_in(query, 0);
    Ok(*memoized_b::in_query(query, tracked)?)
}
fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
    _input: MyTracked,
) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn memoized_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, MyTracked<'db>>,
) -> Result<u32, salsa::Stopped> {
    let incr = MyTracked::field_in(query.slotted(tracked), query);
    let a = *memoized_a::in_query(query, tracked)?;
    Ok(if a > 8 { a } else { a + incr })
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[test]
fn cycle_memoized() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 2).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    memoized::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };
    assert_eq!(run(&mut outside, &db), 10);
    MyInput::set_field(&mut outside, input, &mut db)
        .unwrap()
        .to(3);
    assert_eq!(run(&mut outside, &db), 9);
}
