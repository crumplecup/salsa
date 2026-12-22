#![cfg(not(feature = "inventory"))]


trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<MyTracked<'static>> + salsa::Has<MyInterned<'static>> {}

#[salsa::db(jars(MyInput, MyTracked<'static>, MyInterned<'static>))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for DatabaseImpl {}

impl Needs for TestDb {}
mod ingredients {
    #[salsa::input]
    pub(super) struct MyInput {
        #[returns(copy)]
        field: u32,
    }

    #[salsa::tracked]
    pub(super) struct MyTracked<'db> {
        #[returns(copy)]
        pub(super) field: u32,
    }

    #[salsa::interned]
    pub(super) struct MyInterned<'db> {
        #[returns(copy)]
        pub(super) field: u32,
    }

    #[salsa::tracked(returns(copy))]
    pub(super) fn intern<'db>(db: &'db impl Needs, input: MyInput) -> MyInterned<'db> {
        MyInterned::new(db, input.field(db))
    }

    #[salsa::tracked(returns(copy))]
    pub(super) fn track<'db>(db: &'db impl Needs, input: MyInput) -> MyTracked<'db> {
        MyTracked::new(db, input.field(db))
    }
}

#[salsa::db(jars(MyInput, MyTracked<'static>, MyInterned<'static>))]
#[derive(Clone, Default)]
pub struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

#[test]
fn single_database() {
    let db = TestDb {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::track>()
            .ingredient::<ingredients::intern>()
            .ingredient::<ingredients::MyInput>()
            .ingredient::<ingredients::MyTracked<'_>>()
            .ingredient::<ingredients::MyInterned<'_>>()
            .build(),
    };

    let input = ingredients::MyInput::new(&db, 1);

    let tracked = ingredients::track(&db, input);
    let interned = ingredients::intern(&db, input);

    assert_eq!(tracked.field(&db), 1);
    assert_eq!(interned.field(&db), 1);
}

#[test]
fn multiple_databases() {
    let db1 = TestDb {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::intern>()
            .ingredient::<ingredients::MyInput>()
            .ingredient::<ingredients::MyInterned<'_>>()
            .build(),
    };

    let input = ingredients::MyInput::new(&db1, 1);
    let interned = ingredients::intern(&db1, input);
    assert_eq!(interned.field(&db1), 1);

    // Create a second database with different ingredient indices.
    let db2 = TestDb {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::track>()
            .ingredient::<ingredients::intern>()
            .ingredient::<ingredients::MyInput>()
            .ingredient::<ingredients::MyTracked<'_>>()
            .ingredient::<ingredients::MyInterned<'_>>()
            .build(),
    };

    let input = ingredients::MyInput::new(&db2, 2);
    let interned = ingredients::intern(&db2, input);
    assert_eq!(interned.field(&db2), 2);

    let input = ingredients::MyInput::new(&db2, 3);
    let tracked = ingredients::track(&db2, input);
    assert_eq!(tracked.field(&db2), 3);
}
