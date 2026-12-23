//! Cycle initializers cannot directly create tracked structs because replacing the initial memo
//! does not transfer ownership of those structs. This also applies to `cycle_result` when it
//! supplies the initial provisional value.
//!
//! An initializer can call another tracked query that creates and owns the struct. Check that
//! this preserves the struct's identity across revisions and updates its specified value.

use salsa::Setter;

trait Needs:
    salsa::Database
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
) -> salsa::Detached<Item<'static>, <D as salsa::Identity>::Is> {
    salsa::with_query(db, |query| {
        query.detach(query.adopt(Item::new(db, 42)).unwrap())
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), cycle_initial = |db, id, _| initial(db, id))]
fn cycle(db: &impl Needs) -> salsa::Detached<Item<'static>, _> {
    cycle(db)
}

#[test]
#[should_panic(expected = "cycle initializers cannot directly create tracked structs")]
fn initializer_cannot_create_tracked_structs() {
    let db = TestDb::default();
    cycle(&db);
}

#[salsa::tracked(returns(copy), cycle_result = initial)]
fn fallback(db: &impl Needs) -> salsa::Detached<Item<'static>, _> {
    fallback(db)
}

#[test]
#[should_panic(expected = "cycle initializers cannot directly create tracked structs")]
fn fallback_initializer_cannot_create_tracked_structs() {
    let db = TestDb::default();
    fallback(&db);
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    revision: u32,
}

#[salsa::tracked(returns(copy), specify)]
fn specified(_db: &impl Needs, _item: Item<'_>) -> u32 {
    100
}

#[salsa::tracked(returns(copy))]
fn initial_item(db: &impl Needs, input: Input) -> salsa::Detached<Item<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({
                    let revision = input.revision(db);
                    let item = Item::new(db, 42);
                    specified::specify(db, item, revision);
                    item
                })
                .unwrap(),
        )
    })
    .unwrap()
}

#[salsa::tracked(returns(copy), cycle_initial = |db, _, _, input| initial_item(db, input))]
fn cycle_with_helper(db: &impl Needs, input: Input) -> salsa::Detached<Item<'static>, _> {
    cycle_with_helper(db, input)
}

#[test]
fn initializer_can_return_tracked_structs_from_a_query() {
    let mut db = TestDb::default();
    let input = Input::new(&db, 0);
    let first = cycle_with_helper(&db, input);
    let first_id = first.id();
    assert_eq!(first.to_db(&db).value(&db), 42);
    assert_eq!(specified(&db, first.to_db(&db)), 0);

    input.set_revision(&mut db).to(1);
    let second = cycle_with_helper(&db, input);
    assert_eq!(second.id(), first_id);
    assert_eq!(second.to_db(&db).value(&db), 42);
    assert_eq!(specified(&db, second.to_db(&db)), 1);
}
