use salsa::{By, Detached, Query};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Child<'static>>
    + salsa::Has<Holder<'static>>
    + salsa::Has<make>
    + salsa::Has<pass>
{
}

#[salsa::db(jars(Child<'static>, Holder<'static>, make, pass))]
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

#[salsa::tracked]
struct Child<'db> {
    value: u32,
}

#[salsa::interned(revisions = usize::MAX)]
struct Holder<'db> {
    #[returns(copy)]
    link: Detached<Child<'static>, TestDb, By<make>>,
}

/// Makes the child, and says so in the type of the link it gives.
#[salsa::tracked(returns(copy))]
fn make<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs, By<make>>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> Result<Detached<Child<'static>, TestDb, By<make>>, salsa::Stopped> {
    let _ = holder;
    Ok({ let made = Child::new_in(query, 1); query.detach_made(&made) })
}

/// Gives back a link to a child that `make` made, which it read from the field of an interned struct and not from `make`.
#[salsa::tracked(returns(copy))]
fn pass<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> Result<Detached<Child<'static>, TestDb, By<make>>, salsa::Stopped> {
    Ok(Holder::link_in(query.slotted(holder), query))
}

/// A link that `make` made is opened out of a read of `make`, and a read of `pass` does not say that `pass` made the child: what a read
/// of `pass` vouches for is the structs `pass` makes, and the child may be gone though `pass` is verified.
fn open_it<'db, 'b>(query: &mut Query<'db, 'b, '_, impl Needs>, holder: salsa::Branded<'db, 'b, Holder<'db>>) {
    let link = pass::in_query(query, holder).unwrap();
    let _ = query.open::<Child<'static>>(link);
}

fn main() {}
