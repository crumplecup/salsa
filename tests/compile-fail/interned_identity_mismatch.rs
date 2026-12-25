mod schema {
    #[salsa::interned]
    pub struct Name<'db> {
        text: String,
    }

    #[salsa::interned]
    pub struct Path<'db, Is: 'static> {
        name: salsa::Detached<Name<'static>, Is>,
    }
}

#[salsa::db(jars(schema::Name<'static>, schema::Path<'static, DbA>))]
#[derive(Default, Clone)]
struct DbA {
    storage: salsa::Storage<Self>,
}
impl salsa::Database for DbA {}

#[salsa::db(jars(schema::Name<'static>, schema::Path<'static, DbB>))]
#[derive(Default, Clone)]
struct DbB {
    storage: salsa::Storage<Self>,
}
impl salsa::Database for DbB {}

fn store_in_the_other(name: salsa::Detached<schema::Name<'static>, DbA>, db: &DbB) {
    salsa::with_session(db, |session| {
        schema::Path::<DbB>::new_in(session, name);
    })
    .unwrap();
}

fn main() {}
