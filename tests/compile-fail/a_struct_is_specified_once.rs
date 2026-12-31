//! The right to specify the value of a struct is spent in specifying it: a struct that a query made is specified once.

trait Needs: salsa::Database + salsa::Has<Cell> + salsa::Has<Node<'static>> + salsa::Has<extra> + salsa::Identity<Is = TestDb> {}

#[salsa::db(jars(Cell, Node<'static>, extra))]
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
struct Cell {
    value: u32,
}

#[salsa::tracked]
struct Node<'db> {
    weight: u32,
}

#[salsa::tracked(specify)]
fn extra<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

fn specifies_twice<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, TestDb>) {
    // The right to specify was spent by the first `specify`, which gave back the struct as it is read: a second one has no `Made`.
    let made = Node::new_in(query, 1);
    extra::specify_in(query, made, 1);
    extra::specify_in(query, made, 2);
}

fn main() {}
