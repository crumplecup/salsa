#![cfg(feature = "persistence")]

//! A link that says which function made the struct it names is saved as the id and restored as the restoring storage's own, and what a
//! query read through it depends on is as it was: nothing runs again after a restore, and a child that its maker stops making (or
//! makes again) is followed after one. Two ways the link is kept: in the memo of the function that made it (opened from a read of it), and in
//! the field of a persisted interned struct (attached, which is the dependency on the struct that is saved with it).

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::Setter;
use salsa::{By, Database, Detached, Storage};

#[path = "common/process.rs"]
mod process;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Number>
    + salsa::Has<Child<'static>>
    + salsa::Has<Holder<'static>>
    + salsa::Has<make>
    + salsa::Has<use_made>
    + salsa::Has<make_holder>
    + salsa::Has<use_loose>
    + salsa::Has<use_link_alone>
{
}

impl Needs for Db {}

#[salsa::db(jars(Number, Child<'static>, Holder<'static>, make, use_made, make_holder, use_loose, use_link_alone))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl Database for Db {}

#[salsa::input(persist)]
struct Number {
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(persist)]
struct Child<'db> {
    value: u32,
}

/// Never reclaimed, so that what changes is only the tracked struct.
#[salsa::interned(persist, revisions = usize::MAX)]
struct Holder<'db> {
    #[returns(copy)]
    link: Detached<Child<'static>, Db, By<make_holder>>,
}

static MADE_RUNS: AtomicUsize = AtomicUsize::new(0);
static LOOSE_RUNS: AtomicUsize = AtomicUsize::new(0);
static ALONE_RUNS: AtomicUsize = AtomicUsize::new(0);

/// Makes a child while the number is not zero, and gives the link in its own result.
#[salsa::tracked(persist, returns(copy))]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, By<make>>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Result<Option<Detached<Child<'static>, Db, By<make>>>, salsa::Stopped> {
    let value = Number::value_in(query.slotted(number), query);
    Ok((value != 0).then(|| {
        let made = Child::new_in(query, value);
        query.detach_made(&made)
    }))
}

/// Opens the link in what it read from `make`.
#[salsa::tracked(persist, returns(copy))]
fn use_made<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Result<Option<u32>, salsa::Stopped> {
    MADE_RUNS.fetch_add(1, Ordering::Relaxed);
    let Some(link) = make::in_query(query, number)?.some() else {
        return Ok(None);
    };
    let child = query.open::<Child<'static>>(link);
    Ok(Some(*Child::value_in(query.slotted(child), query)))
}

/// Makes a child, and keeps the link to it in the field of an interned struct, which is what it gives.
#[salsa::tracked(persist, returns(copy))]
fn make_holder<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, By<make_holder>>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Result<Option<Detached<Holder<'static>, Db>>, salsa::Stopped> {
    let value = Number::value_in(query.slotted(number), query);
    Ok((value != 0).then(|| {
        let made = Child::new_in(query, value);
        let link = query.detach_made(&made);
        {
            let made = Holder::new_in(query, link).key();
            query.detach(made)
        }
    }))
}

/// Reads the holder from `make_holder`, and attaches the link it keeps: a link read from a field, which nothing says is live.
#[salsa::tracked(persist, returns(copy))]
fn use_loose<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    number: salsa::Branded<'db, 'b, Number>,
) -> Result<Option<u32>, salsa::Stopped> {
    LOOSE_RUNS.fetch_add(1, Ordering::Relaxed);
    let Some(holder) = make_holder::in_query(query, number)?.some() else {
        return Ok(None);
    };
    let holder = query.open::<Holder<'static>>(holder);
    let link = Holder::link_in(query.slotted(holder), query);
    let Ok(child) = query.attach::<Child<'static>>(link) else {
        return Ok(None);
    };
    Ok(Some(*Child::value_in(query.slotted(child), query)))
}

/// Depends on nothing but the link the holder keeps and the child it names: only the dependency on the struct says that it is gone.
#[salsa::tracked(persist, returns(copy))]
fn use_link_alone<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    holder: salsa::Branded<'db, 'b, Holder<'db>>,
) -> Result<Option<u32>, salsa::Stopped> {
    ALONE_RUNS.fetch_add(1, Ordering::Relaxed);
    let link = Holder::link_in(query.slotted(holder), query);
    let Ok(child) = query.attach::<Child<'static>>(link) else {
        return Ok(None);
    };
    Ok(Some(*Child::value_in(query.slotted(child), query)))
}

fn new_number(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: u32,
) -> salsa::Detached<Number, Db> {
    outside
        .session(db, |session| {
            let made = Number::new_in(session, value).key();
            session.detach(made)
        })
        .unwrap()
}

macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident, $number:expr) => {{
        let number = $number;
        $outside
            .session($db, |session| {
                {
                    let arg = session.attach(number).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    }};
}

/// Saves a database in which `$query` has been asked for a number of 5, and restores it in a process of its own: asked again nothing runs
/// (`$runs` counts the executions of the reader), and after the maker stops making the child, and makes another, the answers follow it.
macro_rules! restored_follows_the_maker {
    ($outside:ident, $test:literal, $query:ident, $runs:ident) => {
        process::across_restart(
            $test,
            || {
                let (mut db, mut $outside) = Db::open();
                let number = new_number(&mut $outside, &db, 5);
                assert_eq!(ask!($outside, &db, $query, number), Some(5));
                assert_eq!($runs.load(Ordering::Relaxed), 1);
                let json =
                    serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut $outside)).unwrap();
                (json, number.id().as_bits())
            },
            |(json, number): (String, u64)| {
                let (mut db, mut $outside) = Db::open();
                salsa::PersistenceExt::deserialize(&mut db, &mut $outside,
                    &mut serde_json::Deserializer::from_str(&json),
                )
                .unwrap();
                let number = $outside.session(&db, |session| {
                    let number = session
                        .adopt_id::<Number>(salsa::Id::from_bits(number))
                        .unwrap();
                    session.detach(number)
                })
                .unwrap();
                assert_eq!(ask!($outside, &db, $query, number), Some(5));
                assert_eq!($runs.load(Ordering::Relaxed), 0, "the memo was restored");

                // The maker stops making the child: what read it through the link is not given a struct that is gone.
                Number::set_value(&mut $outside, number, &mut db).unwrap().to(0);
                assert_eq!(ask!($outside, &db, $query, number), None);

                // And makes another.
                Number::set_value(&mut $outside, number, &mut db).unwrap().to(9);
                assert_eq!(ask!($outside, &db, $query, number), Some(9));
            },
        );
    };
}

#[test]
fn a_restored_link_in_the_memo_of_its_maker_follows_the_maker() {
    restored_follows_the_maker!(
        outside,
        "a_restored_link_in_the_memo_of_its_maker_follows_the_maker",
        use_made,
        MADE_RUNS
    );
}

#[test]
fn a_restored_link_in_a_persisted_field_follows_the_maker() {
    restored_follows_the_maker!(
        outside,
        "a_restored_link_in_a_persisted_field_follows_the_maker",
        use_loose,
        LOOSE_RUNS
    );
}

/// A reader that depends on the link alone, restored: the maker stops making the child while nothing the reader reads has changed, and the
/// reader runs again for it, which only the dependency on the struct (saved with the struct) can say.
#[test]
fn a_restored_reader_of_a_link_alone_runs_again_when_the_child_is_deleted() {
    process::across_restart(
        "a_restored_reader_of_a_link_alone_runs_again_when_the_child_is_deleted",
        || {
            let (mut db, mut outside) = Db::open();
            let number = new_number(&mut outside, &db, 5);
            let holder = ask!(outside, &db, make_holder, number).unwrap();
            let answer = outside
                .session(&db, |session| {
                    let holder = session.attach::<Holder<'static>>(holder).unwrap();
                    use_link_alone::in_session(session, holder).unwrap()
                })
                .unwrap();
            assert_eq!(answer, Some(5));
            let json =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (json, number.id().as_bits(), holder.id().as_bits())
        },
        |(json, number, holder): (String, u64, u64)| {
            let (mut db, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut db,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&json),
            )
            .unwrap();
            let number = outside
                .session(&db, |session| {
                    let number = session
                        .adopt_id::<Number>(salsa::Id::from_bits(number))
                        .unwrap();
                    session.detach(number)
                })
                .unwrap();
            let holder = outside
                .session(&db, |session| {
                    session.detach(
                        session
                            .adopt_id::<Holder<'static>>(salsa::Id::from_bits(holder))
                            .unwrap(),
                    )
                })
                .unwrap();
            let ask_alone = |outside: &mut salsa::Outside<Db>, db: &Db| {
                outside
                    .session(db, |session| {
                        let holder = session.attach::<Holder<'static>>(holder).unwrap();
                        use_link_alone::in_session(session, holder).unwrap()
                    })
                    .unwrap()
            };
            assert_eq!(ask_alone(&mut outside, &db), Some(5));
            assert_eq!(
                ALONE_RUNS.load(Ordering::Relaxed),
                0,
                "the memo was restored"
            );

            // The maker stops making the child. The reader's own inputs are as they were; the child is not.
            Number::set_value(&mut outside, number, &mut db)
                .unwrap()
                .to(0);
            assert_eq!(ask!(outside, &db, make_holder, number), None);
            assert_eq!(
                ask_alone(&mut outside, &db),
                None,
                "the answer was kept after the child was gone"
            );
        },
    );
}
