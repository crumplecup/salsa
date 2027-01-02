//! Test that disambiguation works, that is when we have a revision where we track multiple structs
//! that have the same hash, we can still differentiate between them.
#![allow(warnings)]

use std::hash::Hash;

use rayon::iter::Either;
use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<MyInput>
    + salsa::Has<MyInputs>
    + salsa::Has<TrackedStruct<'static>>
    + salsa::Has<TrackedStruct2<'static>>
    + salsa::Has<batch>
{
}

#[salsa::db(jars(MyInput, MyInputs, TrackedStruct<'static>, TrackedStruct2<'static>, batch))]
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

#[salsa::input]
struct MyInputs {
    #[returns(clone)]
    field: Vec<salsa::Detached<MyInput, TestDb>>,
}

#[salsa::tracked]
struct TrackedStruct<'db> {
    field: DumbHashable,
}

#[salsa::tracked]
struct TrackedStruct2<'db> {
    field: DumbHashable,
}

#[derive(Debug, Clone)]
pub struct DumbHashable {
    field: u32,
}

impl Eq for DumbHashable {}
impl PartialEq for DumbHashable {
    fn eq(&self, other: &Self) -> bool {
        self.field == other.field
    }
}

// Force collisions, note that this is still a correct implementation wrt. PartialEq / Eq above
// as keep the property that k1 == k2 -> hash(k1) == hash(k2)
impl Hash for DumbHashable {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (self.field % 3).hash(state);
    }
}

fn alternate<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Slotted<'db, 'b, MyInput>,
) -> Either<salsa::Made<'db, 'b, TrackedStruct<'db>>, salsa::Made<'db, 'b, TrackedStruct2<'db>>> {
    let field = MyInput::field_in(input, query);
    if field % 2 == 0 {
        Either::Left(TrackedStruct::new_in(query, DumbHashable { field }))
    } else {
        Either::Right(TrackedStruct2::new_in(query, DumbHashable { field }))
    }
}

#[salsa::tracked(returns(clone))]
fn batch<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    inputs: salsa::Branded<'db, 'b, MyInputs>,
) -> Result<
    Vec<
        Either<
            salsa::Detached<TrackedStruct<'static>, TestDb>,
            salsa::Detached<TrackedStruct2<'static>, TestDb>,
        >,
    >,
    salsa::Stopped,
> {
    Ok(MyInputs::field_in(query.slotted(inputs), query)
        .iter()
        .map(|input| {
            let made = query.attach(*input).unwrap();
            let input = query.slotted(made);
            match alternate(query, input) {
                Either::Left(made) => Either::Left(query.detach(made.slotted().key())),
                Either::Right(made) => Either::Right(query.detach(made.slotted().key())),
            }
        })
        .collect())
}

#[test]
fn execute() {
    let (mut db, mut outside) = TestDb::open();

    let (inputs, inner) = outside
        .session(&db, |session| {
            let inner: Vec<salsa::Detached<MyInput, TestDb>> = (0..64)
                .map(|i| {
                    let made = MyInput::new_in(session, i).key();
                    session.detach(made)
                })
                .collect();
            let inputs = MyInputs::new_in(session, inner.clone()).key();
            (session.detach(inputs), inner)
        })
        .unwrap();
    let mut run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(inputs).unwrap();
                    batch::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    for (id, tracked) in run(&mut outside, &db).into_iter().enumerate() {
        assert_eq!(id % 2 == 0, tracked.is_left());
        assert_eq!(id % 2 != 0, tracked.is_right());
    }

    for (i, input) in inner.iter().enumerate() {
        MyInput::set_field(&mut outside, *input, &mut db)
            .unwrap()
            .to(i as u32);
    }

    for (id, tracked) in run(&mut outside, &db).into_iter().enumerate() {
        assert_eq!(id % 2 == 0, tracked.is_left());
        assert_eq!(id % 2 != 0, tracked.is_right());
    }
}
