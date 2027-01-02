#![cfg(feature = "statistics")]

//! What holding a value is for: the reads that repeat one the query already made are the ones that go away.

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Cell>
    + salsa::Has<double>
    + salsa::Has<read_each_time>
    + salsa::Has<read_once>
    + salsa::Has<Cell_tripled>
{
}

#[salsa::db(jars(Cell, double, read_each_time, read_once, Cell_tripled))]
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

/// A new cell, as the database holds it.
fn cell(
    outside: &mut salsa::Outside<TestDb>,
    db: &TestDb,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[salsa::tracked(returns(copy))]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Cell::value_in(query.slotted(cell), query) * 2)
}

/// Reads it again every time.
#[salsa::tracked(returns(copy))]
fn read_each_time<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    Ok((0..100)
        .map(|_| double::in_session(query, cell).unwrap())
        .sum())
}

/// Reads it once.
#[salsa::tracked(returns(copy))]
fn read_once<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    let doubled = double::in_query(query, cell)?;
    Ok((0..100).map(|_| *doubled).sum())
}

fn reads_of_double(outside: &salsa::Outside<TestDb>, db: &TestDb) -> (u64, u64) {
    outside
        .statistics()
        .reads_by_ingredient(db)
        .into_iter()
        .filter(|(name, _)| name.ends_with("double"))
        .fold((0, 0), |(n, r), (_, (new, repeat))| (n + new, r + repeat))
}

#[test]
fn reading_each_time_repeats_the_read_and_holding_does_not() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 1);

    let read = outside
        .session(&db, |session| {
            read_each_time::in_session(session, session.attach(cell).unwrap()).unwrap()
        })
        .unwrap();
    assert_eq!(read, 200);
    assert_eq!(reads_of_double(&outside, &db), (1, 99));
}

#[test]
fn holding_the_value_is_one_read() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 1);

    let read = outside
        .session(&db, |session| {
            read_once::in_session(session, session.attach(cell).unwrap()).unwrap()
        })
        .unwrap();
    assert_eq!(read, 200);
    assert_eq!(reads_of_double(&outside, &db), (1, 0));
}

#[salsa::tracked]
impl Cell {
    #[salsa::tracked(returns(copy))]
    fn tripled<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        this: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(*Cell::value_in(query.slotted(this), query) * 3)
    }
}

/// The hits of `name`, by the line they were called from, with the lines that made them.
fn hits_of(outside: &salsa::Outside<TestDb>, db: &TestDb, name: &str) -> Vec<u64> {
    let mut lines: Vec<_> = outside
        .statistics()
        .hits_by_site(db)
        .into_iter()
        .filter(|(query, file, _, _)| {
            query.contains(name) && file.ends_with("session_seared_statistics.rs")
        })
        .map(|(_, _, line, hits)| (line, hits))
        .collect();
    lines.sort();
    lines.into_iter().map(|(_, hits)| hits).collect()
}

#[test]
fn hits_are_counted_for_the_line_that_made_them() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 1);

    outside
        .session(&db, |session| {
            let key = session.attach(cell).unwrap();
            // The first call runs the query, and the rest are hits: three from one line and one from the other.
            double::in_session(session, key).unwrap();
            for _ in 0..3 {
                double::in_session(session, key).unwrap();
            }
            double::in_session(session, key).unwrap();
        })
        .unwrap();

    assert_eq!(hits_of(&outside, &db, "double"), vec![3, 1]);
}

#[test]
fn hits_of_a_method_are_counted_for_the_line_that_called_the_method() {
    let (db, mut outside) = TestDb::open();
    let cell = cell(&mut outside, &db, 1);

    outside
        .session(&db, |session| {
            let key = session.attach(cell).unwrap();
            Cell_tripled::in_session(session, key).unwrap();
            for _ in 0..5 {
                Cell_tripled::in_session(session, key).unwrap();
            }
            Cell_tripled::in_session(session, key).unwrap();
            Cell_tripled::in_session(session, key).unwrap();
        })
        .unwrap();

    assert_eq!(hits_of(&outside, &db, "tripled"), vec![5, 1, 1]);
}
