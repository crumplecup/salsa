mod common;

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Tracked<'static>>
    + salsa::Has<MyInput>
    + salsa::Has<intermediate>
    + salsa::Has<accumulate>
    + salsa::Has<read_tracked_1>
    + salsa::Has<read_tracked_2>
{
}

#[salsa::db(jars(Tracked<'static>, MyInput, intermediate, accumulate, read_tracked_1, read_tracked_2))]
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

// A tracked struct with mixed tracked and untracked fields to ensure
// the correct field indices are used when tracking dependencies.
#[salsa::tracked]
struct Tracked<'db> {
    #[returns(copy)]
    untracked_1: usize,

    #[tracked]
    #[returns(copy)]
    tracked_1: usize,

    #[returns(copy)]
    untracked_2: usize,

    #[returns(copy)]
    untracked_3: usize,

    #[tracked]
    #[returns(copy)]
    tracked_2: usize,

    #[returns(copy)]
    untracked_4: usize,
}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    field1: usize,
    #[returns(copy)]
    field2: usize,
}

#[salsa::tracked(returns(copy))]
fn intermediate<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<salsa::Detached<Tracked<'static>, TestDb>, salsa::Stopped> {
    let input = query.slotted(input);
    let tracked = {
        let arg0 = MyInput::field1_in(input, query);
        let arg1 = MyInput::field2_in(input, query);
        Tracked::new_in(query, 0, arg0, 0, 0, arg1, 0)
    };
    Ok(query.detach(tracked.slotted().key()))
}

#[salsa::tracked(returns(copy))]
fn accumulate<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(usize, usize), salsa::Stopped> {
    let tracked = *intermediate::in_query(query, input)?;
    let tracked = query.attach::<Tracked<'static>>(tracked).unwrap();
    let one = *read_tracked_1::in_query(query, tracked)?;
    let two = *read_tracked_2::in_query(query, tracked)?;
    Ok((one, two))
}

#[salsa::tracked(returns(copy))]
fn read_tracked_1<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, Tracked<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Tracked::tracked_1_in(query.slotted(tracked), query))
}

#[salsa::tracked(returns(copy))]
fn read_tracked_2<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    tracked: salsa::Branded<'db, 'b, Tracked<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Tracked::tracked_2_in(query.slotted(tracked), query))
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let input = outside
        .session(&db, |session| {
            let made = MyInput::new_in(session, 1, 1).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    accumulate::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), (1, 1));

    // Should only re-execute `read_tracked_1`.
    MyInput::set_field1(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(run(&mut outside, &db), (2, 1));

    // Should only re-execute `read_tracked_2`.
    MyInput::set_field2(&mut outside, input, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(run(&mut outside, &db), (2, 2));
}
