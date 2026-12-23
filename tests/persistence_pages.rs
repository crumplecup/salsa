#![cfg(feature = "persistence")]

//! The pages of the table of two ingredients that interleave are made, with their owners, before any slot is restored: the slots of the
//! first ingredient are restored before the second ingredient's first page exists, and no page stands in for one that is not there yet.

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
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

/// A page is 128 slots: the first input is on page 0, the first name on page 1, and the 129th input on page 2, so the inputs, which are
/// restored first, have a page past one that is the interned names' and not yet made.
const PAGE_LEN: usize = 128;

fn populate(db: &Db) -> Vec<Number> {
    let mut numbers = vec![Number::new(db, 0)];
    let _ = Name::new(db, 0);
    for i in 1..=PAGE_LEN {
        numbers.push(Number::new(db, i));
    }
    let _ = Name::new(db, 1);
    numbers
}

fn check(db: &Db, numbers: &[Number]) {
    for (i, number) in numbers.iter().enumerate() {
        assert_eq!(number.value(db), i);
    }
}

/// What is made after a restore is where it would have been without one: the names go on their page, the inputs on theirs.
fn check_new(db: &Db) {
    assert_eq!(Name::new(db, 0).n(db), 0);
    assert_eq!(Name::new(db, 1).n(db), 1);
    assert_eq!(Name::new(db, 2).n(db), 2);
    assert_eq!(Number::new(db, 7).value(db), 7);
}

#[test]
fn a_whole_state_whose_pages_interleave_restores_without_holes() {
    let mut db = Db::default();
    let numbers = populate(&db);
    let json = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    // Three pages, and the first and the last are the same ingredient's: the second is another's.
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let pages = value["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 3);
    assert_eq!(pages[0], pages[2]);
    assert_ne!(pages[0], pages[1]);

    drop(db);
    let mut restored = Db::default();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut serde_json::Deserializer::from_str(&json),
    )
    .unwrap();
    check(&restored, &numbers);

    let again = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut restored)).unwrap();
    assert!(
        json == again,
        "a state saved again from a restore is the same"
    );
    check_new(&restored);
}

#[test]
fn a_segmented_state_whose_pages_interleave_restores_without_holes() {
    let mut db = Db::default();
    let numbers = populate(&db);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        &mut db,
        &mut BytesSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .unwrap();

    drop(db);
    let mut restored = Db::default();
    let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
    for (index, bytes) in &segments {
        salsa::PersistenceExt::restore_segment(
            &mut restored,
            &header,
            *index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap();
    }
    salsa::PersistenceExt::finish_segments(&mut restored, header);
    check(&restored, &numbers);
    check_new(&restored);
}

#[test]
fn a_state_that_says_an_ingredient_that_does_not_exist_owns_a_page_is_refused() {
    let mut db = Db::default();
    let _ = populate(&db);
    let json = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    let broken = json.replacen("\"pages\":[", "\"pages\":[9999,", 1);
    drop(db);
    let mut restored = Db::default();
    let error = salsa::PersistenceExt::try_deserialize(
        &mut restored,
        &mut serde_json::Deserializer::from_str(&broken),
    )
    .unwrap_err();
    let text = format!("{:?}", eyre::Report::new(error));
    assert!(text.contains("9999"), "{text}");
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
