//! The entry points that a query generates for a session are callable from outside the module that defines the query.
//!
//! They are generated beside a configuration type that the query keeps private, and a signature that named it through the
//! type of the key (`<Configuration as function::Configuration>::SalsaStruct`) could not be named by a caller: the compiler
//! refused the call from another module as a use of a private type. The signatures write the types of the query instead.

mod producer {
    use super::Needs;

    #[salsa::input]
    pub struct Cell {
        pub value: u32,
    }

    #[salsa::tracked]
    pub struct Item<'db> {
        #[returns(copy)]
        pub number: u32,
    }

    /// A copied result, for a public query.
    #[salsa::tracked(returns(copy))]
    pub fn double(db: &impl Needs, cell: Cell) -> u32 {
        cell.value(db) * 2
    }

    /// A borrowed result.
    #[salsa::tracked(returns(ref))]
    pub fn label(db: &impl Needs, cell: Cell) -> String {
        format!("cell {}", cell.value(db))
    }

    /// A key that has the lifetime of the database.
    #[salsa::tracked(returns(copy))]
    pub fn make(db: &impl Needs, cell: Cell) -> salsa::Detached<Item<'static>, _> {
        salsa::with_query(db, |query| {
            query.detach(query.adopt(Item::new(db, cell.value(db) + 100)).unwrap())
        })
        .unwrap()
    }

    #[salsa::tracked(returns(copy))]
    pub fn number_of<'db>(db: &'db impl Needs, item: Item<'db>) -> u32 {
        item.number(db)
    }

    #[salsa::tracked(returns(copy))]
    pub(crate) fn triple(db: &impl Needs, cell: Cell) -> u32 {
        cell.value(db) * 3
    }

    pub mod inner {
        use super::Cell;
        use crate::Needs;

        #[salsa::tracked(returns(copy))]
        pub(crate) fn quadruple(db: &impl Needs, cell: Cell) -> u32 {
            cell.value(db) * 4
        }
    }

    /// `quadruple` is private to `producer`, and is called from `producer`, outside of the module that defines it.
    pub fn quadruple_in_a_session(db: &impl Needs, cell: Cell) -> u32 {
        salsa::with_session(db, |session| {
            inner::quadruple::in_session(session, session.adopt(cell).unwrap())
        })
        .unwrap()
    }
}

use producer::{Cell, double, label, make, number_of, triple};

trait Needs:
    salsa::Database
    + salsa::Has<Cell>
    + salsa::Has<producer::Item<'static>>
    + salsa::Has<double>
    + salsa::Has<label>
    + salsa::Has<make>
    + salsa::Has<number_of>
    + salsa::Has<triple>
    + salsa::Has<producer::inner::quadruple>
    + salsa::Has<reads_in_a_query>
{
}

#[salsa::db(jars(Cell, producer::Item<'static>, double, label, make, number_of, triple, producer::inner::quadruple, reads_in_a_query))]
#[derive(Default, Clone)]
struct TestDb {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for TestDb {}

impl Needs for TestDb {}

#[test]
fn a_public_query_is_called_in_a_session_from_another_module() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 4);
    let answer = salsa::with_session(&db, |session| {
        double::in_session(session, session.adopt(cell).unwrap())
    });
    assert_eq!(answer.unwrap(), 8);
}

#[test]
fn a_query_that_gives_a_borrowed_result_and_one_that_is_crate_visible_are_too() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 5);
    salsa::with_session(&db, |session| {
        assert_eq!(
            label::in_session(session, session.adopt(cell).unwrap()),
            "cell 5"
        );
        assert_eq!(
            triple::in_session(session, session.adopt(cell).unwrap()),
            15
        );
    })
    .unwrap();
}

#[test]
fn a_query_that_is_visible_to_a_parent_module_is_called_from_it() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 6);
    assert_eq!(producer::quadruple_in_a_session(&db, cell), 24);
}

#[test]
fn a_key_that_has_the_lifetime_of_the_database_is_adopted_and_read_in_a_session() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 7);
    let item = make(&db, cell).to_db(&db);
    salsa::with_session(&db, |session| {
        assert_eq!(
            number_of::in_session(session, session.adopt(item).unwrap()),
            107
        );
    })
    .unwrap();
}

#[salsa::tracked(returns(copy))]
fn reads_in_a_query(db: &impl Needs, cell: Cell) -> u32 {
    salsa::with_query(db, |query| {
        let key = query.adopt(cell).unwrap();
        let doubled = double::in_query(query, key);
        let tripled = triple::in_query(query, query.adopt(cell).unwrap());
        *doubled + *tripled
    })
    .unwrap()
}

#[test]
fn the_entry_that_a_running_query_reads_with_is_called_from_another_module() {
    let db = TestDb::default();
    let cell = Cell::new(&db, 2);
    assert_eq!(reads_in_a_query(&db, cell), 4 + 6);
}
