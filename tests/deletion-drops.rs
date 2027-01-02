//! Basic deletion test:
//!
//! * entities not created in a revision are deleted, as is any memoized data keyed on them.

mod common;

use salsa::Setter;
use test_log::test;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyTracked<'static>>
    + salsa::Has<create_tracked_struct>
{
}

#[salsa::db(jars(MyInput, MyTracked<'static>, create_tracked_struct))]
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
    identity: u32,
}

#[salsa::tracked]
struct MyTracked<'db> {
    #[returns(copy)]
    identifier: u32,

    #[tracked]
    #[returns(ref)]
    field: Bomb,
}

thread_local! {
    static DROPPED: std::cell::RefCell<Vec<u32>> = const { std::cell::RefCell::new(vec![]) };
}

fn dropped() -> Vec<u32> {
    DROPPED.with(|d| d.borrow().clone())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bomb {
    identity: u32,
}

impl Drop for Bomb {
    fn drop(&mut self) {
        DROPPED.with(|d| d.borrow_mut().push(self.identity));
    }
}

#[salsa::tracked(returns(copy))]
fn create_tracked_struct<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    this: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<MyTracked<'static>, TestDb>, salsa::Stopped> {
    let identity = MyInput::identity_in(query.slotted(this), query);
    let made = MyTracked::new_in(query, identity, Bomb { identity });
    Ok(query.detach(made.slotted().key()))
}

fn new_input(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    identity: u32,
) -> salsa::Detached<MyInput, TestDb> {
    outside
        .session(db, |session| {
            let made = MyInput::new_in(session, identity).key();
            session.detach(made)
        })
        .unwrap()
}

/// The identity of the bomb of the struct that the input creates.
fn create(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    input: salsa::Detached<MyInput, TestDb>,
) -> u32 {
    outside
        .session(db, |session| {
            let tracked =
                create_tracked_struct::in_session(session, session.attach(input).unwrap()).unwrap();
            let tracked = session.slotted(session.attach::<MyTracked<'static>>(tracked).unwrap());
            MyTracked::field_in(tracked, session).identity
        })
        .unwrap()
}

#[test]
fn deletion_drops() {
    let (mut db, mut outside) = TestDb::open();

    let input = new_input(&mut outside, &db, 22);
    expect_test::expect![[r#"
        []
    "#]]
    .assert_debug_eq(&dropped());

    assert_eq!(create(&mut outside, &db, input), 22);
    expect_test::expect![[r#"
        []
    "#]]
    .assert_debug_eq(&dropped());

    MyInput::set_identity(&mut outside, input, &mut db)
        .unwrap()
        .to(44);
    expect_test::expect![[r#"
        []
    "#]]
    .assert_debug_eq(&dropped());

    // Now that we execute with rev = 44, the old id is put on the free list
    assert_eq!(create(&mut outside, &db, input), 44);
    expect_test::expect![[r#"
        []
    "#]]
    .assert_debug_eq(&dropped());

    // When we execute again with `input1`, that id is re-used, so the old value is deleted
    let input1 = new_input(&mut outside, &db, 66);
    create(&mut outside, &db, input1);
    expect_test::expect![[r#"
        [
            22,
        ]
    "#]]
    .assert_debug_eq(&dropped());
}
