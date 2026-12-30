//! A session is opened by what holds an `Outside`, with the database borrowed shared: what was made of the database is held
//! across sessions, and a query, which holds no `Outside`, opens none.

trait Needs: salsa::Database + salsa::Has<Name<'static>> + salsa::Has<length> {}

#[salsa::db(jars(Name<'static>, length))]
struct Db {
    storage: salsa::Storage<Self>,
}

impl salsa::Database for Db {}

impl Needs for Db {}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

#[salsa::interned]
struct Name<'db> {
    #[returns(ref)]
    text: String,
}

#[salsa::tracked(returns(copy))]
fn length<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Name::text_in(query.slotted(name), query).len())
}

#[test]
fn a_handle_of_a_struct_is_held_across_sessions() {
    let (db, mut outside) = Db::open();
    let name = outside
        .session(&db, |session| {
            session
                .detach(Name::new_in(session, "salsa").key())
                .to_db(&db)
        })
        .unwrap();
    // `name` borrows the database, and the next session only borrows it too.
    let asked = |outside: &mut salsa::Outside<Db>| {
        outside
            .session(&db, |session| {
                length::in_session(session, session.adopt(name).unwrap()).unwrap()
            })
            .unwrap()
    };
    assert_eq!(asked(&mut outside), 5);
    let mut other = outside.another();
    assert_eq!(asked(&mut other), 5);
}
