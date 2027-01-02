#![cfg(feature = "persistence")]

//! A save that verifies by revisions and runs nothing keeps what a restore needs to find a stale memo stale.
//!
//! A memo that nothing asked about after its input was written is saved as it is held. The state after it must not call it current: whatever way the stamps are written, the memo
//! has to be compared with when the input was really written. This is what a change of the saved format is held to.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Edited>
    + salsa::Has<Untouched>
    + salsa::Has<Made<'static>>
    + salsa::Has<of_the_edited>
    + salsa::Has<of_the_untouched>
    + salsa::Has<setting>
    + salsa::Has<make>
    + salsa::Has<what_it_says>
{
}

impl Needs for Db {}

static RUNS: AtomicUsize = AtomicUsize::new(0);

#[salsa::input(persist, singleton)]
struct Edited {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Untouched {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn of_the_edited<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(Edited::value_in(Edited::get_in(query).unwrap(), query) * 10)
}

#[salsa::tracked(returns(copy), persist)]
fn of_the_untouched<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(Untouched::value_in(Untouched::get_in(query).unwrap(), query) * 10)
}

/// What a query that takes no key gives, asked of a database.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session).unwrap())
            .unwrap()
    };
}

/// A new singleton input, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident, $value:expr) => {
        $outside
            .session($db, |session| {
                $input::new_in(session, $value).unwrap();
            })
            .unwrap()
    };
}

#[salsa::db(jars(Edited, Untouched, Made<'static>, of_the_edited, of_the_untouched, setting, make, what_it_says))]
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

#[derive(serde::Serialize, serde::Deserialize)]
struct Saved {
    header: Vec<u8>,
    segments: Vec<(u32, Vec<u8>)>,
    /// The ingredients the save said hold what the state they were restored from holds: a caller keeps their bytes and does not take these.
    /// Only the process that saved has them.
    #[serde(skip)]
    unchanged: Vec<&'static str>,
}

/// Save as cordial does: what can be shown current by revisions is marked so, and nothing is run for the rest.
fn save(outside: &mut salsa::Outside<Db>, db: &mut Db) -> Saved {
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(db, outside, 0, 1);
    salsa::PersistenceExt::verify_persisted_memos_without_running_part(db, outside, 0, 1);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    let mut unchanged = Vec::new();
    salsa::PersistenceExt::save_segments(
        db,
        outside,
        &mut UnchangedSink {
            header: &mut header,
            segments: &mut segments,
            unchanged: &mut unchanged,
        },
    )
    .expect("a save to memory");
    Saved {
        header,
        segments,
        unchanged,
    }
}

fn restore(saved: &Saved) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    let header: salsa::SegmentHeader = rmp_serde::from_slice(&saved.header).expect("a header");
    for (index, bytes) in &saved.segments {
        salsa::PersistenceExt::restore_segment(
            &mut db,
            &mut outside,
            &header,
            *index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .expect("a segment restores");
    }
    salsa::PersistenceExt::finish_segments(&mut db, &mut outside, header);
    // A restored memo is verified before anything has called its function, which has to be set up first.
    (db, outside)
}

/// The one `Edited`, as the handle that a write takes.
fn edited(outside: &mut salsa::Outside<Db>, db: &Db) -> salsa::Detached<Edited, Db> {
    outside
        .session(db, |session| {
            session.detach(Edited::get_in(session).unwrap().key())
        })
        .unwrap()
}

#[test]
fn a_memo_saved_unasked_after_its_input_was_written_is_stale_to_every_process_after_and_the_others_run_nothing()
 {
    const TEST: &str = "a_memo_saved_unasked_after_its_input_was_written_is_stale_to_every_process_after_and_the_others_run_nothing";
    // Four processes, each of which restores what the one before saved.
    process::across_restarts::<Saved>(TEST, 4, |stage, carried| match stage {
        0 => {
            let (mut db, mut outside) = Db::open();
            make!(outside, &db, Edited, 1);
            make!(outside, &db, Untouched, 1);
            assert_eq!(
                (
                    ask!(outside, &db, of_the_edited),
                    ask!(outside, &db, of_the_untouched)
                ),
                (10, 10)
            );
            save(&mut outside, &mut db)
        }
        1 => {
            // This process writes one input and asks nothing before it saves.
            let (mut second, mut outside) = restore(&carried.unwrap());
            let hoisted0 = edited(&mut outside, &second);
            Edited::set_value(&mut outside, hoisted0, &mut second)
                .unwrap()
                .to(2);
            let runs = RUNS.load(Ordering::Relaxed);
            let after_the_write = save(&mut outside, &mut second);
            assert_eq!(RUNS.load(Ordering::Relaxed), runs, "the save ran a query");
            // The bytes the first state has of the memo say it is current, which it is not: they are not to be kept.
            assert!(
                !after_the_write.unchanged.contains(&"of_the_edited"),
                "{:?}",
                after_the_write.unchanged
            );
            assert!(
                after_the_write.unchanged.contains(&"of_the_untouched"),
                "not vacuous: what nothing wrote is kept: {:?}",
                after_the_write.unchanged
            );
            after_the_write
        }
        2 => {
            // And the one after that asks nothing either, and saves what it holds.
            let (mut third, mut outside) = restore(&carried.unwrap());
            save(&mut outside, &mut third)
        }
        _ => {
            let passed_on = carried.unwrap();
            let (fourth, mut outside) = restore(&passed_on);
            let runs = RUNS.load(Ordering::Relaxed);
            assert_eq!(ask!(outside, &fourth, of_the_untouched), 10);
            assert_eq!(
                RUNS.load(Ordering::Relaxed),
                runs,
                "the memo of the input nothing wrote ran again"
            );
            assert_eq!(
                ask!(outside, &fourth, of_the_edited),
                20,
                "the memo of the written input was called current"
            );
            assert_eq!(RUNS.load(Ordering::Relaxed), runs + 1);
            passed_on
        }
    });
}

/// A struct a query makes, with a field that says what the setting says.
#[salsa::tracked(persist)]
struct Made<'db> {
    key: usize,
    #[tracked]
    says: usize,
}

/// What a maker reads the setting by, as cfgs are read: a query, which the swap that ends a flip puts back as it was.
#[salsa::tracked(returns(copy), persist)]
fn setting<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(Edited::value_in(Edited::get_in(query).unwrap(), query))
}

#[salsa::tracked(returns(copy), persist)]
fn make<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Made<'static>, Db>, salsa::Stopped> {
    let setting = *setting::in_query(query)?;
    let made = Made::new_in(query, 0, setting).slotted().key();
    Ok(query.detach(made))
}

static READS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn what_it_says<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    READS.fetch_add(1, Ordering::Relaxed);
    let detached = *make::in_query(query)?;
    let made = query.attach::<Made<'static>>(detached).unwrap();
    Ok(*Made::says_in(query.slotted(made), query))
}

/// The field a flip writes, as the struct that `make` gives has it.
fn says_of_made(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| {
            let detached = make::in_session(session).unwrap();
            let made = session.attach::<Made<'static>>(detached).unwrap();
            *Made::says_in(session.slotted(made), session)
        })
        .unwrap()
}

/// A flip writes a field of the struct, and the swap that ends it leaves the maker to be run again. A save that runs nothing, with nothing having asked for the maker since,
/// holds the flip's field: the process after is not to read it as the ordinary state's.
#[test]
fn a_struct_a_flip_wrote_is_not_read_as_the_ordinary_one_by_the_process_after_a_save() {
    const TEST: &str =
        "a_struct_a_flip_wrote_is_not_read_as_the_ordinary_one_by_the_process_after_a_save";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            make!(outside, &db, Edited, 1);
            make!(outside, &db, Untouched, 1);
            assert_eq!(ask!(outside, &db, what_it_says), 1);
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = edited(&mut outside, &db);
            Edited::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(
                ask!(outside, &db, what_it_says),
                2,
                "not vacuous: the flip makes the struct again"
            );
            let hoisted0 = edited(&mut outside, &db);
            Edited::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            let layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            assert!(
                format!("{layer:?}").contains("made_out_of_date: 1"),
                "not vacuous: the maker is left to be run again: {layer:?}"
            );

            save(&mut outside, &mut db)
        },
        |saved| {
            let (restored, mut outside) = restore(&saved);
            assert_eq!(
                ask!(outside, &restored, what_it_says),
                1,
                "the process after reads the flip's field"
            );
        },
    );
}

/// The same flip, with the maker asked for after it as a run that goes on does: the struct has the field it had before the flip, and what read it before the flip reads
/// nothing that is not what it was, in this process or the one after.
#[test]
fn what_read_a_field_a_flip_wrote_and_wrote_back_does_not_run_again() {
    const TEST: &str = "what_read_a_field_a_flip_wrote_and_wrote_back_does_not_run_again";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            salsa::PersistenceExt::keep_fields_over_layers::<Made<'static>, (usize, usize)>(
                &mut db,
                &mut outside,
            );
            make!(outside, &db, Edited, 1);
            make!(outside, &db, Untouched, 1);
            assert_eq!(ask!(outside, &db, what_it_says), 1);
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = edited(&mut outside, &db);
            Edited::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(
                ask!(outside, &db, what_it_says),
                2,
                "not vacuous: the flip makes the struct again"
            );
            let hoisted0 = edited(&mut outside, &db);
            Edited::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            let layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            assert!(
                format!("{layer:?}").contains("made_out_of_date: 0"),
                "the maker is put back with the fields: {layer:?}"
            );
            let reads = READS.load(Ordering::Relaxed);
            assert_eq!(ask!(outside, &db, what_it_says), 1);
            assert_eq!(
                READS.load(Ordering::Relaxed),
                reads,
                "the reader ran again in the process of the flip"
            );
            // The other way: the flip swapped in again holds the flip's field, and swapped out the ordinary one.
            let hoisted0 = edited(&mut outside, &db);
            Edited::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            let ordinary = salsa::Database::swap_memo_layer(&mut db, &mut outside, layer);
            assert_eq!(
                says_of_made(&mut outside, &db),
                2,
                "the flip's field is swapped in"
            );
            let hoisted0 = edited(&mut outside, &db);
            Edited::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            let _flip = salsa::Database::swap_memo_layer(&mut db, &mut outside, ordinary);
            assert_eq!(
                ask!(outside, &db, what_it_says),
                1,
                "and the ordinary one back"
            );
            assert_eq!(
                READS.load(Ordering::Relaxed),
                reads,
                "the reader ran again after the swaps"
            );

            save(&mut outside, &mut db)
        },
        |saved| {
            let (restored, mut outside) = restore(&saved);
            assert_eq!(ask!(outside, &restored, what_it_says), 1);
            assert_eq!(
                READS.load(Ordering::Relaxed),
                0,
                "the reader ran in the process after"
            );
        },
    );
}

/// Collects the header and each ingredient as the bytes MessagePack writes, and the names of those that said they were unchanged.
struct UnchangedSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
    unchanged: &'a mut Vec<&'static str>,
}

impl salsa::SegmentSink for UnchangedSink<'_> {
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
        if segment.unchanged {
            self.unchanged.push(segment.name);
        }
        Ok(())
    }
}
