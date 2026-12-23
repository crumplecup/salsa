#![cfg(feature = "salsa_unstable")]

trait Needs:
    salsa::Database
    + salsa::Has<InternedStruct<'static>>
    + salsa::Has<InputStruct>
    + salsa::Has<TrackedStruct<'static>>
    + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(InternedStruct<'static>, InputStruct, TrackedStruct<'static>, tracked_fn))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}
#[salsa::interned(debug)]
struct InternedStruct<'db> {
    name: String,
}

#[salsa::input(debug)]
struct InputStruct {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(debug)]
struct TrackedStruct<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn(db: &impl Needs, input: InputStruct) -> salsa::Detached<TrackedStruct<'static>, _> {
    salsa::with_query(db, |query| {
        query.detach(
            query
                .adopt({ TrackedStruct::new(db, input.field(db) * 2) })
                .unwrap(),
        )
    })
    .unwrap()
}

#[test]
fn execute() {
    use salsa::plumbing::ZalsaDatabase;
    let db = TestDb::default();

    let interned1 = InternedStruct::new(&db, "Salsa".to_string());
    let interned2 = InternedStruct::new(&db, "Salsa2".to_string());

    // test interned structs
    let interned = salsa::plumbing::interned::IngredientImpl::entries(
        InternedStruct::ingredient_bound(db.zalsa()),
    )
    .collect::<Vec<_>>();

    assert_eq!(interned.len(), 2);
    assert_eq!(interned[0].as_struct(), interned1);
    assert_eq!(interned[1].as_struct(), interned2);
    assert_eq!(interned[0].fields().0, "Salsa");
    assert_eq!(interned[1].fields().0, "Salsa2");

    // test input structs
    let input1 = InputStruct::new(&db, 22);

    let inputs = InputStruct::ingredient(&db).entries().collect::<Vec<_>>();

    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0].as_struct(), input1);
    assert_eq!(inputs[0].value().fields().0, 22);

    // test tracked structs
    let tracked1 = tracked_fn(&db, input1);
    assert_eq!(tracked1.to_db(&db).field(&db), 44);

    let tracked = salsa::plumbing::tracked_struct::IngredientImpl::entries(
        TrackedStruct::ingredient_bound(db.zalsa()),
    )
    .collect::<Vec<_>>();

    assert_eq!(tracked.len(), 1);
    assert_eq!(tracked[0].as_struct(), tracked1.to_db(&db));
    assert_eq!(tracked[0].fields().0, tracked1.to_db(&db).field(&db));
}
