//! A link kept in a field of an interned struct names a slot that can be reused. The parent holds a pin on it: while the parent's slot
//! is alive, the child's is not reused, so a link read from the parent is live without anything being looked at where it is opened.

use salsa::Setter;

#[derive(Clone, Debug, PartialEq, Eq)]
struct SameShard(u32);
impl std::hash::Hash for SameShard {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

/// Reused after one revision without a read.
#[salsa::interned(revisions = 1)]
struct Child<'db> {
    value: SameShard,
}

/// Never reused, so it is retained in every revision: the child it names is only as live as the pin it holds.
#[salsa::interned(revisions = usize::MAX)]
struct Parent<'db> {
    child: salsa::Pinned<Child<'static>, TestDb>,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Child<'static>>
    + salsa::Has<Parent<'static>>
    + salsa::Has<make>
    + salsa::Has<churn>
{
}

#[salsa::db(jars(Input, Child<'static>, Parent<'static>, make, churn))]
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

/// Interns inside a query, which is what makes a child that can be reused, and a parent that names it.
#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Parent<'static>, TestDb>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    let child = Child::new_in(query, SameShard(value));
    Ok({
        let made = {
            let arg = query.pinning(child);
            Parent::new_in(query, arg)
        }
        .key();
        query.detach(made)
    })
}

/// Interns children that nothing reads, so that slots are reused.
#[salsa::tracked(returns(copy))]
fn churn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Child::new_in(query, SameShard(1_000 + value));
    Ok(value)
}

/// A `Pinned` is the id and nothing more: what makes it `!Unpin` (so that a `Pinned` held any way but as a whole field is refused) has no size.
#[test]
fn a_pinned_is_the_size_of_its_id() {
    assert_eq!(
        std::mem::size_of::<salsa::Pinned<Child<'static>, TestDb>>(),
        std::mem::size_of::<salsa::Id>()
    );
}

#[test]
fn a_link_in_a_field_names_a_slot_that_is_not_reused() {
    let (mut db, mut outside) = TestDb::open();
    let (input, other) = outside
        .session(&db, |session| {
            (
                {
                    let made = Input::new_in(session, 7).key();
                    session.detach(made)
                },
                {
                    let made = Input::new_in(session, 0).key();
                    session.detach(made)
                },
            )
        })
        .unwrap();
    // The parent is made once; what keeps it is this handle, and nothing verifies `make` again.
    let parent = outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                make::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap();

    for step in 1..40u32 {
        Input::set_value(&mut outside, other, &mut db)
            .unwrap()
            .to(step);
        outside
            .session(&db, |session| {
                {
                    let arg = session.attach(other).unwrap();
                    churn::in_session(session, arg)
                }
                .unwrap();
            })
            .unwrap();
        if step % 4 != 0 {
            continue;
        }
        outside
            .session(&db, |session| {
                let parent = session.slotted(session.attach::<Parent<'static>>(parent).unwrap());
                let child = session.slotted(
                    session.open_pinned::<Child<'static>>(Parent::child_in(parent, session)),
                );
                assert_eq!(Child::value_in(child, session).0, 7, "step {step}");
            })
            .unwrap();
    }
}
