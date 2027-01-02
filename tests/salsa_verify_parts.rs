#![cfg(feature = "persistence")]

//! Verifying the persisted memos in parts verifies every memo, whatever the memos that exist while the parts run.
//!
//! A save takes what is unchanged from the last state only when every persisted memo is verified in the revision it is
//! made, and a memo that is not is written as out of date, so that a restore verifies it again when it is read. The parts of
//! a parallel verification run queries, which make memos, so the set of memos is not the same when one part looks at it as
//! when another does: a memo that exists for an earlier key when a later part looks shifts what that part counts, and a memo
//! that no part took is never verified. On amenable, one memo of ten thousand of `crate_modules_in_file` kept every save from
//! being reusable, and with it the chunk plan and all reuse. What is seen here is what that costs: a memo that was not verified
//! runs again in the database that restores the save.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<saved_of>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Source, Key<'static>, saved_of))]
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

/// How many times `saved_of` ran.
static EXECUTED: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(ref), persist)]
fn saved_of<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<String, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    let value = Source::value_in(Source::get_in(query).unwrap(), query);
    Ok(format!(
        "{}:{}",
        Key::n_in(query.slotted(key), query),
        value
    ))
}

/// What `saved_of` gives for the key of the number, which is interned if it is not.
fn saved(outside: &mut salsa::Outside<Db>, db: &Db, n: usize) -> String {
    outside
        .session(db, |session| {
            {
                let arg = Key::new_in(session, n).key();
                saved_of::in_session(session, arg)
            }
            .unwrap()
            .clone()
        })
        .unwrap()
}

/// The key of the number, interned if it is not.
fn saved_key(outside: &mut salsa::Outside<Db>, db: &Db, n: usize) {
    outside
        .session(db, |session| {
            Key::new_in(session, n);
        })
        .unwrap();
}

/// How many times `saved_of` runs when a database restored from a save of the database after the two parts of a verification
/// reads the three keys.
fn executions_after_a_restore(
    test: &str,
    second_key_has_a_memo_when_the_first_part_runs: bool,
) -> usize {
    process::across_restart(
        test,
        || {
            let (mut db, mut outside) = Db::open();
            let source = outside
                .session(&db, |session| {
                    let made = Source::new_in(session, 1).unwrap().key();
                    session.detach(made)
                })
                .unwrap();
            // The first of the three keys has a memo when the first part runs, or only when the second does.
            let early: &[usize] = if second_key_has_a_memo_when_the_first_part_runs {
                &[0, 1, 2]
            } else {
                &[1, 2]
            };
            let late: &[usize] = if second_key_has_a_memo_when_the_first_part_runs {
                &[]
            } else {
                &[0]
            };
            for n in 0..3 {
                saved_key(&mut outside, &db, n);
            }
            for n in early {
                saved(&mut outside, &db, *n);
            }
            Source::set_value(&mut outside, source, &mut db)
                .unwrap()
                .to(2);
            salsa::PersistenceExt::verify_persisted_memos_part(&db, &mut outside, 1, 2);
            for n in late {
                saved(&mut outside, &db, *n);
            }
            salsa::PersistenceExt::verify_persisted_memos_part(&db, &mut outside, 0, 2);

            let mut header = String::new();
            let mut parts = Vec::new();
            salsa::PersistenceExt::save_segments(
                &mut db,
                &mut outside,
                &mut JsonSink {
                    header: &mut header,
                    segments: &mut parts,
                    key: |segment| segment.index,
                },
            )
            .expect("the database is saved");
            (header, parts)
        },
        |(header, parts): (String, Vec<(u32, String)>)| {
            let (mut restored, mut outside) = Db::open();
            let header: salsa::SegmentHeader =
                serde_json::from_str(&header).expect("the header restores");
            for (index, text) in &parts {
                salsa::PersistenceExt::restore_segment(
                    &mut restored,
                    &mut outside,
                    &header,
                    *index,
                    &mut serde_json::Deserializer::from_str(text),
                )
                .expect("the segment restores");
            }
            salsa::PersistenceExt::finish_segments(&mut restored, &mut outside, header);

            let before = EXECUTED.load(Ordering::SeqCst);
            for n in 0..3 {
                assert_eq!(saved(&mut outside, &restored, n), format!("{n}:2"));
            }
            EXECUTED.load(Ordering::SeqCst) - before
        },
    )
}

#[test]
fn a_memo_that_appears_for_an_earlier_key_while_the_parts_run_is_still_verified() {
    const TEST: &str =
        "a_memo_that_appears_for_an_earlier_key_while_the_parts_run_is_still_verified";
    let runs = process::each(TEST, &[true, false], |&early| {
        executions_after_a_restore(TEST, early)
    });
    assert_eq!(
        runs[0], 0,
        "not vacuous: with the memos there from the start, two parts verify them all, and none runs again"
    );
    assert_eq!(
        runs[1], 0,
        "the memo of the first key appeared after the second part had counted the others, and no part verified the one \
         between: it was saved as out of date and ran again"
    );
}

/// Collects the header and each ingredient as JSON text.
struct JsonSink<'a, K> {
    header: &'a mut String,
    segments: &'a mut Vec<(K, String)>,
    key: fn(salsa::Segment) -> K,
}

impl<K> salsa::SegmentSink for JsonSink<'_, K> {
    type Error = serde_json::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        *self.header = serde_json::to_string(part)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        self.segments
            .push(((self.key)(segment), serde_json::to_string(part)?));
        Ok(())
    }
}
