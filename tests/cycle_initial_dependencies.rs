//! Regression test for a panic when reusing an interned value created by `cycle_initial`.
//!
//! Previously, the initializer's reads were recorded only on the calling query, leaving the
//! initial memo without dependencies. Other cycle heads reading that memo did not inherit
//! those dependencies. After an input change, a consumer could therefore reexecute with an
//! interned argument that had not been validated for the new revision, panicking when it
//! accessed the argument's fields.
//!
//! `head` first calls itself, so its initializer reads `input.value` and creates an interned
//! value before `reader` starts its own cycle. `reader` then reads `head`'s provisional value
//! and passes it to `consume`. When flattening `reader`'s dependencies, Salsa must include the
//! initializer's reads, including the dependency recorded by interning the value.
//!
//! The next revision changes only `input.revision`: the interned payload stays the same, but
//! `consume` must reexecute. Entering through `reader` is important because validating `head`
//! first could validate the interned value and hide the missing dependency. `consume` reads
//! `input.revision` before accessing the interned field, so validation discovers the change
//! and reexecutes it with its cached interned argument.
//!
//! The final assertion protects against this regression by checking that entering through
//! `reader` returns the unchanged payload without panicking on the interned field access.

use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Interned<'static>>
    + salsa::Has<head>
    + salsa::Has<reader>
    + salsa::Has<consume>
{
}

#[salsa::db(jars(Input, Interned<'static>, head, reader, consume))]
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
struct Input {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    revision: u32,
}

#[salsa::interned]
struct Interned<'db> {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy), cycle_initial = initial)]
fn head<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Interned<'static>, TestDb>, salsa::Stopped> {
    // The first read creates the cycle's initial value.
    let initial = *head::in_query(query, input)?;
    reader::in_query(query, input)?;
    Ok(initial)
}

#[salsa::tracked(returns(copy), cycle_initial = |_, _, _, _| 0)]
fn reader<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    // Start a subcycle before reading the head's initial value.
    reader::in_query(query, input)?;
    let head = *head::in_query(query, input)?;
    Ok(*{
        let arg = query.attach::<Interned<'static>>(head).unwrap();
        consume::in_query(query, input, arg)
    }?)
}

#[salsa::tracked(returns(copy))]
fn consume<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
    value: salsa::Branded<'db, 'b, Interned<'db>>,
) -> Result<u32, salsa::Stopped> {
    // Reexecute during reader validation, before using the interned argument.
    Input::revision_in(query.slotted(input), query);
    Ok(Interned::value_in(query.slotted(value), query))
}

fn initial<D: Needs>(
    query: &mut salsa::Query<'_, '_, '_, D, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<
        salsa::Provisional<'_, salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is>>,
    >,
    input: Input,
) -> salsa::Detached<Interned<'static>, <D as salsa::Identity>::Is> {
    {
        let input = query.slotted(query.adopt(input).unwrap());
        {
            let made = {
                let arg = Input::value_in(input, query);
                Interned::new_in(query, arg)
            }
            .key();
            query.detach(made)
        }
    }
}

fn new_input(outside: &mut salsa::Outside<TestDb>, db: &TestDb) -> salsa::Detached<Input, TestDb> {
    outside
        .session(db, |session| {
            let made = Input::new_in(session, 0, 0).key();
            session.detach(made)
        })
        .unwrap()
}

#[test]
fn initial_value_is_validated_before_its_consumer() {
    let (mut db, mut outside) = TestDb::open();
    let input = new_input(&mut outside, &db);
    outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                head::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();

    // The initial payload stays unchanged; only its consumer is invalidated.
    Input::set_revision(&mut outside, input, &mut db)
        .unwrap()
        .to(1);
    assert_eq!(
        outside
            .session(&db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    reader::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap(),
        0
    );
}

#[test]
fn initial_value_changes_invalidate_other_cycle_heads() {
    let (mut db, mut outside) = TestDb::open();
    let input = new_input(&mut outside, &db);
    outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                head::in_session(session, arg)
            }
            .unwrap();
        })
        .unwrap();

    Input::set_value(&mut outside, input, &mut db)
        .unwrap()
        .to(9);
    assert_eq!(
        outside
            .session(&db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    reader::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap(),
        9
    );
}
