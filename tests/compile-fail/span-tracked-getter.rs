trait Needs: salsa::Database + salsa::Has<MyTracked<'static>> + salsa::Has<my_fn> {}

#[salsa::db(jars(MyTracked<'static>, my_fn))]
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
pub struct MyTracked<'db> {
    field: u32,
}

#[salsa::tracked]
fn my_fn<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>) -> Result<(), salsa::Stopped> {
    let x = MyTracked::new_in(query, 22);
    MyTracked::field_in(x.slotted(), query, 22);
Ok(())
}

fn main() {}
