#![cfg(all(feature = "accumulator"))]

//! `accumulate` with the proof of a running query: no database to find the query through, and no query to be absent.

use salsa::{Accumulator, Database};

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<Note> + salsa::Has<notes> {}

#[salsa::db(jars(MyInput, Note, notes))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct MyInput {
    #[returns(copy)]
    count: u32,
}

#[salsa::accumulator]
#[derive(Debug, PartialEq, Eq)]
struct Note(u32);

/// Accumulates one value by the token and one the plain way, in the one query.
#[salsa::tracked(returns(copy))]
fn notes(db: &impl Needs, input: MyInput) {
    salsa::with_query(db, |query| {
        for i in 0..input.count(db) {
            Note(i).accumulate_in(query);
        }
    })
    .unwrap();
    Note(100).accumulate(db);
}

#[test]
fn what_is_accumulated_by_the_token_is_read_as_what_is_accumulated() {
    let db = TestDb::default();
    let input = MyInput::new(&db, 3);
    notes(&db, input);
    let accumulated: Vec<_> = notes::accumulated::<Note>(&db, input)
        .into_iter()
        .map(|note| note.0)
        .collect();
    assert_eq!(accumulated, [0, 1, 2, 100]);
}

#[test]
fn a_query_that_runs_again_replaces_what_it_accumulated_by_the_token() {
    use salsa::Setter;
    let mut db = TestDb::default();
    let input = MyInput::new(&db, 2);
    notes(&db, input);
    input.set_count(&mut db).to(1);
    notes(&db, input);
    let accumulated: Vec<_> = notes::accumulated::<Note>(&db, input)
        .into_iter()
        .map(|note| note.0)
        .collect();
    assert_eq!(accumulated, [0, 100]);
}
