#![cfg(feature = "persistence")]

//! The pages of the table of two ingredients that interleave are made, with their owners, before any slot is restored: the slots of the
//! first ingredient are restored before the second ingredient's first page exists, and no page stands in for one that is not there yet.

#[path = "common/process.rs"]
mod process;

use salsa::{Database, Storage};

#[salsa::input(persist)]
struct Number {
    #[returns(copy)]
    value: usize,
}

#[salsa::interned(persist)]
struct Name<'db> {
    #[returns(copy)]
    n: usize,
}

#[salsa::db(jars(Number, Name<'static>))]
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

/// A page is 128 slots: the first input is on page 0, the first name on page 1, and the 129th input on page 2, so the inputs, which are
/// restored first, have a page past one that is the interned names' and not yet made.
const PAGE_LEN: usize = 128;

/// The inputs, as the numbers a saved state keeps for them: a handle is not carried to another process, its number is.
fn populate(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u64> {
    outside
        .session(db, |session| {
            let mut numbers = vec![{
                let made = Number::new_in(session, 0).key();
                session.detach(made)
            }];
            let _ = Name::new_in(session, 0);
            for i in 1..=PAGE_LEN {
                numbers.push({
                    let made = Number::new_in(session, i).key();
                    session.detach(made)
                });
            }
            let _ = Name::new_in(session, 1);
            numbers.iter().map(|number| number.id().as_bits()).collect()
        })
        .unwrap()
}

fn check(outside: &mut salsa::Outside<Db>, db: &Db, numbers: &[u64]) {
    outside
        .session(db, |session| {
            for (i, &bits) in numbers.iter().enumerate() {
                // The number is what a saved state keeps: the storage that was restored names the same slot by it.
                let key = session
                    .adopt_id::<Number>(salsa::Id::from_bits(bits))
                    .unwrap();
                let slot = session.slotted(key);
                assert_eq!(Number::value_in(slot, session), i);
            }
        })
        .unwrap();
}

/// What is made after a restore is where it would have been without one: the names go on their page, the inputs on theirs.
fn check_new(outside: &mut salsa::Outside<Db>, db: &Db) {
    outside
        .session(db, |session| {
            for n in 0..3 {
                assert_eq!(Name::n_in(Name::new_in(session, n), session), n);
            }
            assert_eq!(Number::value_in(Number::new_in(session, 7), session), 7);
        })
        .unwrap();
}

#[test]
fn a_whole_state_whose_pages_interleave_restores_without_holes() {
    const TEST: &str = "a_whole_state_whose_pages_interleave_restores_without_holes";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            let numbers = populate(&mut outside, &db);
            let json =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            // Three pages, and the first and the last are the same ingredient's: the second is another's.
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            let pages = value["pages"].as_array().unwrap();
            assert_eq!(pages.len(), 3);
            assert_eq!(pages[0], pages[2]);
            assert_ne!(pages[0], pages[1]);

            (numbers, json)
        },
        |(numbers, json)| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&json),
            )
            .unwrap();
            check(&mut outside, &restored, &numbers);

            let again = serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                &mut restored,
                &mut outside,
            ))
            .unwrap();
            assert!(
                json == again,
                "a state saved again from a restore is the same"
            );
            check_new(&mut outside, &restored);
        },
    );
}

#[test]
fn a_segmented_state_whose_pages_interleave_restores_without_holes() {
    const TEST: &str = "a_segmented_state_whose_pages_interleave_restores_without_holes";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            let numbers = populate(&mut outside, &db);
            let mut header = Vec::new();
            let mut segments = Vec::new();
            salsa::PersistenceExt::save_segments(
                &mut db,
                &mut outside,
                &mut BytesSink {
                    header: &mut header,
                    segments: &mut segments,
                },
            )
            .unwrap();

            (numbers, header, segments)
        },
        |(numbers, header, segments)| {
            let (mut restored, mut outside) = Db::open();
            let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
            for (index, bytes) in &segments {
                salsa::PersistenceExt::restore_segment(
                    &mut restored,
                    &mut outside,
                    &header,
                    *index,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
            }
            salsa::PersistenceExt::finish_segments(&mut restored, &mut outside, header);
            check(&mut outside, &restored, &numbers);
            check_new(&mut outside, &restored);
        },
    );
}

#[test]
fn a_state_that_says_an_ingredient_that_does_not_exist_owns_a_page_is_refused() {
    const TEST: &str = "a_state_that_says_an_ingredient_that_does_not_exist_owns_a_page_is_refused";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            let _ = populate(&mut outside, &db);
            let json =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();

            json.replacen("\"pages\":[", "\"pages\":[9999,", 1)
        },
        |broken| {
            let (mut restored, mut outside) = Db::open();
            let error = salsa::PersistenceExt::try_deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&broken),
            )
            .unwrap_err();
            let text = format!("{:?}", eyre::Report::new(error));
            assert!(text.contains("9999"), "{text}");
        },
    );
}

/// Collects the header and each ingredient as the bytes MessagePack writes.
struct BytesSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
}

impl salsa::SegmentSink for BytesSink<'_> {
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
        self.segments.push((segment.index, bytes));
        Ok(())
    }
}
