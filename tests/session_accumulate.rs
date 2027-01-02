#![cfg(feature = "accumulator")]

//! `accumulate` with the proof of a running query: no database to find the query through, and no query to be absent.

use salsa::Accumulator;

trait Needs: salsa::Database + salsa::Has<MyInput> + salsa::Has<Note> + salsa::Has<notes> {}

#[salsa::db(jars(MyInput, Note, notes))]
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
struct MyInput {
    #[returns(copy)]
    count: u32,
}

#[salsa::accumulator]
#[derive(Debug, PartialEq, Eq)]
struct Note(u32);

/// Accumulates by the token of the query that is running.
#[salsa::tracked(returns(copy))]
fn notes<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, MyInput>,
) -> Result<(), salsa::Stopped> {
    for i in 0..MyInput::count_in(query.slotted(input), query) {
        Note(i).accumulate_in(query);
    }
    Ok(())
}

fn accumulated<'s, 'b>(
    session: &mut salsa::Session<'s, 'b, '_, TestDb, salsa::Outer>,
    input: salsa::Branded<'s, 'b, MyInput>,
) -> Vec<u32> {
    notes::accumulated_in::<Note, _>(session, input)
        .unwrap()
        .into_iter()
        .map(|note| note.0)
        .collect()
}

#[test]
fn what_is_accumulated_by_the_token_is_read_as_what_is_accumulated() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 3).key();
            assert_eq!(accumulated(session, input), [0, 1, 2]);
        })
        .unwrap();
}

#[test]
fn a_query_that_runs_again_replaces_what_it_accumulated_by_the_token() {
    use salsa::Setter;
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let input = MyInput::new_in(session, 2).key();
            assert_eq!(accumulated(session, input), [0, 1]);
            session.detach(input)
        })
        .unwrap();
    MyInput::set_count(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    outside
        .session(&db, |session| {
            assert_eq!(accumulated(session, session.attach(input).unwrap()), [0]);
        })
        .unwrap();
}
