#![cfg(feature = "statistics")]

//! What holding a value is for: the reads that repeat one the query already made are the ones that go away.

trait Needs:
    salsa::Database
    + salsa::Has<Cell>
    + salsa::Has<double>
    + salsa::Has<read_each_time>
    + salsa::Has<read_once>
    + salsa::Has<Cell_tripled>
{
}

#[salsa::db(jars(Cell, double, read_each_time, read_once, Cell_tripled))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[salsa::input]
struct Cell {
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn double(db: &impl Needs, cell: Cell) -> u32 {
    *cell.value(db) * 2
}

/// Reads it again every time.
#[salsa::tracked(returns(copy))]
fn read_each_time(db: &impl Needs, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        (0..100).map(|_| double::in_session(query, key)).sum()
    })
    .unwrap()
}

/// Reads it once.
#[salsa::tracked(returns(copy))]
fn read_once(db: &impl Needs, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        let doubled = double::in_query(query, key);
        (0..100).map(|_| *doubled).sum()
    })
    .unwrap()
}

fn reads_of_double() -> (u64, u64) {
    salsa::reads_by_ingredient()
        .into_iter()
        .filter(|(name, _)| name.ends_with("double"))
        .fold((0, 0), |(n, r), (_, (new, repeat))| (n + new, r + repeat))
}

#[test]
fn reading_each_time_repeats_the_read_and_holding_does_not() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 1);

    assert_eq!(read_each_time(&db, cell), 200);
    assert_eq!(reads_of_double(), (1, 99));
}

#[test]
fn holding_the_value_is_one_read() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 1);

    assert_eq!(read_once(&db, cell), 200);
    assert_eq!(reads_of_double(), (1, 0));
}

#[salsa::tracked]
impl Cell {
    #[salsa::tracked(returns(copy))]
    fn tripled(self, db: &impl Needs) -> u32 {
        *self.value(db) * 3
    }
}

/// The hits of `name`, by the line they were called from, with the lines that made them.
fn hits_of(name: &str) -> Vec<u64> {
    let mut lines: Vec<_> = salsa::hits_by_site()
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
    let db = TestDb::default();
    let cell = Cell::new(&db, 1);

    // The first call runs the query, and the rest are hits: three from one line and one from the other.
    double(&db, cell);
    for _ in 0..3 {
        double(&db, cell);
    }
    double(&db, cell);

    assert_eq!(hits_of("double"), vec![3, 1]);
}

#[test]
fn hits_of_a_method_are_counted_for_the_line_that_called_the_method() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 1);

    cell.tripled(&db);
    for _ in 0..5 {
        cell.tripled(&db);
    }
    cell.tripled(&db);
    cell.tripled(&db);

    assert_eq!(hits_of("tripled"), vec![5, 1, 1]);
}
