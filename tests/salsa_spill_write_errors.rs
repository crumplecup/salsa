#![cfg(feature = "persistence")]

mod common;
#[path = "common/process.rs"]
mod process;

use salsa::{
    Database, Id, QueryOwnership, Setter, SpillKey, SpillStore, SpillWriteError,
    SpillWriteErrorKind,
};
use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Input>
    + salsa::Has<Alternate<'static>>
    + salsa::Has<Reusable<'static>>
    + salsa::Has<Produced<'static>>
    + salsa::Has<memo>
    + salsa::Has<transient>
    + salsa::Has<either_payload>
    + salsa::Has<paired_payload>
    + salsa::Has<reusable>
    + salsa::Has<reusable_payload>
    + salsa::Has<produced>
    + salsa::Has<produced_payload>
{
}

impl Needs for Db {}

#[salsa::input(persist)]
struct Input {
    #[returns(copy)]
    value: u32,
    #[returns(copy)]
    owner: Option<Id>,
}

static EXECUTED: AtomicUsize = AtomicUsize::new(0);
static DECODED: AtomicUsize = AtomicUsize::new(0);
static REJECT_ENCODING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Payload {
    #[serde(serialize_with = "encode", deserialize_with = "decode")]
    value: u32,
    #[serde(skip)]
    alive: Arc<()>,
}

fn encode<S: serde::Serializer>(value: &u32, serializer: S) -> Result<S::Ok, S::Error> {
    if REJECT_ENCODING.load(Ordering::SeqCst) && *value == 2 {
        return Err(serde::ser::Error::custom("fixture rejects encoding"));
    }
    serde::Serialize::serialize(value, serializer)
}

fn decode<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u32, D::Error> {
    DECODED.fetch_add(1, Ordering::SeqCst);
    serde::Deserialize::deserialize(deserializer)
}

fn compute<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Payload {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Payload {
        value: Input::value_in(query.slotted(input), query),
        alive: Arc::new(()),
    }
}

#[salsa::tracked(persist, returns(ref))]
fn memo<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Payload, salsa::Stopped> {
    Ok(compute(query, input))
}

#[salsa::tracked(returns(ref))]
fn transient<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<Payload, salsa::Stopped> {
    Ok(compute(query, input))
}

#[salsa::interned(persist)]
struct Alternate<'db> {
    value: u32,
}

#[derive(salsa::Supertype, salsa::Persist)]
enum Either<'db> {
    Input(Input),
    Alternate(Alternate<'db>),
}

#[salsa::tracked(persist, returns(ref))]
fn either_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Either<'db>>,
) -> Result<Payload, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(Payload {
        value: match Either::split(key, query) {
            EitherSplit::Input(input) => Input::value_in(query.slotted(input), query),
            EitherSplit::Alternate(key) => *Alternate::value_in(query.slotted(key), query),
        },
        alive: Arc::new(()),
    })
}

#[salsa::tracked(persist, returns(ref))]
fn paired_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    first: salsa::Branded<'db, 'b, Input>,
    second: salsa::Branded<'db, 'b, Input>,
) -> Result<Payload, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(Payload {
        value: Input::value_in(query.slotted(first), query)
            + Input::value_in(query.slotted(second), query),
        alive: Arc::new(()),
    })
}

// Keep all keys in one shard so that reuse is deterministic in a small fixture.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct ReusableNumber(u32);

impl std::hash::Hash for ReusableNumber {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}

#[salsa::interned(persist, revisions = 1)]
struct Reusable<'db> {
    number: ReusableNumber,
}

#[salsa::tracked(returns(copy))]
fn reusable<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Reusable<'static>, Db>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok({
        let made = Reusable::new_in(query, ReusableNumber(value)).key();
        query.detach(made)
    })
}

#[salsa::tracked(persist, returns(ref))]
fn reusable_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Reusable<'db>>,
) -> Result<Payload, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(Payload {
        value: Reusable::number_in(query.slotted(key), query).0,
        alive: Arc::new(()),
    })
}

#[salsa::tracked(persist)]
struct Produced<'db> {
    #[tracked]
    value: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn produced<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, Input>,
) -> Result<salsa::Detached<Produced<'static>, Db>, salsa::Stopped> {
    let value = Input::value_in(query.slotted(input), query);
    Ok({
        let made = Produced::new_in(query, value).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(persist, returns(ref))]
fn produced_payload<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Produced<'db>>,
) -> Result<Payload, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(Payload {
        value: *Produced::value_in(query.slotted(key), query),
        alive: Arc::new(()),
    })
}

/// A new input, as the database holds it.
macro_rules! make {
    ($outside:expr, $db:expr, $input:ident $(, $arg:expr)*) => {{
        let db: &Db = &*$db;
        $outside.session(db, |session| {
            { let made = $input::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// What a `Payload` is, without the borrow of the session that read it.
struct Seen {
    alive: Weak<()>,
    value: u32,
}

impl Seen {
    fn of(payload: &Payload) -> Self {
        Self {
            alive: Arc::downgrade(&payload.alive),
            value: payload.value,
        }
    }
}

/// What a query that is keyed on an input gives for it.
macro_rules! seen {
    ($outside:expr, $db:expr, $query:ident, $input:expr) => {{
        let db: &Db = &*$db;
        let input = $input;
        $outside
            .session(db, |session| {
                Seen::of($query::in_session(session, session.attach(input).unwrap()).unwrap())
            })
            .unwrap()
    }};
}

fn either_of_input(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    input: salsa::Detached<Input, Db>,
) -> Seen {
    outside
        .session(db, |session| {
            Seen::of(
                either_payload::in_session(
                    session,
                    session.attach(input.widen::<Either>().any()).unwrap(),
                )
                .unwrap(),
            )
        })
        .unwrap()
}

fn either_of_alternate(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    alternate: salsa::Detached<Alternate<'static>, Db>,
) -> Seen {
    outside
        .session(db, |session| {
            Seen::of(
                either_payload::in_session(
                    session,
                    session
                        .attach(alternate.widen::<Either<'static>>().any())
                        .unwrap(),
                )
                .unwrap(),
            )
        })
        .unwrap()
}

fn alternate_key(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    value: u32,
) -> (salsa::Detached<Alternate<'static>, Db>, Id) {
    outside
        .session(db, |session| {
            let key = Alternate::new_in(session, value).key();
            (session.detach(key), key.id())
        })
        .unwrap()
}

fn paired_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    first: salsa::Detached<Input, Db>,
    second: salsa::Detached<Input, Db>,
) -> Seen {
    outside
        .session(db, |session| {
            Seen::of(
                paired_payload::in_session(
                    session,
                    session.attach(first).unwrap(),
                    session.attach(second).unwrap(),
                )
                .unwrap(),
            )
        })
        .unwrap()
}

/// The key `reusable` gives for the input.
fn reusable_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    input: salsa::Detached<Input, Db>,
) -> salsa::Detached<Reusable<'static>, Db> {
    outside
        .session(db, |session| {
            reusable::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn reusable_seen(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    key: salsa::Detached<Reusable<'static>, Db>,
) -> Seen {
    outside
        .session(db, |session| {
            Seen::of(
                reusable_payload::in_session(
                    session,
                    session.attach::<Reusable<'static>>(key).unwrap(),
                )
                .unwrap(),
            )
        })
        .unwrap()
}

/// The key `produced` gives for the input.
fn produced_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    input: salsa::Detached<Input, Db>,
) -> salsa::Detached<Produced<'static>, Db> {
    outside
        .session(db, |session| {
            produced::in_session(session, session.attach(input).unwrap()).unwrap()
        })
        .unwrap()
}

fn produced_seen(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    key: salsa::Detached<Produced<'static>, Db>,
) -> Seen {
    outside
        .session(db, |session| {
            Seen::of(
                produced_payload::in_session(
                    session,
                    session.attach::<Produced<'static>>(key).unwrap(),
                )
                .unwrap(),
            )
        })
        .unwrap()
}

#[salsa::db(jars(Input, Alternate<'static>, Reusable<'static>, Produced<'static>, memo, transient, either_payload, paired_payload, reusable, reusable_payload, produced, produced_payload), spill(common::GlobalSpill))]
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

impl Database for Db {}

#[derive(Clone, Copy)]
enum Mode {
    Normal,
    WriteIo(usize),
    WriteWrapped(usize),
    FlushIo,
    FlushWrapped,
    FlushPanic,
}

#[derive(Debug)]
struct StoreFailure(io::Error);
impl std::fmt::Display for StoreFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreign store failure")
    }
}
impl Error for StoreFailure {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.0)
    }
}

#[derive(Default)]
struct Bytes {
    pending: HashMap<SpillKey, Vec<u8>>,
    flushed: HashMap<SpillKey, Vec<u8>>,
}

struct Store {
    bytes: Mutex<Bytes>,
    mode: Mutex<Mode>,
    puts: AtomicUsize,
    flushes: AtomicUsize,
    reads: AtomicUsize,
}

impl Store {
    fn new() -> Arc<Self> {
        Arc::new(Store {
            bytes: Mutex::new(Bytes::default()),
            mode: Mutex::new(Mode::Normal),
            puts: AtomicUsize::new(0),
            flushes: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
        })
    }
}

impl SpillStore for Store {
    fn put(&self, _: SpillKey, _: &[u8]) {
        panic!("Salsa must use try_put");
    }
    fn flush(&self) {
        panic!("Salsa must use try_flush");
    }
    fn get(&self, key: SpillKey) -> Option<Vec<u8>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.bytes.lock().unwrap().flushed.get(&key).cloned()
    }
    fn try_put(&self, key: SpillKey, bytes: &[u8]) -> Result<(), Box<dyn Error + Send + Sync>> {
        let put = self.puts.fetch_add(1, Ordering::SeqCst) + 1;
        match *self.mode.lock().unwrap() {
            Mode::WriteIo(n) if put == n => return Err(Box::new(io::Error::from_raw_os_error(28))),
            Mode::WriteWrapped(n) if put == n => {
                return Err(Box::new(StoreFailure(io::Error::from_raw_os_error(28))));
            }
            _ => {}
        }
        self.bytes
            .lock()
            .unwrap()
            .pending
            .insert(key, bytes.to_vec());
        Ok(())
    }
    fn try_flush(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        self.flushes.fetch_add(1, Ordering::SeqCst);
        let mode = *self.mode.lock().unwrap();
        // A failing buffered store can discard this batch. Retaining only decoded
        // payloads or only held snapshot bytes must still suffice to retry it.
        let pending = std::mem::take(&mut self.bytes.lock().unwrap().pending);
        match mode {
            Mode::FlushIo => Err(Box::new(io::Error::from_raw_os_error(28))),
            Mode::FlushWrapped => Err(Box::new(StoreFailure(io::Error::from_raw_os_error(28)))),
            Mode::FlushPanic => panic!("application store panic"),
            _ => {
                self.bytes.lock().unwrap().flushed.extend(pending);
                Ok(())
            }
        }
    }
}

static SERIAL: Mutex<()> = Mutex::new(());
struct Fixture {
    db: Db,
    outside: salsa::Outside<Db>,
    store: Arc<Store>,
    root: Id,
    inputs: [salsa::Detached<Input, Db>; 2],
    alive: [Weak<()>; 2],
    _guard: MutexGuard<'static, ()>,
    _reset: Reset,
}

/// What a fixture sets in statics, put back when it ends: not a `Drop` of the fixture, so a test can end its database alone.
struct Reset;

impl Fixture {
    fn new() -> Self {
        let guard = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        EXECUTED.store(0, Ordering::SeqCst);
        DECODED.store(0, Ordering::SeqCst);
        REJECT_ENCODING.store(false, Ordering::SeqCst);
        let store = Store::new();
        common::set_spill_store(Some(store.clone()));
        let (mut db, mut outside) = Db::open();
        fn owners(session: &mut salsa::Session<'_, '_, '_, Db>, id: Id) -> QueryOwnership {
            let owner = {
                Input::owner_in(
                    session.slotted(session.adopt_id::<Input>(id).unwrap()),
                    session,
                )
            };
            QueryOwnership::owned(owner)
        }
        salsa::register_query_ownership::<memo, Db>(&mut outside, &mut db, owners).unwrap();
        salsa::register_query_ownership::<transient, Db>(&mut outside, &mut db, owners).unwrap();
        let root = make!(outside, &db, Input, 0, None).id();
        salsa::activate_owner_roots(&mut outside, &mut db, &[root]);
        let inputs = [
            make!(outside, &db, Input, 1, Some(root)),
            make!(outside, &db, Input, 2, Some(root)),
        ];
        let alive = inputs.map(|input| seen!(outside, &db, memo, input).alive);
        Self {
            db,
            outside,
            store,
            root,
            inputs,
            alive,
            _guard: guard,
            _reset: Reset,
        }
    }
    fn mode(&self, mode: Mode) {
        *self.store.mode.lock().unwrap() = mode;
    }
    fn resident(&mut self) {
        assert!(self.alive.iter().all(|alive| alive.strong_count() == 1));
        assert_eq!(
            salsa::owner_index_stats(&mut self.outside, &mut self.db).memberships,
            2
        );
        for (input, value) in self.inputs.into_iter().zip([1, 2]) {
            assert_eq!(seen!(self.outside, &self.db, memo, input).value, value);
        }
        assert_eq!(self.store.reads.load(Ordering::SeqCst), 0);
        assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);
    }
    fn retry(&mut self) {
        self.mode(Mode::Normal);
        let report = self.db.try_spill_persisted(&mut self.outside).unwrap();
        assert_eq!((report.written, report.dropped_again), (2, 0));
        assert_eq!(report.by_query[0].values, 2);
        assert_eq!(
            salsa::owner_index_stats(&mut self.outside, &mut self.db).memberships,
            0
        );
        assert!(self.alive.iter().all(|alive| alive.strong_count() == 0));
        for (input, value) in self.inputs.into_iter().zip([1, 2]) {
            assert_eq!(seen!(self.outside, &self.db, memo, input).value, value);
        }
        assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);
    }
}
impl Drop for Reset {
    fn drop(&mut self) {
        REJECT_ENCODING.store(false, Ordering::SeqCst);
        common::set_spill_store(None);
    }
}

fn source_chain(error: SpillWriteError, wrapped: bool) {
    if wrapped {
        assert!(error.source().unwrap().is::<StoreFailure>());
    } else {
        assert!(error.source().unwrap().is::<io::Error>());
    }
    let report = eyre::Report::new(error);
    let io = report
        .chain()
        .find_map(|error| error.downcast_ref::<io::Error>())
        .unwrap();
    assert_eq!(io.raw_os_error(), Some(28));
}

#[test]
fn failed_writes_preserve_the_entire_batch_and_foreign_source_chains() {
    let mut params = Vec::new();
    for mode in [Mode::WriteIo(2), Mode::WriteWrapped(2)] {
        params.push(mode);
    }
    process::each(
        "failed_writes_preserve_the_entire_batch_and_foreign_source_chains",
        &params,
        |&mode| {
            let mut fixture = Fixture::new();
            fixture.mode(mode);
            let (db, outside) = (&mut fixture.db, &mut fixture.outside);
            let line = line!() + 1;
            let error = db.try_spill_persisted(outside).unwrap_err();
            assert_eq!(error.location().file(), file!());
            assert_eq!(error.location().line(), line);
            let SpillWriteErrorKind::Write { query, key } = error.kind() else {
                panic!("wrong operation")
            };
            assert_eq!(query, "memo");
            assert!(
                fixture
                    .inputs
                    .iter()
                    .any(|input| input.id().as_bits() == key.id)
            );
            assert_eq!(fixture.store.puts.load(Ordering::SeqCst), 2);
            assert_eq!(fixture.store.flushes.load(Ordering::SeqCst), 0);
            assert_eq!(fixture.store.bytes.lock().unwrap().pending.len(), 1);
            source_chain(error, matches!(mode, Mode::WriteWrapped(_)));
            fixture.resident();
            fixture.retry();
        },
    );
}

#[track_caller]
fn spill_helper(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
) -> Result<salsa::SpillReport, eyre::Report> {
    db.try_spill_persisted(outside).map_err(eyre::Report::new)
}

#[test]
fn failed_flushes_keep_values_and_forward_helper_callers_through_trait_objects() {
    const TEST: &str =
        "failed_flushes_keep_values_and_forward_helper_callers_through_trait_objects";
    fn untracked(outside: &mut salsa::Outside<Db>, db: &mut Db) -> (eyre::Report, u32) {
        let line = line!() + 1;
        let error = spill_helper(outside, db).unwrap_err();
        (error, line)
    }
    process::each(TEST, &[Mode::FlushIo, Mode::FlushWrapped], |&mode| {
        let mut fixture = Fixture::new();
        fixture.mode(mode);
        let line = line!() + 1;
        let report = spill_helper(&mut fixture.outside, &mut fixture.db).unwrap_err();
        let error = report.downcast_ref::<SpillWriteError>().unwrap();
        assert_eq!(error.kind(), SpillWriteErrorKind::Flush);
        assert_eq!(error.location().line(), line);
        assert_eq!(error.location().file(), file!());
        assert!(format!("{report:?}").contains(&format!("{}:{line}:", file!())));
        assert!(report.chain().any(|error| error.is::<io::Error>()));
        let (report, line) = untracked(&mut fixture.outside, &mut fixture.db);
        let error = report.downcast_ref::<SpillWriteError>().unwrap();
        assert_eq!(error.location().line(), line);
        assert_eq!(fixture.store.bytes.lock().unwrap().flushed.len(), 0);
        assert_eq!(fixture.store.bytes.lock().unwrap().pending.len(), 0);
        fixture.resident();
        // Check the immediate source separately from the report's chain.
        let error = fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap_err();
        source_chain(error, matches!(mode, Mode::FlushWrapped));
        fixture.retry();
    });
}

#[test]
fn codec_errors_are_typed_and_leave_every_value_and_link_available_for_retry() {
    let mut fixture = Fixture::new();
    REJECT_ENCODING.store(true, Ordering::SeqCst);
    let (db, outside) = (&mut fixture.db, &mut fixture.outside);
    let line = line!() + 1;
    let error = db.try_spill_persisted(outside).unwrap_err();
    assert_eq!(error.location().line(), line);
    assert!(
        matches!(error.kind(), SpillWriteErrorKind::Encode { query: "memo", key } if key.id == fixture.inputs[1].id().as_bits())
    );
    assert!(error.source().unwrap().is::<rmp_serde::encode::Error>());
    assert_eq!(fixture.store.flushes.load(Ordering::SeqCst), 0);
    fixture.resident();
    REJECT_ENCODING.store(false, Ordering::SeqCst);
    fixture.retry();
}

#[test]
fn input_selection_limits_writes_and_release_and_an_empty_selection_does_not_flush() {
    let mut fixture = Fixture::new();
    fixture.mode(Mode::FlushIo);
    let selected = [fixture.inputs[0].id(), fixture.inputs[0].id()];
    #[track_caller]
    fn helper(
        outside: &mut salsa::Outside<Db>,
        db: &mut Db,
        inputs: &[Id],
    ) -> Result<salsa::SpillReport, SpillWriteError> {
        db.try_spill_persisted_for_inputs(outside, inputs)
    }
    let line = line!() + 1;
    let error = helper(&mut fixture.outside, &mut fixture.db, &selected).unwrap_err();
    assert_eq!(error.location().line(), line);
    assert_eq!(fixture.store.puts.load(Ordering::SeqCst), 1);
    fixture.resident();
    let flushes = fixture.store.flushes.load(Ordering::SeqCst);
    assert_eq!(
        helper(&mut fixture.outside, &mut fixture.db, &[])
            .unwrap()
            .written,
        0
    );
    assert_eq!(fixture.store.flushes.load(Ordering::SeqCst), flushes);
    fixture.mode(Mode::Normal);
    assert_eq!(
        helper(&mut fixture.outside, &mut fixture.db, &selected)
            .unwrap()
            .written,
        1
    );
    assert_eq!(
        (
            fixture.alive[0].strong_count(),
            fixture.alive[1].strong_count()
        ),
        (0, 1)
    );
    assert_eq!(
        salsa::owner_index_stats(&mut fixture.outside, &mut fixture.db).memberships,
        1
    );
}

#[test]
fn spill_traversal_covers_supertype_leaves_and_generated_argument_keys() {
    let mut fixture = Fixture::new();
    let [first, second] = fixture.inputs;
    let (alternate, alternate_id) = alternate_key(&mut fixture.outside, &fixture.db, 17);
    let alive = [
        either_of_input(&mut fixture.outside, &fixture.db, first).alive,
        either_of_alternate(&mut fixture.outside, &fixture.db, alternate).alive,
        paired_of(&mut fixture.outside, &fixture.db, first, second).alive,
    ];
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 5);
    assert_eq!(
        fixture
            .db
            .try_spill_persisted_for_inputs(&mut fixture.outside, &[alternate_id])
            .unwrap()
            .written,
        1
    );
    assert_eq!(alive.each_ref().map(Weak::strong_count), [1, 0, 1]);
    assert_eq!(
        fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap()
            .written,
        4
    );
    assert!(
        alive
            .iter()
            .chain(&fixture.alive)
            .all(|alive| alive.strong_count() == 0)
    );
    let (again, _) = alternate_key(&mut fixture.outside, &fixture.db, 17);
    assert_eq!(
        either_of_input(&mut fixture.outside, &fixture.db, first).value,
        1
    );
    assert_eq!(
        either_of_alternate(&mut fixture.outside, &fixture.db, again).value,
        17
    );
    assert_eq!(
        paired_of(&mut fixture.outside, &fixture.db, first, second).value,
        3
    );
    for input in fixture.inputs {
        seen!(fixture.outside, &fixture.db, memo, input);
    }
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 5);
    assert_eq!(
        fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap()
            .dropped_again,
        5
    );
}

#[test]
fn spill_inspection_does_not_revive_idle_keys_or_release_a_reused_generation() {
    let mut fixture = Fixture::new();
    let first = reusable_of(&mut fixture.outside, &fixture.db, fixture.inputs[0]);
    let first_id = first.id();
    reusable_seen(&mut fixture.outside, &fixture.db, first);
    Input::set_value(&mut fixture.outside, fixture.inputs[0], &mut fixture.db)
        .unwrap()
        .to(2);
    assert_eq!(
        fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap()
            .written,
        3
    );
    // Re-interning also checks that memo mutation preserved the hash map/LRU
    // pointers. Taking `&mut` to the whole slot here used to invalidate them.
    let second = reusable_of(&mut fixture.outside, &fixture.db, fixture.inputs[0]);
    let second_id = second.id();
    assert_eq!(
        second_id,
        first_id.next_generation().unwrap(),
        "spilling must not retain the idle key"
    );
    let alive = reusable_seen(&mut fixture.outside, &fixture.db, second).alive;
    assert_eq!(
        fixture
            .db
            .try_spill_persisted_for_inputs(&mut fixture.outside, &[first_id])
            .unwrap()
            .written,
        0
    );
    assert_eq!(
        alive.strong_count(),
        1,
        "the stale key must not select its replacement"
    );
    assert_eq!(
        fixture
            .db
            .try_spill_persisted_for_inputs(&mut fixture.outside, &[second_id])
            .unwrap()
            .written,
        1
    );
    assert_eq!(alive.strong_count(), 0);
    let second = reusable_of(&mut fixture.outside, &fixture.db, fixture.inputs[0]);
    assert_eq!(
        reusable_seen(&mut fixture.outside, &fixture.db, second).value,
        2
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 4);
}

#[test]
fn spill_mutation_handles_tracked_keys_without_freezing_their_fields() {
    let mut fixture = Fixture::new();
    let input = fixture.inputs[0];
    let key = produced_of(&mut fixture.outside, &fixture.db, input);
    let id = key.id();
    let alive = produced_seen(&mut fixture.outside, &fixture.db, key).alive;
    assert_eq!(
        fixture
            .db
            .try_spill_persisted_for_inputs(&mut fixture.outside, &[id])
            .unwrap()
            .written,
        1
    );
    assert_eq!(alive.strong_count(), 0);
    let key = produced_of(&mut fixture.outside, &fixture.db, input);
    assert_eq!(
        produced_seen(&mut fixture.outside, &fixture.db, key).value,
        1
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 3);
    Input::set_value(&mut fixture.outside, input, &mut fixture.db)
        .unwrap()
        .to(20);
    // Spill the old memo before its creator has updated this tracked key.
    assert_eq!(
        fixture
            .db
            .try_spill_persisted_for_inputs(&mut fixture.outside, &[id])
            .unwrap()
            .dropped_again,
        1
    );
    let key = produced_of(&mut fixture.outside, &fixture.db, input);
    assert_eq!(key.id(), id);
    assert_eq!(
        produced_seen(&mut fixture.outside, &fixture.db, key).value,
        20
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 4);
}

#[test]
fn snapshot_bytes_survive_flush_failure_without_decoding_or_recomputing() {
    // The first process saves a snapshot; the second restores it, with a store of its own.
    process::across_restart(
        "snapshot_bytes_survive_flush_failure_without_decoding_or_recomputing",
        || {
            let mut fixture = Fixture::new();
            let snapshot = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(
                &mut fixture.db,
                &mut fixture.outside,
            ))
            .unwrap();
            let inputs = fixture.inputs.map(|input| input.id().as_bits());
            (snapshot, inputs)
        },
        |(snapshot, bits): (Vec<u8>, [u64; 2])| {
            let store = Store::new();
            common::set_spill_store(Some(store.clone()));
            let _reset = Reset;
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::new(snapshot.as_slice()),
            )
            .unwrap();
            // A handle is not carried to another process, its number is.
            let inputs = bits.map(|bits| {
                outside
                    .session(&restored, |session| {
                        let key = session
                            .adopt_id::<Input>(salsa::Id::from_bits(bits))
                            .unwrap();
                        session.detach(key)
                    })
                    .unwrap()
            });
            *store.mode.lock().unwrap() = Mode::FlushIo;
            let error = restored.try_spill_persisted(&mut outside).unwrap_err();
            assert_eq!(error.kind(), SpillWriteErrorKind::Flush);
            assert_eq!(store.reads.load(Ordering::SeqCst), 0);
            assert_eq!(DECODED.load(Ordering::SeqCst), 0);
            // Decoding one held snapshot payload after the failure needs no store read.
            assert_eq!(seen!(outside, &restored, memo, inputs[0]).value, 1);
            assert_eq!(DECODED.load(Ordering::SeqCst), 1);
            *store.mode.lock().unwrap() = Mode::Normal;
            let report = restored.try_spill_persisted(&mut outside).unwrap();
            assert_eq!(
                report.written, 2,
                "both held representations are still spillable"
            );
            assert_eq!(DECODED.load(Ordering::SeqCst), 1);
            for (input, value) in inputs.into_iter().zip([1, 2]) {
                assert_eq!(seen!(outside, &restored, memo, input).value, value);
            }
            assert_eq!(
                EXECUTED.load(Ordering::SeqCst),
                0,
                "nothing ran in this process"
            );
        },
    );
}

#[test]
fn decoded_spill_values_are_not_discarded_when_a_later_flush_fails() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap()
            .written,
        2
    );
    fixture.alive = fixture
        .inputs
        .map(|input| seen!(fixture.outside, &fixture.db, memo, input).alive);
    fixture.store.reads.store(0, Ordering::SeqCst);
    let puts = fixture.store.puts.load(Ordering::SeqCst);
    fixture.mode(Mode::FlushIo);
    assert_eq!(
        fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap_err()
            .kind(),
        SpillWriteErrorKind::Flush
    );
    assert_eq!(
        fixture.store.puts.load(Ordering::SeqCst),
        puts,
        "decoded values need no rewrite"
    );
    fixture.resident();
    fixture.mode(Mode::Normal);
    let report = fixture
        .db
        .try_spill_persisted(&mut fixture.outside)
        .unwrap();
    assert_eq!((report.written, report.dropped_again), (0, 2));
    assert!(fixture.alive.iter().all(|alive| alive.strong_count() == 0));
    assert_eq!(
        salsa::owner_index_stats(&mut fixture.outside, &mut fixture.db).memberships,
        0
    );
    assert_eq!(
        seen!(fixture.outside, &fixture.db, memo, fixture.inputs[0]).value,
        1
    );
    assert_eq!(EXECUTED.load(Ordering::SeqCst), 2);
}

#[track_caller]
fn retire_helper(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    root: Id,
) -> Result<salsa::OwnerRetirementReport, eyre::Report> {
    salsa::try_retire_owned_values(outside, db, &[root]).map_err(eyre::Report::new)
}

#[test]
fn retirement_preserves_failure_sources_counts_and_links_for_exact_retry() {
    const TEST: &str = "retirement_preserves_failure_sources_counts_and_links_for_exact_retry";
    process::each(
        TEST,
        &[
            (Mode::WriteWrapped(2), false),
            (Mode::FlushWrapped, false),
            (Mode::Normal, true),
        ],
        |&(mode, codec)| {
            let mut fixture = Fixture::new();
            fixture.mode(mode);
            REJECT_ENCODING.store(codec, Ordering::SeqCst);
            let transient = seen!(fixture.outside, &fixture.db, transient, fixture.inputs[0]).alive;
            let root = fixture.root;
            let (db, outside) = (&mut fixture.db, &mut fixture.outside);
            let line = line!() + 1;
            let report = retire_helper(outside, db, root).unwrap_err();
            let error = report
                .downcast_ref::<salsa::OwnerRetirementError>()
                .unwrap();
            assert_eq!(error.location().file(), file!());
            assert_eq!(error.location().line(), line);
            assert_eq!(error.spill_error().location().line(), line);
            assert_eq!(
                (
                    error.report().selected,
                    error.report().retained,
                    error.report().released
                ),
                (3, 2, 1)
            );
            assert_eq!(error.report().spill_failed, 2);
            assert_eq!(error.report().spill, salsa::SpillReport::default());
            assert!(error.source().unwrap().is::<SpillWriteError>());
            if codec {
                assert!(
                    report
                        .chain()
                        .any(|error| error.is::<rmp_serde::encode::Error>())
                );
            } else {
                assert!(report.chain().any(|error| error.is::<StoreFailure>()));
                assert!(report.chain().any(|error| error.is::<io::Error>()));
            }
            assert_eq!(
                transient.strong_count(),
                0,
                "non-persisted retirement already completed"
            );
            assert!(fixture.alive.iter().all(|alive| alive.strong_count() == 1));
            assert_eq!(
                salsa::owner_index_stats(&mut fixture.outside, &mut fixture.db).memberships,
                2
            );
            fixture.mode(Mode::Normal);
            REJECT_ENCODING.store(false, Ordering::SeqCst);
            let report = salsa::try_retire_owned_values(
                &mut fixture.outside,
                &mut fixture.db,
                &[fixture.root],
            )
            .unwrap();
            assert_eq!(
                (
                    report.selected,
                    report.released,
                    report.retained,
                    report.spill_failed
                ),
                (2, 2, 0, 0)
            );
            assert_eq!(report.spill.written, 2);
            assert_eq!(
                salsa::owner_index_stats(&mut fixture.outside, &mut fixture.db).memberships,
                0
            );
            assert!(fixture.alive.iter().all(|alive| alive.strong_count() == 0));
            assert_eq!(EXECUTED.load(Ordering::SeqCst), 3);
        },
    );
}

#[test]
fn store_panics_propagate_without_releasing_any_persisted_payload() {
    let mut params = Vec::new();
    for retirement in [false, true] {
        params.push(retirement);
    }
    process::each(
        "store_panics_propagate_without_releasing_any_persisted_payload",
        &params,
        |&retirement| {
            let mut fixture = Fixture::new();
            fixture.mode(Mode::FlushPanic);
            let payload = catch_unwind(AssertUnwindSafe(|| {
                if retirement {
                    salsa::try_retire_owned_values(
                        &mut fixture.outside,
                        &mut fixture.db,
                        &[fixture.root],
                    )
                    .unwrap();
                } else {
                    fixture
                        .db
                        .try_spill_persisted(&mut fixture.outside)
                        .unwrap();
                }
            }))
            .unwrap_err();
            assert_eq!(
                *payload.downcast::<&str>().unwrap(),
                "application store panic"
            );
            fixture.resident();
            fixture.retry();
        },
    );
}

#[test]
fn compatibility_boundaries_preserve_typed_storage_errors_and_their_callers() {
    let mut params = Vec::new();
    for retirement in [false, true] {
        params.push(retirement);
    }
    process::each(
        "compatibility_boundaries_preserve_typed_storage_errors_and_their_callers",
        &params,
        |&retirement| {
            let mut fixture = Fixture::new();
            fixture.mode(Mode::FlushIo);
            #[track_caller]
            fn helper(outside: &mut salsa::Outside<Db>, db: &mut Db, root: Id) {
                salsa::retire_owned_values(outside, db, &[root]);
            }
            let line = std::cell::Cell::new(0);
            let payload = catch_unwind(AssertUnwindSafe(|| {
                if retirement {
                    line.set(line!() + 1);
                    helper(&mut fixture.outside, &mut fixture.db, fixture.root);
                } else {
                    line.set(line!() + 1);
                    fixture.db.spill_persisted(&mut fixture.outside);
                }
            }))
            .unwrap_err();
            let line = line.get();
            if retirement {
                let error = payload.downcast::<salsa::OwnerRetirementError>().unwrap();
                assert_eq!(error.location().line(), line);
                assert!(error.source().unwrap().source().unwrap().is::<io::Error>());
            } else {
                let error = payload.downcast::<SpillWriteError>().unwrap();
                assert_eq!(error.location().line(), line);
                assert!(error.source().unwrap().is::<io::Error>());
            }
            fixture.resident();
            fixture.retry();
        },
    );
}

#[test]
fn compatibility_encoding_failures_and_missing_stores_leave_values_resident() {
    let mut fixture = Fixture::new();
    common::set_spill_store(None);
    assert_eq!(
        fixture
            .db
            .try_spill_persisted(&mut fixture.outside)
            .unwrap(),
        salsa::SpillReport::default()
    );
    let report =
        salsa::try_retire_owned_values(&mut fixture.outside, &mut fixture.db, &[fixture.root])
            .unwrap();
    assert_eq!((report.spill_unavailable, report.retained), (2, 2));
    fixture.resident();
    common::set_spill_store(Some(fixture.store.clone()));
    REJECT_ENCODING.store(true, Ordering::SeqCst);
    assert_eq!(
        fixture.db.spill_persisted(&mut fixture.outside).written,
        1,
        "legacy calls skip encoding failures"
    );
    assert_eq!(
        (
            fixture.alive[0].strong_count(),
            fixture.alive[1].strong_count()
        ),
        (0, 1)
    );
    assert_eq!(
        salsa::owner_index_stats(&mut fixture.outside, &mut fixture.db).memberships,
        1
    );
    let report = salsa::retire_owned_values(&mut fixture.outside, &mut fixture.db, &[fixture.root]);
    assert_eq!(
        (report.spill_failed, report.retained, report.released),
        (1, 1, 0)
    );
}
