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

#[salsa::tracked]
struct Item<'db> {
    #[returns(copy)]
    value: u32,
}

fn initial<D: Needs>(
    query: &mut salsa::Query<'_, '_, '_, D, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
) -> salsa::Detached<Item<'static>, <D as salsa::Identity>::Is> {
    {
        let made = Item::new_in(query, 42).key();
        query.detach(made)
    }
}

#[salsa::tracked(returns(copy), cycle_initial = |query, id, _| initial(query, id))]
fn cycle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Stopped> {
    Ok(*cycle::in_query(query)?)
}

#[test]
fn initializer_cannot_create_tracked_structs() {
    let (db, mut outside) = TestDb::open();
    let failed = outside
        .session(&db, |session| {
            cycle::in_session(session)
                .map_err(|stopped| session.why(stopped).expect("why it stopped"))
        })
        .unwrap()
        .expect_err("a cycle initializer that makes tracked structs is refused");
    assert!(
        matches!(
            failed.reason(),
            salsa::Reason::Unsupported(unsupported) if unsupported.kind() == salsa::Unmet::TrackedInInitial
        ),
        "{failed}"
    );
}

#[salsa::tracked(returns(copy), cycle_result = initial)]
fn fallback<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Stopped> {
    Ok(*fallback::in_query(query)?)
}

#[test]
fn fallback_initializer_cannot_create_tracked_structs() {
    let (db, mut outside) = TestDb::open();
    let failed = outside
        .session(&db, |session| {
            fallback::in_session(session)
                .map_err(|stopped| session.why(stopped).expect("why it stopped"))
        })
        .unwrap()
        .expect_err("a cycle initializer that makes tracked structs is refused");
    assert!(
        matches!(
            failed.reason(),
            salsa::Reason::Unsupported(unsupported) if unsupported.kind() == salsa::Unmet::TrackedInInitial
        ),
        "{failed}"
    );
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    revision: u32,
}

#[salsa::tracked(returns(copy), specify)]
fn specified<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _item: salsa::Branded<'db, 'b, Item<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(100)
}

#[salsa::tracked(returns(copy))]
fn initial_item<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Stopped> {
    let revision = Input::revision_in(query.slotted(input), query);
    let item = Item::new_in(query, 42);
    let item = specified::specify_in(query, item, revision);
    Ok(query.detach(item.key()))
}

fn initial_from_a_query<D: Needs>(
    query: &mut salsa::Query<'_, '_, '_, D, salsa::Anyone, impl salsa::Running>,
    input: Input,
) -> salsa::Detached<Item<'static>, <D as salsa::Identity>::Is> {
    let input = query.adopt(input).unwrap();
    *initial_item::in_query(query, input).unwrap()
}

#[salsa::tracked(returns(copy), cycle_initial = |query, _, _, input: Input| initial_from_a_query(query, input))]
fn cycle_with_helper<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Item<'static>, TestDb>, salsa::Stopped> {
    Ok(*cycle_with_helper::in_query(query, input)?)
}

#[test]
fn initializer_can_return_tracked_structs_from_a_query() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    // The item and what is specified of it, as of the revision the query ran in.
    let read = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let first =
                    cycle_with_helper::in_session(session, session.attach(input).unwrap()).unwrap();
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

    let (first_id, value, specified) = read(&mut outside, &db);
    assert_eq!((value, specified), (42, 0));

    Input::set_revision(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    let (second_id, value, specified) = read(&mut outside, &db);
    assert_eq!(second_id, first_id);
    assert_eq!((value, specified), (42, 1));
}
