//! A lower crate keeps typed links without depending on the application's database.

#![cfg(feature = "persistence")]

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::container::{SavedFile, save};

static RUNS: AtomicUsize = AtomicUsize::new(0);

mod schema {
    #[salsa::interned(debug, persist)]
    pub struct Name<'db> {
        pub text: String,
    }

    #[salsa::interned(debug, persist)]
    pub struct Path<'db, Is: 'static> {
        #[returns(copy)]
        pub name: salsa::Detached<Name<'static>, Is>,
    }

    pub trait Needs:
        salsa::Database
        + salsa::Has<Name<'static>>
        + salsa::Has<Path<'static, <Self as salsa::Identity>::Is>>
        + salsa::Has<text>
    {
    }

    #[salsa::tracked(returns(clone), persist)]
    pub fn text<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        path: salsa::Branded<'db, 'b, Path<'db, _>>,
    ) -> Result<String, salsa::Stopped> {
        super::RUNS.fetch_add(1, super::Ordering::Relaxed);
        let name = Path::name_in(query.slotted(path), query);
        let made = query.attach(name).unwrap();
        let name = query.slotted(made);
        Ok(Name::text_in(name, query).clone())
    }
}

#[salsa::input(singleton, persist)]
struct Root {
    #[returns(copy)]
    path: salsa::Detached<schema::Path<'static, Db>, Db>,
}

#[salsa::db(jars(Root, schema::Name<'static>, schema::Path<'static, Db>, schema::text))]
#[derive(Clone)]
struct Db {
    storage: salsa::Storage<Self>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (Self { storage }, outside)
    }
}

impl salsa::Database for Db {}
impl schema::Needs for Db {}

#[test]
fn nested_handles_keep_the_application_identity() {
    let (db, mut outside) = Db::open();
    let path = outside
        .session(&db, |session| {
            let name = schema::Name::new_in(session, "crate");
            let kept = session.detach(name.key());
            let path = schema::Path::new_in(session, kept);
            session.detach(path.key())
        })
        .unwrap();
    outside
        .session(&db, |session| {
            let key = session.attach(path).unwrap();
            assert_eq!(schema::text::in_session(session, key).unwrap(), "crate");
            assert_eq!(schema::text::in_session(session, key).unwrap(), "crate");
            assert_eq!(RUNS.load(Ordering::Relaxed), 1);
            let slot = session.slotted(key);
            let name = schema::Path::name_in(slot, session);
            let made = session.attach(name).unwrap();
            let name = session.slotted(made);
            assert_eq!(schema::Name::text_in(name, session), "crate");
        })
        .unwrap();
}

fn answer(outside: &mut salsa::Outside<Db>, db: &Db) -> String {
    outside
        .session(db, |session| {
            let path = Root::path_in(Root::get_in(session).unwrap(), session);
            {
                let arg = session.attach(path).unwrap();
                schema::text::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

#[test]
fn nested_identity_and_memo_survive_restart() {
    process::across_restart(
        "nested_identity_and_memo_survive_restart",
        || {
            let (mut db, mut outside) = Db::open();
            outside
                .session(&db, |session| {
                    let name = schema::Name::new_in(session, "saved");
                    let name = session.detach(name.key());
                    let path = schema::Path::new_in(session, name);
                    {
                        let arg = session.detach(path.key());
                        Root::new_in(session, arg).unwrap()
                    };
                })
                .unwrap();
            assert_eq!(answer(&mut outside, &db), "saved");
            assert_eq!(RUNS.load(Ordering::Relaxed), 1);
            let directory =
                std::env::temp_dir().join(format!("salsa-layered-interned-{}", std::process::id()));
            std::fs::create_dir_all(&directory).unwrap();
            let path = directory.join("db.saved");
            save(&mut outside, &mut db, b"", None, &path).unwrap();
            path
        },
        |path: std::path::PathBuf| {
            let (mut db, mut outside) = Db::open();
            SavedFile::open(&path)
                .unwrap()
                .restore(&mut outside, &mut db, &|_| true)
                .unwrap();
            assert_eq!(answer(&mut outside, &db), "saved");
            assert_eq!(RUNS.load(Ordering::Relaxed), 0, "the memo was restored");
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        },
    );
}

#[test]
fn identity_parameter_does_not_prevent_reclamation() {
    use salsa::Setter;
    use std::marker::PhantomData;

    static DROPPED_FIRST: AtomicUsize = AtomicUsize::new(0);

    // The same shard must be revisited for its old entries to be reclaimed.
    #[derive(Clone, Debug, PartialEq, Eq)]
    struct SameShard(u32);
    impl Drop for SameShard {
        fn drop(&mut self) {
            if self.0 == 0 {
                DROPPED_FIRST.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    impl std::hash::Hash for SameShard {
        fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
            state.write_u8(0);
        }
    }

    #[salsa::input]
    struct Input {
        #[returns(copy)]
        value: u32,
    }

    #[salsa::interned(revisions = 1)]
    struct Value<'db, Is: 'static> {
        value: SameShard,
        identity: PhantomData<fn() -> Is>,
    }

    trait Needs:
        salsa::Database
        + salsa::Has<Input>
        + salsa::Has<Value<'static, <Self as salsa::Identity>::Is>>
        + salsa::Has<intern_value>
    {
    }

    #[salsa::tracked(returns(copy))]
    fn intern_value<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
        input: salsa::Branded<'db, 'b, Input>,
    ) -> Result<salsa::Detached<Value<'static, _>, _>, salsa::Stopped> {
        let value = Input::value_in(query.slotted(input), query);
        Ok({
            let made = Value::new_in(query, SameShard(value), PhantomData).key();
            query.detach(made)
        })
    }

    #[salsa::db(jars(Input, Value<'static, GcDb>, intern_value))]
    #[derive(Clone)]
    struct GcDb {
        storage: salsa::Storage<Self>,
    }
    impl GcDb {
        fn open() -> (Self, salsa::Outside<Self>) {
            let (storage, outside) = salsa::Storage::open();
            (Self { storage }, outside)
        }
    }
    impl salsa::Database for GcDb {}
    impl Needs for GcDb {}

    let (mut db, mut outside) = GcDb::open();
    let input = outside
        .session(&db, |session| {
            let made = Input::new_in(session, 0).key();
            session.detach(made)
        })
        .unwrap();
    let first = outside
        .session(&db, |session| {
            {
                let arg = session.attach(input).unwrap();
                intern_value::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap();
    let mut reused = false;
    for value in 1..10 {
        Input::set_value(&mut outside, input, &mut db)
            .unwrap()
            .to(value);
        outside
            .session(&db, |session| {
                let current = {
                    let arg = session.attach(input).unwrap();
                    intern_value::in_session(session, arg)
                }
                .unwrap();
                if current.id().index() == first.id().index() {
                    assert_ne!(current, first, "reuse must advance the generation");
                    reused = true;
                }
                let made = session.attach(current).unwrap();
                let slot = session.slotted(made);
                assert_eq!(Value::value_in(slot, session).0, value);
            })
            .unwrap();
    }
    assert!(reused, "the first slot was reused");
    assert_eq!(DROPPED_FIRST.load(Ordering::Relaxed), 1);
}
