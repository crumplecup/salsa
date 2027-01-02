//! Test that the `constructor` macro overrides
//! the `new` method's name and `get` and `set`
//! change the name of the getter and setter of the fields.
#![allow(warnings)]

use std::fmt::Display;

use salsa::Setter;

trait Needs:
    salsa::Database
    + Db
    + salsa::Has<MyInput>
    + salsa::Has<MyInterned<'static>>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<tracked_text>
    + salsa::Identity<Is = TestDb>
{
}

#[salsa::db(jars(MyInput, MyInterned<'static>, MyTracked<'static>, tracked_text))]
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

impl Db for TestDb {}

trait Db: salsa::Database {}

#[salsa::input(constructor = from_string)]
struct MyInput {
    #[get(text)]
    #[set(set_text)]
    field: String,
}

#[salsa::interned(constructor = from_string)]
struct MyInterned<'db> {
    #[get(text)]
    #[returns(ref)]
    field: String,
}

#[salsa::tracked(constructor = from_string)]
struct MyTracked<'db> {
    #[get(text)]
    field: String,
}

#[salsa::tracked(returns(copy))]
fn tracked_text<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<usize, salsa::Stopped> {
    let made = MyTracked::from_string_in(query, "tracked".to_string());
    Ok(MyTracked::text_in(made.slotted(), query).len())
}

/// The names that the attributes give are the names of the session forms, which are named after them.
#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let input = MyInput::from_string_in(session, "input".to_string());
            assert_eq!(MyInput::text_in(input, session), "input");

            let interned = MyInterned::from_string_in(session, "interned".to_string());
            assert_eq!(MyInterned::text_in(interned, session), "interned");

            assert_eq!(
                tracked_text::in_session(session, input.key()).unwrap(),
                "tracked".len()
            );

            session.detach(input.key())
        })
        .unwrap();
    MyInput::set_text(&mut outside, input, &mut db)
        .unwrap()
        .to("changed".to_string());
    outside
        .session(&db, |session| {
            let input = session.slotted(session.attach(input).unwrap());
            assert_eq!(MyInput::text_in(input, session), "changed");
        })
        .unwrap();
}
