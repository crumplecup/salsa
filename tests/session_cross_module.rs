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
    pub fn double<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        cell: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(Cell::value_in(query.slotted(cell), query) * 2)
    }

    /// A borrowed result.
    #[salsa::tracked(returns(ref))]
    pub fn label<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        cell: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<String, salsa::Stopped> {
        Ok(format!(
            "cell {}",
            Cell::value_in(query.slotted(cell), query)
        ))
    }

    /// A key that has the lifetime of the database.
    #[salsa::tracked(returns(copy))]
    pub(crate) fn make<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        cell: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<salsa::Detached<Item<'static>, crate::TestDb>, salsa::Stopped> {
        let value = Cell::value_in(query.slotted(cell), query);
        Ok({
            let made = Item::new_in(query, value + 100).slotted().key();
            query.detach(made)
        })
    }

    #[salsa::tracked(returns(copy))]
    pub fn number_of<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        item: salsa::Branded<'db, 'b, Item<'db>>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(Item::number_in(query.slotted(item), query))
    }

    #[salsa::tracked(returns(copy))]
    pub(crate) fn triple<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        cell: salsa::Branded<'db, 'b, Cell>,
    ) -> Result<u32, salsa::Stopped> {
        Ok(Cell::value_in(query.slotted(cell), query) * 3)
    }

    pub mod inner {
        use super::Cell;
        use crate::Needs;

        #[salsa::tracked(returns(copy))]
        pub(crate) fn quadruple<'db, 'b>(
            query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
            cell: salsa::Branded<'db, 'b, Cell>,
        ) -> Result<u32, salsa::Stopped> {
            Ok(Cell::value_in(query.slotted(cell), query) * 4)
        }
    }

    /// `quadruple` is private to `producer`, and is called from `producer`, outside of the module that defines it.
    pub fn quadruple_in_a_session(
        db: &crate::TestDb,
        outside: &mut salsa::Outside<crate::TestDb>,
        cell: salsa::Detached<Cell, crate::TestDb>,
    ) -> u32 {
        outside
            .session(db, |session| {
                inner::quadruple::in_session(session, session.attach(cell).unwrap()).unwrap()
            })
            .unwrap()
    }
}

use producer::{Cell, double, label, make, number_of, triple};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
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
#[derive(Clone)]
pub(crate) struct TestDb {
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

/// A cell of the database, as a handle that is kept.
fn new_cell(
    db: &TestDb,
    outside: &mut salsa::Outside<TestDb>,
    value: u32,
) -> salsa::Detached<Cell, TestDb> {
    outside
        .session(db, |session| {
            let made = Cell::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

#[test]
fn a_public_query_is_called_in_a_session_from_another_module() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&db, &mut outside, 4);

    let answer = outside.session(&db, |session| {
        double::in_session(session, session.attach(cell).unwrap()).unwrap()
    });
    assert_eq!(answer.unwrap(), 8);
}

#[test]
fn a_query_that_gives_a_borrowed_result_and_one_that_is_crate_visible_are_too() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&db, &mut outside, 5);

    outside
        .session(&db, |session| {
            assert_eq!(
                label::in_session(session, session.attach(cell).unwrap()).unwrap(),
                "cell 5"
            );
            assert_eq!(
                triple::in_session(session, session.attach(cell).unwrap()).unwrap(),
                15
            );
        })
        .unwrap();
}

#[test]
fn a_query_that_is_visible_to_a_parent_module_is_called_from_it() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&db, &mut outside, 6);

    assert_eq!(
        producer::quadruple_in_a_session(&db, &mut outside, cell),
        24
    );
}

#[test]
fn a_key_that_has_the_lifetime_of_the_database_is_adopted_and_read_in_a_session() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&db, &mut outside, 7);

    outside
        .session(&db, |session| {
            let item = make::in_session(session, session.attach(cell).unwrap()).unwrap();
            assert_eq!(
                number_of::in_session(
                    session,
                    session.attach::<producer::Item<'static>>(item).unwrap()
                )
                .unwrap(),
                107
            );
        })
        .unwrap();
}

#[salsa::tracked(returns(copy))]
fn reads_in_a_query<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    cell: salsa::Branded<'db, 'b, Cell>,
) -> Result<u32, salsa::Stopped> {
    let doubled = double::in_query(query, cell)?;
    let tripled = triple::in_query(query, cell)?;
    Ok(*doubled + *tripled)
}

#[test]
fn the_entry_that_a_running_query_reads_with_is_called_from_another_module() {
    let (db, mut outside) = TestDb::open();
    let cell = new_cell(&db, &mut outside, 2);

    let answer = outside
        .session(&db, |session| {
            reads_in_a_query::in_session(session, session.attach(cell).unwrap()).unwrap()
        })
        .unwrap();
    assert_eq!(answer, 4 + 6);
}
