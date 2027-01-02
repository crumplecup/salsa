#![cfg(feature = "persistence")]

//! Select cached exact-key values without running queries or decoding saved payloads.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::{Database, Setter, Storage};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Unused<'static>>
    + salsa::Has<saved>
    + salsa::Has<transient>
    + salsa::Has<composite>
{
}

impl Needs for Db {}

static EXECUTIONS: AtomicUsize = AtomicUsize::new(0);

#[salsa::input(persist)]
struct Source {
    #[returns(copy)]
    value: u32,
}

#[salsa::interned(persist)]
struct Unused<'db> {
    value: u32,
}

/// Says that the cancellation flag was set.
struct Cancelled(std::sync::mpsc::Sender<()>);

impl<Db> salsa::EventSink<Db> for Cancelled {
    fn event(&self, _zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: salsa::Database,
    {
        if matches!(event.kind, salsa::EventKind::DidSetCancellationFlag) {
            self.0.send(()).unwrap();
        }
    }
}

/// The sink of the databases that do not say what they see.
#[derive(Default)]
struct Quiet(Option<Cancelled>);

impl<Db> salsa::EventSink<Db> for Quiet {
    fn event(&self, zalsa: &salsa::plumbing::Zalsa<Db>, event: salsa::Event)
    where
        Db: salsa::Database,
    {
        if let Some(cancelled) = &self.0 {
            salsa::EventSink::<Db>::event(cancelled, zalsa, event);
        }
    }
}

#[salsa::db(jars(Source, Unused<'static>, saved, transient, composite), events(Quiet))]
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

#[salsa::tracked(persist, returns(ref))]
fn saved<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<Vec<u32>, salsa::Stopped> {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(vec![Source::value_in(query.slotted(source), query); 16])
}

#[salsa::tracked(returns(copy))]
fn transient<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<u32, salsa::Stopped> {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(Source::value_in(query.slotted(source), query))
}

#[salsa::tracked(returns(copy))]
fn composite<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
    offset: u32,
) -> Result<u32, salsa::Stopped> {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(Source::value_in(query.slotted(source), query) + offset)
}

/// A new struct, as the database holds it.
macro_rules! make {
    ($outside:ident, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// What `saved` gives for the source.
fn saved_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    source: salsa::Detached<Source, Db>,
) -> Vec<u32> {
    outside
        .session(db, |session| {
            saved::in_session(session, session.attach(source).unwrap())
                .unwrap()
                .clone()
        })
        .unwrap()
}

/// What `transient` gives for the source.
fn transient_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    source: salsa::Detached<Source, Db>,
) -> u32 {
    outside
        .session(db, |session| {
            transient::in_session(session, session.attach(source).unwrap()).unwrap()
        })
        .unwrap()
}

/// What `composite` gives for the source and the offset.
fn composite_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    source: salsa::Detached<Source, Db>,
    offset: u32,
) -> u32 {
    outside
        .session(db, |session| {
            composite::in_session(session, session.attach(source).unwrap(), offset).unwrap()
        })
        .unwrap()
}

#[test]
fn cached_keys_skip_missing_dropped_stale_and_composite_memos() {
    let (mut db, mut outside) = Db::open();
    let selected = make!(outside, &db, Source, 1);
    let other = make!(outside, &db, Source, 2);
    let missing = make!(outside, &db, Source, 3);
    let unused = make!(outside, &db, Unused, 4).id();
    let inputs = [
        selected.id(),
        other.id(),
        selected.id(),
        missing.id(),
        unused,
    ];
    saved_of(&mut outside, &db, selected);
    transient_of(&mut outside, &db, other);
    composite_of(&mut outside, &db, missing, 5);
    let before = EXECUTIONS.load(Ordering::SeqCst);
    assert_eq!(
        db.cached_query_keys(&mut outside, &inputs, &["saved"]),
        [selected.id()]
    );
    assert_eq!(
        db.cached_query_keys(&mut outside, &inputs, &["transient"]),
        [other.id()]
    );
    assert_eq!(
        db.cached_query_keys(&mut outside, &inputs, &[]),
        [selected.id(), other.id()]
    );
    assert!(db.cached_query_keys(&mut outside, &[], &[]).is_empty());
    assert!(
        db.cached_query_keys(&mut outside, &inputs, &["absent"])
            .is_empty()
    );
    assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);

    db.drop_regenerable_values(&mut outside);
    assert_eq!(
        db.cached_query_keys(&mut outside, &inputs, &[]),
        [selected.id()]
    );
    Source::set_value(&mut outside, selected, &mut db)
        .unwrap()
        .to(8);
    assert!(
        db.cached_query_keys(&mut outside, &inputs, &[]).is_empty(),
        "stale values are not validated"
    );
    assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);
    assert_eq!(saved_of(&mut outside, &db, selected), [8; 16]);
    assert_eq!(
        db.cached_query_keys(&mut outside, &inputs, &[]),
        [selected.id()]
    );
    transient_of(&mut outside, &db, other);
    assert_eq!(
        db.cached_query_keys(&mut outside, &inputs, &[]),
        [selected.id(), other.id()]
    );
}

#[test]
fn cached_keys_include_encoded_values_without_decoding_them() {
    const TEST: &str = "cached_keys_include_encoded_values_without_decoding_them";
    process::across_restart(
        TEST,
        || {
            let (mut db, mut outside) = Db::open();
            let source = make!(outside, &db, Source, 7);
            saved_of(&mut outside, &db, source);
            transient_of(&mut outside, &db, source);
            let encoded =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            (source.id().as_bits(), encoded)
        },
        |(bits, encoded)| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::new(encoded.as_slice()),
            )
            .unwrap();
            // A handle is not carried to another process: its number is, and the storage that was restored names the same slot by it.
            let source = outside
                .session(&restored, |session| {
                    let key = session
                        .adopt_id::<Source>(salsa::Id::from_bits(bits))
                        .unwrap();
                    session.detach(key)
                })
                .unwrap();
            let before = EXECUTIONS.load(Ordering::SeqCst);
            assert_eq!(
                restored.cached_query_keys(&mut outside, &[source.id()], &["saved"]),
                [source.id()]
            );
            assert!(
                restored
                    .cached_query_keys(&mut outside, &[source.id()], &["transient"])
                    .is_empty()
            );
            let mut held = 0;
            restored.values_in_memory(&mut outside, false, true, &["saved"], &mut |_, count| {
                held += count
            });
            assert_eq!(
                held, 0,
                "metadata inspection leaves the saved value encoded"
            );
            assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);
            assert_eq!(saved_of(&mut outside, &restored, source), [7; 16]);
            assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);
        },
    );
}

#[test]
fn repeated_storage_inspection_preserves_current_cached_values() {
    let (mut db, mut outside) = Db::open();
    let source = make!(outside, &db, Source, 7);
    saved_of(&mut outside, &db, source);
    transient_of(&mut outside, &db, source);
    let inputs = [source.id()];
    let revision = salsa::plumbing::current_revision(&db);
    let executions = EXECUTIONS.load(Ordering::SeqCst);

    // More inspections than the cancellation counter can hold must not age
    // untouched memos out of current-value selection.
    for _ in 0..512 {
        assert_eq!(db.tracked_output_keys(&mut outside, &inputs), inputs);
        assert_eq!(
            db.cached_query_keys(&mut outside, &inputs, &["saved", "transient"]),
            inputs
        );
        let mut all = 0;
        db.values_in_memory(
            &mut outside,
            false,
            true,
            &["saved", "transient"],
            &mut |_, count| {
                all += count;
            },
        );
        let mut selected = 0;
        db.values_in_memory_for_inputs(
            &mut outside,
            &inputs,
            false,
            true,
            &["saved", "transient"],
            &mut |_, count| selected += count,
        );
        assert_eq!(all, 2);
        assert_eq!(selected, 2);
        assert_eq!(salsa::plumbing::current_revision(&db), revision);
    }
    assert_eq!(EXECUTIONS.load(Ordering::SeqCst), executions);
    Source::set_value(&mut outside, source, &mut db)
        .unwrap()
        .to(9);
    assert!(db.cached_query_keys(&mut outside, &inputs, &[]).is_empty());
    assert_eq!(saved_of(&mut outside, &db, source), [9; 16]);
    assert_eq!(transient_of(&mut outside, &db, source), 9);
}

#[test]
fn storage_inspection_cancels_another_handle_before_reading_memos() {
    let (cancelled, wait_for_cancellation) = std::sync::mpsc::channel();
    let (storage, mut outside) = Storage::open_with(Quiet(Some(Cancelled(cancelled))));
    let mut db = Db { storage };
    let source = make!(outside, &db, Source, 7);
    saved_of(&mut outside, &db, source);
    let other = db.clone();
    let worker = std::thread::spawn(move || {
        wait_for_cancellation
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        drop(other);
    });
    assert_eq!(
        db.cached_query_keys(&mut outside, &[source.id()], &["saved"]),
        [source.id()]
    );
    worker.join().unwrap();
    assert_eq!(saved_of(&mut outside, &db, source), [7; 16]);
}
