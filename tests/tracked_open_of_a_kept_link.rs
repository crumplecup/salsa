//! `Query::open` takes a link out of a value that the running query read, and does not look at its slot: a value that a read gave is of a memo
//! that was verified, and what that memo names is made by the queries it depends on. A link that a query read out of an interned field and
//! gave back is not that: nothing the query depends on says when the child it names is deleted. It is a link that the query that made the
//! child never gave, and the type of the link does not say so.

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

/// Never reused, so that what is gone is only the tracked struct.
#[salsa::interned(revisions = usize::MAX)]
struct Holder<'db> {
    #[returns(copy)]
    link: salsa::Detached<Child<'static>, TestDb>,
    #[returns(copy)]
    input: salsa::Detached<Input, TestDb>,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Child<'static>>
    + salsa::Has<Holder<'static>>
    + salsa::Has<make>
    + salsa::Has<pass>
    + salsa::Has<use_it>
{
}

#[salsa::db(jars(Input, Child<'static>, Holder<'static>, make, pass, use_it))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}
impl salsa::Database for TestDb {}
impl Needs for TestDb {}

/// Makes a child and a holder of the link to it, while the input is not zero.
#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Option<salsa::Detached<Holder<'static>, TestDb>> {
    let value = Input::value_in(query.slotted(input), query);
    if value == 0 {
        return None;
    }
    let child = Child::new_in(query, value);
    let holder = Holder::new_in(query, query.detach(child.key()), query.detach(input));
    Some(query.detach(holder.key()))
}

/// Gives back the link the holder keeps, which it read from the field of an interned struct: it depends on nothing that says the child is gone.
#[salsa::tracked(returns(copy))]
fn pass<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> salsa::Detached<Child<'static>, TestDb> {
    Holder::link_in(query.slotted(holder), query)
}

/// Depends on the input, so that it runs again when it changes, and opens the link that `pass` gave as one that its read vouches for.
#[salsa::tracked(returns(copy))]
fn use_it<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> u32 {
    let input = query
        .attach::<Input>(Holder::input_in(query.slotted(holder), query))
        .unwrap();
    let value = Input::value_in(query.slotted(input), query);
    let link = pass::in_query(query, holder);
    let child = query.open::<Child<'static>>(link);
    value + *Child::value_in(query.slotted(child), query)
}

#[test]
#[ignore = "a link a query gave back is opened as live though its child is gone: the link does not say who made the child"]
fn a_link_given_by_a_query_that_did_not_make_the_child_is_not_opened_as_live() {
    let mut db = TestDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Input::new_in(session, 5).key()).to_db(&db)
    })
    .unwrap();
    let holder = salsa::with_session(&db, |session| {
        make::in_session(session, session.adopt(input).unwrap())
    })
    .unwrap()
    .unwrap();
    let ask = |db: &TestDb| {
        salsa::with_session(db, |session| {
            let holder = session.attach::<Holder<'static>>(holder).unwrap();
            use_it::in_session(session, holder)
        })
        .unwrap()
    };
    assert_eq!(ask(&db), 10);

    // The query that made the child runs again and does not make it: the child is gone.
    input.set_value(&mut db).to(0);
    salsa::with_session(&db, |session| {
        assert_eq!(
            make::in_session(session, session.adopt(input).unwrap()),
            None
        );
    })
    .unwrap();
    // `use_it` runs again, as the input changed, and opens a link that its read of `pass` gave and that `pass` kept.
    ask(&db);
}
