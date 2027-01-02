//! A pin is given back where the value that holds it is dropped from a slot that is reused: the slot it named is reusable again, so a
//! pin does not keep slots for good.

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

#[salsa::interned(revisions = 1)]
struct Child<'db> {
    value: SameShard,
}

#[salsa::interned(revisions = 1)]
struct Parent<'db> {
    tag: SameShard,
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

/// A parent that pins a child, and links to both.
/// A link to the child and to the parent that pins it.
type ChildAndParent = (
    salsa::Detached<Child<'static>, TestDb>,
    salsa::Detached<Parent<'static>, TestDb>,
);

#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<ChildAndParent, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    let child = Child::new_in(query, SameShard(value));
    let link = query.detach(child.key());
    let parent = {
        let arg = query.pinning(child);
        Parent::new_in(query, SameShard(value), arg)
    };
    Ok((link, query.detach(parent.key())))
}

/// Makes parents and children that nothing reads, so that slots are reused.
#[salsa::tracked(returns(copy))]
fn churn<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    let child = Child::new_in(query, SameShard(1_000 + value));
    {
        let arg = query.pinning(child);
        Parent::new_in(query, SameShard(1_000 + value), arg)
    };
    Ok(value)
}

#[test]
fn a_pin_is_given_back_when_its_parent_is_reused() {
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
    let (child, _parent) = outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                make::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap();

    let mut gone_at = None;
    for step in 1..60u32 {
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
        let attached = outside
            .session(&db, |session| {
                session.attach::<Child<'static>>(child).map(|_| ())
            })
            .unwrap();
        if matches!(attached, Err(salsa::AttachError::Replaced)) && gone_at.is_none() {
            gone_at = Some(step);
        }
        if gone_at.is_some() {
            assert!(
                attached.is_err(),
                "step {step}: a slot that was reused came back"
            );
        }
    }
    assert!(
        gone_at.is_some(),
        "the child was never reused: the pin was not given back with the parent"
    );
}
