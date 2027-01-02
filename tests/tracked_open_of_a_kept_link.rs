//! A link to a tracked struct is opened with nothing looked at only when it says which function made the struct (`By<f>`) and the value
//! it is in was read from `f`: a verified memo of `f` has its outputs verified with it, and a struct that `f` stopped making is an output
//! that changed, so what read `f` runs again. A link that is kept anywhere else is attached, which looks (see `tracked_stale_link`), and
//! a link that a read of another function gave is not opened at all: that is a compile error (`tests/compile-fail`), where it used to
//! be a panic on a slot that was gone.

use salsa::Setter;

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked]
struct Child<'db> {
    value: u32,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Child<'static>>
    + salsa::Has<make>
    + salsa::Has<use_it>
    + salsa::Has<Input_made_by_a_method>
    + salsa::Has<use_the_method>
{
}

#[salsa::db(jars(Input, Child<'static>, make, use_it, Input_made_by_a_method, use_the_method))]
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

/// Makes a child while the input is not zero, and says in the type of the link it gives that it made it.
#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::By<make>>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<salsa::Detached<Child<'static>, TestDb, salsa::By<make>>>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    if value == 0 {
        return Ok(None);
    }
    Ok(Some({
        let made = Child::new_in(query, value);
        query.detach_made(&made)
    }))
}

/// Opens the link in what it read from `make`, with no check, whenever there is one.
#[salsa::tracked(returns(copy))]
fn use_it<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<u32>, salsa::Stopped> {
    let Some(link) = make::in_query(query, input)?.some() else {
        return Ok(None);
    };
    let child = query.open::<Child<'static>>(link);
    Ok(Some(*Child::value_in(query.slotted(child), query)))
}

#[salsa::tracked]
impl Input {
    /// A tracked method is a function of the module named after the type and the method, and that name is what the link says made it.
    #[salsa::tracked(returns(copy))]
    fn made_by_a_method<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::By<Input_made_by_a_method>>,
        this: salsa::Branded<'db, 'b, Input>,
    ) -> Result<
        Option<salsa::Detached<Child<'static>, TestDb, salsa::By<Input_made_by_a_method>>>,
        salsa::Stopped,
    > {
        let value = Input::value_in(query.slotted(this), query);
        Ok((value != 0).then(|| {
            let made = Child::new_in(query, value);
            query.detach_made(&made)
        }))
    }
}

/// Opens the link in what it read from the method.
#[salsa::tracked(returns(copy))]
fn use_the_method<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Option<u32>, salsa::Stopped> {
    let Some(link) = Input_made_by_a_method::in_query(query, input)?.some() else {
        return Ok(None);
    };
    let child = query.open::<Child<'static>>(link);
    Ok(Some(*Child::value_in(query.slotted(child), query)))
}

#[test]
fn a_link_made_by_a_tracked_method_is_opened_from_a_read_of_the_method() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 3).key();
            session.detach(made)
        })
        .unwrap();
    let ask = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    use_the_method::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };
    assert_eq!(ask(&mut outside, &db), Some(3));
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(0);
    assert_eq!(ask(&mut outside, &db), None);
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(9);
    assert_eq!(ask(&mut outside, &db), Some(9));
}

#[test]
fn a_link_opened_from_a_read_of_its_maker_follows_the_maker() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 5).key();
            session.detach(made)
        })
        .unwrap();
    let ask = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    use_it::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };
    assert_eq!(ask(&mut outside, &db), Some(5));

    // The maker stops making the child, and what opened the link read the maker, so it runs again and is not given a struct that is gone.
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(0);
    assert_eq!(ask(&mut outside, &db), None);

    // And makes another, which is read.
    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(7);
    assert_eq!(ask(&mut outside, &db), Some(7));
}
