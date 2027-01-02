#![recursion_limit = "512"]
#![cfg(feature = "persistence")]

//! A result computed under a flip is kept, and given back, by what it read, in a later flip and in a later process.
//!
//! A flip's results are neither the ordinary state's nor out of date: the next flip of the same context reads the same values and wants the same results. They are told apart by
//! what they read, compared by value: a result is given back when everything it read has the value it had, and computed when anything does not.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Setting>
    + salsa::Has<Names>
    + salsa::Has<Name<'static>>
    + salsa::Has<Steady>
    + salsa::Has<Held<'static>>
    + salsa::Has<Holder<'static>>
    + salsa::Has<Size>
    + salsa::Has<Word<'static>>
    + salsa::Has<Count>
    + salsa::Has<Made<'static>>
    + salsa::Has<Asked<'static>>
    + salsa::Has<Of>
    + salsa::Has<read>
    + salsa::Has<unsaved>
    + salsa::Has<derived>
    + salsa::Has<looked_up>
    + salsa::Has<looked_up_by_number>
    + salsa::Has<steady>
    + salsa::Has<both>
    + salsa::Has<holder>
    + salsa::Has<the_held>
    + salsa::Has<identity_of_the_held>
    + salsa::Has<squares>
    + salsa::Has<total>
    + salsa::Has<only_in_the_flip>
    + salsa::Has<asks_in_the_flip>
    + salsa::Has<asked_before_the_flip_writes>
    + salsa::Has<is_set>
    + salsa::Has<reads_whether_set>
    + salsa::Has<names>
    + salsa::Has<the_first_name>
    + salsa::Has<made>
    + salsa::Has<reads_the_made>
    + salsa::Has<of_the_asked>
    + salsa::Has<asked_key>
    + salsa::Has<asks_in_one_context>
    + salsa::Has<of_the_input>
{
}

impl Needs for Db {}

static RUNS: AtomicUsize = AtomicUsize::new(0);

/// The tests count the runs of one query, so they run one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a query gives, asked from outside any query.
macro_rules! ask {
    ($outside:ident, $db:expr, $query:ident) => {{
        let db: &Db = &*$db;
        $outside
            .session(db, |session| $query::in_session(session).unwrap())
            .unwrap()
    }};
}

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// As `make`, for a singleton, which there is one of.
macro_rules! make_single {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// The input there is one of, as the database holds it.
macro_rules! the {
    ($outside:ident, $db:expr, $input:ident) => {{
        let db: &Db = &*$db;
        $outside
            .session(db, |session| {
                session.detach($input::get_in(session).unwrap().key())
            })
            .unwrap()
    }};
}

#[salsa::input(persist, singleton)]
struct Setting {
    #[returns(copy)]
    value: usize,
}

/// The setting, read by a query.
fn setting_value(query: &mut salsa::Query<'_, '_, '_, impl Needs>) -> usize {
    Setting::value_in(Setting::get_in(query).unwrap(), query)
}

/// What the setting is now.
fn setting_now(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    setting: salsa::Detached<Setting, Db>,
) -> usize {
    outside
        .session(db, |session| {
            Setting::value_in(
                {
                    let made = session.attach(setting).unwrap();
                    session.slotted(made)
                },
                session,
            )
        })
        .unwrap()
}

/// What reads the setting through a query that is saved too, as results read other results.
#[salsa::tracked(returns(copy), persist)]
fn read<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(setting_value(query))
}

/// What is not saved is read through, as a parse is: what a result read of it is what it read.
#[salsa::tracked(returns(copy))]
fn unsaved<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(*read::in_query(query)?)
}

#[salsa::tracked(returns(copy), persist)]
fn derived<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(*unsaved::in_query(query)? * 10)
}

#[salsa::db(jars(Setting, Names, Name<'static>, Steady, Held<'static>, Holder<'static>, Size, Word<'static>, Count, Made<'static>, Asked<'static>, Of, read, unsaved, derived, looked_up, looked_up_by_number, steady, both, holder, the_held, identity_of_the_held, squares, total, only_in_the_flip, asks_in_the_flip, asked_before_the_flip_writes, is_set, reads_whether_set, names, the_first_name, made, reads_the_made, of_the_asked, asked_key, asks_in_one_context, of_the_input))]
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
}

fn save(outside: &mut salsa::Outside<Db>, mut db: Db) -> Saved {
    let db = &mut db;
    salsa::PersistenceExt::verify_persisted_memos_by_closure_part(db, outside, 0, 1);
    salsa::PersistenceExt::verify_persisted_memos_without_running_part(db, outside, 0, 1);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        db,
        outside,
        &mut BytesSink {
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
    (db, outside)
}

/// A flip to `flipped` that is written back, as a pass over a context does it.
fn flip(outside: &mut salsa::Outside<Db>, db: &mut Db, flipped: usize) {
    let setting = the!(outside, db, Setting);
    let ordinary = setting_now(outside, db, setting);
    salsa::Database::record_memo_layer(db, outside);
    Setting::set_value(outside, setting, db)
        .unwrap()
        .to(flipped);
    assert_eq!(ask!(outside, db, derived), flipped * 10);
    salsa::PersistenceExt::keep_variants(db, outside);
    Setting::set_value(outside, setting, db)
        .unwrap()
        .to(ordinary);
    let _layer = salsa::Database::end_memo_layer(db, outside);
}

/// A database whose ordinary setting is 1 and in which a flip to 2 was made and written back.
fn flipped_once() -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    make_single!(outside, &db, Setting, 1);
    assert_eq!(ask!(outside, &db, derived), 10);
    flip(&mut outside, &mut db, 2);
    assert_eq!(
        ask!(outside, &db, derived),
        10,
        "not vacuous: the ordinary result is the one in force after the flip"
    );
    (db, outside)
}

/// What `derived` says in a restored process under `setting`, and how many times it ran to say it.
fn asked_after_a_restore(test: &str, setting: usize) -> (usize, usize) {
    process::across_restart(
        test,
        || {
            let (db, mut outside) = flipped_once();
            save(&mut outside, db)
        },
        |saved: Saved| {
            let (mut db, mut outside) = restore(&saved);
            let hoisted0 = the!(outside, &db, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(setting);
            let before = RUNS.load(Ordering::Relaxed);
            let said = ask!(outside, &db, derived);
            (said, RUNS.load(Ordering::Relaxed) - before)
        },
    )
}

#[test]
fn a_result_of_a_flip_is_given_back_to_a_later_process_whose_values_are_those_it_read() {
    assert_eq!(
        asked_after_a_restore(
            "a_result_of_a_flip_is_given_back_to_a_later_process_whose_values_are_those_it_read",
            2
        ),
        (20, 0),
        "(the answer, the runs it took)"
    );
}

#[test]
fn a_result_is_computed_when_a_value_it_read_is_not_what_it_was() {
    assert_eq!(
        asked_after_a_restore(
            "a_result_is_computed_when_a_value_it_read_is_not_what_it_was",
            3
        ),
        (30, 1),
        "(the answer, the runs it took)"
    );
}

#[test]
fn a_result_of_a_flip_is_given_back_to_the_next_flip_of_the_same_values() {
    let _serial = serial();
    let (mut db, mut outside) = flipped_once();
    let before = RUNS.load(Ordering::Relaxed);
    flip(&mut outside, &mut db, 2);
    assert_eq!(
        RUNS.load(Ordering::Relaxed) - before,
        0,
        "the second flip to the same setting ran the query again"
    );
}

#[test]
fn a_restored_result_can_be_captured_as_a_variant() {
    // The first process saves; the second restores that, captures a variant and saves; the third restores the capture and uses it.
    process::across_restarts::<Saved>(
        "a_restored_result_can_be_captured_as_a_variant",
        3,
        |stage, carried| match (stage, carried) {
            (0, _) => {
                let (db, mut outside) = Db::open();
                make_single!(outside, &db, Setting, 1);
                assert_eq!(ask!(outside, &db, derived), 10);
                save(&mut outside, db)
            }
            (1, Some(saved)) => {
                let (mut db, mut outside) = restore(&saved);
                let setting = the!(outside, &db, Setting);

                // Separate the restored memo, whose unsaved reads became shared sets,
                // from a newly computed memo for the other context.
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                Setting::set_value(&mut outside, setting, &mut db)
                    .unwrap()
                    .to(2);
                assert_eq!(ask!(outside, &db, derived), 20);
                let computed = salsa::Database::end_memo_layer(&mut db, &mut outside);
                let restored = salsa::Database::swap_memo_layer(&mut db, &mut outside, computed);

                salsa::Database::record_memo_layer(&mut db, &mut outside);
                Setting::set_value(&mut outside, setting, &mut db)
                    .unwrap()
                    .to(1);
                assert_eq!(ask!(outside, &db, derived), 10);
                let _computed = salsa::Database::swap_memo_layer(&mut db, &mut outside, restored);
                let before = RUNS.load(Ordering::Relaxed);
                assert_eq!(ask!(outside, &db, derived), 10);
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                assert_eq!(RUNS.load(Ordering::Relaxed), before, "capture runs nothing");
                Setting::set_value(&mut outside, setting, &mut db)
                    .unwrap()
                    .to(2);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                assert_eq!(ask!(outside, &db, derived), 20);
                save(&mut outside, db)
            }
            (_, Some(saved)) => {
                let (mut db, mut outside) = restore(&saved);
                let hoisted0 = the!(outside, &db, Setting);
                Setting::set_value(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(1);
                let before = RUNS.load(Ordering::Relaxed);
                assert_eq!(ask!(outside, &db, derived), 10);
                assert_eq!(
                    RUNS.load(Ordering::Relaxed),
                    before,
                    "reuse the captured memo"
                );
                saved
            }
            (_, None) => unreachable!("a later stage is given what the one before saved"),
        },
    );
}

#[test]
fn a_result_that_was_given_back_is_computed_again_when_what_it_read_is_written() {
    let _serial = serial();
    let (mut db, mut outside) = flipped_once();
    let setting = the!(outside, &db, Setting);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    let before = RUNS.load(Ordering::Relaxed);
    assert_eq!(ask!(outside, &db, derived), 20);
    assert_eq!(
        RUNS.load(Ordering::Relaxed) - before,
        0,
        "not vacuous: the kept result is the one given"
    );
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(3);
    assert_eq!(
        (
            ask!(outside, &db, derived),
            RUNS.load(Ordering::Relaxed) - before
        ),
        (30, 1)
    );
}

/// Contexts are flipped one after another over each other: what the first computed is replaced by the second, and is kept all the same.
#[test]
fn a_result_replaced_by_the_next_flip_of_the_same_layer_is_given_back() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(ask!(outside, &db, derived), 10);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    for value in [2, 3] {
        Setting::set_value(&mut outside, setting, &mut db)
            .unwrap()
            .to(value);
        assert_eq!(ask!(outside, &db, derived), value * 10);
        salsa::PersistenceExt::keep_variants(&db, &mut outside);
    }
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    let before = RUNS.load(Ordering::Relaxed);
    for value in [2, 3] {
        Setting::set_value(&mut outside, setting, &mut db)
            .unwrap()
            .to(value);
        assert_eq!(ask!(outside, &db, derived), value * 10);
    }
    assert_eq!(
        RUNS.load(Ordering::Relaxed) - before,
        0,
        "a result of one of the two flips was computed again"
    );
}

/// A table of what names hold, read one name at a time.
#[salsa::input(persist, singleton)]
struct Names {
    #[returns(ref)]
    held: Vec<(usize, usize)>,
}

#[salsa::interned(persist, revisions = usize::MAX)]
struct Name<'db> {
    n: usize,
}

static LOOKUPS: AtomicUsize = AtomicUsize::new(0);

/// The kind the names are read as.
const NAMES: u32 = 1;

/// What the table holds for a number, if it holds anything.
fn held_value(
    session: &mut salsa::Session<'_, '_, '_, Db, salsa::Reading>,
    wanted: usize,
) -> Option<usize> {
    let names = Names::get_in(session)?;
    Names::held_in(names, session)
        .iter()
        .find(|(n, _)| *n == wanted)
        .map(|(_, value)| *value)
}

/// What one name holds, 0 for a name nothing holds: a dependency on the name and not on the table.
#[salsa::tracked(returns(copy), persist)]
fn looked_up<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<usize, salsa::Stopped> {
    LOOKUPS.fetch_add(1, Ordering::Relaxed);
    let names = Names::get_in(query).unwrap();
    let wanted = *Name::n_in(query.slotted(name), query);
    let (found, durability) = {
        let arg = |query: &mut _| {
            Names::held_in(names, query)
                .iter()
                .find(|(n, _)| *n == wanted)
                .map_or(0, |(_, value)| *value)
        };
        salsa::keyed::unrecorded(query, arg)
    };
    salsa::keyed::read_of(query, NAMES, names.id(), name.id(), durability);
    Ok(found)
}

/// What the name that is 1 holds, asked from outside any query.
fn looked_up_of_one(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| {
            {
                let arg = Name::new_in(session, 1).key();
                looked_up::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

/// What a name holds now, said by the owner of the keys: a name nothing holds says so too.
fn name_holds(
    session: &mut salsa::Session<'_, '_, '_, Db, salsa::Reading>,
    _scope: salsa::Id,
    key: salsa::Id,
) -> Option<u64> {
    let wanted = {
        *Name::n_in(
            session.slotted(session.adopt_id::<Name>(key).unwrap()),
            session,
        )
    };
    Some(
        {
            let arg = |session: &mut _| held_value(session, wanted);
            salsa::keyed::unrecorded(session, arg)
        }
        .0
        .map_or(u64::MAX, |value| value as u64),
    )
}

/// The id of a name, as the database has it.
fn name_id(outside: &mut salsa::Outside<Db>, db: &Db, n: usize) -> salsa::Id {
    outside
        .session(db, |session| Name::new_in(session, n).key().id())
        .unwrap()
}

/// Write the table and say which names are not what they were, as the owner of keys does.
fn write(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    names: salsa::Detached<Names, Db>,
    held: Vec<(usize, usize)>,
) {
    let before = held_of(outside, db, names);
    Names::set_held(outside, names, db)
        .unwrap()
        .to(held.clone());
    for n in 1..=3 {
        let of = |held: &[(usize, usize)]| {
            held.iter()
                .find(|(name, _)| *name == n)
                .map(|(_, value)| *value)
        };
        if of(&before) != of(&held) {
            salsa::keyed::touch(db, name_id(outside, db, n));
        }
    }
}

/// What the table holds.
fn held_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    names: salsa::Detached<Names, Db>,
) -> Vec<(usize, usize)> {
    outside
        .session(db, |session| {
            Names::held_in(
                {
                    let made = session.attach(names).unwrap();
                    session.slotted(made)
                },
                session,
            )
            .clone()
        })
        .unwrap()
}

/// How often the name is looked up again by a second flip to `second`, after a first to `first`.
fn lookups_of_a_second_flip(
    first: Vec<(usize, usize)>,
    second: Vec<(usize, usize)>,
) -> (usize, usize) {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    salsa::PersistenceExt::describe_keys(&mut db, &mut outside, NAMES, name_holds);
    let names = make_single!(outside, &db, Names, vec![(1, 10)]);
    looked_up_of_one(&mut outside, &db);
    let mut said = 0;
    let mut lookups = 0;
    for held in [first, second] {
        salsa::Database::record_memo_layer(&mut db, &mut outside);
        write(&mut outside, &mut db, names, held);
        let before = LOOKUPS.load(Ordering::Relaxed);
        said = looked_up_of_one(&mut outside, &db);
        lookups = LOOKUPS.load(Ordering::Relaxed) - before;
        salsa::PersistenceExt::keep_variants(&db, &mut outside);
        write(&mut outside, &mut db, names, vec![(1, 10)]);
        let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    }
    (said, lookups)
}

#[test]
fn a_result_that_read_a_key_that_holds_what_it_held_is_given_back_whatever_else_changed() {
    assert_eq!(
        lookups_of_a_second_flip(vec![(1, 20), (2, 1)], vec![(1, 20), (2, 2)]),
        (20, 0)
    );
}

#[test]
fn a_result_that_read_a_key_that_holds_something_else_is_computed() {
    assert_eq!(
        lookups_of_a_second_flip(vec![(1, 20)], vec![(1, 30)]),
        (30, 1)
    );
}

#[test]
fn a_result_that_read_a_key_nothing_holds_is_given_back_while_nothing_does() {
    assert_eq!(
        lookups_of_a_second_flip(vec![(2, 1)], vec![(2, 2), (3, 3)]),
        (0, 0)
    );
}

#[test]
fn a_result_that_read_a_key_nothing_held_is_computed_once_something_does() {
    assert_eq!(
        lookups_of_a_second_flip(vec![(2, 1)], vec![(1, 40)]),
        (40, 1)
    );
}

/// The kind the numbered keys are read as.
const NUMBERS: u32 = 2;

/// The key of a number: not a slot of anything, as the key of a kind that stands for something outside the database is
/// (a hash of it, say). This one's index is far past the last slot of the table.
fn number_key(n: usize) -> salsa::Id {
    salsa::Id::from_bits(1_500_000_001 + n as u64)
}

/// What a name holds, read through the key of its number instead of the name.
#[salsa::tracked(returns(copy), persist)]
fn looked_up_by_number<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    name: salsa::Branded<'db, 'b, Name<'db>>,
) -> Result<usize, salsa::Stopped> {
    LOOKUPS.fetch_add(1, Ordering::Relaxed);
    let names = Names::get_in(query).unwrap();
    let wanted = *Name::n_in(query.slotted(name), query);
    let (found, durability) = {
        let arg = |query: &mut _| {
            Names::held_in(names, query)
                .iter()
                .find(|(n, _)| *n == wanted)
                .map_or(0, |(_, value)| *value)
        };
        salsa::keyed::unrecorded(query, arg)
    };
    salsa::keyed::read_of(query, NUMBERS, names.id(), number_key(wanted), durability);
    Ok(found)
}

/// What the number says a key holds: what the name of that number holds.
fn number_holds(
    session: &mut salsa::Session<'_, '_, '_, Db, salsa::Reading>,
    _scope: salsa::Id,
    key: salsa::Id,
) -> Option<u64> {
    let n = (key.as_bits() - 1_500_000_001) as usize;
    Some(
        {
            let arg = |session: &mut _| held_value(session, n);
            salsa::keyed::unrecorded(session, arg)
        }
        .0
        .map_or(u64::MAX, |value| value as u64),
    )
}

/// What the name that is 1 holds, read through the key of its number.
fn looked_up_by_number_of_one(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| {
            {
                let arg = Name::new_in(session, 1).key();
                looked_up_by_number::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

/// A result that read a key that is not a slot of any struct is given back by the next flip while the key holds what it held.
#[test]
fn a_result_that_read_a_key_that_is_not_a_slot_is_given_back_while_it_holds_what_it_held() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    salsa::PersistenceExt::describe_keys(&mut db, &mut outside, NUMBERS, number_holds);
    let names = make_single!(outside, &db, Names, vec![(1, 10)]);
    looked_up_by_number_of_one(&mut outside, &db);
    let mut said = 0;
    let mut lookups = 0;
    for held in [vec![(1, 20)], vec![(1, 20)]] {
        salsa::Database::record_memo_layer(&mut db, &mut outside);
        let before = held_of(&mut outside, &db, names);
        Names::set_held(&mut outside, names, &mut db)
            .unwrap()
            .to(held.clone());
        if before != held {
            salsa::keyed::touch(&db, number_key(1));
        }
        let runs = LOOKUPS.load(Ordering::Relaxed);
        said = looked_up_by_number_of_one(&mut outside, &db);
        lookups = LOOKUPS.load(Ordering::Relaxed) - runs;
        salsa::PersistenceExt::keep_variants(&db, &mut outside);
        Names::set_held(&mut outside, names, &mut db)
            .unwrap()
            .to(vec![(1, 10)]);
        salsa::keyed::touch(&db, number_key(1));
        let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    }
    assert_eq!((said, lookups), (20, 0));
}

/// A result a flip computes for what had none before, which the swap out leaves in its slot, is the flip's all the same: kept, and given back.
#[test]
fn a_result_first_computed_in_a_flip_is_given_back_to_a_later_process() {
    process::across_restart(
        "a_result_first_computed_in_a_flip_is_given_back_to_a_later_process",
        || {
            let (mut db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, derived), 20);
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(1);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            assert_eq!(
                ask!(outside, &db, derived),
                10,
                "what the ordinary state computes is its own, and replaces what is in the slot"
            );
            save(&mut outside, db)
        },
        |saved: Saved| {
            let (mut restored, mut outside) = restore(&saved);
            let hoisted0 = the!(outside, &restored, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            let before = RUNS.load(Ordering::Relaxed);
            assert_eq!(
                (
                    ask!(outside, &restored, derived),
                    RUNS.load(Ordering::Relaxed) - before
                ),
                (20, 0)
            );
        },
    );
}

#[salsa::input(persist, singleton)]
struct Steady {
    #[returns(copy)]
    value: usize,
}

/// A saved query nothing writes under: in a process that restored it, its value is the bytes it was saved as until something asks for it.
#[salsa::tracked(returns(copy), persist)]
fn steady<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(Steady::value_in(Steady::get_in(query).unwrap(), query))
}

static BOTH: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn both<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    BOTH.fetch_add(1, Ordering::Relaxed);
    Ok(*read::in_query(query)? * 10 + *steady::in_query(query)?)
}

#[test]
fn a_result_that_read_a_value_a_restored_process_has_not_decoded_is_given_back() {
    process::across_restart(
        "a_result_that_read_a_value_a_restored_process_has_not_decoded_is_given_back",
        || {
            let (mut db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            make_single!(outside, &db, Steady, 7);
            assert_eq!(
                (ask!(outside, &db, both), ask!(outside, &db, steady)),
                (17, 7)
            );
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, both), 27);
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(1);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            save(&mut outside, db)
        },
        |saved: Saved| {
            let (mut restored, mut outside) = restore(&saved);
            let hoisted0 = the!(outside, &restored, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            let before = BOTH.load(Ordering::Relaxed);
            assert_eq!(
                (
                    ask!(outside, &restored, both),
                    BOTH.load(Ordering::Relaxed) - before
                ),
                (27, 0)
            );
        },
    );
}

// Soundness: what is given back must be right even where the owner of a key says too little of what it holds, and a describer that runs a query is found out.

/// A struct that is another struct when the setting is another: its identity is what the setting says.
#[salsa::tracked(persist)]
struct Held<'db> {
    identity: usize,
}

#[salsa::tracked(persist)]
struct Holder<'db> {
    #[tracked]
    #[returns(copy)]
    held: salsa::Detached<Held<'static>, Db>,
}

#[salsa::tracked(returns(copy), persist)]
fn holder<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Holder<'static>, Db>, salsa::Stopped> {
    let made = {
        let arg = setting_value(query);
        Held::new_in(query, arg)
    }
    .slotted()
    .key();
    let held = query.detach(made);
    Ok({
        let made = Holder::new_in(query, held).slotted().key();
        query.detach(made)
    })
}

static HELD_RUNS: AtomicUsize = AtomicUsize::new(0);

/// The kind of the key of what the holder holds.
const HELD: u32 = 2;

/// The struct the holder holds, read as a module's cell is read: the handle unrecorded, and a key beside it.
#[salsa::tracked(returns(copy), persist)]
fn the_held<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Held<'static>, Db>, salsa::Stopped> {
    HELD_RUNS.fetch_add(1, Ordering::Relaxed);
    let holder = *holder::in_query(query)?;
    let made = query.attach::<Holder<'static>>(holder).unwrap();
    let slot = query.slotted(made);
    let (held, durability) = {
        let arg = |query: &mut _| Holder::held_in(slot, query);
        salsa::keyed::unrecorded(query, arg)
    };
    salsa::keyed::read_of(query, HELD, holder.id(), holder.id(), durability);
    Ok(held)
}

/// A describer that says too little: that there is a struct, and not which.
fn something_is_held(
    _db: &mut salsa::Session<'_, '_, '_, Db, salsa::Reading>,
    _scope: salsa::Id,
    _key: salsa::Id,
) -> Option<u64> {
    Some(1)
}

/// Write the setting, as the owner of the key does: the key changes when what is held does.
fn write_what_is_held(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    setting: salsa::Detached<Setting, Db>,
    value: usize,
) {
    Setting::set_value(outside, setting, db).unwrap().to(value);
    let key = ask!(outside, db, holder).id();
    salsa::keyed::touch(db, key);
}

#[salsa::tracked(returns(copy))]
fn identity_of_the_held<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    let held = *the_held::in_query(query)?;
    Ok(*Held::identity_in(
        {
            let made = query.attach::<Held<'static>>(held).unwrap();
            query.slotted(made)
        },
        query,
    ))
}

#[test]
fn a_kept_result_that_is_a_handle_to_a_struct_since_replaced_is_not_given_back() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    salsa::PersistenceExt::describe_keys(&mut db, &mut outside, HELD, something_is_held);
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(ask!(outside, &db, identity_of_the_held), 1);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    write_what_is_held(&mut outside, &mut db, setting, 2);
    assert_eq!(ask!(outside, &db, identity_of_the_held), 2);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    write_what_is_held(&mut outside, &mut db, setting, 1);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    // Revisions in which the maker does not make the struct of the flip: a result is kept that is a handle to it, which the describer alone would give back, and the
    // handle is not of a struct that is there.
    let gone = salsa::dead_reads();
    for value in [3, 4, 1] {
        write_what_is_held(&mut outside, &mut db, setting, value);
        let runs = HELD_RUNS.load(Ordering::Relaxed);
        assert_eq!(
            ask!(outside, &db, identity_of_the_held),
            value,
            "the handle of a struct that is not there any more was given back"
        );
        assert!(
            HELD_RUNS.load(Ordering::Relaxed) > runs,
            "not vacuous: the query ran, and what was kept for another struct was refused"
        );
    }
    // And made again, it is the struct it was, which a flip's was kept to be.
    write_what_is_held(&mut outside, &mut db, setting, 2);
    assert_eq!(ask!(outside, &db, identity_of_the_held), 2);
    assert_eq!(salsa::dead_reads(), gone, "a struct that is gone was read");
}

// A value is what it equals, and not the order a map happens to give its entries in.

#[salsa::input(persist, singleton)]
struct Size {
    #[returns(copy)]
    value: usize,
}

/// A map whose entries come out in an order of its own each time it is made, as a `HashMap`'s do.
#[salsa::tracked(returns(ref), persist)]
fn squares<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<std::collections::HashMap<usize, usize>, salsa::Stopped> {
    let size = Size::value_in(Size::get_in(query).unwrap(), query);
    Ok((0..size).map(|n| (n, n * n)).collect())
}

/// How many squares there are.
fn squares_len(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| squares::in_session(session).unwrap().len())
        .unwrap()
}

static TOTALS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn total<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    TOTALS.fetch_add(1, Ordering::Relaxed);
    Ok(setting_value(query) * squares::in_query(query)?.values().sum::<usize>())
}

#[test]
fn a_result_is_given_back_when_what_it_read_was_made_again_equal_in_another_order() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let size = make_single!(outside, &db, Size, 64);
    let sum: usize = (0..64).map(|n| n * n).sum();
    assert_eq!(ask!(outside, &db, total), sum);
    let flip = |outside: &mut salsa::Outside<Db>, db: &mut Db| {
        salsa::Database::record_memo_layer(db, outside);
        Setting::set_value(outside, setting, db).unwrap().to(2);
        assert_eq!(ask!(outside, db, total), 2 * sum);
        salsa::PersistenceExt::keep_variants(db, outside);
        Setting::set_value(outside, setting, db).unwrap().to(1);
        let _layer = salsa::Database::end_memo_layer(db, outside);
    };
    flip(&mut outside, &mut db);
    // The map is made again, equal to what it was and in an order of its own.
    Size::set_value(&mut outside, size, &mut db).unwrap().to(65);
    assert_eq!(squares_len(&mut outside, &db), 65);
    Size::set_value(&mut outside, size, &mut db).unwrap().to(64);
    assert_eq!(squares_len(&mut outside, &db), 64);
    let before = TOTALS.load(Ordering::Relaxed);
    flip(&mut outside, &mut db);
    assert_eq!(
        TOTALS.load(Ordering::Relaxed) - before,
        0,
        "the result ran again, and what it read is what it was"
    );
}

// Whether a result is given back does not depend on whether something else asked first for what it read.

static INNER_RUNS: AtomicUsize = AtomicUsize::new(0);
static OUTER_RUNS: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn only_in_the_flip<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    INNER_RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(setting_value(query) * 10)
}

#[salsa::tracked(returns(copy), persist)]
fn asks_in_the_flip<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    OUTER_RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(if setting_value(query) == 2 {
        *only_in_the_flip::in_query(query)?
    } else {
        0
    })
}

#[test]
fn a_result_is_given_back_whose_dependency_nothing_has_asked_for_yet() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(ask!(outside, &db, asks_in_the_flip), 0);
    let runs = || {
        (
            OUTER_RUNS.load(Ordering::Relaxed),
            INNER_RUNS.load(Ordering::Relaxed),
        )
    };
    // What runs while the flip is on: the outer query and the inner one.
    let flip = |outside: &mut salsa::Outside<Db>, db: &mut Db| {
        salsa::Database::record_memo_layer(db, outside);
        Setting::set_value(outside, setting, db).unwrap().to(2);
        let before = runs();
        assert_eq!(ask!(outside, db, asks_in_the_flip), 20);
        let ran = (runs().0 - before.0, runs().1 - before.1);
        salsa::PersistenceExt::keep_variants(db, outside);
        Setting::set_value(outside, setting, db).unwrap().to(1);
        let _layer = salsa::Database::end_memo_layer(db, outside);
        assert_eq!(ask!(outside, db, asks_in_the_flip), 0);
        ran
    };
    assert_eq!(
        flip(&mut outside, &mut db),
        (1, 1),
        "not vacuous: both run the first time"
    );
    assert_eq!(
        flip(&mut outside, &mut db),
        (0, 0),
        "a result of the flip ran again, which asking for what it read first would have saved"
    );
}

// A result is kept only as the answer to the values in force when it is kept.

#[salsa::tracked(returns(copy), persist)]
fn asked_before_the_flip_writes<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(setting_value(query) * 7)
}

#[test]
fn a_result_from_before_the_write_is_not_kept_as_the_answer_to_what_was_written() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    // The layer begins, a result is first computed with the ordinary value, and only then is the flip written: nothing asks again while it is on.
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    assert_eq!(ask!(outside, &db, asked_before_the_flip_writes), 7);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    // A later flip of the same value.
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(
        ask!(outside, &db, asked_before_the_flip_writes),
        14,
        "the ordinary result was given as the flip's"
    );
}

// A kept result that is the value it replaces has not changed it, whether or not that value was decoded.

static READER_RUNS: AtomicUsize = AtomicUsize::new(0);

/// The same under every setting of the test.
#[salsa::tracked(returns(copy), persist)]
fn is_set<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    Ok(setting_value(query) > 0)
}

#[salsa::tracked(returns(copy), persist)]
fn reads_whether_set<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    READER_RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(usize::from(*is_set::in_query(query)?))
}

#[test]
fn what_read_a_value_a_kept_result_leaves_as_it_was_is_not_run_again_after_a_restore() {
    process::across_restart(
        "what_read_a_value_a_kept_result_leaves_as_it_was_is_not_run_again_after_a_restore",
        || {
            let (mut db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            assert_eq!(ask!(outside, &db, reads_whether_set), 1);
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, reads_whether_set), 1);
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(1);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            save(&mut outside, db)
        },
        |saved: Saved| {
            let (mut db, mut outside) = restore(&saved);
            let hoisted0 = the!(outside, &db, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            let before = READER_RUNS.load(Ordering::Relaxed);
            assert_eq!(ask!(outside, &db, reads_whether_set), 1);
            assert_eq!(
                READER_RUNS.load(Ordering::Relaxed) - before,
                0,
                "the reader ran again, and what it read is what it was"
            );
        },
    );
}

// What is kept is saved as the rest is: left encoded until it is asked for, and written again as it was when it is what it was.

#[test]
fn a_restore_decodes_no_kept_result_until_one_is_asked_for() {
    process::across_restart(
        "a_restore_decodes_no_kept_result_until_one_is_asked_for",
        || {
            let (db, mut outside) = flipped_once();
            save(&mut outside, db)
        },
        |saved: Saved| {
            let before = salsa::kept_results().decoded;
            let (mut db, mut outside) = restore(&saved);
            assert_eq!(
                salsa::kept_results().decoded - before,
                0,
                "the restore decoded a kept result"
            );
            let hoisted0 = the!(outside, &db, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, derived), 20);
            assert!(
                salsa::kept_results().decoded > before,
                "not vacuous: what is asked for is decoded"
            );
        },
    );
}

#[test]
fn a_save_encodes_only_the_kept_results_that_are_not_what_the_state_had() {
    // Each save is of a process of its own, and each later process restores what the one before saved.
    process::across_restarts::<Saved>(
        "a_save_encodes_only_the_kept_results_that_are_not_what_the_state_had",
        4,
        |stage, carried| match (stage, carried) {
            (0, _) => {
                let before = salsa::kept_results().encoded;
                let saved = {
                    let (db, mut outside) = flipped_once();
                    save(&mut outside, db)
                };
                assert!(
                    salsa::kept_results().encoded > before,
                    "not vacuous: a new kept result is encoded"
                );
                saved
            }
            (1, Some(saved)) => {
                // Nothing asked: what was restored is written as it was.
                let (db, mut outside) = restore(&saved);
                let before = salsa::kept_results().encoded;
                let again = save(&mut outside, db);
                assert_eq!(
                    salsa::kept_results().encoded - before,
                    0,
                    "a result nothing asked for was encoded again"
                );
                again
            }
            (2, Some(again)) => {
                // Asked, given back and kept again by the same flip: it is what the state had.
                let (mut db, mut outside) = restore(&again);
                flip(&mut outside, &mut db, 2);
                let before = salsa::kept_results().encoded;
                let third = save(&mut outside, db);
                assert_eq!(
                    salsa::kept_results().encoded - before,
                    0,
                    "a result that was given back and kept as it was is encoded again"
                );
                third
            }
            (_, Some(third)) => {
                // And it is still there.
                let (mut db, mut outside) = restore(&third);
                let hoisted0 = the!(outside, &db, Setting);
                Setting::set_value(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(2);
                let runs = RUNS.load(Ordering::Relaxed);
                assert_eq!(
                    (
                        ask!(outside, &db, derived),
                        RUNS.load(Ordering::Relaxed) - runs
                    ),
                    (20, 0)
                );
                third
            }
            (_, None) => unreachable!("a later stage is given what the one before saved"),
        },
    );
}

// When each kept result was last of use, said so that a run that changes nothing writes nothing.

#[test]
fn a_kept_result_is_marked_idle_once_and_unmarked_when_it_is_of_use() {
    // Saved with what was just computed; restored and marked, then saved; restored with the marks, and given something back.
    process::across_restarts::<(Saved, usize)>(
        "a_kept_result_is_marked_idle_once_and_unmarked_when_it_is_of_use",
        3,
        |stage, carried| match (stage, carried) {
            (0, _) => {
                let (db, mut outside) = flipped_once();
                assert_eq!(
                    salsa::PersistenceExt::age_kept_results(&db),
                    0,
                    "what was just computed is in use"
                );
                let kept = salsa::PersistenceExt::kept_idle_since(&db).len();
                assert!(kept > 0, "not vacuous: results are kept");
                (save(&mut outside, db), kept)
            }
            (1, Some((saved, kept))) => {
                // A pass that asks for none of them marks each, once.
                let (db, mut outside) = restore(&saved);
                let counts = salsa::kept_results();
                assert_eq!(salsa::PersistenceExt::age_kept_results(&db), kept as u64);
                assert_eq!(
                    salsa::PersistenceExt::age_kept_results(&db),
                    0,
                    "a result already marked is marked again"
                );
                assert!(
                    salsa::PersistenceExt::kept_idle_since(&db)
                        .iter()
                        .all(Option::is_some)
                );
                let marked = save(&mut outside, db);
                let after = salsa::kept_results();
                assert_eq!(
                    (after.decoded, after.encoded),
                    (counts.decoded, counts.encoded),
                    "marking decoded or encoded a result"
                );
                (marked, kept)
            }
            (_, Some((marked, kept))) => {
                // The marks are saved, and one that is given back is in use again.
                let (mut db, mut outside) = restore(&marked);
                assert!(
                    salsa::PersistenceExt::kept_idle_since(&db)
                        .iter()
                        .all(Option::is_some),
                    "the marks are saved"
                );
                flip(&mut outside, &mut db, 2);
                let _ = salsa::PersistenceExt::age_kept_results(&db);
                assert!(
                    salsa::PersistenceExt::kept_idle_since(&db)
                        .iter()
                        .any(Option::is_none),
                    "what was given back is in use again"
                );
                (marked, kept)
            }
            (_, None) => unreachable!("a later stage is given what the one before saved"),
        },
    );
}

/// What a kept result read is compared by asking the query it read, which nothing in the process may have asked yet.
#[test]
fn a_kept_result_is_compared_with_a_query_nothing_has_set_up() {
    process::across_restart(
        "a_kept_result_is_compared_with_a_query_nothing_has_set_up",
        || {
            let (mut db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            assert_eq!(ask!(outside, &db, asks_in_the_flip), 0);
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, asks_in_the_flip), 20);
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            Setting::set_value(&mut outside, setting, &mut db)
                .unwrap()
                .to(1);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            save(&mut outside, db)
        },
        |saved: Saved| {
            // Restored as `restore` does, and no view set up for what nothing calls.
            let (mut db, mut outside) = Db::open();
            let header: salsa::SegmentHeader =
                rmp_serde::from_slice(&saved.header).expect("a header");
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
            let hoisted0 = the!(outside, &db, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(2);
            assert_eq!(ask!(outside, &db, asks_in_the_flip), 20);
        },
    );
}

/// What a save has to walk is what is not current: found once, and only that handed out to be walked.
#[test]
fn only_the_memos_that_are_not_current_are_walked_before_a_save() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let size = make_single!(outside, &db, Size, 4);
    assert_eq!(
        (ask!(outside, &db, derived), squares_len(&mut outside, &db)),
        (10, 4)
    );
    assert_eq!(
        salsa::PersistenceExt::unverified_persisted_memos(&db).len(),
        0,
        "what was just computed is current"
    );
    // A write leaves each memo to be shown current again, and walking them shows what did not read it.
    Size::set_value(&mut outside, size, &mut db).unwrap().to(5);
    let stale = salsa::PersistenceExt::unverified_persisted_memos(&db);
    assert!(
        stale.len() > 1,
        "not vacuous: each persisted memo is from the revision before: {stale:?}"
    );
    salsa::PersistenceExt::verify_memos_without_running(&db, &mut outside, &stale);
    let left = salsa::PersistenceExt::unverified_persisted_memos(&db);
    assert_eq!(
        left.len(),
        1,
        "the one that read what was written stays, since nothing runs: {left:?}"
    );
    assert_eq!(
        (
            setting_now(&mut outside, &db, setting),
            ask!(outside, &db, derived)
        ),
        (1, 10)
    );
}

/// The keys of the entries of a saved ingredient.
fn keys_of(bytes: &[u8]) -> Vec<String> {
    struct Keys<'a>(&'a mut Vec<String>);
    impl<'de> serde::de::Visitor<'de> for Keys<'_> {
        type Value = ();
        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a map")
        }
        fn visit_map<M: serde::de::MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            let mut found = Vec::new();
            // To where the bytes end: a chunk that is taken stands as one entry, and the map's header counts those it stands for, which the tool that writes the
            // state accounts for and a plain decoding does not.
            while let Ok(Some(key)) = map.next_key::<String>() {
                if map.next_value::<serde::de::IgnoredAny>().is_err() {
                    break;
                }
                found.push(key);
            }
            *self.0 = found;
            Ok(())
        }
    }
    let mut found = Vec::new();
    // The decoding ends in an error where the header counts more than the bytes hold, with the keys it read kept.
    let _ = serde::Deserializer::deserialize_map(
        &mut rmp_serde::Deserializer::new(bytes),
        Keys(&mut found),
    );
    found
}

/// As the tool says it cut an ingredient: one chunk of all its entries.
fn one_chunk(keys: &[String]) -> Vec<salsa::PlannedChunk> {
    vec![salsa::PlannedChunk {
        first_key: keys[0].clone(),
        entries: keys.len() as u64,
        keys: salsa::key_digest(keys.iter().map(String::as_str)),
    }]
}

/// The table of dependency sets an ingredient is saved with is part of what the last state wrote, and is taken from it when no set is new, as its memos are.
#[test]
fn the_table_of_sets_is_taken_from_the_last_state_when_no_set_is_new() {
    process::across_restart(
        "the_table_of_sets_is_taken_from_the_last_state_when_no_set_is_new",
        || {
            let (db, mut outside) = Db::open();
            make_single!(outside, &db, Setting, 1);
            assert_eq!(ask!(outside, &db, derived), 10);
            save(&mut outside, db)
        },
        |first: Saved| {
            // As the tool says it cut them: each ingredient that has a table, as one chunk of all its entries.
            let planned: Vec<(u32, Vec<salsa::PlannedChunk>)> = first
                .segments
                .iter()
                .map(|(index, bytes)| (*index, keys_of(bytes)))
                .filter(|(_, keys)| keys.first().is_some_and(|key| key == "universe"))
                .map(|(index, keys)| {
                    (
                        index,
                        vec![salsa::PlannedChunk {
                            first_key: keys[0].clone(),
                            entries: keys.len() as u64,
                            keys: salsa::key_digest(keys.iter().map(String::as_str)),
                        }],
                    )
                })
                .collect();
            assert!(
                !planned.is_empty(),
                "not vacuous: an ingredient is saved with a table"
            );
            let (mut db, mut outside) = restore(&first);
            salsa::PersistenceExt::set_chunk_plan(&mut db, &mut outside, planned.clone());
            let again = save(&mut outside, db);
            for (index, _) in &planned {
                let written = again
                    .segments
                    .iter()
                    .find(|(found, _)| found == index)
                    .map(|(_, bytes)| keys_of(bytes))
                    .unwrap_or_default();
                assert_eq!(
                    written,
                    [format!("{}0", salsa::REUSED_PREFIX)],
                    "the table was written again, and not taken"
                );
            }
        },
    );
}

// Interned values are taken from the last state a chunk at a time, as memos are: the ones nothing changed, and no others.

#[salsa::interned(persist)]
struct Word<'db> {
    number: usize,
}

#[salsa::input(persist, singleton)]
struct Count {
    #[returns(copy)]
    value: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn names<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    // How many of the numbers their words give back.
    let count = Count::value_in(Count::get_in(query).unwrap(), query);
    Ok((0..count)
        .filter(|&number| *Word::number_in(Word::new_in(query, number), query) == number)
        .count())
}

#[salsa::tracked(returns(copy), persist)]
fn the_first_name<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(setting_value(query) + *Word::number_in(Word::new_in(query, 0), query))
}

/// The segments of `saved` that hold the interned names, with the chunks a tool would plan for each.
fn names_of(saved: &Saved) -> Vec<(u32, Vec<String>)> {
    saved
        .segments
        .iter()
        .map(|(index, bytes)| (*index, keys_of(bytes)))
        .filter(|(_, keys)| keys.len() == 3 && keys.iter().all(|key| key.parse::<u64>().is_ok()))
        .collect()
}

#[test]
fn interned_values_that_nothing_changed_are_taken_from_the_last_state() {
    process::across_restart(
        "interned_values_that_nothing_changed_are_taken_from_the_last_state",
        || {
            let (db, mut outside) = Db::open();
            make_single!(outside, &db, Setting, 1);
            let count = make_single!(outside, &db, Count, 3);
            assert_eq!(ask!(outside, &db, names), 3);
            let _ = count;
            save(&mut outside, db)
        },
        |first: Saved| {
            let found = names_of(&first);
            assert_eq!(
                found.len(),
                1,
                "not vacuous: one ingredient holds the three names"
            );
            let (index, keys) = &found[0];
            let (mut db, mut outside) = restore(&first);
            salsa::PersistenceExt::set_chunk_plan(
                &mut db,
                &mut outside,
                vec![(*index, one_chunk(keys))],
            );
            let hoisted0 = the!(outside, &db, Count);
            Count::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(4);
            assert_eq!(ask!(outside, &db, names), 4);
            let again = save(&mut outside, db);
            let written = again
                .segments
                .iter()
                .find(|(found, _)| found == index)
                .map(|(_, bytes)| keys_of(bytes))
                .unwrap_or_default();
            assert_eq!(
                written.first().cloned(),
                Some(format!("{}0", salsa::REUSED_PREFIX)),
                "the three that did not change are written again: {written:?}"
            );
            assert_eq!(written.len(), 2, "the chunk and the new name: {written:?}");
        },
    );
}

#[test]
fn an_interned_value_whose_durability_rose_is_written_again() {
    process::across_restart(
        "an_interned_value_whose_durability_rose_is_written_again",
        || {
            let (db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            let count = make_single!(outside, &db, Count, 3);
            assert_eq!(ask!(outside, &db, names), 3);
            let _ = (setting, count);
            save(&mut outside, db)
        },
        |first: Saved| {
            let (index, keys) = names_of(&first).remove(0);
            let (mut db, mut outside) = restore(&first);
            salsa::PersistenceExt::set_chunk_plan(
                &mut db,
                &mut outside,
                vec![(index, one_chunk(&keys))],
            );
            // Interned again by a query that reads only what changes seldom: the value lasts as long as that.
            let hoisted0 = the!(outside, &db, Setting);
            Setting::set_value(&mut outside, hoisted0, &mut db)
                .unwrap()
                .with_durability(salsa::Durability::HIGH)
                .to(2);
            assert_eq!(ask!(outside, &db, the_first_name), 2);
            let again = save(&mut outside, db);
            let written = again
                .segments
                .iter()
                .find(|(found, _)| *found == index)
                .map(|(_, bytes)| keys_of(bytes))
                .unwrap_or_default();
            assert!(
                !written
                    .iter()
                    .any(|key| key.starts_with(salsa::REUSED_PREFIX)),
                "a chunk with a changed value is taken as it was: {written:?}"
            );
        },
    );
}

// What only a flip makes is the same struct when a later process flips the same way again.

#[salsa::tracked(persist)]
struct Made<'db> {
    #[tracked]
    #[returns(copy)]
    holds: usize,
}

/// A struct always, and another only under the flip's setting, as a crate's map makes a cell for each module and one more under a context that declares one. Each is told
/// apart by what it is made for, as a module cell is.
#[salsa::tracked(persist, returns(clone))]
fn made<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<Vec<salsa::Detached<Made<'static>, Db>>, salsa::Stopped> {
    let mut made = vec![{
        let made = Made::new_in(query, 10).slotted().key();
        query.detach(made)
    }];
    if setting_value(query) == 2 {
        made.push({
            let made = Made::new_in(query, 20).slotted().key();
            query.detach(made)
        });
    }
    Ok(made)
}

static READS_OF_THE_MADE: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn reads_the_made<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    READS_OF_THE_MADE.fetch_add(1, Ordering::Relaxed);
    Ok(made::in_query(query)?
        .iter()
        .map(|made| {
            Made::holds_in(
                {
                    let made = query.attach::<Made<'static>>(*made).unwrap();
                    query.slotted(made)
                },
                query,
            )
        })
        .sum())
}

#[test]
fn what_read_a_struct_only_a_flip_makes_is_given_back_to_a_later_process() {
    process::across_restart(
        "what_read_a_struct_only_a_flip_makes_is_given_back_to_a_later_process",
        || {
            let (mut db, mut outside) = Db::open();
            let setting = make_single!(outside, &db, Setting, 1);
            let flip = |outside: &mut salsa::Outside<Db>,
                        db: &mut Db,
                        setting: salsa::Detached<Setting, Db>|
             -> (usize, usize) {
                salsa::Database::record_memo_layer(db, outside);
                Setting::set_value(outside, setting, db).unwrap().to(2);
                let before = READS_OF_THE_MADE.load(Ordering::Relaxed);
                let said = ask!(outside, db, reads_the_made);
                let ran = READS_OF_THE_MADE.load(Ordering::Relaxed) - before;
                salsa::PersistenceExt::keep_variants(db, outside);
                Setting::set_value(outside, setting, db).unwrap().to(1);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                // The ordinary state is made again once the flips are done, which deletes what only they made.
                assert_eq!(ask!(outside, db, reads_the_made), 10);
                (said, ran)
            };
            assert_eq!(ask!(outside, &db, reads_the_made), 10);
            assert_eq!(
                flip(&mut outside, &mut db, setting),
                (30, 1),
                "not vacuous: the reader runs in the first flip"
            );
            save(&mut outside, db)
        },
        |saved: Saved| {
            let flip = |outside: &mut salsa::Outside<Db>,
                        db: &mut Db,
                        setting: salsa::Detached<Setting, Db>|
             -> (usize, usize) {
                salsa::Database::record_memo_layer(db, outside);
                Setting::set_value(outside, setting, db).unwrap().to(2);
                let before = READS_OF_THE_MADE.load(Ordering::Relaxed);
                let said = ask!(outside, db, reads_the_made);
                let ran = READS_OF_THE_MADE.load(Ordering::Relaxed) - before;
                salsa::PersistenceExt::keep_variants(db, outside);
                Setting::set_value(outside, setting, db).unwrap().to(1);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                // The ordinary state is made again once the flips are done, which deletes what only they made.
                assert_eq!(ask!(outside, db, reads_the_made), 10);
                (said, ran)
            };
            let (mut db, mut outside) = restore(&saved);
            let setting = the!(outside, &db, Setting);
            assert_eq!(
                flip(&mut outside, &mut db, setting),
                (30, 0),
                "the reader ran again: the struct it read was made again as another"
            );
        },
    );
}

/// A held struct its maker does not make now is not among the structs there are: what is built from every struct there is (a map of a crate from its module cells)
/// does not take it for one.
#[test]
fn a_struct_only_a_flip_makes_is_not_listed_once_the_flip_is_out() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    // As cordial lists the module cells there are.
    let listed = |db: &Db| salsa::plumbing::live_struct_ids(db, "Made").len();
    assert_eq!(ask!(outside, &db, reads_the_made), 10);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(
        (ask!(outside, &db, reads_the_made), listed(&db)),
        (30, 2),
        "not vacuous: both are there in the flip"
    );
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(1);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    assert_eq!(ask!(outside, &db, reads_the_made), 10);
    assert_eq!(
        listed(&db),
        1,
        "the flip's struct is listed though nothing makes it"
    );
}

// Capture looks at every memo a layer recorded, those of an earlier context among them, whose keys nothing has asked for since.

#[salsa::interned(persist)]
struct Asked<'db> {
    number: usize,
}

#[salsa::tracked(returns(copy), persist)]
fn of_the_asked<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    asked: salsa::Branded<'db, 'b, Asked<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(*Asked::number_in(query.slotted(asked), query))
}

#[salsa::tracked(returns(copy))]
fn asked_key<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<salsa::Detached<Asked<'static>, Db>, salsa::Stopped> {
    Ok({
        let made = {
            let arg = setting_value(query);
            Asked::new_in(query, arg)
        }
        .key();
        query.detach(made)
    })
}

#[test]
fn a_query_fingerprint_validates_an_idle_interned_key_first() {
    use salsa::plumbing::ZalsaDatabase;

    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 7);
    let key = ask!(outside, &db, asked_key);
    assert_eq!(
        outside
            .session(&db, |session| {
                let arg = session.attach::<Asked<'static>>(key).unwrap();
                of_the_asked::in_session(session, arg)
            }
            .unwrap())
            .unwrap(),
        7
    );
    let tag = outside
        .session(&db, |session| {
            session.attach::<Asked<'static>>(key).unwrap().tag()
        })
        .unwrap();
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(8);

    // A shared set can put the function before the key's own validation edge.
    // Ask for its fingerprint without interning the key in this revision.
    let query = of_the_asked::fn_ingredient_(&db, db.zalsa()).ingredient();
    let fingerprint = outside
        .session(&db, |session| {
            salsa::plumbing::Ingredient::fingerprint(query, &db, session.zalsa_local(), tag)
        })
        .unwrap();
    assert!(fingerprint.is_some());
}

/// Interns its key only under the first context's setting.
#[salsa::tracked(returns(copy), persist)]
fn asks_in_one_context<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(match setting_value(query) {
        2 => *{
            let arg = Asked::new_in(query, 7).key();
            of_the_asked::in_query(query, arg)
        }?,
        _ => 0,
    })
}

#[test]
fn capture_after_a_later_context_does_not_read_a_key_only_an_earlier_one_asked_for() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    assert_eq!(ask!(outside, &db, asks_in_one_context), 0);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(ask!(outside, &db, asks_in_one_context), 7);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    // The next context of the same layer does not ask for the key.
    Setting::set_value(&mut outside, setting, &mut db)
        .unwrap()
        .to(3);
    assert_eq!(ask!(outside, &db, asks_in_one_context), 0);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
}

#[salsa::input(persist)]
struct Of {
    #[returns(copy)]
    number: usize,
}

static OF_RUNS: AtomicUsize = AtomicUsize::new(0);

/// A query keyed on an input, as the queries of a crate are.
#[salsa::tracked(returns(copy), persist)]
fn of_the_input<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    of: salsa::Branded<'db, 'b, Of>,
) -> Result<usize, salsa::Stopped> {
    OF_RUNS.fetch_add(1, Ordering::Relaxed);
    Ok(Of::number_in(query.slotted(of), query) * setting_value(query))
}

/// What the query gives for an input.
fn of_the_input_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    of: salsa::Detached<Of, Db>,
) -> usize {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(of).unwrap();
                of_the_input::in_session(session, arg)
            }
            .unwrap()
        })
        .unwrap()
}

#[test]
fn what_a_flip_computed_of_an_input_is_kept() {
    let _serial = serial();
    let (mut db, mut outside) = Db::open();
    let setting = make_single!(outside, &db, Setting, 1);
    let of = make!(outside, &db, Of, 5);
    assert_eq!(of_the_input_of(&mut outside, &db, of), 5);
    let flip = |outside: &mut salsa::Outside<Db>, db: &mut Db| -> usize {
        salsa::Database::record_memo_layer(db, outside);
        Setting::set_value(outside, setting, db).unwrap().to(2);
        let before = OF_RUNS.load(Ordering::Relaxed);
        assert_eq!(of_the_input_of(outside, db, of), 10);
        let ran = OF_RUNS.load(Ordering::Relaxed) - before;
        salsa::PersistenceExt::keep_variants(db, outside);
        Setting::set_value(outside, setting, db).unwrap().to(1);
        let _layer = salsa::Database::end_memo_layer(db, outside);
        assert_eq!(of_the_input_of(outside, db, of), 5);
        ran
    };
    assert_eq!(flip(&mut outside, &mut db), 1);
    assert_eq!(
        flip(&mut outside, &mut db),
        0,
        "the flip's result of an input was not kept"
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
