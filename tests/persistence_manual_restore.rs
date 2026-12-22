#![cfg(all(feature = "persistence", not(feature = "inventory")))]

use salsa::{Database, Storage};

trait Needs: salsa::Database + salsa::Has<Input> + salsa::Has<Name<'static>> + salsa::Has<value> {}

impl Needs for Db {}

#[salsa::input(persist)]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(persist)]
struct Name<'db> {
    text: String,
}

#[salsa::tracked(persist, returns(copy))]
fn value(db: &impl Needs, input: Input) -> u32 {
    input.value(db) + 1
}

#[salsa::db(jars(Input, Name<'static>, value))]
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}
impl Database for Db {}

fn db() -> Db {
    Db {
        storage: Storage::builder()
            .ingredient::<value>()
            .ingredient::<Name<'_>>()
            .ingredient::<Input>()
            .build(),
    }
}

#[test]
fn atomic_restore_keeps_the_explicit_ingredient_layout() {
    let mut source = db();
    let input = Input::new(&source, 41);
    assert_eq!(value(&source, input), 42);
    Name::new(&source, "incoming");
    let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut source)).unwrap();
    let mut target = db();
    Input::new(&target, 7);
    Name::new(&target, "old");
    let before = salsa::PersistenceExt::ingredient_layout(&mut target);
    salsa::PersistenceExt::try_deserialize(&mut target, &mut rmp_serde::Deserializer::new(&bytes[..]))
        .unwrap();
    assert_eq!(before, salsa::PersistenceExt::ingredient_layout(&mut target));
    assert_eq!(value(&target, input), 42);
    assert_eq!(Name::new(&target, "incoming").text(&target), "incoming");
    let next = Input::new(&target, 10);
    assert_eq!(value(&target, next), 11);
    // A second explicit layout in the same process must retain its own indices.
    let mut other = Db {
        storage: Storage::builder().ingredient::<Input>().build(),
    };
    let input = Input::new(&other, 99);
    let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut other)).unwrap();
    salsa::PersistenceExt::try_deserialize(&mut other, &mut rmp_serde::Deserializer::new(&bytes[..]))
        .unwrap();
    assert_eq!(input.value(&other), 99);
}
