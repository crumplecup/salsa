//! Cycle initializers cannot directly create tracked structs because replacing the initial memo
//! does not transfer ownership of those structs. This also applies to `cycle_result` when it
//! supplies the initial provisional value.
//!
//! An initializer can call another tracked query that creates and owns the struct. Check that
//! this preserves the struct's identity across revisions and updates its specified value.

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Item<'static>>
    + salsa::Has<Input>
    + salsa::Has<cycle>
    + salsa::Has<fallback>
    + salsa::Has<specified>
    + salsa::Has<initial_item>
    + salsa::Has<cycle_with_helper>
{
}

#[salsa::db(jars(Item<'static>, Input, cycle, fallback, specified, initial_item, cycle_with_helper))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::tracked]
struct Item<'db> {
    #[returns(copy)]
    value: u32,
}

fn initial<D: Needs>(
    db: &D,
    _id: salsa::Id,
) -> Result<salsa::Detached<Item<'static>, <D as salsa::Identity>::Is>, salsa::Failed> {
    Ok(salsa::with_query(db, |query| query.detach(Item::new_in(query, 42).key())).unwrap())
}

#[salsa::tracked(returns(copy), cycle_initial = |db, id, _| initial(db, id))]
fn cycle<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Failed> {
    Ok(*cycle::in_query(query)?)
}

#[test]
#[should_panic(expected = "cycle initializers cannot directly create tracked structs")]
fn initializer_cannot_create_tracked_structs() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| cycle::in_session(session).unwrap()).unwrap();
}

#[salsa::tracked(returns(copy), cycle_result = initial)]
fn fallback<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Failed> {
    Ok(*fallback::in_query(query)?)
}

#[test]
#[should_panic(expected = "cycle initializers cannot directly create tracked structs")]
fn fallback_initializer_cannot_create_tracked_structs() {
    let db = TestDb::default();
    salsa::with_session(&db, |session| fallback::in_session(session).unwrap()).unwrap();
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    revision: u32,
}

#[salsa::tracked(returns(copy), specify)]
fn specified<'db, 'b>(
    _query: &salsa::Query<'db, 'b, impl Needs>,
    _item: salsa::Branded<'db, 'b, Item<'db>>,
) -> Result<u32, salsa::Failed> {
    Ok(100)
}

#[salsa::tracked(returns(copy))]
fn initial_item<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Failed> {
    let revision = Input::revision_in(query.slotted(input), query);
    let item = Item::new_in(query, 42);
    specified::specify_in(query, item, Ok(revision));
    Ok(query.detach(item.key()))
}

#[salsa::tracked(returns(copy), cycle_initial = |db, _, _, input: Input| Ok(salsa::with_query(db, |query| *initial_item::in_query(query, query.adopt(input).unwrap()).unwrap()).unwrap()))]
fn cycle_with_helper<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Failed> {
    Ok(*cycle_with_helper::in_query(query, input)?)
}

#[test]
fn initializer_can_return_tracked_structs_from_a_query() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Input::new_in(session, 0).key()).to_db(&db)
    })
    .unwrap();
    // The item and what is specified of it, as of the revision the query ran in.
    let read = |db: &TestDb| {
        salsa::with_session(db, |session| {
            let first =
                cycle_with_helper::in_session(session, session.adopt(input).unwrap()).unwrap();
            let item = session.attach::<Item<'static>>(first).unwrap();
            let value = Item::value_in(session.slotted(item), session);
            (
                first.id(),
                value,
                specified::in_session(session, item).unwrap(),
            )
        })
        .unwrap()
    };

    let (first_id, value, specified) = read(&db);
    assert_eq!((value, specified), (42, 0));

    input.set_revision(&mut db).to(1);
    let (second_id, value, specified) = read(&db);
    assert_eq!(second_id, first_id);
    assert_eq!((value, specified), (42, 1));
}
