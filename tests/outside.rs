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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(Name::text_in(query.slotted(name), query).len())
}

#[test]
fn a_handle_of_a_struct_is_held_across_sessions() {
    let (db, mut outside) = Db::open();
    let name = outside
        .session(&db, |session| {
            let made = Name::new_in(session, "salsa").key();
            session.detach(made)
        })
        .unwrap();
    // `name` borrows the database, and the next session only borrows it too.
    let asked = |outside: &mut salsa::Outside<Db>| {
        outside
            .session(&db, |session| {
                {
                    let arg = session.attach(name).unwrap();
                    length::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };
    assert_eq!(asked(&mut outside), 5);
    let mut other = outside.another();
    assert_eq!(asked(&mut other), 5);
}

#[test]
fn sessions_nested_on_one_handle_each_run_on_the_state_of_their_own_outside() {
    // What a thread is dealt of the pools is lent to a session and given back when it ends. A session inside another on the same handle is
    // dealt what is new, and what both are given back is kept once and released once: the second is no more than the first.
    let (db, mut outer) = Db::open();
    let mut inner = outer.another();
    let total = outer
        .session(&db, |outer_session| {
            let before = Name::new_in(outer_session, "outer").key();
            let nested = inner
                .session(&db, |session| {
                    let name = Name::new_in(session, "inner").key();
                    length::in_session(session, name).unwrap()
                })
                .unwrap();
            nested + length::in_session(outer_session, before).unwrap()
        })
        .unwrap();
    assert_eq!(total, 5 + 5);

    // Both are usable again afterwards, on the same handle, and the pools were not damaged.
    for outside in [&mut outer, &mut inner] {
        let asked = outside
            .session(&db, |session| {
                {
                    let arg = Name::new_in(session, "again").key();
                    length::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap();
        assert_eq!(asked, 5);
    }
}
