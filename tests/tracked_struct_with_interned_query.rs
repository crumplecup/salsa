mod common;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<Tracked<'static>>
    + salsa::Has<query_tracked>
    + salsa::Has<join>
{
}

#[salsa::db(jars(MyInput, Tracked<'static>, query_tracked, join))]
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
struct MyInput {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked]
struct Tracked<'db> {
    value: String,
}

#[salsa::tracked(returns(copy))]
fn query_tracked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<Tracked<'static>, TestDb>, salsa::Stopped> {
    let value = MyInput::value_in(query.slotted(input), query);
    Ok({
        let made = Tracked::new_in(query, format!("{value}")).slotted().key();
        query.detach(made)
    })
}

/// A query with a tracked struct among several arguments takes the struct as the handle that was kept: a tracked struct can be gone
/// when a key that names it is run again, so it is attached where the query runs, which checks that it is there.
#[salsa::tracked(returns(clone))]
fn join<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Detached<Tracked<'static>, TestDb>,
    with: String,
) -> Result<String, salsa::Stopped> {
    let tracked = query.attach::<Tracked<'static>>(tracked).unwrap();
    Ok(format!(
        "{}{}",
        Tracked::value_in(query.slotted(tracked), query),
        with
    ))
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 1).key();
            session.detach(made)
        })
        .unwrap();
    let joined = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let tracked =
                    query_tracked::in_session(session, session.attach(input).unwrap()).unwrap();
                join::in_session(session, tracked, "world".to_string()).unwrap()
            })
            .unwrap()
    };

    assert_eq!(joined(&mut outside, &db), "1world");

    // Create a new revision: This puts the tracked struct created in revision 0
    // into the free list.
    MyInput::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(joined(&mut outside, &db), "2world");

    // Create a new revision: The tracked struct created in revision 0 is now
    // reused, including its id. The argument to `join` will hash and compare
    // equal to the argument used in revision 0 but the return value should be
    // 3world and not 1world.
    MyInput::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(3);
    assert_eq!(joined(&mut outside, &db), "3world");
}
