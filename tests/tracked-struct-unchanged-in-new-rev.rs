use salsa::{Database as Db, Setter};
use test_log::test;

trait Needs:
    salsa::Database
    + Db
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_fn>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, tracked_fn))]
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
    field: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    field: u32,
}

#[salsa::tracked(returns(copy))]
fn tracked_fn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let field = MyInput::field_in(query.slotted(input), query);
    Ok({
        let made = MyTracked::new_in(query, field / 2).key();
        query.detach(made)
    })
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let [input1, input2] = outside
        .session(&db, |session| {
            [22, 44].map(|field| {
                let made = MyInput::new_in(session, field).key();
                session.detach(made)
            })
        })
        .unwrap()
        .map(|input| input);
    let run =
        |outside: &mut salsa::Outside<_>, db: &TestDb, input: salsa::Detached<MyInput, TestDb>| {
            outside
                .session(db, |session| {
                    tracked_fn::in_session(session, session.attach(input).unwrap()).unwrap()
                })
                .unwrap()
        };

    let _tracked1 = run(&mut outside, &db, input1);
    let _tracked2 = run(&mut outside, &db, input2);

    // modify the input and change the revision
    MyInput::set_field(&mut outside, input1, &mut db)
        .unwrap()
        .to(24);
    let tracked2 = run(&mut outside, &db, input2);

    // this should not panic
    outside
        .session(&db, |session| {
            let tracked2 = session.attach::<MyTracked<'static>>(tracked2).unwrap();
            MyTracked::field_in(session.slotted(tracked2), session);
        })
        .unwrap();
}
