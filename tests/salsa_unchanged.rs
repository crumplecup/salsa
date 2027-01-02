#![cfg(feature = "persistence")]

//! A save says which ingredients hold what the state the database was restored from holds, so that a
//! caller can keep that state's encoding of them and not encode them again. An ingredient is unchanged
//! until something is inserted, replaced, dropped, made, written or freed in it. The claim is checked
//! the plain way: every ingredient that says it is unchanged encodes to the bytes the state had.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Other>
    + salsa::Has<Key<'static>>
    + salsa::Has<derived>
    + salsa::Has<independent>
    + salsa::Has<keys>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Other {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Source, Other, Key<'static>, derived, independent, keys))]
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

#[salsa::tracked(returns(ref), persist)]
fn derived<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<String, salsa::Stopped> {
    let source = Source::get_in(query).unwrap();
    Ok(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        Source::value_in(source, query)
    ))
}

#[salsa::tracked(returns(ref), persist)]
fn independent<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<String, salsa::Stopped> {
    let other = Other::get_in(query).unwrap();
    Ok(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        Other::value_in(other, query)
    ))
}

#[salsa::tracked(returns(ref))]
fn keys<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Key<'static>, Db>>, salsa::Stopped> {
    Ok((0..5)
        .map(|n| Key::new_in(query, n))
        .collect::<Vec<_>>()
        .into_iter()
        .map(|made| query.detach(made.key()))
        .collect())
}

fn populate(outside: &mut salsa::Outside<Db>, db: &Db) {
    outside
        .session(db, |session| {
            for key in keys::in_session(session).unwrap() {
                let key = session.attach::<Key<'static>>(*key).unwrap();
                derived::in_session(session, key).unwrap();
                independent::in_session(session, key).unwrap();
            }
        })
        .unwrap();
}

/// A database with the two inputs, and what is derived of the keys.
fn populated() -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    outside
        .session(&db, |session| {
            Source::new_in(session, 1).unwrap();
            Other::new_in(session, 1).unwrap();
        })
        .unwrap();
    populate(&mut outside, &db);
    (db, outside)
}

/// The input that the database has one of.
fn source(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Source, Db> {
    outside
        .session(db, |session| {
            session.detach(Source::get_in(session).unwrap().key())
        })
        .unwrap()
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    header: Vec<u8>,
    /// Each ingredient: its index, name, whether it said it was unchanged, and its bytes.
    segments: Vec<(u32, String, bool, Vec<u8>)>,
}

fn save(outside: &mut salsa::Outside<Db>, db: &mut Db) -> Saved {
    salsa::PersistenceExt::verify_persisted_memos(db, outside);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        db,
        outside,
        &mut NamedSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .expect("a save to memory");
    Saved { header, segments }
}

fn restore(saved: &Saved) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    let header: salsa::SegmentHeader = rmp_serde::from_slice(&saved.header).expect("a header");
    for (index, name, _, bytes) in &saved.segments {
        salsa::PersistenceExt::restore_segment(
            &mut db,
            &mut outside,
            &header,
            *index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap_or_else(|error| panic!("restoring {name}: {error}"));
    }
    salsa::PersistenceExt::finish_segments(&mut db, &mut outside, header);
    (db, outside)
}

fn unchanged(saved: &Saved, name: &str) -> bool {
    saved
        .segments
        .iter()
        .find(|(_, ingredient, ..)| ingredient.contains(name))
        .unwrap_or_else(|| {
            panic!(
                "no {name} among {:?}",
                saved
                    .segments
                    .iter()
                    .map(|s| s.1.as_str())
                    .collect::<Vec<_>>()
            )
        })
        .2
}

/// Every ingredient that says it is unchanged encodes to the bytes of the state it was restored from.
fn assert_unchanged_means_same_bytes(first: &Saved, second: &Saved) {
    for (index, name, said, bytes) in &second.segments {
        if !said {
            continue;
        }
        let (_, _, _, before) = first
            .segments
            .iter()
            .find(|(before, ..)| before == index)
            .unwrap_or_else(|| panic!("{name} was not in the first state"));
        assert_eq!(
            bytes, before,
            "{name} said it was unchanged and encodes differently"
        );
    }
}

#[test]
fn a_restored_database_that_changed_nothing_says_every_ingredient_is_unchanged() {
    const TEST: &str =
        "a_restored_database_that_changed_nothing_says_every_ingredient_is_unchanged";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = populated();

            save(&mut outside, &mut db)
        },
        |first| {
            let (mut restored, mut outside) = restore(&first);
            let second = save(&mut outside, &mut restored);
            assert!(
                second.segments.iter().all(|(_, _, said, _)| *said),
                "nothing was done: {:?}",
                second
                    .segments
                    .iter()
                    .map(|s| (s.1.as_str(), s.2))
                    .collect::<Vec<_>>()
            );
            assert_unchanged_means_same_bytes(&first, &second);
        },
    );
}

#[test]
fn a_write_changes_the_ingredients_it_reaches_and_no_others() {
    const TEST: &str = "a_write_changes_the_ingredients_it_reaches_and_no_others";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = populated();

            save(&mut outside, &mut db)
        },
        |first| {
            let (mut restored, mut outside) = restore(&first);
            let hoisted0 = source(&mut outside, &restored);
            Source::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            // Run the queries again: the ones that read what was written run again, and the others are as they were.
            populate(&mut outside, &restored);
            let second = save(&mut outside, &mut restored);

            assert!(!unchanged(&second, "Source"), "the input was written");
            assert!(!unchanged(&second, "derived"), "its memos ran again");
            assert!(unchanged(&second, "Other"), "an input nothing wrote");
            assert!(
                unchanged(&second, "independent"),
                "memos that read only that input are as they were"
            );
            assert!(unchanged(&second, "Key"), "the keys were found, not made");
            assert_unchanged_means_same_bytes(&first, &second);
        },
    );
}

#[test]
fn a_new_value_in_an_interner_changes_it() {
    const TEST: &str = "a_new_value_in_an_interner_changes_it";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = populated();

            save(&mut outside, &mut db)
        },
        |first| {
            let (mut restored, mut outside) = restore(&first);
            populate(&mut outside, &restored);
            outside
                .session(&restored, |session| {
                    Key::new_in(session, 99);
                })
                .unwrap();
            let second = save(&mut outside, &mut restored);
            assert!(!unchanged(&second, "Key"));
            assert!(unchanged(&second, "Source"));
            assert_unchanged_means_same_bytes(&first, &second);
        },
    );
}

#[test]
fn a_save_after_a_save_says_unchanged_what_nothing_was_done_in_since_the_first() {
    let (mut db, mut outside) = populated();
    let first = save(&mut outside, &mut db);
    assert!(
        !unchanged(&first, "derived"),
        "not vacuous: the first save of a database that was made and not restored has them changed"
    );
    salsa::Database::mark_saved(&mut db, &mut outside);

    let hoisted0 = source(&mut outside, &db);
    Source::set_value(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(2);
    populate(&mut outside, &db);
    let second = save(&mut outside, &mut db);
    assert!(!unchanged(&second, "Source"), "the input was written");
    assert!(!unchanged(&second, "derived"), "its memos ran again");
    assert!(unchanged(&second, "Other"), "an input nothing wrote");
    assert!(
        unchanged(&second, "independent"),
        "memos that read only that input are as the first save has them"
    );
    assert!(unchanged(&second, "Key"), "the keys were found, not made");
    assert_unchanged_means_same_bytes(&first, &second);
}

/// Collects the header and each ingredient as the bytes MessagePack writes, with what it said of itself.
struct NamedSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, String, bool, Vec<u8>)>,
}

impl salsa::SegmentSink for NamedSink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        rmp_serde::encode::write(self.header, part)
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        let mut bytes = Vec::new();
        rmp_serde::encode::write(&mut bytes, part)?;
        self.segments.push((
            segment.index,
            segment.name.to_string(),
            segment.unchanged,
            bytes,
        ));
        Ok(())
    }
}
