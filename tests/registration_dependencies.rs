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
    pub(super) fn double(db: &dyn salsa::Database, input: Number) -> u32 {
        input.value(db) * 2
    }
}

#[salsa::db]
#[derive(Clone, Default)]
struct DatabaseImpl {
    storage: salsa::Storage<Self>,
}

#[salsa::db]
impl salsa::Database for DatabaseImpl {}

#[test]
fn a_function_alone_registers_its_struct() {
    let db = DatabaseImpl {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::double>()
            .build(),
    };
    let input = ingredients::Number::new(&db, 21);
    assert_eq!(ingredients::double(&db, input), 42);
}

#[test]
fn the_struct_registered_too_is_the_same_database() {
    let db = DatabaseImpl {
        storage: salsa::Storage::builder()
            .ingredient::<ingredients::double>()
            .ingredient::<ingredients::Number>()
            .ingredient::<ingredients::double>()
            .build(),
    };
    let input = ingredients::Number::new(&db, 4);
    assert_eq!(ingredients::double(&db, input), 8);
}
