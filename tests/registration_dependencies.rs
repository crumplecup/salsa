
trait Needs: salsa::Database + salsa::Has<Number> {}

#[salsa::db(jars(Number))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for DatabaseImpl {}

impl Needs for TestDb {}
#![cfg(not(feature = "inventory"))]
//! A tracked function brings the jars of the structs it is over: registering the function alone is enough, and registering the struct as
//! well, before or after, is the same database.

mod ingredients {
    #[salsa::input]
    pub(super) struct Number {
        #[returns(copy)]
        pub(super) value: u32,
    }

    #[salsa::tracked(returns(copy))]
    pub(super) fn double(db: &impl Needs, input: Number) -> u32 {
        input.value(db) * 2
    }
}

#[salsa::db(jars(Number))]
#[derive(Clone, Default)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

#[test]
fn a_function_alone_registers_its_struct() {
    let db = TestDb {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::double>()
            .build(),
    };
    let input = ingredients::Number::new(&db, 21);
    assert_eq!(ingredients::double(&db, input), 42);
}

#[test]
fn the_struct_registered_too_is_the_same_database() {
    let db = TestDb {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::double>()
            .ingredient::<ingredients::Number>()
            .ingredient::<ingredients::double>()
            .build(),
    };
    let input = ingredients::Number::new(&db, 4);
    assert_eq!(ingredients::double(&db, input), 8);
}
