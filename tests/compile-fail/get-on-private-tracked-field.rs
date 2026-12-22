mod a {
    #[salsa::tracked]
    pub struct MyTracked<'db> {
        field: u32,
    }
}

fn test<'db>(db: &'db impl salsa::Database, tracked: a::MyTracked<'db>) {
    tracked.field(db);
}

fn main() {}
