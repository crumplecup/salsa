//! A tracked function written for a `Query` with several arguments: each salsa struct is `Branded` in the body, and the key is made of
//! their `Detached` ids.

use salsa::{Branded, Query, Setter};
use std::sync::atomic::{AtomicUsize, Ordering};

trait Needs: salsa::Database + salsa::Has<N> + salsa::Has<add3> + salsa::Has<add> {}

#[salsa::db(jars(N, add3, add))]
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

static ADDED: AtomicUsize = AtomicUsize::new(0);

#[salsa::input]
struct N {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(returns(copy))]
fn add3<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    a: Branded<'db, 'b, N>,
    b: Branded<'db, 'b, N>,
    c: Branded<'db, 'b, N>,
    scale: u32,
) -> Result<u32, salsa::Stopped> {
    Ok((*add::in_query(query, a, b)? + N::value_in(query.slotted(c), query)) * scale)
}

#[salsa::tracked(returns(copy))]
fn add<'db, 'b>(
    query: &mut Query<'db, 'b, '_, impl Needs>,
    a: Branded<'db, 'b, N>,
    b: Branded<'db, 'b, N>,
) -> Result<u32, salsa::Stopped> {
    ADDED.fetch_add(1, Ordering::SeqCst);
    Ok(N::value_in(query.slotted(a), query) + N::value_in(query.slotted(b), query))
}

#[test]
fn a_query_with_several_keys_is_given_them_branded_and_depends_on_what_it_reads() {
    let (mut db, mut outside) = TestDb::open();
    let [a, b, c] = outside
        .session(&db, |session| {
            [1, 2, 3].map(|value| {
                let made = N::new_in(session, value).key();
                session.detach(made)
            })
        })
        .unwrap();
    let run = |outside: &mut salsa::Outside<_>, db: &TestDb| {
        outside
            .session(db, |session| {
                let [a, b, c] = [a, b, c].map(|key| session.attach::<N>(key).unwrap());
                add3::in_session(session, a, b, c, 10).unwrap()
            })
            .unwrap()
    };
    assert_eq!(run(&mut outside, &db), 60);
    assert_eq!(run(&mut outside, &db), 60);
    assert_eq!(ADDED.load(Ordering::SeqCst), 1);

    N::set_value(&mut outside, a, &mut db).unwrap().to(5);
    assert_eq!(run(&mut outside, &db), 100);
    assert_eq!(ADDED.load(Ordering::SeqCst), 2);
}
