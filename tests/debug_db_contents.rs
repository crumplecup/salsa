#![cfg(feature = "salsa_unstable")]

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<InternedStruct<'static>>
    + salsa::Has<InputStruct>
    + salsa::Has<TrackedStruct<'static>>
    + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(InternedStruct<'static>, InputStruct, TrackedStruct<'static>, tracked_fn))]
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
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, InputStruct>,
) -> Result<salsa::Detached<TrackedStruct<'static>, TestDb>, salsa::Stopped> {
    let field = InputStruct::field_in(query.slotted(input), query);
    Ok({
        let made = TrackedStruct::new_in(query, field * 2).slotted().key();
        query.detach(made)
    })
}

#[test]
fn execute() {
    use salsa::plumbing::ZalsaDatabase;

    let (db, mut outside) = TestDb::open();
    let (interned1, interned2) = outside
        .session(&db, |session| {
            let interned1 = InternedStruct::new_in(session, "Salsa".to_string());
            let interned2 = InternedStruct::new_in(session, "Salsa2".to_string());
            (
                session.detach(interned1.key()),
                session.detach(interned2.key()),
            )
        })
        .unwrap();

    // test interned structs
    let interned = salsa::plumbing::interned::IngredientImpl::entries(
        InternedStruct::ingredient_bound(db.zalsa()),
    )
    .collect::<Vec<_>>();
    assert_eq!(interned.len(), 2);
    assert_eq!(
        salsa::plumbing::AsId::as_id(&interned[0].as_struct()),
        interned1.id()
    );
    assert_eq!(
        salsa::plumbing::AsId::as_id(&interned[1].as_struct()),
        interned2.id()
    );
    assert_eq!(interned[0].fields().0, "Salsa");
    assert_eq!(interned[1].fields().0, "Salsa2");

    // test input structs
    let input1 = outside
        .session(&db, |session| {
            let made = InputStruct::new_in(session, 22).key();
            session.detach(made)
        })
        .unwrap();
    let inputs = InputStruct::ingredient(&db).entries().collect::<Vec<_>>();
    assert_eq!(inputs.len(), 1);
    assert_eq!(
        salsa::plumbing::AsId::as_id(&inputs[0].as_struct()),
        input1.id()
    );
    assert_eq!(inputs[0].value().fields().0, 22);

    // test tracked structs
    let (tracked1, field) = outside
        .session(&db, |session| {
            let tracked1 =
                tracked_fn::in_session(session, session.attach(input1).unwrap()).unwrap();
            let slot = session.slotted(session.attach::<TrackedStruct<'static>>(tracked1).unwrap());
            (tracked1, TrackedStruct::field_in(slot, session))
        })
        .unwrap();
    assert_eq!(field, 44);
    let tracked = salsa::plumbing::tracked_struct::IngredientImpl::entries(
        TrackedStruct::ingredient_bound(db.zalsa()),
    )
    .collect::<Vec<_>>();
    assert_eq!(tracked.len(), 1);
    assert_eq!(
        salsa::plumbing::AsId::as_id(&tracked[0].as_struct()),
        tracked1.id()
    );
    assert_eq!(tracked[0].fields().0, field);
}
