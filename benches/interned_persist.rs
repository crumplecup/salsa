//! Saving and restoring interned values.
//!
//! A plain `main` and one case to a process, as a storage is one to a process: the case is the first argument (`save` or `restore`), the
//! number of values the second, and the file the state is written to or read from (a `restore` reads what a `save` wrote) the third. The whole process is counted, the set-up with it; `timed` is what a profiler can toggle on to count the
//! timed part alone. The values are interned in a query, so that they are reusable and saved with their durability and revision.

#![cfg(feature = "persistence")]

use std::hint::black_box;

use salsa::{Database, PersistenceExt, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Name<'static>>
    + salsa::Has<Seed>
    + salsa::Has<intern_names>
{
}

impl Needs for Db {}

#[salsa::input(persist)]
struct Seed {
    #[returns(copy)]
    count: usize,
}

#[salsa::interned(persist)]
struct Name<'db> {
    value: usize,
}

#[salsa::tracked(persist, returns(copy))]
fn intern_names<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    seed: salsa::Branded<'db, 'b, Seed>,
) -> Result<usize, salsa::Stopped> {
    let count = Seed::count_in(query.slotted(seed), query);
    for value in 0..count {
        black_box(Name::new_in(query, value));
    }
    Ok(count)
}

#[salsa::db(jars(Seed, Name<'static>, intern_names))]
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

/// A database with `count` values interned in a query.
fn made(count: usize) -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    let seed = outside
        .session(&db, |session| {
            let made = Seed::new_in(session, count).key();
            session.detach(made)
        })
        .unwrap();
    outside
        .session(&db, |session| {
            black_box(intern_names::in_session(session, session.attach(seed).unwrap()).unwrap());
        })
        .unwrap();
    (db, outside)
}

#[inline(never)]
fn timed<R>(run: impl FnOnce() -> R) -> R {
    run()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let count: usize = args.get(1).expect("a count").parse().expect("a number");
    let path = args.get(2).expect("a path of the state");
    match args.first().map(String::as_str).expect("a case") {
        "save" => {
            let (mut db, mut outside) = made(count);
            let bytes = timed(|| rmp_serde::to_vec(&db.as_serialize(&mut outside)).unwrap());
            std::fs::write(path, bytes).unwrap();
        }
        "restore" => {
            // A storage is one to a process, so the state is read from what a process of the case `save` wrote.
            let bytes = std::fs::read(path).unwrap();
            let (mut db, mut outside) = Db::open();
            timed(|| {
                db.deserialize(
                    &mut outside,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
            });
            black_box(db);
        }
        other => panic!("unknown case {other}"),
    }
}
