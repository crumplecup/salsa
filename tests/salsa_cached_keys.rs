#![cfg(feature = "persistence")]

//! Select cached exact-key values without running queries or decoding saved payloads.

#[path = "common/process.rs"]
mod process;

use std::sync::atomic::{AtomicUsize, Ordering};

use salsa::plumbing::AsId;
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
#[derive(Clone, Default)]
struct Db {
    storage: Storage<Self>,
}

impl Database for Db {}

#[salsa::tracked(persist, returns(ref))]
fn saved<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<Vec<u32>, salsa::Stopped> {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(vec![Source::value_in(query.slotted(source), query); 16])
}

#[salsa::tracked(returns(copy))]
fn transient<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
) -> Result<u32, salsa::Stopped> {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(Source::value_in(query.slotted(source), query))
}

#[salsa::tracked(returns(copy))]
fn composite<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    source: salsa::Branded<'db, 'b, Source>,
    offset: u32,
) -> Result<u32, salsa::Stopped> {
    EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(Source::value_in(query.slotted(source), query) + offset)
}

/// A new struct, as the database holds it.
macro_rules! make {
    ($db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        salsa::with_session(db, |session| {
            session.detach($input::new_in(session $(, $arg)*).key()).to_db(db)
        })
        .unwrap()
    }};
}

/// What `saved` gives for the source.
fn saved_of(db: &Db, source: Source) -> Vec<u32> {
    salsa::with_session(db, |session| {
        saved::in_session(session, session.adopt(source).unwrap())
            .unwrap()
            .clone()
    })
    .unwrap()
}

/// What `transient` gives for the source.
fn transient_of(db: &Db, source: Source) -> u32 {
    salsa::with_session(db, |session| {
        transient::in_session(session, session.adopt(source).unwrap()).unwrap()
    })
    .unwrap()
}

/// What `composite` gives for the source and the offset.
fn composite_of(db: &Db, source: Source, offset: u32) -> u32 {
    salsa::with_session(db, |session| {
        composite::in_session(session, session.adopt(source).unwrap(), offset).unwrap()
    })
    .unwrap()
}

#[test]
fn cached_keys_skip_missing_dropped_stale_and_composite_memos() {
    let mut db = Db::default();
    let selected = make!(&db, Source, 1);
    let other = make!(&db, Source, 2);
    let missing = make!(&db, Source, 3);
    let unused = make!(&db, Unused, 4).as_id();
    let inputs = [
        selected.as_id(),
        other.as_id(),
        selected.as_id(),
        missing.as_id(),
        unused,
    ];
    saved_of(&db, selected);
    transient_of(&db, other);
    composite_of(&db, missing, 5);
    let before = EXECUTIONS.load(Ordering::SeqCst);
    assert_eq!(
        db.cached_query_keys(&inputs, &["saved"]),
        [selected.as_id()]
    );
    assert_eq!(
        db.cached_query_keys(&inputs, &["transient"]),
        [other.as_id()]
    );
    assert_eq!(
        db.cached_query_keys(&inputs, &[]),
        [selected.as_id(), other.as_id()]
    );
    assert!(db.cached_query_keys(&[], &[]).is_empty());
    assert!(db.cached_query_keys(&inputs, &["absent"]).is_empty());
    assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);

    db.drop_regenerable_values();
    assert_eq!(db.cached_query_keys(&inputs, &[]), [selected.as_id()]);
    Source::set_value(selected, &mut db).to(8);
    assert!(
        db.cached_query_keys(&inputs, &[]).is_empty(),
        "stale values are not validated"
    );
    assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);
    assert_eq!(saved_of(&db, selected), [8; 16]);
    assert_eq!(db.cached_query_keys(&inputs, &[]), [selected.as_id()]);
    transient_of(&db, other);
    assert_eq!(
        db.cached_query_keys(&inputs, &[]),
        [selected.as_id(), other.as_id()]
    );
}

#[test]
fn cached_keys_include_encoded_values_without_decoding_them() {
    const TEST: &str = "cached_keys_include_encoded_values_without_decoding_them";
    process::across_restart(
        TEST,
        || {
            let mut db = Db::default();
            let source = make!(&db, Source, 7);
            saved_of(&db, source);
            transient_of(&db, source);
            let encoded = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
            (source.as_id().as_bits(), encoded)
        },
        |(bits, encoded)| {
            let mut restored = Db::default();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut rmp_serde::Deserializer::new(encoded.as_slice()),
            )
            .unwrap();
            // A handle is not carried to another process: its number is, and the storage that was restored names the same slot by it.
            let source = salsa::with_session(&restored, |session| {
                let key = session
                    .adopt_id::<Source>(salsa::Id::from_bits(bits))
                    .unwrap();
                session.detach(key).to_db(&restored)
            })
            .unwrap();
            let before = EXECUTIONS.load(Ordering::SeqCst);
            assert_eq!(
                restored.cached_query_keys(&[source.as_id()], &["saved"]),
                [source.as_id()]
            );
            assert!(
                restored
                    .cached_query_keys(&[source.as_id()], &["transient"])
                    .is_empty()
            );
            let mut held = 0;
            restored.values_in_memory(false, true, &["saved"], &mut |_, count| held += count);
            assert_eq!(
                held, 0,
                "metadata inspection leaves the saved value encoded"
            );
            assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);
            assert_eq!(saved_of(&restored, source), [7; 16]);
            assert_eq!(EXECUTIONS.load(Ordering::SeqCst), before);
        },
    );
}

#[test]
fn repeated_storage_inspection_preserves_current_cached_values() {
    let mut db = Db::default();
    let source = make!(&db, Source, 7);
    saved_of(&db, source);
    transient_of(&db, source);
    let inputs = [source.as_id()];
    let revision = salsa::plumbing::current_revision(&db);
    let executions = EXECUTIONS.load(Ordering::SeqCst);

    // More inspections than the cancellation counter can hold must not age
    // untouched memos out of current-value selection.
    for _ in 0..512 {
        assert_eq!(db.tracked_output_keys(&inputs), inputs);
        assert_eq!(
            db.cached_query_keys(&inputs, &["saved", "transient"]),
            inputs
        );
        let mut all = 0;
        db.values_in_memory(false, true, &["saved", "transient"], &mut |_, count| {
            all += count;
        });
        let mut selected = 0;
        db.values_in_memory_for_inputs(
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
    Source::set_value(source, &mut db).to(9);
    assert!(db.cached_query_keys(&inputs, &[]).is_empty());
    assert_eq!(saved_of(&db, source), [9; 16]);
    assert_eq!(transient_of(&db, source), 9);
}

#[test]
fn storage_inspection_cancels_another_handle_before_reading_memos() {
    let (cancelled, wait_for_cancellation) = std::sync::mpsc::channel();
    let mut db = Db {
        storage: Storage::new(Quiet(Some(Cancelled(cancelled)))),
    };
    let source = make!(&db, Source, 7);
    saved_of(&db, source);
    let other = db.clone();
    let worker = std::thread::spawn(move || {
        wait_for_cancellation
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        drop(other);
    });
    assert_eq!(
        db.cached_query_keys(&[source.as_id()], &["saved"]),
        [source.as_id()]
    );
    worker.join().unwrap();
    assert_eq!(saved_of(&db, source), [7; 16]);
}
