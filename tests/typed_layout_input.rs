use salsa::Setter;

#[salsa::input]
struct Input {
    x: u32,
}

#[salsa::interned(debug)]
struct Name<'db> {
    text: String,
}

#[salsa::db(jars(Input, Name<'static>, Out<'static>, double, sum, answer, make_out))]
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

#[test]
fn reads_what_was_set() {
    let (mut db, mut outside) = TestDb::open();
    let input = outside
        .session(&db, |session| {
            let input = Input::new_in(session, 1);
            assert_eq!(*Input::x_in(input, session), 1);
            session.detach(input.key())
        })
        .unwrap();

    Input::set_x(&mut outside, input, &mut db).unwrap().to(2);
    outside
        .session(&db, |session| {
            let input = session.attach_slot(input).unwrap();
            assert_eq!(*Input::x_in(input, session), 2);
        })
        .unwrap();
}

#[test]
fn interns_equal_values_to_one() {
    let (db, mut outside) = TestDb::open();
    outside
        .session(&db, |session| {
            let a = Name::new_in(session, "a".to_string());
            let b = Name::new_in(session, "a".to_string());
            assert_eq!(a.key().id(), b.key().id());
            assert_eq!(Name::text_in(a, session), "a");
        })
        .unwrap();
}

trait Db:
    salsa::Database
    + salsa::Identity<Is = TestDb>
    + salsa::Has<Input>
    + salsa::Has<Out<'static>>
    + salsa::Has<double>
{
}
impl Db for TestDb {}

#[salsa::tracked]
fn double<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Db>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Input::x_in(query.slotted(input), query) * 2)
}

#[salsa::tracked]
fn sum<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Db>,
    a: salsa::Branded<'db, 'b, Input>,
    b: salsa::Branded<'db, 'b, Input>,
) -> Result<u32, salsa::Stopped> {
    Ok(*Input::x_in(query.slotted(a), query) + *Input::x_in(query.slotted(b), query))
}

#[salsa::tracked]
fn answer<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl salsa::Has<Input>>,
) -> Result<u32, salsa::Stopped> {
    Ok(42)
}

#[test]
fn queries_recompute_after_writes() {
    let (mut db, mut outside) = TestDb::open();
    let (a, b) = outside
        .session(&db, |session| {
            let a = Input::new_in(session, 1).key();
            let b = Input::new_in(session, 2).key();
            (session.detach(a), session.detach(b))
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let (a, b) = (session.attach(a).unwrap(), session.attach(b).unwrap());
                (
                    *double::in_session(session, a).unwrap(),
                    *sum::in_session(session, a, b).unwrap(),
                    *answer::in_session(session).unwrap(),
                )
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), (2, 3, 42));

    Input::set_x(&mut outside, a, &mut db).unwrap().to(10);
    assert_eq!(run(&mut outside, &db), (20, 12, 42));
}

#[salsa::tracked(debug)]
struct Out<'db> {
    v: u32,
}

#[salsa::tracked]
fn make_out<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Db>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Out<'static>, TestDb>, salsa::Stopped> {
    let doubled = *double::in_query(query, input)?;
    Ok({
        let made = Out::new_in(query, doubled + 1).slotted().key();
        query.detach(made)
    })
}

#[test]
fn tracked_structs_are_made_in_queries() {
    let (mut db, mut outside) = TestDb::open();
    let a = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 5).key();
            session.detach(made)
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let out = *make_out::in_session(session, session.attach(a).unwrap()).unwrap();
                let out = session.slotted(session.attach::<Out<'static>>(out).unwrap());
                *Out::v_in(out, session)
            })
            .unwrap()
    };

    assert_eq!(run(&mut outside, &db), 11);
    Input::set_x(&mut outside, a, &mut db).unwrap().to(7);
    assert_eq!(run(&mut outside, &db), 15);
}
