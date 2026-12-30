//! An interned link that nothing has kept alive: its slot has not been reused, but it was not interned in the latest revision. Attaching
//! it is refused with `Unretained` (never a panic, and never by waiting for a lock), and it is let in after what made it is read, which
//! retains the slot.

use salsa::Setter;

#[salsa::input]
struct Input {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(revisions = 1)]
struct Value<'db> {
    value: u32,
}

trait Needs:
    salsa::Database
    + salsa::Identity<Is = GcDb>
    + salsa::Has<Input>
    + salsa::Has<Value<'static>>
    + salsa::Has<intern_value>
{
}

#[salsa::tracked(returns(copy))]
fn intern_value<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Value<'static>, GcDb>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok(query.detach(Value::new_in(query, value).key()))
}

#[salsa::db(jars(Input, Value<'static>, intern_value))]
#[derive(Default, Clone)]
struct GcDb {
    storage: salsa::Storage<Self>,
}
impl salsa::Database for GcDb {}
impl Needs for GcDb {}

#[test]
fn an_unretained_interned_handle_is_refused_until_what_made_it_is_read() {
    let mut db = GcDb::default();
    let input = salsa::with_session(&db, |session| {
        session.detach(Input::new_in(session, 0).key()).to_db(&db)
    })
    .unwrap();
    let make = |db: &GcDb| {
        salsa::with_session(db, |session| {
            intern_value::in_session(session, session.adopt(input).unwrap()).unwrap()
        })
        .unwrap()
    };
    let first = make(&db);
    // A new revision in which nothing interns again: the slot is as it was, and was not interned in this revision.
    Input::set_value(input, &mut db).to(0);
    let refused =
        salsa::with_session(&db, |session| session.attach::<Value<'_>>(first).err()).unwrap();
    assert_eq!(refused, Some(salsa::AttachError::Unretained));

    // Reading the query that made the link verifies it, which retains the slot: the link is let in.
    assert_eq!(make(&db).id(), first.id());
    salsa::with_session(&db, |session| {
        let slot = session.slotted(session.attach::<Value<'_>>(first).unwrap());
        assert_eq!(*Value::value_in(slot, session), 0);
    })
    .unwrap();
}
