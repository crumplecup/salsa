#![recursion_limit = "512"]
#![cfg(feature = "persistence")]

//! Flattening the dependencies of persisted queries is done once per query, not once per
//! persisted query that reaches it, and what is saved still covers every dependency.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use salsa::{Database, Setter, Storage};

#[path = "common/process.rs"]
mod process;
use tracing_subscriber::layer::SubscriberExt as _;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + salsa::Has<Source>
    + salsa::Has<Key<'static>>
    + salsa::Has<Library>
    + salsa::Has<Plain<'static>>
    + salsa::Has<Unrelated>
    + salsa::Has<Mode>
    + salsa::Has<Switch>
    + salsa::Has<SideA>
    + salsa::Has<SideB>
    + salsa::Has<Page>
    + salsa::Has<Pages>
    + salsa::Has<Cell>
    + salsa::Has<Group>
    + salsa::Has<Shaped<'static>>
    + salsa::Has<layer>
    + salsa::Has<ping>
    + salsa::Has<pong>
    + salsa::Has<cluster>
    + salsa::Has<persisted>
    + salsa::Has<reads_both>
    + salsa::Has<reads_workspace>
    + salsa::Has<keyed_by_plain>
    + salsa::Has<reads_keyed_by_plain>
    + salsa::Has<middle>
    + salsa::Has<outer>
    + salsa::Has<reader>
    + salsa::Has<total>
    + salsa::Has<member>
    + salsa::Has<shape>
    + salsa::Has<shape_fingerprint>
    + salsa::Has<sized>
    + salsa::Has<shaped>
    + salsa::Has<shaped_fingerprint>
    + salsa::Has<sized_through_a_struct>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct Source {
    #[returns(copy)]
    value: usize,
}

/// The argument of every query: a number, interned.
#[salsa::interned(persist)]
struct Key<'db> {
    n: usize,
}

#[salsa::db(jars(Source, Key<'static>, Library, Plain<'static>, Unrelated, Mode, Switch, SideA, SideB, Page, Pages, Cell, Group, Shaped<'static>, layer, ping, pong, cluster, persisted, reads_both, reads_workspace, keyed_by_plain, reads_keyed_by_plain, middle, outer, reader, total, member, shape, shape_fingerprint, sized, shaped, shaped_fingerprint, sized_through_a_struct))]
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

/// The one value of a singleton input's field, read in a query or a session.
macro_rules! single {
    ($session:expr, $S:ident, $getter:ident) => {
        $S::$getter($S::get_in($session).unwrap(), $session)
    };
}

/// A new struct, whose handle is not wanted.
macro_rules! make {
    ($outside:expr, $db:expr, $Struct:ident $(, $arg:expr)*) => {
        $outside.session($db, |session| {
            $Struct::new_in(session $(, $arg)*);
        })
        .unwrap()
    };
}

/// As `make`, for a singleton, which there is one of.
macro_rules! make_single {
    ($outside:expr, $db:expr, $Struct:ident $(, $arg:expr)*) => {
        $outside.session($db, |session| {
            $Struct::new_in(session $(, $arg)*).unwrap();
        })
        .unwrap()
    };
}

/// What a query gives, asked of a database: the plain keys are admitted by the session.
macro_rules! ask {
    ($outside:expr, $db:expr, $query:ident) => {
        $outside
            .session($db, |session| $query::in_session(session).unwrap())
            .unwrap()
    };
    ($outside:expr, $db:expr, $query:ident, $a:expr) => {{
        let a = $a;
        $outside
            .session($db, |session| {
                {
                    let arg = session.attach(a).unwrap();
                    $query::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    }};
}

/// A new input, as the database holds it.
macro_rules! make_handle {
    ($outside:ident, $db:expr, $Struct:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $Struct::new_in(session $(, $arg)*).key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// A new singleton, as the database holds it.
macro_rules! make_single_handle {
    ($outside:ident, $db:expr, $Struct:ident $(, $arg:expr)*) => {{
        let db = &*$db;
        $outside.session(db, |session| {
            { let made = $Struct::new_in(session $(, $arg)*).unwrap().key(); session.detach(made) }
        })
        .unwrap()
    }};
}

/// The handle of the struct that `bits` names, in the storage of this process.
macro_rules! handle_of {
    ($outside:ident, $db:expr, $Struct:ident, $bits:expr) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                let id = salsa::Id::from_bits($bits);
                session.detach(session.adopt_id::<$Struct>(id).unwrap())
            })
            .unwrap()
    }};
}

/// The number that names a handle's slot.
fn bits<S: salsa::plumbing::SalsaStructInDb>(handle: &salsa::Detached<S, Db>) -> u64 {
    handle.id().as_bits()
}

/// The handle of a singleton input.
macro_rules! singleton {
    ($outside:ident, $db:expr, $Struct:ident) => {{
        let db = &*$db;
        $outside
            .session(db, |session| {
                session.detach($Struct::get_in(session).unwrap().key())
            })
            .unwrap()
    }};
}

/// The interned key of a number, as the database holds it.
fn new_key(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    n: usize,
) -> salsa::Detached<Key<'static>, Db> {
    outside
        .session(db, |session| {
            let made = Key::new_in(session, n).key();
            session.detach(made)
        })
        .unwrap()
}

/// The library input, whose value rarely changes.
fn make_library(outside: &mut salsa::Outside<Db>, db: &Db) {
    outside
        .session(db, |session| {
            Library::builder(10)
                .durability(salsa::Durability::HIGH)
                .new_in(session)
                .unwrap();
        })
        .unwrap()
}

fn cell_value(outside: &mut salsa::Outside<Db>, db: &Db, cell: salsa::Detached<Cell, Db>) -> usize {
    outside
        .session(db, |session| {
            Cell::value_in(session.attach_slot(cell).unwrap(), session)
        })
        .unwrap()
}

fn library_value(outside: &mut salsa::Outside<Db>, db: &Db) -> usize {
    outside
        .session(db, |session| single!(session, Library, value_in))
        .unwrap()
}

/// A chain of queries that are not persisted, each reading the one below and the input.
#[salsa::tracked(returns(copy))]
fn layer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    depth: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    let source = single!(query, Source, value_in);
    Ok(match *Key::n_in(query.slotted(depth), query) {
        0 => source,
        n => {
            *{
                let arg = Key::new_in(query, n - 1).key();
                layer::in_query(query, arg)
            }? + source
        }
    })
}

/// Two queries that call each other and settle: a cycle between queries not persisted.
#[salsa::tracked(returns(copy), cycle_initial = ping_initial)]
fn ping<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok((*pong::in_query(query, key)?).max(single!(query, Source, value_in)))
}

fn ping_initial<'db>(
    _query: &mut salsa::Query<'db, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, usize>>,
    _key: Key<'db>,
) -> usize {
    0
}

#[salsa::tracked(returns(copy), cycle_initial = pong_initial)]
fn pong<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok((*ping::in_query(query, key)?).min(single!(query, Source, value_in)))
}

fn pong_initial<'db>(
    _query: &mut salsa::Query<'db, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, usize>>,
    _key: Key<'db>,
) -> usize {
    0
}

/// Queries that all call each other, as rust-analyzer's do: walked along every path through
/// them, a group of this many is walked this many factorial times.
const CLUSTER: usize = 14;

#[salsa::tracked(returns(copy), cycle_initial = cluster_initial)]
fn cluster<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    let me = *Key::n_in(query.slotted(key), query);
    let others = (0..CLUSTER)
        .filter(|other| *other != me)
        .map(|other| {
            {
                let arg = Key::new_in(query, other).key();
                cluster::in_query(query, arg)
            }
            .map(|value| *value)
        })
        .try_fold(0, |max, value| value.map(|value: usize| value.max(max)))?;
    Ok(others.min(single!(query, Source, value_in)))
}

fn cluster_initial<'db>(
    _query: &mut salsa::Query<'db, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, usize>>,
    _key: Key<'db>,
) -> usize {
    0
}

static EXECUTED: AtomicUsize = AtomicUsize::new(0);

/// Persisted, and reads the chain and the cycle.
#[salsa::tracked(returns(copy), persist)]
fn persisted<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    k: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    EXECUTED.fetch_add(1, Ordering::SeqCst);
    Ok(*{
        let arg = Key::new_in(query, DEPTH).key();
        layer::in_query(query, arg)
    }? + *{
        let arg = Key::new_in(query, 0).key();
        ping::in_query(query, arg)
    }? + *{
        let arg = Key::new_in(query, 0).key();
        cluster::in_query(query, arg)
    }? + *Key::n_in(query.slotted(k), query))
}

const DEPTH: usize = 60;
const PERSISTED: usize = 40;

/// What the persisted queries' flattening said, from the events it logs.
#[derive(Default, Clone)]
struct Reports(Arc<Mutex<Vec<Report>>>);

/// One ingredient's report: its name, memos, queries walked and queries reused.
type Report = (String, u64, u64, u64, u64);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Reports {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != "salsa::persistence" {
            return;
        }
        #[derive(Default)]
        struct Fields {
            ingredient: String,
            memos: u64,
            walked: u64,
            reused: u64,
            sets: u64,
        }
        impl tracing::field::Visit for Fields {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                match field.name() {
                    "memos" => self.memos = value,
                    "walked" => self.walked = value,
                    "reused" => self.reused = value,
                    "sets" => self.sets = value,
                    _ => {}
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "ingredient" {
                    self.ingredient = value.to_owned();
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        if let Ok(mut reports) = self.0.lock() {
            reports.push((
                fields.ingredient,
                fields.memos,
                fields.walked,
                fields.reused,
                fields.sets,
            ));
        }
    }
}

#[test]
fn a_shared_graph_is_walked_once_and_what_is_saved_still_covers_it() {
    process::across_restart(
        "a_shared_graph_is_walked_once_and_what_is_saved_still_covers_it",
        a_shared_graph_is_saved,
        a_shared_graph_is_restored,
    );
}

fn a_shared_graph_is_saved() -> (String, Vec<usize>) {
    let reports = Reports::default();
    let subscriber = tracing_subscriber::registry().with(reports.clone());
    let _guard = tracing::subscriber::set_default(subscriber);

    let (mut db, mut outside) = Db::open();
    make_single!(outside, &db, Source, 1);
    let expected: Vec<usize> = (0..PERSISTED)
        .map(|k| ask!(outside, &db, persisted, new_key(&mut outside, &db, k)))
        .collect();
    assert_eq!(EXECUTED.load(Ordering::SeqCst), PERSISTED);

    let saved = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
        .unwrap_or_else(|error| panic!("serializing: {error}"));

    // Every persisted memo reads the same chain and cycle; they are walked once between
    // them, not once each (that would be PERSISTED times as many).
    let (memos, walked, reused, sets) = reports
        .0
        .lock()
        .map(|reports| {
            reports
                .iter()
                .filter(|(name, ..)| name.contains("persisted"))
                .map(|(_, memos, walked, reused, sets)| (*memos, *walked, *reused, *sets))
                .fold((0, 0, 0, 0), |(a, b, c, d), (e, f, g, h)| {
                    (a + e, b + f, c + g, d + h)
                })
        })
        .unwrap_or_default();
    assert_eq!(memos, PERSISTED as u64);
    let nodes = (DEPTH + 1 + 2 + CLUSTER) as u64; // the chain, ping and pong, the cluster
    assert!(
        walked <= nodes + 4,
        "walked {walked} queries for {memos} memos over a graph of {nodes}"
    );

    // They all depend on the same graph, so the file holds its edges once, not once each.
    assert!(
        sets <= 6,
        "the {memos} memos refer to {sets} distinct sets of edges, not one each"
    );
    assert!(
        reused >= PERSISTED as u64 - 1,
        "the memos after the first were answered from what the first found: {reused}"
    );

    (saved, expected)
}

fn a_shared_graph_is_restored((saved, expected): (String, Vec<usize>)) {
    // Restored: nothing is computed again, because nothing changed...
    let before = EXECUTED.load(Ordering::SeqCst);
    let (mut restored, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut outside,
        &mut serde_json::Deserializer::from_str(&saved),
    )
    .unwrap_or_else(|error| panic!("deserializing: {error}"));
    let again: Vec<usize> = (0..PERSISTED)
        .map(|k| {
            ask!(
                outside,
                &restored,
                persisted,
                new_key(&mut outside, &restored, k)
            )
        })
        .collect();
    assert_eq!(again, expected);
    assert_eq!(
        EXECUTED.load(Ordering::SeqCst),
        before,
        "restored memos were reused"
    );

    // ...and when the input changes, every one that reached it through the chain and the
    // cycle is computed again: the flattened edges cover what the queries between read.
    let hoisted0 = singleton!(outside, &restored, Source);
    Source::set_value(&mut outside, hoisted0, &mut restored)
        .unwrap()
        .to(2);
    let changed: Vec<usize> = (0..PERSISTED)
        .map(|k| {
            ask!(
                outside,
                &restored,
                persisted,
                new_key(&mut outside, &restored, k)
            )
        })
        .collect();
    assert_ne!(changed, expected);
    assert_eq!(
        EXECUTED.load(Ordering::SeqCst),
        before + PERSISTED,
        "each memo noticed the change"
    );
}

#[salsa::input(persist, singleton)]
struct Library {
    #[returns(copy)]
    value: usize,
}

/// Reads the input that changes (workspace) and the one that rarely does (library).
#[salsa::tracked(returns(copy), persist)]
fn reads_both<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    EXECUTED_BOTH.fetch_add(1, Ordering::SeqCst);
    Ok(single!(query, Source, value_in)
        + single!(query, Library, value_in)
        + *Key::n_in(query.slotted(key), query))
}

/// Reads only the workspace's input.
#[salsa::tracked(returns(copy), persist)]
fn reads_workspace<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    EXECUTED_WORKSPACE.fetch_add(1, Ordering::SeqCst);
    Ok(single!(query, Source, value_in) + *Key::n_in(query.slotted(key), query))
}

static EXECUTED_BOTH: AtomicUsize = AtomicUsize::new(0);
static EXECUTED_WORKSPACE: AtomicUsize = AtomicUsize::new(0);

#[test]
fn what_rarely_changes_is_one_edge_and_still_invalidates_what_read_it() {
    process::across_restart(
        "what_rarely_changes_is_one_edge_and_still_invalidates_what_read_it",
        || {
            let (mut db, mut outside) = Db::open();
            make_single!(outside, &db, Source, 1);
            make_library(&mut outside, &db);
            let key = new_key(&mut outside, &db, 0);
            assert_eq!(ask!(outside, &db, reads_both, key), 11);
            assert_eq!(ask!(outside, &db, reads_workspace, key), 1);

            let saved =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap_or_else(|error| panic!("serializing: {error}"));
            // The library input is not an edge of its own: one edge stands for it, so a memo that
            // reads it carries two edges (the workspace input and the watermark), not thousands.
            assert!(
                !saved.contains("Library"),
                "no edge names the library input: {saved}"
            );
            saved
        },
        |saved: String| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing: {error}"));
            let key = new_key(&mut outside, &restored, 0);
            let (both, workspace) = (
                EXECUTED_BOTH.load(Ordering::SeqCst),
                EXECUTED_WORKSPACE.load(Ordering::SeqCst),
            );

            // Nothing changed: both are reused.
            assert_eq!(ask!(outside, &restored, reads_both, key), 11);
            assert_eq!(ask!(outside, &restored, reads_workspace, key), 1);
            assert_eq!(EXECUTED_BOTH.load(Ordering::SeqCst), both);
            assert_eq!(EXECUTED_WORKSPACE.load(Ordering::SeqCst), workspace);

            // The workspace's input changes: only what read it is computed again.
            let hoisted0 = singleton!(outside, &restored, Source);
            Source::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(2);
            let key = new_key(&mut outside, &restored, 0);
            assert_eq!(ask!(outside, &restored, reads_both, key), 12);
            assert_eq!(ask!(outside, &restored, reads_workspace, key), 2);
            assert_eq!(EXECUTED_BOTH.load(Ordering::SeqCst), both + 1);
            assert_eq!(EXECUTED_WORKSPACE.load(Ordering::SeqCst), workspace + 1);

            // The library's input changes: what read it is computed again, whichever of its inputs.
            let hoisted0 = singleton!(outside, &restored, Library);
            Library::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(20);
            let key = new_key(&mut outside, &restored, 0);
            assert_eq!(ask!(outside, &restored, reads_both, key), 22);
            assert_eq!(EXECUTED_BOTH.load(Ordering::SeqCst), both + 2);
        },
    );
}

/// An interned struct that is not persisted.
#[salsa::interned]
struct Plain<'db> {
    n: usize,
}

#[salsa::input(persist, singleton)]
struct Unrelated {
    #[returns(copy)]
    value: usize,
}

/// Not persisted, keyed by an interned value.
#[salsa::tracked(returns(copy))]
fn keyed_by_plain<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Plain<'db>>,
) -> Result<usize, salsa::Stopped> {
    Ok(single!(query, Source, value_in) + *Plain::n_in(query.slotted(key), query))
}

/// Whether the query that interns the key has read an input yet.
///
/// An interned value takes the durability of what its creator read before interning it. One
/// interned first has the highest durability and is never reused, so the database never treats
/// it as stale. One interned after a read of an input that changes is reusable, and is stale
/// once revisions pass without it being interned again: the case rust-analyzer's keys are in.
#[derive(Clone, Copy, Debug)]
enum Scenario {
    SomethingToCatch,
    NothingToSeeHere,
}

#[salsa::input(persist, singleton)]
struct Mode {
    #[returns(copy)]
    read_before_interning: bool,
}

#[salsa::tracked(returns(copy), persist)]
fn reads_keyed_by_plain<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    if single!(query, Mode, read_before_interning_in) {
        let _ = single!(query, Unrelated, value_in);
    }
    Ok(*{
        let arg = Plain::new_in(query, 7).key();
        keyed_by_plain::in_query(query, arg)
    }?)
}

/// Compute the query, let revisions pass that neither read it nor intern its key again, save,
/// restore, and ask again.
fn save_and_restore(test: &str, scenario: Scenario) {
    process::across_restart(
        test,
        || save_with_a_stale_key(scenario),
        |saved: String| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing {scenario:?}: {error}"));
            assert_eq!(
                ask!(outside, &restored, reads_keyed_by_plain),
                8,
                "{scenario:?}"
            );
        },
    );
}

fn save_with_a_stale_key(scenario: Scenario) -> String {
    let (mut db, mut outside) = Db::open();
    make_single!(outside, &db, Source, 1);
    make_single!(
        outside,
        &db,
        Mode,
        matches!(scenario, Scenario::SomethingToCatch)
    );
    let unrelated = make_single_handle!(outside, &db, Unrelated, 0);
    assert_eq!(ask!(outside, &db, reads_keyed_by_plain), 8);

    for step in 1..=4 {
        Unrelated::set_value(&mut outside, unrelated, &mut db)
            .unwrap()
            .to(step);
    }

    // Saving looks at the memo of the query behind the interned key, which was last interned
    // revisions ago.
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
        .unwrap_or_else(|error| panic!("serializing {scenario:?}: {error}"))
}

/// Saving must not look at a stale interned key through the checked accessor: it refused
/// (a panic, "was not interned in the latest revision for its durability") and a cold run of
/// cordial died in its save. `SomethingToCatch` is that case; `NothingToSeeHere` never could be.
#[test]
fn a_memo_behind_a_stale_interned_key_can_be_saved_when_there_is_one() {
    save_and_restore(
        "a_memo_behind_a_stale_interned_key_can_be_saved_when_there_is_one",
        Scenario::SomethingToCatch,
    );
}

#[test]
fn a_memo_behind_a_stale_interned_key_can_be_saved_when_there_is_none() {
    save_and_restore(
        "a_memo_behind_a_stale_interned_key_can_be_saved_when_there_is_none",
        Scenario::NothingToSeeHere,
    );
}

#[salsa::input(persist, singleton)]
struct Switch {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct SideA {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct SideB {
    #[returns(copy)]
    value: usize,
}

/// Not persisted; which input it reads depends on the switch, and its answer is the same either way.
#[salsa::tracked(returns(copy))]
fn middle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    Ok(if single!(query, Switch, value_in) == 0 {
        single!(query, SideA, value_in)
    } else {
        single!(query, SideB, value_in)
    })
}

static EXECUTED_OUTER: AtomicUsize = AtomicUsize::new(0);

#[salsa::tracked(returns(copy), persist)]
fn outer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    EXECUTED_OUTER.fetch_add(1, Ordering::SeqCst);
    Ok(*middle::in_query(query)? + 1)
}

/// What is done between the rerun of `middle` and the save.
#[derive(Clone, Copy, Debug)]
enum BeforeSaving {
    /// Nothing: `outer` was last verified before `middle` ran again.
    SomethingToCatch,
    /// `outer` is asked for, which verifies it.
    AskedOuter,
    /// Every persisted memo is verified, as cordial does before it saves.
    VerifiedPersisted,
}

/// Whether `outer` ran again in a database restored from one saved after the switch was flipped
/// and `middle` (not `outer`) was asked, and then `before` was done: `again` is what is expected.
fn outer_runs_again(test: &str, before: BeforeSaving, again: bool, why: &'static str) {
    process::across_restart(
        test,
        || outer_is_saved(before),
        move |saved: String| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing {before:?}: {error}"));

            let executed = EXECUTED_OUTER.load(Ordering::SeqCst);
            assert_eq!(ask!(outside, &restored, outer), 2, "{before:?}");
            assert_eq!(
                EXECUTED_OUTER.load(Ordering::SeqCst) != executed,
                again,
                "{why}"
            );
        },
    );
}

fn outer_is_saved(before: BeforeSaving) -> String {
    let (mut db, mut outside) = Db::open();
    make_single!(outside, &db, Switch, 0);
    make_single!(outside, &db, SideA, 1);
    make_single!(outside, &db, SideB, 1);
    assert_eq!(ask!(outside, &db, outer), 2);

    // The switch flips; `middle` is asked on its own and now depends on the other side. Its
    // answer is the same, so `outer` is as valid as it was, but nothing has verified it since.
    let hoisted0 = singleton!(outside, &db, Switch);
    Switch::set_value(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    assert_eq!(ask!(outside, &db, middle), 1);
    match before {
        BeforeSaving::SomethingToCatch => {}
        BeforeSaving::AskedOuter => assert_eq!(ask!(outside, &db, outer), 2),
        BeforeSaving::VerifiedPersisted => {
            salsa::PersistenceExt::verify_persisted_memos(&db, &mut outside)
        }
    }

    serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
        .unwrap_or_else(|error| panic!("serializing {before:?}: {error}"))
}

/// A persisted query is saved with what its dependencies are now, and with the revision it was
/// last verified at. If a query between them has run again since, onto inputs that did not exist
/// when it was verified, a restored database finds the persisted query out of date though nothing
/// it depends on changed, unless it was verified before the save.
#[test]
fn without_verifying_a_restored_persisted_query_is_out_of_date() {
    outer_runs_again(
        "without_verifying_a_restored_persisted_query_is_out_of_date",
        BeforeSaving::SomethingToCatch,
        true,
        "without verifying, a restored `outer` is out of date: this is what the others prevent",
    );
}

#[test]
fn a_persisted_query_asked_before_the_save_is_valid_when_restored() {
    outer_runs_again(
        "a_persisted_query_asked_before_the_save_is_valid_when_restored",
        BeforeSaving::AskedOuter,
        false,
        "asked before saving, it was verified at the revision it is saved with",
    );
}

#[test]
fn every_persisted_memo_verified_before_the_save_is_valid_when_restored() {
    outer_runs_again(
        "every_persisted_memo_verified_before_the_save_is_valid_when_restored",
        BeforeSaving::VerifiedPersisted,
        false,
        "every persisted memo verified before the save is valid when restored",
    );
}

#[salsa::input(persist)]
struct Page {
    #[returns(copy)]
    value: usize,
}

#[salsa::input(persist, singleton)]
struct Pages {
    #[returns(ref)]
    all: Vec<salsa::Detached<Page, Db>>,
}

static EXECUTED_READERS: AtomicUsize = AtomicUsize::new(0);

/// Persisted, and reads every page, as a function of a crate reads the files of every crate.
#[salsa::tracked(returns(copy), persist)]
fn reader<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    k: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<usize, salsa::Stopped> {
    EXECUTED_READERS.fetch_add(1, Ordering::SeqCst);
    let mut sum = 0;
    for &page in single!(query, Pages, all_in) {
        sum += Page::value_in(query.attach_slot(page).unwrap(), query);
    }
    Ok(sum + *Key::n_in(query.slotted(k), query))
}

/// How long a restored database takes to find `readers` memos that each read `pages` inputs still valid, and how many ran again.
fn verify_restored(test: &str, pages: usize, readers: usize) {
    process::across_restart(
        test,
        || {
            let (mut db, mut outside) = Db::open();
            let all = (0..pages)
                .map(|n| make_handle!(outside, &db, Page, n))
                .collect();
            make_single!(outside, &db, Pages, all);
            make_single!(outside, &db, Unrelated, 0);
            for n in 0..readers {
                ask!(outside, &db, reader, new_key(&mut outside, &db, n));
            }
            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap_or_else(|error| panic!("serializing: {error}"))
        },
        |saved: String| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&saved),
            )
            .unwrap_or_else(|error| panic!("deserializing: {error}"));
            let hoisted0 = singleton!(outside, &restored, Unrelated);
            Unrelated::set_value(&mut outside, hoisted0, &mut restored)
                .unwrap()
                .to(1);
            let executed = EXECUTED_READERS.load(Ordering::SeqCst);
            let started = std::time::Instant::now();
            for n in 0..readers {
                ask!(
                    outside,
                    &restored,
                    reader,
                    new_key(&mut outside, &restored, n)
                );
            }
            let (elapsed, executed) = (
                started.elapsed(),
                EXECUTED_READERS.load(Ordering::SeqCst) - executed,
            );
            assert_eq!(executed, 0, "nothing changed");
            // Measured at 20 ms in release; the bound only catches verification turning into a walk of
            // every input for every memo again.
            assert!(
                elapsed < std::time::Duration::from_secs(10),
                "verifying {executed} restored memos over many inputs took {elapsed:?}"
            );
        },
    );
}

#[test]
fn restored_memos_over_many_inputs_are_verified_quickly() {
    verify_restored(
        "restored_memos_over_many_inputs_are_verified_quickly",
        2000,
        1660,
    );
}

// ---------------------------------------------------------------------------------------------
// Memos that share what their dependencies flatten to keep sharing it once restored.
// ---------------------------------------------------------------------------------------------

/// One input a group of queries reads.
#[salsa::input(persist)]
struct Cell {
    #[returns(copy)]
    value: usize,
}

/// The inputs a group of queries all read, through a query that is not persisted.
#[salsa::input(persist)]
struct Group {
    #[returns(ref)]
    cells: Vec<salsa::Detached<Cell, Db>>,
}

/// Not persisted: everything a persisted query of the group reaches goes through here, so the
/// group's queries all flatten to the same set of edges, one for each cell and the library.
#[salsa::tracked(returns(copy))]
fn total<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
) -> Result<usize, salsa::Stopped> {
    let mut cells = 0;
    for &cell in Group::cells_in(query.slotted(group), query) {
        cells += Cell::value_in(query.attach_slot(cell).unwrap(), query);
    }
    Ok(cells + single!(query, Library, value_in))
}

static MEMBER_EXECUTIONS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// Persisted, and reads its group's cells (through `total`) and its own number.
#[salsa::tracked(returns(copy), persist)]
fn member<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
    key: salsa::Detached<Key<'static>, Db>,
) -> Result<usize, salsa::Stopped> {
    let key = query.attach::<Key<'static>>(key).unwrap();
    let n = *Key::n_in(query.slotted(key), query);
    MEMBER_EXECUTIONS[n % 2].fetch_add(1, Ordering::SeqCst);
    Ok(*total::in_query(query, group)? + n)
}

/// What `member` gives for a group and the key of a number, asked of a database.
fn member_of(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    group: salsa::Detached<Group, Db>,
    key: salsa::Detached<Key<'static>, Db>,
) -> usize {
    outside
        .session(db, |session| {
            {
                let arg = session.attach(group).unwrap();
                member::in_session(session, arg, key)
            }
            .unwrap()
        })
        .unwrap()
}

/// Cells each group reads, queries in each group, and how many of the cells both groups read.
const CELLS: usize = 200;
const MEMBERS: usize = 30;
const COMMON: usize = 40;

/// Two groups of cells and the key of each member: the members with an even key are of the first
/// group, the odd of the second. The first `COMMON` cells of each group are the same cells, then
/// each group has cells of its own: the edges of the first group's set are numbered one after another,
/// and the second's are the common ones and, after the first group's own, its own: a gap.
#[derive(serde::Serialize, serde::Deserialize)]
struct FixtureIds {
    groups: [u64; 2],
    cells: [Vec<u64>; 2],
    unread: u64,
}

struct Fixture {
    groups: [salsa::Detached<Group, Db>; 2],
    cells: [Vec<salsa::Detached<Cell, Db>>; 2],
    /// A cell no query reads.
    unread: salsa::Detached<Cell, Db>,
}

impl Fixture {
    fn new(outside: &mut salsa::Outside<Db>, db: &Db) -> Self {
        make_library(outside, db);
        let common: Vec<salsa::Detached<Cell, Db>> = (0..COMMON)
            .map(|n| make_handle!(outside, db, Cell, n))
            .collect();
        let cells = [0, 1].map(|group| {
            common
                .iter()
                .copied()
                .chain((COMMON..CELLS).map(|n| make_handle!(outside, db, Cell, group * 1000 + n)))
                .collect::<Vec<_>>()
        });
        let groups = [0, 1].map(|group| make_handle!(outside, db, Group, cells[group].clone()));
        Self {
            groups,
            cells,
            unread: make_handle!(outside, db, Cell, 5),
        }
    }

    /// What names the fixture's handles to a process that did not make them.
    fn ids(&self) -> FixtureIds {
        FixtureIds {
            groups: self.groups.map(|group| bits(&group)),
            cells: self
                .cells
                .each_ref()
                .map(|cells| cells.iter().map(bits).collect()),
            unread: bits(&self.unread),
        }
    }

    /// The fixture that `ids` names in the storage of this process, which restored what it was made in.
    fn of(outside: &mut salsa::Outside<Db>, db: &Db, ids: &FixtureIds) -> Self {
        Self {
            groups: ids
                .groups
                .map(|group| handle_of!(outside, db, Group, group)),
            cells: ids.cells.each_ref().map(|cells| {
                cells
                    .iter()
                    .map(|&cell| handle_of!(outside, db, Cell, cell))
                    .collect()
            }),
            unread: handle_of!(outside, db, Cell, ids.unread),
        }
    }

    /// Ask for every member of both groups, summing what each group answers.
    fn ask_all(&self, outside: &mut salsa::Outside<Db>, db: &Db) -> [usize; 2] {
        let mut answers = [0, 0];
        for n in 0..MEMBERS * 2 {
            let key = new_key(outside, db, n);
            answers[n % 2] += member_of(outside, db, self.groups[n % 2], key);
        }
        answers
    }
}

/// What a restored database is asked to change before its queries are asked for again.
#[derive(Clone, Copy, Debug)]
enum Change {
    /// A cell of the first group: every query of that group reaches it through the set.
    InTheFirstGroup,
    /// A cell of the second group.
    InTheSecondGroup,
    /// A cell both groups read: it is in both sets, as the start of one run in each.
    InTheCommonCells,
    /// The library's input, which every query reaches through the watermark in its set.
    InTheLibrary,
    /// A cell no query reads, made: no new revision, so no memo has anything to verify.
    NothingToSee,
    /// A cell no query reads, written: a new revision, so every memo has to be verified, and none
    /// finds anything it reads changed.
    InAnUnreadCell,
}

impl Change {
    /// The queries of each group this change makes compute again.
    fn reaches(self) -> [usize; 2] {
        match self {
            Self::InTheFirstGroup => [MEMBERS, 0],
            Self::InTheSecondGroup => [0, MEMBERS],
            Self::InTheCommonCells | Self::InTheLibrary => [MEMBERS, MEMBERS],
            Self::NothingToSee | Self::InAnUnreadCell => [0, 0],
        }
    }
}

/// How many times the database is saved and restored before the changes.
#[derive(Clone, Copy, Debug)]
enum Trips {
    Once,
    /// Saved again after being restored, as a run that reuses a state and saves it does.
    Twice,
}

/// What the state is written in: text, which a test can read, or the binary format runs save in,
/// which counts the entries of a map before it reads them.
#[derive(Clone, Copy, Debug)]
enum Format {
    Json,
    MessagePack,
    JsonReader,
    MessagePackReader,
}

impl Format {
    const ALL: [Self; 4] = [
        Self::Json,
        Self::MessagePack,
        Self::JsonReader,
        Self::MessagePackReader,
    ];
}

/// What a database is saved as, in `format`.
fn save_in(outside: &mut salsa::Outside<Db>, db: &mut Db, format: Format) -> Vec<u8> {
    let saved = salsa::PersistenceExt::as_serialize(db, outside);
    match format {
        Format::Json | Format::JsonReader => serde_json::to_vec(&saved),
        Format::MessagePack | Format::MessagePackReader => {
            rmp_serde::to_vec(&saved).map_err(|error| serde::ser::Error::custom(error.to_string()))
        }
    }
    .unwrap_or_else(|error| panic!("serializing: {error}"))
}

/// The database that `saved` restores into, in the storage of this process: the readers hand the bytes over a few at a time.
fn restore_in(saved: &[u8], format: Format) -> (Db, salsa::Outside<Db>) {
    let (mut restored, mut outside) = Db::open();
    match format {
        Format::Json => salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut outside,
            &mut serde_json::Deserializer::from_str(
                std::str::from_utf8(saved).expect("json is text"),
            ),
        )
        .map_err(|error| error.to_string()),
        Format::MessagePack => salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut outside,
            &mut rmp_serde::Deserializer::from_read_ref(saved),
        )
        .map_err(|error| error.to_string()),
        Format::JsonReader => salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut outside,
            &mut serde_json::Deserializer::from_reader(std::io::BufReader::with_capacity(7, saved)),
        )
        .map_err(|error| error.to_string()),
        Format::MessagePackReader => salsa::PersistenceExt::deserialize(
            &mut restored,
            &mut outside,
            &mut rmp_serde::Deserializer::new(std::io::BufReader::with_capacity(7, saved)),
        )
        .map_err(|error| error.to_string()),
    }
    .unwrap_or_else(|error| panic!("deserializing in {format:?}: {error}"));
    (restored, outside)
}

/// What a stage tells the one after it: a handle names a slot of the storage it is made in, so what is carried is the ids.
#[derive(serde::Serialize, serde::Deserialize)]
struct Carry<E, R> {
    saved: Vec<u8>,
    fixture: Option<FixtureIds>,
    /// One, or none: a value that is itself nothing is not mistaken for none.
    made: Vec<E>,
    sizes: Vec<usize>,
    result: Vec<R>,
}

/// What a restored stage is told of the stages before it.
struct Before<'a, E> {
    /// What the first stage made of its fixture.
    made: &'a E,
    /// The bytes of each save so far.
    sizes: &'a [usize],
    /// The state this stage restored.
    saved: &'a [u8],
    /// Whether no stage follows: this one gives the result.
    last: bool,
}

/// A fixture made in one process, saved in `format`, and restored in a new one, `trips` times: the database restarts as a run that reuses
/// a state does, and each stage is in a process of its own, with a storage of its own.
/// `made` runs on the fixture as it is made, `restored` on each restored database before it is saved again, and `finish` on the last.
fn restarted<E, R>(
    test: &str,
    format: Format,
    trips: Trips,
    made: impl Fn(&mut salsa::Outside<Db>, &mut Db, &Fixture) -> E,
    restored: impl Fn(&mut salsa::Outside<Db>, &mut Db, &Fixture, &Before<'_, E>),
    finish: impl Fn(&mut salsa::Outside<Db>, &mut Db, &Fixture, &Before<'_, E>) -> R,
) -> R
where
    E: serde::Serialize + serde::de::DeserializeOwned,
    R: serde::Serialize + serde::de::DeserializeOwned,
{
    let stages = 1 + match trips {
        Trips::Once => 1,
        Trips::Twice => 2,
    };
    let carry = process::across_restarts::<Carry<E, R>>(test, stages, |index, before| {
        let Some(carry) = before else {
            let (mut db, mut outside) = Db::open();
            let fixture = Fixture::new(&mut outside, &db);
            let made = made(&mut outside, &mut db, &fixture);
            let saved = save_in(&mut outside, &mut db, format);
            return Carry {
                sizes: vec![saved.len()],
                saved,
                fixture: Some(fixture.ids()),
                made: vec![made],
                result: Vec::new(),
            };
        };
        let (made, ids) = (
            carry
                .made
                .into_iter()
                .next()
                .expect("the first stage made it"),
            carry.fixture.expect("the first stage made it"),
        );
        let (mut db, mut outside) = restore_in(&carry.saved, format);
        let fixture = Fixture::of(&mut outside, &db, &ids);
        let last = index + 1 == stages;
        let seen = Before {
            made: &made,
            sizes: &carry.sizes,
            saved: &carry.saved,
            last,
        };
        restored(&mut outside, &mut db, &fixture, &seen);
        if last {
            let result = finish(&mut outside, &mut db, &fixture, &seen);
            return Carry {
                saved: Vec::new(),
                fixture: None,
                made: Vec::new(),
                sizes: carry.sizes,
                result: vec![result],
            };
        }
        let saved = save_in(&mut outside, &mut db, format);
        let mut sizes = carry.sizes;
        sizes.push(saved.len());
        Carry {
            saved,
            fixture: Some(ids),
            made: vec![made],
            sizes,
            result: Vec::new(),
        }
    });
    carry
        .result
        .into_iter()
        .next()
        .expect("the last stage gives the result")
}

/// Every way of saving and restoring that a test runs its changes after.
fn all_ways() -> Vec<(Format, Trips)> {
    Format::ALL
        .into_iter()
        .flat_map(|format| [Trips::Once, Trips::Twice].map(|trips| (format, trips)))
        .collect()
}

fn executions() -> [usize; 2] {
    [
        MEMBER_EXECUTIONS[0].load(Ordering::SeqCst),
        MEMBER_EXECUTIONS[1].load(Ordering::SeqCst),
    ]
}

/// A restored database, after `trips`, given each of `changes` in turn and asked for every query
/// after each: the queries of each group that computed again for each change, and the answers.
fn after(
    test: &str,
    format: Format,
    trips: Trips,
    changes: &[Change],
) -> (Vec<[usize; 2]>, Vec<[usize; 2]>) {
    restarted(
        test,
        format,
        trips,
        |outside, db, fixture| fixture.ask_all(outside, db),
        |outside, db, fixture, before| {
            // Asking for every query makes each one verified, so each is saved again.
            assert_eq!(fixture.ask_all(outside, db), *before.made);
            if let [first, second] = before.sizes {
                // What a restored memo is saved as is what it was restored as: the sets stay sets.
                assert!(
                    *second <= first + first / 10,
                    "{format:?}: saved again, the state is {second} bytes against {first}"
                );
            }
        },
        |outside, restored, fixture, _| {
            let (mut computed, mut answers) = (Vec::new(), Vec::new());
            for (step, change) in changes.iter().enumerate() {
                let before = executions();
                match change {
                    Change::InTheFirstGroup => {
                        let cell = fixture.cells[0][CELLS / 2];
                        Cell::set_value(outside, cell, restored)
                            .unwrap()
                            .to(900_000 + step);
                    }
                    Change::InTheSecondGroup => {
                        let cell = fixture.cells[1][CELLS / 3];
                        Cell::set_value(outside, cell, restored)
                            .unwrap()
                            .to(800_000 + step);
                    }
                    Change::InTheCommonCells => {
                        let cell = fixture.cells[0][COMMON / 2];
                        Cell::set_value(outside, cell, restored)
                            .unwrap()
                            .to(600_000 + step);
                    }
                    Change::InTheLibrary => {
                        let hoisted0 = singleton!(outside, &*restored, Library);
                        Library::set_value(outside, hoisted0, restored)
                            .unwrap()
                            .to(700_000 + step);
                    }
                    Change::NothingToSee => {
                        make!(outside, &*restored, Cell, 7);
                    }
                    Change::InAnUnreadCell => {
                        Cell::set_value(outside, fixture.unread, restored)
                            .unwrap()
                            .to(8_000 + step);
                    }
                }
                let actual = fixture.ask_all(outside, restored);
                let expected = [0, 1].map(|group| {
                    let total = fixture.cells[group]
                        .iter()
                        .map(|&cell| cell_value(outside, restored, cell))
                        .sum::<usize>()
                        + library_value(outside, restored);
                    (0..MEMBERS * 2)
                        .filter(|n| n % 2 == group)
                        .map(|n| total + n)
                        .sum::<usize>()
                });
                assert_eq!(actual, expected, "{format:?}, {trips:?}, {change:?}");
                answers.push(actual);
                let now = executions();
                computed.push([now[0] - before[0], now[1] - before[1]]);
            }
            (computed, answers)
        },
    )
}

#[test]
fn what_a_change_reaches_through_a_shared_set_is_computed_again_and_nothing_else() {
    const TEST: &str =
        "what_a_change_reaches_through_a_shared_set_is_computed_again_and_nothing_else";
    let mut params = Vec::new();
    for (format, trips) in all_ways() {
        for change in [
            Change::InTheFirstGroup,
            Change::InTheSecondGroup,
            Change::InTheCommonCells,
            Change::InTheLibrary,
            Change::NothingToSee,
            Change::InAnUnreadCell,
        ] {
            params.push((format, trips, change));
        }
    }
    let results = process::each(TEST, &params, |&(format, trips, change)| {
        after(TEST, format, trips, &[change]).0
    });
    for ((format, trips, change), computed) in params.into_iter().zip(results) {
        assert_eq!(
            computed,
            vec![change.reaches()],
            "{format:?}, {trips:?}, {change:?}: the queries that read what changed computed \
             again, and only those"
        );
    }
}

#[test]
fn a_change_after_another_is_noticed_by_what_was_verified_in_between() {
    const TEST: &str = "a_change_after_another_is_noticed_by_what_was_verified_in_between";
    // The memos the first change did not reach are verified again at the revision it made; the
    // second change must still reach them, and must not reach what the first already recomputed
    // and the second does not touch.
    let changes = [
        Change::InTheFirstGroup,
        Change::InTheSecondGroup,
        Change::NothingToSee,
        Change::InTheSecondGroup,
        Change::InAnUnreadCell,
        Change::InTheCommonCells,
        Change::InTheLibrary,
    ];
    let ways = all_ways();
    let results = process::each(TEST, &ways, |&(format, trips)| {
        after(TEST, format, trips, &changes)
    });
    for ((format, trips), (computed, answers)) in ways.into_iter().zip(results) {
        let expected: Vec<[usize; 2]> = changes.iter().map(|change| change.reaches()).collect();
        assert_eq!(
            computed, expected,
            "{format:?}, {trips:?}: each change reached what read it"
        );
        // The answers moved exactly when something that was read did.
        for (step, change) in changes.iter().enumerate() {
            if step > 0 {
                let moved = answers[step] != answers[step - 1];
                assert_eq!(
                    moved,
                    !matches!(change, Change::NothingToSee | Change::InAnUnreadCell),
                    "{trips:?}, step {step} ({change:?}): the answers {} when they should {}",
                    if moved { "moved" } else { "stood" },
                    if moved { "stand" } else { "move" }
                );
            }
        }
    }
}

#[cfg(feature = "statistics")]
#[test]
fn memos_that_read_the_same_cells_do_not_each_take_a_copy_of_them() {
    // The process restoring has done nothing else, so what it counts is what restoring gave.
    let given = restarted(
        "memos_that_read_the_same_cells_do_not_each_take_a_copy_of_them",
        Format::Json,
        Trips::Once,
        |outside, db, fixture| {
            fixture.ask_all(outside, db);
        },
        |_, _, _, _| {},
        |_, restored, _, _| salsa::edges_expanded(&*restored),
    );
    // A memo is given a reference to its group's set, and what it reads itself: not a copy of
    // the set's CELLS edges. Copies would be CELLS for each of the 2 x MEMBERS queries.
    let copies = (2 * MEMBERS * CELLS) as u64;
    assert!(
        given < copies / 10,
        "restoring gave memos {given} edges, where copies of their sets are {copies}"
    );
}

#[cfg(feature = "statistics")]
/// What `set_verifications` counted since `before`: references verified and sets checked.
fn set_work_since(outside: &salsa::Outside<Db>, before: (u64, u64, u64)) -> (u64, u64) {
    let now = outside.statistics().set_verifications();
    (now.0 - before.0, now.1 - before.1)
}

#[cfg(feature = "statistics")]
#[test]
fn a_set_is_checked_once_for_all_the_memos_that_share_it_in_a_revision() {
    let (references, checks, unchecked) = restarted(
        "a_set_is_checked_once_for_all_the_memos_that_share_it_in_a_revision",
        Format::Json,
        Trips::Once,
        |outside, db, fixture| {
            fixture.ask_all(outside, db);
        },
        |_, _, _, _| {},
        |outside, restored, fixture, _| {
            // Nothing changed since the save, so no memo is verified by looking at its dependencies at
            // all: the sets are not checked.
            let before = outside.statistics().set_verifications();
            fixture.ask_all(outside, restored);
            let unchecked = set_work_since(outside, before);

            // After a change, every memo has to be verified: each refers to its group's set, and the two
            // sets are checked once each between all the memos, and a change inside one is found.
            let cell = fixture.cells[0][CELLS / 2];
            Cell::set_value(outside, cell, restored)
                .unwrap()
                .to(424_242);
            let before = outside.statistics().set_verifications();
            fixture.ask_all(outside, restored);
            let (references, checks) = set_work_since(outside, before);
            (references, checks, unchecked)
        },
    );
    assert_eq!(
        unchecked,
        (0, 0),
        "a restore nothing changed after is not verified through its sets"
    );
    let memos = (2 * MEMBERS) as u64;
    assert!(
        references >= memos,
        "each of the {memos} memos had its set verified: {references}"
    );
    assert!(
        (1..=4).contains(&checks),
        "{references} references to 2 sets checked the sets {checks} times"
    );
}

/// Every ingredient's sets in a saved state, each as the runs it is saved as.
fn saved_sets(saved: &str) -> Vec<Vec<(u64, u64)>> {
    fn walk(value: &serde_json::Value, found: &mut Vec<Vec<(u64, u64)>>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(serde_json::Value::Array(sets)) = map.get("sets") {
                    for set in sets {
                        let runs = set
                            .as_array()
                            .map(|runs| {
                                runs.iter()
                                    .filter_map(|run| {
                                        let run = run.as_array()?;
                                        Some((run.first()?.as_u64()?, run.get(1)?.as_u64()?))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                        found.push(runs);
                    }
                }
                map.values().for_each(|value| walk(value, found));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|value| walk(value, found)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(saved) {
        walk(&value, &mut found);
    }
    found
}

#[test]
fn what_the_memos_share_is_saved_as_runs_of_positions_not_as_edges() {
    let sets = restarted(
        "what_the_memos_share_is_saved_as_runs_of_positions_not_as_edges",
        Format::Json,
        Trips::Once,
        |outside, db, fixture| {
            fixture.ask_all(outside, db);
        },
        |_, _, _, _| {},
        |_, _, _, before| saved_sets(std::str::from_utf8(before.saved).expect("json is text")),
    );
    // The two groups' sets: the cells each reads (hundreds of them, in a few runs of consecutive positions)
    // and the few other edges they share between them, which fall where the edges' keys put them (the
    // positions are in the order of the edges themselves, so that an ingredient whose sets have not changed
    // saves the same bytes however the others were walked). A run for every edge would be hundreds.
    let runs: Vec<usize> = sets.iter().map(Vec::len).collect();
    assert!(
        runs.len() == 2 && runs.iter().all(|runs| *runs <= 3),
        "the sets are saved as runs of positions: {sets:?}"
    );
    let edges: u64 = sets.iter().flatten().map(|(_, length)| length).sum();
    assert!(
        edges >= 2 * CELLS as u64,
        "the runs stand for the cells each group reads, {edges} edges"
    );
}

/// What verifying the persisted memos before a save reported, from its events: how many memos,
/// how many were already current, and how many were found unchanged and changed by walking what
/// they read, and how many were verified from the flatten.
#[derive(Default, Clone)]
struct Verified(Arc<Mutex<Vec<[u64; 5]>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Verified {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        #[derive(Default)]
        struct Fields {
            member: bool,
            from_the_flatten: bool,
            counts: [u64; 5],
        }
        impl tracing::field::Visit for Fields {
            fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                match field.name() {
                    "memos" => self.counts[0] = value,
                    "already_current" => self.counts[1] = value,
                    "unchanged_after_walking" => self.counts[2] = value,
                    "changed_and_run_again" => self.counts[3] = value,
                    "verified_from_the_flatten" => {
                        self.counts[4] = value;
                        self.from_the_flatten = true;
                    }
                    _ => {}
                }
            }
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "ingredient" {
                    self.member = value == "member";
                }
            }
            fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        // The memos the flatten looked at are not the memos walking verified: count them once.
        if fields.from_the_flatten {
            fields.counts[0] = 0;
        }
        if fields.member
            && let Ok(mut all) = self.0.lock()
        {
            all.push(fields.counts);
        }
    }
}

/// How the memos are verified.
#[derive(Clone, Copy, Debug)]
enum How {
    /// By walking what each reads, as every memo was.
    ByWalkingOnly,
    /// By what flattening their dependencies shows first, and by walking for the rest.
    FlattenFirst,
}

/// What verifying the memos of `member` in `parts` parts, each on a thread of its own, reports
/// after `change` (the counts of every part added up), and how many queries then computed again
/// when every one was asked for.
fn verified_after(change: Change, parts: usize, how: How) -> ([u64; 5], usize) {
    let verified = Verified::default();
    let subscriber = tracing_subscriber::registry().with(verified.clone());
    let dispatch = tracing::Dispatch::new(subscriber);
    let _guard = tracing::dispatcher::set_default(&dispatch);
    let (mut db, mut outside) = Db::open();
    let fixture = Fixture::new(&mut outside, &db);
    fixture.ask_all(&mut outside, &db);
    match change {
        Change::InTheFirstGroup => {
            let cell = fixture.cells[0][CELLS / 2];
            Cell::set_value(&mut outside, cell, &mut db)
                .unwrap()
                .to(31_337);
        }
        Change::NothingToSee => {
            make!(outside, &db, Cell, 7);
        }
        Change::InAnUnreadCell => {
            Cell::set_value(&mut outside, fixture.unread, &mut db)
                .unwrap()
                .to(31_338);
        }
        other => panic!("{other:?} is not one this test makes"),
    }
    let before = executions();
    if let How::FlattenFirst = how {
        salsa::PersistenceExt::verify_persisted_memos_by_closure_part(&db, &mut outside, 0, 1);
    }
    let handles: Vec<(Db, salsa::Outside<Db>)> = (0..parts)
        .map(|_| (db.clone(), outside.another()))
        .collect();
    std::thread::scope(|scope| {
        for (part, (handle, mut outside)) in handles.into_iter().enumerate() {
            let dispatch = dispatch.clone();
            scope.spawn(move || {
                tracing::dispatcher::with_default(&dispatch, || {
                    salsa::PersistenceExt::verify_persisted_memos_part(
                        &handle,
                        &mut outside,
                        part,
                        parts,
                    );
                });
            });
        }
    });
    fixture.ask_all(&mut outside, &db);
    let now = executions();
    let computed = (now[0] - before[0]) + (now[1] - before[1]);
    let total = verified
        .0
        .lock()
        .map(|all| {
            all.iter().fold([0u64; 5], |sum, counts| {
                [
                    sum[0] + counts[0],
                    sum[1] + counts[1],
                    sum[2] + counts[2],
                    sum[3] + counts[3],
                    sum[4] + counts[4],
                ]
            })
        })
        .unwrap_or_default();
    (total, computed)
}

/// Verifying in parts, on several threads, finds what verifying all at once does: the same memos
/// current, unchanged and changed, and the same queries computed again, whichever the change, so a
/// part that walks through what another has already walked is no more and no less sound.
#[test]
fn verifying_before_a_save_in_parts_finds_what_verifying_at_once_does() {
    const TEST: &str = "verifying_before_a_save_in_parts_finds_what_verifying_at_once_does";
    let members = 2 * MEMBERS as u64;
    let mut params = Vec::new();
    for change in [Change::InTheFirstGroup, Change::InAnUnreadCell] {
        for parts in [1, 2, 4, 7] {
            params.push((change, parts, How::ByWalkingOnly));
        }
    }
    let mut runs = process::each(TEST, &params, |&(change, parts, how)| {
        verified_after(change, parts, how)
    })
    .into_iter();
    for change in [Change::InTheFirstGroup, Change::InAnUnreadCell] {
        let (whole, whole_computed) = runs.next().expect("the run at once");
        assert_eq!(whole[0], members, "{change:?}: every memo is verified once");
        for parts in [2, 4, 7] {
            let (found, computed) = runs.next().expect("a run in parts");
            assert_eq!(
                found, whole,
                "{change:?}: in {parts} parts the memos were found {found:?}, at once {whole:?}"
            );
            assert_eq!(
                computed, whole_computed,
                "{change:?}: in {parts} parts {computed} queries computed again, at once {whole_computed}"
            );
        }
        // And what the change reaches, and only that, is what was found changed and computed again.
        let reached: usize = change.reaches().iter().sum();
        assert_eq!(
            whole[3] as usize, reached,
            "{change:?}: the memos found changed"
        );
        assert_eq!(
            whole_computed, reached,
            "{change:?}: the queries computed again"
        );
    }
}

/// What flattening a memo's dependencies shows is enough to verify it when nothing it covers
/// changed, and is not when something did: the memos of a group whose set has a changed cell are
/// left to be walked, found changed and computed again, as they are when only walked, and the
/// others are verified without a walk. Whichever the change and however the walk is split, the
/// memos found current, changed, and the queries computed again are those of walking alone.
#[test]
fn what_flattening_shows_verifies_a_memo_only_when_nothing_it_covers_changed() {
    const TEST: &str = "what_flattening_shows_verifies_a_memo_only_when_nothing_it_covers_changed";
    let members = 2 * MEMBERS as u64;
    let mut params = Vec::new();
    for change in [Change::InTheFirstGroup, Change::InAnUnreadCell] {
        params.push((change, 1, How::ByWalkingOnly));
        for parts in [1, 3] {
            params.push((change, parts, How::FlattenFirst));
        }
    }
    let mut runs = process::each(TEST, &params, |&(change, parts, how)| {
        verified_after(change, parts, how)
    })
    .into_iter();
    for change in [Change::InTheFirstGroup, Change::InAnUnreadCell] {
        let (walked, walked_computed) = runs.next().expect("the run by walking");
        for _ in [1, 3] {
            let (flattened, computed) = runs.next().expect("a run by the flatten");
            // Verified from the flatten: every memo no change reached.
            let reached = change.reaches().iter().sum::<usize>() as u64;
            assert_eq!(
                flattened[4],
                members - reached,
                "{change:?}: the memos no change reached are verified from the flatten"
            );
            // And the same memos are changed, and the same queries computed again.
            assert_eq!(
                flattened[3], walked[3],
                "{change:?}: the memos found changed"
            );
            assert_eq!(
                computed, walked_computed,
                "{change:?}: the queries computed again"
            );
            // What the flatten verified, walking finds already current.
            assert_eq!(
                flattened[1], flattened[4],
                "{change:?}: what the flatten verified is current when walking comes to it"
            );
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A query whose value has a saved fingerprint: what reads it depends on the fingerprint.
// ---------------------------------------------------------------------------------------------

/// Not persisted: how many cells of a group are large. A cell changing rarely changes this.
#[salsa::tracked(returns(copy))]
fn shape<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
) -> Result<usize, salsa::Stopped> {
    Ok(Group::cells_in(query.slotted(group), query)
        .iter()
        .filter(|&&cell| Cell::value_in(query.attach_slot(cell).unwrap(), query) >= LARGE)
        .count())
}

/// The value at which a cell is large.
const LARGE: usize = 10_000;

static SHAPE_FINGERPRINTED: AtomicUsize = AtomicUsize::new(0);

/// Persisted, and what `shape` is a fingerprint of: its value, a number being its own fingerprint.
#[salsa::tracked(returns(copy), persist)]
fn shape_fingerprint<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
) -> Result<usize, salsa::Stopped> {
    SHAPE_FINGERPRINTED.fetch_add(1, Ordering::SeqCst);
    Ok(*shape::in_query(query, group)?)
}

static SIZED_EXECUTIONS: AtomicUsize = AtomicUsize::new(0);

/// Persisted, and reads only the shape of its group: not the cells.
#[salsa::tracked(returns(copy), persist)]
fn sized<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
    key: salsa::Detached<Key<'static>, Db>,
) -> Result<usize, salsa::Stopped> {
    let key = query.attach::<Key<'static>>(key).unwrap();
    SIZED_EXECUTIONS.fetch_add(1, Ordering::SeqCst);
    Ok(*shape::in_query(query, group)? + *Key::n_in(query.slotted(key), query))
}

/// Whether `shape` is declared to have a saved fingerprint.
#[derive(Clone, Copy, Debug)]
enum Cutoff {
    /// It is: what read `shape` depends on the fingerprint.
    Registered,
    /// It is not: what read `shape` depends on every cell the shape was made from.
    NotRegistered,
}

/// What is written to a cell of the first group.
#[derive(Clone, Copy, Debug)]
enum Edit {
    /// A value that leaves the cell small: the shape is the same.
    LeavesTheShape,
    /// A value that makes the cell large: the shape is not the same.
    ChangesTheShape,
}

/// The queries asked for, for each of the groups.
fn ask_sizes(outside: &mut salsa::Outside<Db>, db: &Db, fixture: &Fixture) {
    for n in 0..MEMBERS * 2 {
        let key = new_key(outside, db, n);
        let group = fixture.groups[n % 2];
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(group).unwrap();
                    sized::in_session(session, arg, key)
                }
                .unwrap()
            })
            .unwrap();
    }
}

/// The fingerprints asked for, which a save needs to find before it can depend on them, and
/// which a restored run asks for before the memos that depend on them (so each is set up).
fn ask_fingerprints(outside: &mut salsa::Outside<Db>, db: &Db, fixture: &Fixture) {
    for group in fixture.groups {
        ask!(outside, db, shape_fingerprint, group);
    }
}

/// Declares `shape` to have a fingerprint, when `cutoff` says it has one.
fn declare(cutoff: Cutoff, outside: &mut salsa::Outside<Db>, db: &mut Db) {
    if let Cutoff::Registered = cutoff {
        assert!(
            salsa::PersistenceExt::register_cutoff(db, outside, "shape", "shape_fingerprint"),
            "both queries are there to be declared"
        );
    }
}

/// How many `sized` queries ran again after `edit`, in a database saved and restored `trips` times
/// in `format`, with `shape` declared as `cutoff` says.
fn sized_after(test: &str, cutoff: Cutoff, format: Format, trips: Trips, edit: Edit) -> usize {
    restarted(
        test,
        format,
        trips,
        |outside, db, fixture| {
            ask_sizes(outside, db, fixture);
            ask_fingerprints(outside, db, fixture);
            declare(cutoff, outside, db);
        },
        |outside, db, fixture, before| {
            declare(cutoff, outside, db);
            ask_fingerprints(outside, db, fixture);
            if !before.last {
                ask_sizes(outside, db, fixture);
            }
        },
        |outside, restored, fixture, _| {
            // Asking before the edit settles what is verified, which the edit must not be hidden behind.
            ask_sizes(outside, restored, fixture);
            let before = SIZED_EXECUTIONS.load(Ordering::SeqCst);
            let cell = fixture.cells[0][CELLS / 2];
            Cell::set_value(outside, cell, restored)
                .unwrap()
                .to(match edit {
                    Edit::LeavesTheShape => 7,
                    Edit::ChangesTheShape => LARGE + 1,
                });
            ask_sizes(outside, restored, fixture);
            SIZED_EXECUTIONS.load(Ordering::SeqCst) - before
        },
    )
}

#[test]
fn what_read_a_query_with_a_fingerprint_depends_on_the_fingerprint_and_not_on_what_it_read() {
    const TEST: &str =
        "what_read_a_query_with_a_fingerprint_depends_on_the_fingerprint_and_not_on_what_it_read";
    let mut params = Vec::new();
    for (format, trips) in all_ways() {
        for (cutoff, edit) in [
            // An edit that leaves the shape as it was: what read the shape does not run again, when
            // its fingerprint stands for it; and does, for every query of the group, when it does not.
            (Cutoff::Registered, Edit::LeavesTheShape),
            (Cutoff::NotRegistered, Edit::LeavesTheShape),
            // An edit that changes the shape: those that read it run again, with a fingerprint or not,
            // and only those of the group the cell is in.
            (Cutoff::Registered, Edit::ChangesTheShape),
            (Cutoff::NotRegistered, Edit::ChangesTheShape),
        ] {
            params.push((format, trips, cutoff, edit));
        }
    }
    let results = process::each(TEST, &params, |&(format, trips, cutoff, edit)| {
        sized_after(TEST, cutoff, format, trips, edit)
    });
    for ((format, trips, cutoff, edit), ran) in params.into_iter().zip(results) {
        let expected = match (cutoff, edit) {
            (Cutoff::Registered, Edit::LeavesTheShape) => 0,
            _ => MEMBERS,
        };
        assert_eq!(
            ran, expected,
            "{format:?}, {trips:?}, {cutoff:?}, {edit:?}: the shape's fingerprint says what read it runs again only if the shape changed, \
             and without a fingerprint every query of the group read the cell"
        );
    }
}

/// Which groups' fingerprints were asked for before the save.
#[derive(Clone, Copy, Debug)]
enum Asked {
    BothGroups,
    /// Only the first group's: the second has none for a save to depend on.
    TheFirstGroupsOnly,
}

/// How many `sized` queries ran again after an edit to a cell of the second group that leaves its
/// shape as it was, in a database saved and restored in `format` with `asked` fingerprints.
fn sized_after_an_edit_to_the_second_group(test: &str, asked: Asked, format: Format) -> usize {
    let register = |outside: &mut salsa::Outside<Db>, db: &mut Db| {
        assert!(salsa::PersistenceExt::register_cutoff(
            db,
            outside,
            "shape",
            "shape_fingerprint"
        ));
    };
    restarted(
        test,
        format,
        Trips::Once,
        |outside, db, fixture| {
            ask_sizes(outside, db, fixture);
            match asked {
                Asked::BothGroups => ask_fingerprints(outside, db, fixture),
                Asked::TheFirstGroupsOnly => {
                    ask!(outside, db, shape_fingerprint, fixture.groups[0]);
                }
            }
            register(outside, db);
        },
        |outside, db, fixture, _| {
            register(outside, db);
            ask_fingerprints(outside, db, fixture);
        },
        |outside, restored, fixture, _| {
            ask_sizes(outside, restored, fixture);
            let before = SIZED_EXECUTIONS.load(Ordering::SeqCst);
            let cell = fixture.cells[1][CELLS / 2];
            Cell::set_value(outside, cell, restored).unwrap().to(7);
            ask_sizes(outside, restored, fixture);
            SIZED_EXECUTIONS.load(Ordering::SeqCst) - before
        },
    )
}

#[test]
fn a_query_with_no_fingerprint_asked_for_is_walked_through_and_not_depended_on() {
    const TEST: &str =
        "a_query_with_no_fingerprint_asked_for_is_walked_through_and_not_depended_on";
    let params: Vec<(Asked, Format)> = Format::ALL
        .into_iter()
        .flat_map(|format| {
            [Asked::BothGroups, Asked::TheFirstGroupsOnly].map(|asked| (asked, format))
        })
        .collect();
    let results = process::each(TEST, &params, |&(asked, format)| {
        sized_after_an_edit_to_the_second_group(TEST, asked, format)
    });
    for ((asked, format), ran) in params.into_iter().zip(results) {
        match asked {
            Asked::BothGroups => assert_eq!(
                ran, 0,
                "{format:?}: the second group has a fingerprint, which the edit did not change"
            ),
            Asked::TheFirstGroupsOnly => assert_eq!(
                ran, MEMBERS,
                "{format:?}: the second group has none, so its queries depend on the cells they read, \
                 through the shape, and not on a fingerprint that is not there"
            ),
        }
    }
}

/// What `shape` is, as a tracked struct a query made and others read a field of, as the
/// definition map of a crate is read.
#[salsa::tracked(debug)]
struct Shaped<'db> {
    count: usize,
}

#[salsa::tracked(returns(copy))]
fn shaped<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
) -> Result<salsa::Detached<Shaped<'static>, Db>, salsa::Stopped> {
    let count = *shape::in_query(query, group)?;
    Ok({
        let made = Shaped::new_in(query, count).slotted().key();
        query.detach(made)
    })
}

#[salsa::tracked(returns(copy), persist)]
fn shaped_fingerprint<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
) -> Result<usize, salsa::Stopped> {
    let detached = *shaped::in_query(query, group)?;
    let shaped = query.attach::<Shaped<'static>>(detached).unwrap();
    Ok(*Shaped::count_in(query.slotted(shaped), query))
}

static READ_THROUGH_A_STRUCT: AtomicUsize = AtomicUsize::new(0);

/// Persisted, and reads the field of the tracked struct `shaped` makes.
#[salsa::tracked(returns(copy), persist)]
fn sized_through_a_struct<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    group: salsa::Branded<'db, 'b, Group>,
    key: salsa::Detached<Key<'static>, Db>,
) -> Result<usize, salsa::Stopped> {
    let key = query.attach::<Key<'static>>(key).unwrap();
    READ_THROUGH_A_STRUCT.fetch_add(1, Ordering::SeqCst);
    let detached = *shaped::in_query(query, group)?;
    let shaped = query.attach::<Shaped<'static>>(detached).unwrap();
    Ok(*Shaped::count_in(query.slotted(shaped), query) + *Key::n_in(query.slotted(key), query))
}

/// How many queries that read a tracked struct's field ran again after `edit`, with `shaped`
/// declared as `cutoff` says, in a database saved and restored in `format`.
fn read_through_a_struct_after(test: &str, cutoff: Cutoff, format: Format, edit: Edit) -> usize {
    let ask = |outside: &mut salsa::Outside<Db>, db: &Db, fixture: &Fixture| {
        for n in 0..MEMBERS * 2 {
            let key = new_key(outside, db, n);
            let group = fixture.groups[n % 2];
            outside
                .session(db, |session| {
                    {
                        let arg = session.attach(group).unwrap();
                        sized_through_a_struct::in_session(session, arg, key)
                    }
                    .unwrap()
                })
                .unwrap();
        }
        for group in fixture.groups {
            ask!(outside, db, shaped_fingerprint, group);
        }
    };
    let declare = |outside: &mut salsa::Outside<Db>, db: &mut Db| {
        if let Cutoff::Registered = cutoff {
            assert!(salsa::PersistenceExt::register_cutoff(
                db,
                outside,
                "shaped",
                "shaped_fingerprint"
            ));
        }
    };
    restarted(
        test,
        format,
        Trips::Once,
        |outside, db, fixture| {
            ask(outside, db, fixture);
            declare(outside, db);
        },
        |outside, db, fixture, _| {
            declare(outside, db);
            for group in fixture.groups {
                ask!(outside, db, shaped_fingerprint, group);
            }
        },
        |outside, restored, fixture, _| {
            ask(outside, restored, fixture);
            let before = READ_THROUGH_A_STRUCT.load(Ordering::SeqCst);
            let cell = fixture.cells[0][CELLS / 2];
            Cell::set_value(outside, cell, restored)
                .unwrap()
                .to(match edit {
                    Edit::LeavesTheShape => 7,
                    Edit::ChangesTheShape => LARGE + 1,
                });
            ask(outside, restored, fixture);
            READ_THROUGH_A_STRUCT.load(Ordering::SeqCst) - before
        },
    )
}

#[test]
fn a_query_read_through_a_tracked_struct_it_made_has_its_fingerprint_depended_on_too() {
    const TEST: &str =
        "a_query_read_through_a_tracked_struct_it_made_has_its_fingerprint_depended_on_too";
    let params: Vec<(Format, Cutoff, Edit)> = Format::ALL
        .into_iter()
        .flat_map(|format| {
            [
                (format, Cutoff::Registered, Edit::LeavesTheShape),
                (format, Cutoff::NotRegistered, Edit::LeavesTheShape),
                (format, Cutoff::Registered, Edit::ChangesTheShape),
                (format, Cutoff::NotRegistered, Edit::ChangesTheShape),
            ]
        })
        .collect();
    let results = process::each(TEST, &params, |&(format, cutoff, edit)| {
        read_through_a_struct_after(TEST, cutoff, format, edit)
    });
    for ((format, cutoff, edit), ran) in params.into_iter().zip(results) {
        let expected = match (cutoff, edit) {
            // The struct's field is as it was, and its fingerprint says so.
            (Cutoff::Registered, Edit::LeavesTheShape) => 0,
            // Without a fingerprint the field was made from every cell; and when it changed, what read it runs again.
            _ => MEMBERS,
        };
        assert_eq!(ran, expected, "{format:?}, {cutoff:?}, {edit:?}");
    }
}

/// How many `sized` queries ran after an edit to a restored database, and `None` when
/// verifying them panicked: they depend on `shape_fingerprint`, which nothing has called.
fn sized_after_a_restore(test: &str) -> Option<usize> {
    let register = |outside: &mut salsa::Outside<Db>, db: &mut Db| {
        assert!(salsa::PersistenceExt::register_cutoff(
            db,
            outside,
            "shape",
            "shape_fingerprint"
        ));
    };
    restarted(
        test,
        Format::MessagePack,
        Trips::Once,
        |outside, db, fixture| {
            ask_sizes(outside, db, fixture);
            ask_fingerprints(outside, db, fixture);
            register(outside, db);
        },
        |outside, db, _, _| register(outside, db),
        |outside, restored, fixture, _| {
            let before = SIZED_EXECUTIONS.load(Ordering::SeqCst);
            let cell = fixture.cells[0][CELLS / 2];
            Cell::set_value(outside, cell, restored).unwrap().to(7);
            let verified = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                ask_sizes(outside, restored, fixture);
            }));
            verified
                .ok()
                .map(|()| SIZED_EXECUTIONS.load(Ordering::SeqCst) - before)
        },
    )
}

#[test]
fn a_restored_memo_that_depends_on_a_query_nothing_has_called_is_verified_without_setup() {
    assert_eq!(
        sized_after_a_restore(
            "a_restored_memo_that_depends_on_a_query_nothing_has_called_is_verified_without_setup"
        ),
        Some(0),
        "a tracked function that nothing has called sets itself up when verification first reaches it"
    );
}
