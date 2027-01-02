//! Tests that the durability correctly propagates
//! to all cycle heads.

use salsa::Setter as _;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = MyDbImpl>
    + MyDb
    + salsa::Has<Input>
    + salsa::Has<Interned<'static>>
    + salsa::Has<query_a>
    + salsa::Has<query_b>
    + salsa::Has<query_c>
{
}

impl Needs for MyDbImpl {}

#[test_log::test]
fn low_durability_cycle_enter_from_different_head() {
    let (mut db, mut outside) = MyDbImpl::open();
    // Start with 0, the same as returned by cycle initial
    let input = outside
        .session(&db, |session| {
            let made = Input::builder(0).new_in(session).key();
            session.detach(made)
        })
        .unwrap();
    db.input = Some(input);

    assert_eq!(
        outside
            .session(&db, |session| query_a::in_session(session).unwrap())
            .unwrap(),
        0
    ); // Prime the Db

    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(10);

    assert_eq!(
        outside
            .session(&db, |session| query_b::in_session(session).unwrap())
            .unwrap(),
        10
    );
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

trait MyDb: salsa::Database {
    fn input(&self) -> salsa::Detached<Input, MyDbImpl>;
}

#[salsa::db(jars(Input, Interned<'static>, query_a, query_b, query_c))]
#[derive(Clone)]
struct MyDbImpl {
    storage: salsa::Storage<Self>,
    input: Option<salsa::Detached<Input, MyDbImpl>>,
}

impl MyDbImpl {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (
            Self {
                storage,
                input: Default::default(),
            },
            outside,
        )
    }
}

impl salsa::Database for MyDbImpl {}

impl MyDb for MyDbImpl {
    fn input(&self) -> salsa::Detached<Input, MyDbImpl> {
        self.input.unwrap()
    }
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_a<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    query_b::in_query(query)?;
    Ok(Input::value_in(
        {
            let made = query.attach(query.db().input()).unwrap();
            query.slotted(made)
        },
        query,
    ))
}

fn cycle_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, u32>>,
) -> u32 {
    0
}

#[salsa::interned]
struct Interned {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_initial=cycle_initial)]
fn query_b<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query_c::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn query_c<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    Ok(*query_a::in_query(query)?)
}
