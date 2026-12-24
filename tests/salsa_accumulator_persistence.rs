#![recursion_limit = "512"]
#![cfg(all(feature = "persistence", feature = "accumulator"))]

//! Persist native contributions without replacing their query graph or weakening
//! backdating, execution order, or DAG deduplication.

mod common;

use salsa::plumbing::AsId;
use salsa::{Accumulator, Database, Setter, Storage};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

trait Needs:
    salsa::Database
    + salsa::Identity<Is = Db>
    + TestDb
    + salsa::Has<State>
    + salsa::Has<Order>
    + salsa::Has<Diagnostic>
    + salsa::Has<Opaque>
    + salsa::Has<TransientDiagnostic>
    + salsa::Has<Key<'static>>
    + salsa::Has<Scratch<'static>>
    + salsa::Has<OwnedOutput<'static>>
    + salsa::Has<TransientKey<'static>>
    + salsa::Has<leaf>
    + salsa::Has<branch>
    + salsa::Has<keyed_leaf>
    + salsa::Has<keyed_branch>
    + salsa::Has<root>
    + salsa::Has<inspect_diagnostics>
    + salsa::Has<transient>
    + salsa::Has<flattened>
    + salsa::Has<forwarding>
    + salsa::Has<forwarded>
    + salsa::Has<variant_forwarded>
    + salsa::Has<variant_order>
    + salsa::Has<summary_forwarding>
    + salsa::Has<variant_restored>
    + salsa::Has<scalar_forwarding>
    + salsa::Has<scalar_variant>
    + salsa::Has<native_producer>
    + salsa::Has<native_forwarding>
    + salsa::Has<native_variant>
    + salsa::Has<guarded_variant>
    + salsa::Has<native_guarded_variant>
    + salsa::Has<unsaved_producer>
    + salsa::Has<unsaved_parent>
    + salsa::Has<cutoff_producer>
    + salsa::Has<producer_fingerprint>
    + salsa::Has<cutoff_parent>
    + salsa::Has<untracked_forwarding>
    + salsa::Has<untracked_parent>
    + salsa::Has<forwarding_with_outputs>
    + salsa::Has<specified_output>
    + salsa::Has<side_output_producer>
    + salsa::Has<side_output_variant>
    + salsa::Has<owned_specified>
    + salsa::Has<observe_output>
    + salsa::Has<output_owner>
    + salsa::Has<outputs_parent>
    + salsa::Has<keyed_forwarding>
    + salsa::Has<keyed_forwarded>
    + salsa::Has<plain_leaf>
    + salsa::Has<mixed>
    + salsa::Has<mixed_own>
    + salsa::Has<interruptible>
    + salsa::Has<cyclic>
    + salsa::Has<diagnostic_history_creator>
    + salsa::Has<diagnostic_history_root>
{
}

impl Needs for Db {}

#[salsa::input(persist, singleton)]
struct State {
    #[returns(copy)]
    bits: u32,
}

// Separate inputs ensure variant fingerprints for order do not also compare
// diagnostic-producing state that the parent only reads through its children.
#[salsa::input(persist, singleton)]
struct Order {
    #[returns(copy)]
    reversed: bool,
}

#[salsa::accumulator(persist)]
#[derive(Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Diagnostic(u32);

// Custom codecs do not require serde implementations on the accumulated type.
#[salsa::accumulator(persist(serialize = encode_opaque, deserialize = decode_opaque))]
struct Opaque(u32);

thread_local! {
    static ENCODED: Cell<usize> = const { Cell::new(0) };
    static DECODED: Cell<usize> = const { Cell::new(0) };
    static REJECT_DECODE: Cell<Option<u32>> = const { Cell::new(None) };
    static REJECT_ENCODE: Cell<bool> = const { Cell::new(false) };
}

fn encode_opaque<S: serde::Serializer>(value: &Opaque, serializer: S) -> Result<S::Ok, S::Error> {
    ENCODED.set(ENCODED.get() + 1);
    if REJECT_ENCODE.get() {
        return Err(serde::ser::Error::custom("test codec refused to encode"));
    }
    serde::Serialize::serialize(&value.0, serializer)
}

fn decode_opaque<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Opaque, D::Error> {
    DECODED.with(|count| count.set(count.get() + 1));
    let value = serde::Deserialize::deserialize(deserializer)?;
    if REJECT_DECODE.get() == Some(value) {
        return Err(serde::de::Error::custom("test codec refused to decode"));
    }
    Ok(Opaque(value))
}

#[salsa::accumulator]
struct TransientDiagnostic(u32);

trait TestDb: Database {
    fn record(&self, query: &'static str);
}

#[salsa::db(jars(State, Order, Diagnostic, Opaque, TransientDiagnostic, Key<'static>, Scratch<'static>, OwnedOutput<'static>, TransientKey<'static>, leaf, branch, keyed_leaf, keyed_branch, root, inspect_diagnostics, transient, flattened, forwarding, forwarded, variant_forwarded, variant_order, summary_forwarding, variant_restored, scalar_forwarding, scalar_variant, native_producer, native_forwarding, native_variant, guarded_variant, native_guarded_variant, unsaved_producer, unsaved_parent, cutoff_producer, producer_fingerprint, cutoff_parent, untracked_forwarding, untracked_parent, forwarding_with_outputs, specified_output, side_output_producer, side_output_variant, owned_specified, observe_output, output_owner, outputs_parent, keyed_forwarding, keyed_forwarded, plain_leaf, mixed, mixed_own, interruptible, cyclic, diagnostic_history_creator, diagnostic_history_root), spill(common::GlobalSpill))]
#[derive(Default, Clone)]
struct Db {
    storage: Storage<Self>,
    executed: Arc<Mutex<Vec<&'static str>>>,
}

impl Database for Db {}

/// The handle of a singleton input.
macro_rules! singleton {
    ($db:expr, $Struct:ident) => {{
        let db = &*$db;
        salsa::with_session(db, |session| {
            session
                .detach($Struct::get_in(session).unwrap().key())
                .to_db(db)
                .unwrap()
        })
        .unwrap()
    }};
}

/// A new struct, whose handle is not wanted.
macro_rules! make {
    ($db:expr, $Struct:ident $(, $arg:expr)*) => {
        salsa::with_session($db, |session| {
            $Struct::new_in(session $(, $arg)*);
        })
        .unwrap()
    };
}

/// What a query gives, asked of a database: the plain keys are admitted by the session.
macro_rules! ask {
    ($db:expr, $query:ident) => {
        salsa::with_session($db, |session| $query::in_session(session)).unwrap()
    };
    ($db:expr, $query:ident, $a:expr) => {{
        let a = $a;
        salsa::with_session($db, |session| {
            $query::in_session(session, session.adopt(a).unwrap())
        })
        .unwrap()
    }};
}

/// What a query accumulated, read in a session of the database.
macro_rules! accumulated {
    ($db:expr, $query:ident, $A:ty) => {
        salsa::with_session($db, |session| $query::accumulated_in::<$A, _>(session)).unwrap()
    };
    ($db:expr, $query:ident, $A:ty, $a:expr) => {{
        let a = $a;
        salsa::with_session($db, |session| {
            $query::accumulated_in::<$A, _>(session, session.adopt(a).unwrap())
        })
        .unwrap()
    }};
}

/// What a query accumulated, or the error that reading a payload gave.
macro_rules! try_accumulated {
    ($db:expr, $query:ident, $A:ty) => {
        salsa::with_session($db, |session| $query::try_accumulated_in::<$A, _>(session)).unwrap()
    };
    ($db:expr, $query:ident, $A:ty, $a:expr) => {{
        let a = $a;
        salsa::with_session($db, |session| {
            $query::try_accumulated_in::<$A, _>(session, session.adopt(a).unwrap())
        })
        .unwrap()
    }};
}

/// The interned key of a number, as the database holds it.
fn new_key(db: &Db, n: u32) -> Key<'_> {
    let db_ref = db;
    salsa::with_session(db, |session| {
        session
            .detach(Key::new_in(session, n).key())
            .to_db(db_ref)
            .unwrap()
    })
    .unwrap()
}

impl TestDb for Db {
    fn record(&self, query: &'static str) {
        self.executed.lock().unwrap().push(query);
    }
}

#[salsa::interned(persist)]
struct Key<'db> {
    n: u32,
}

#[salsa::tracked(persist, returns(copy))]
fn leaf<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> u32 {
    query.db().record("leaf");
    let n = *Key::n_in(query.slotted(key), query);
    if State::bits_in(State::get_in(query).unwrap(), query) & (1 << n) != 0 {
        Diagnostic(n).accumulate_in(query);
        Diagnostic(n + 10).accumulate_in(query);
        Opaque(n).accumulate_in(query);
    }
    0
}

#[salsa::tracked(persist, returns(copy))]
fn branch<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("branch");
    *leaf::in_query(query, Key::new_in(query, 0).key())
        + *leaf::in_query(query, Key::new_in(query, 1).key())
}

#[salsa::tracked(persist, returns(copy))]
fn keyed_leaf<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> u32 {
    let n = *Key::n_in(query.slotted(key), query);
    query.db().record(if n == 0 {
        "keyed_leaf_0"
    } else {
        "keyed_leaf_1"
    });
    let (bits, durability) = salsa::keyed::unrecorded(query.db(), || {
        State::bits_in(State::get_in(query).unwrap(), query)
    });
    let scope = if n == 0 {
        State::get_in(query).unwrap().id()
    } else {
        Order::get_in(query).unwrap().id()
    };
    salsa::keyed::read(query, scope, key.id(), durability);
    if bits & (1 << n) != 0 {
        Diagnostic(n + 20).accumulate_in(query);
    }
    0
}

#[salsa::tracked(persist, returns(copy))]
fn keyed_branch<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("keyed_branch");
    *keyed_leaf::in_query(query, Key::new_in(query, 0).key())
        + *keyed_leaf::in_query(query, Key::new_in(query, 1).key())
}

#[salsa::tracked(persist, returns(copy))]
fn root<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("root");
    Diagnostic(99).accumulate_in(query);
    // Call order decides contribution order.
    if Order::reversed_in(Order::get_in(query).unwrap(), query) {
        let leaf = *leaf::in_query(query, Key::new_in(query, 1).key());
        leaf + *branch::in_query(query)
    } else {
        let branch = *branch::in_query(query);
        branch + *leaf::in_query(query, Key::new_in(query, 1).key())
    }
}

#[salsa::tracked(returns(copy))]
fn inspect_diagnostics<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> usize {
    query.db().record("inspect_diagnostics");
    root::try_accumulated_in::<Diagnostic, _>(query)
        .unwrap()
        .len()
}

#[salsa::tracked(returns(copy))]
fn transient<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("transient");
    *branch::in_query(query)
}

#[salsa::tracked(persist, returns(copy))]
fn flattened<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("flattened");
    *transient::in_query(query)
}

#[salsa::tracked(returns(copy))]
fn forwarding<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("forwarding");
    // Call order decides contribution order.
    if Order::reversed_in(Order::get_in(query).unwrap(), query) {
        let leaf = *leaf::in_query(query, Key::new_in(query, 1).key());
        leaf + *transient::in_query(query)
    } else {
        let transient = *transient::in_query(query);
        transient + *leaf::in_query(query, Key::new_in(query, 1).key())
    }
}

#[salsa::tracked(persist, returns(copy))]
fn forwarded<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("forwarded");
    Diagnostic(90).accumulate_in(query);
    *forwarding::in_query(query) + *flattened::in_query(query)
}

// Its value changes with the order, so returning a kept result is observable
// independently of the equal-valued diagnostic producers below it.
#[salsa::tracked(persist, returns(copy))]
fn variant_forwarded<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    query.db().record("variant_forwarded");
    Diagnostic(90).accumulate_in(query);
    forwarding::in_query(query);
    Order::reversed_in(Order::get_in(query).unwrap(), query)
}

#[salsa::tracked(persist, returns(copy))]
fn variant_order<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    Order::reversed_in(Order::get_in(query).unwrap(), query)
}

#[salsa::tracked(returns(copy))]
fn summary_forwarding<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    let reversed = *variant_order::in_query(query);
    if reversed {
        leaf::in_query(query, Key::new_in(query, 1).key());
        branch::in_query(query);
    } else {
        branch::in_query(query);
        leaf::in_query(query, Key::new_in(query, 1).key());
    }
    reversed
}

#[salsa::tracked(persist, returns(copy))]
fn variant_restored<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    query.db().record("variant_restored");
    Diagnostic(90).accumulate_in(query);
    *summary_forwarding::in_query(query)
}

#[salsa::tracked(returns(copy))]
fn scalar_forwarding<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    let reversed = *variant_order::in_query(query);
    let changed = State::bits_in(State::get_in(query).unwrap(), query) != 0;
    if changed {
        Diagnostic(88).accumulate_in(query);
    }
    reversed
}

#[salsa::tracked(persist, returns(copy))]
fn scalar_variant<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    query.db().record("scalar_variant");
    Diagnostic(90).accumulate_in(query);
    *scalar_forwarding::in_query(query)
}

// Neither the return value nor the generated multi-argument tuple has a codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeValue;

#[salsa::tracked(returns(copy))]
fn native_producer<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Detached<Key<'static>, Db>,
    offset: u32,
) -> NativeValue {
    let key = query.attach::<Key<'static>>(key).unwrap();
    let n = *Key::n_in(query.slotted(key), query) + offset;
    query.db().record(if n == 0 {
        "native_producer_0"
    } else {
        "native_producer_1"
    });
    let base = if Order::reversed_in(Order::get_in(query).unwrap(), query) {
        60
    } else {
        70
    };
    if State::bits_in(State::get_in(query).unwrap(), query) & (1 << n) != 0 {
        Diagnostic(base + n).accumulate_in(query);
        Opaque(base + n).accumulate_in(query);
        TransientDiagnostic(base + n).accumulate_in(query);
    }
    forwarding::in_query(query);
    NativeValue
}

#[salsa::tracked(returns(copy))]
fn native_forwarding<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    native_producer::in_query(query, query.detach(Key::new_in(query, 0).key()), 0);
    native_producer::in_query(query, query.detach(Key::new_in(query, 1).key()), 0);
    0
}

#[salsa::tracked(persist, returns(copy))]
fn native_variant<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    query.db().record("native_variant");
    Diagnostic(90).accumulate_in(query);
    let reversed = Order::reversed_in(Order::get_in(query).unwrap(), query);
    if reversed {
        native_producer::in_query(query, query.detach(Key::new_in(query, 1).key()), 0);
        native_forwarding::in_query(query);
    } else {
        native_forwarding::in_query(query);
        native_producer::in_query(query, query.detach(Key::new_in(query, 1).key()), 0);
    }
    reversed
}

#[salsa::tracked(persist, returns(copy))]
fn guarded_variant<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> bool {
    query.db().record("guarded_variant");
    match *Key::n_in(query.slotted(key), query) {
        0 => *unsaved_producer::in_query(query),
        1 => *untracked_forwarding::in_query(query),
        2 => *forwarding_with_outputs::in_query(query),
        3 => *cutoff_producer::in_query(query, State::get_in(query).unwrap().key()),
        4 => {
            TransientDiagnostic(80).accumulate_in(query);
            *forwarding::in_query(query)
        }
        _ => unreachable!(),
    };
    Order::reversed_in(Order::get_in(query).unwrap(), query)
}

// A native own payload must not mask an unsupported child graph. Payload and
// contributor replay are separate requirements even when only one is reported.
#[salsa::tracked(persist, returns(copy))]
fn native_guarded_variant<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> bool {
    query.db().record("native_guarded_variant");
    TransientDiagnostic(80).accumulate_in(query);
    match *Key::n_in(query.slotted(key), query) {
        0 => {
            query.db().report_untracked_read();
            *transient::in_query(query)
        }
        1 => *untracked_forwarding::in_query(query),
        2 => *forwarding_with_outputs::in_query(query),
        3 => *cutoff_producer::in_query(query, State::get_in(query).unwrap().key()),
        _ => unreachable!(),
    };
    Order::reversed_in(Order::get_in(query).unwrap(), query)
}

#[salsa::tracked(returns(copy))]
fn unsaved_producer<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("unsaved_producer");
    if State::bits_in(State::get_in(query).unwrap(), query) != 0 {
        Diagnostic(50).accumulate_in(query);
    }
    *transient::in_query(query)
}

#[salsa::tracked(persist, returns(copy))]
fn unsaved_parent<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("unsaved_parent");
    *unsaved_producer::in_query(query)
}

#[salsa::tracked(returns(copy))]
fn cutoff_producer<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    state: salsa::Branded<'db, 'b, State>,
) -> u32 {
    query.db().record("cutoff_producer");
    if State::bits_in(query.slotted(state), query) != 0 {
        Diagnostic(50).accumulate_in(query);
    }
    *transient::in_query(query)
}

#[salsa::tracked(persist, returns(copy))]
fn producer_fingerprint<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    state: salsa::Branded<'db, 'b, State>,
) -> u32 {
    *cutoff_producer::in_query(query, state)
}

#[salsa::tracked(persist, returns(copy))]
fn cutoff_parent<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("cutoff_parent");
    *cutoff_producer::in_query(query, State::get_in(query).unwrap().key())
}

#[salsa::tracked(returns(copy))]
fn untracked_forwarding<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("untracked_forwarding");
    query.db().report_untracked_read();
    *transient::in_query(query)
}

#[salsa::tracked(persist, returns(copy))]
fn untracked_parent<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("untracked_parent");
    *untracked_forwarding::in_query(query)
}

#[salsa::tracked]
struct Scratch<'db> {
    n: u32,
}

#[salsa::tracked(returns(copy))]
fn forwarding_with_outputs<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("forwarding_with_outputs");
    let scratch = Scratch::new_in(query, 0);
    specified_output::specify_in(query, scratch, 1);
    *transient::in_query(query)
}

#[salsa::tracked(specify, returns(copy))]
fn specified_output<'db, 'b>(
    _query: &salsa::Query<'db, 'b, impl Needs>,
    _scratch: salsa::Branded<'db, 'b, Scratch<'db>>,
) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn side_output_producer<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Detached<Key<'static>, Db>,
    offset: u32,
) -> salsa::Detached<Scratch<'static>, Db> {
    let key = query.attach::<Key<'static>>(key).unwrap();
    query.db().record("side_output_producer");
    let n = *Key::n_in(query.slotted(key), query) + offset;
    let base = if Order::reversed_in(Order::get_in(query).unwrap(), query) {
        60
    } else {
        70
    };
    let bits = State::bits_in(State::get_in(query).unwrap(), query);
    let scratch = Scratch::new_in(query, base + n);
    specified_output::specify_in(query, scratch, bits + n);
    if bits & (1 << n) != 0 {
        Diagnostic(base + n).accumulate_in(query);
        TransientDiagnostic(base + n).accumulate_in(query);
    }
    transient::in_query(query);
    query.detach(scratch.slotted().key())
}

#[salsa::tracked(persist, returns(copy))]
fn side_output_variant<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> bool {
    query.db().record("side_output_variant");
    Diagnostic(90).accumulate_in(query);
    let reversed = Order::reversed_in(Order::get_in(query).unwrap(), query);
    for n in if reversed { [1, 0] } else { [0, 1] } {
        side_output_producer::in_query(query, query.detach(Key::new_in(query, n).key()), 0);
    }
    reversed
}

#[salsa::tracked(persist)]
struct OwnedOutput<'db> {
    #[returns(copy)]
    name: u32,
    #[tracked]
    #[returns(copy)]
    value: u32,
}

#[salsa::tracked(specify, returns(copy))]
fn owned_specified<'db, 'b>(
    _query: &salsa::Query<'db, 'b, impl Needs>,
    _output: salsa::Branded<'db, 'b, OwnedOutput<'db>>,
) -> u32 {
    0
}

#[salsa::tracked(returns(copy))]
fn observe_output<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    output: salsa::Branded<'db, 'b, OwnedOutput<'db>>,
) -> u32 {
    query.db().record("observe_output");
    TransientDiagnostic(100 + OwnedOutput::value_in(query.slotted(output), query))
        .accumulate_in(query);
    0
}

#[salsa::tracked(persist, returns(copy))]
fn output_owner<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> (bool, salsa::Detached<OwnedOutput<'static>, Db>) {
    query.db().record("output_owner");
    let mode = *Key::n_in(query.slotted(key), query);
    let reversed = Order::reversed_in(Order::get_in(query).unwrap(), query);
    Diagnostic(90).accumulate_in(query);
    // Exercise both codec-free and fully persistable own contributions.
    if mode != 4 {
        TransientDiagnostic(91).accumulate_in(query);
    }
    if reversed {
        leaf::in_query(query, Key::new_in(query, 1).key());
        transient::in_query(query);
    } else {
        transient::in_query(query);
        leaf::in_query(query, Key::new_in(query, 1).key());
    }
    let output = OwnedOutput::new_in(
        query,
        if mode == 2 { u32::from(reversed) } else { 0 },
        if mode == 1 && reversed { 8 } else { 7 },
    );
    if (mode == 5 && reversed) || (mode == 6 && !reversed) {
        // This output is not held by the return value. Both adding and dropping
        // it must reject reuse even when the returned output is unchanged.
        OwnedOutput::new_in(query, 99, 7);
    }
    if mode == 3 {
        owned_specified::specify_in(query, output, u32::from(reversed));
    }
    if matches!(mode, 0 | 1) {
        observe_output::in_query(query, output.slotted().key());
    }
    (reversed, query.detach(output.slotted().key()))
}

#[salsa::tracked(persist, returns(copy))]
fn outputs_parent<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("outputs_parent");
    *forwarding_with_outputs::in_query(query)
}

#[salsa::interned]
struct TransientKey<'db> {
    n: u32,
}

#[salsa::tracked(returns(copy))]
fn keyed_forwarding<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, TransientKey<'db>>,
) -> u32 {
    query.db().record("keyed_forwarding");
    let n = *TransientKey::n_in(query.slotted(key), query);
    *leaf::in_query(query, Key::new_in(query, n).key())
}

#[salsa::tracked(persist, returns(copy))]
fn keyed_forwarded<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("keyed_forwarded");
    *keyed_forwarding::in_query(query, TransientKey::new_in(query, 0).key())
}

#[salsa::tracked(persist, returns(copy))]
fn plain_leaf<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("plain_leaf");
    if State::bits_in(State::get_in(query).unwrap(), query) != 0 {
        TransientDiagnostic(7).accumulate_in(query);
    }
    0
}

#[salsa::tracked(persist, returns(copy))]
fn mixed<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("mixed");
    Diagnostic(88).accumulate_in(query);
    *plain_leaf::in_query(query)
}

#[salsa::tracked(persist, returns(copy))]
fn mixed_own<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("mixed_own");
    Diagnostic(80).accumulate_in(query);
    TransientDiagnostic(State::bits_in(State::get_in(query).unwrap(), query)).accumulate_in(query);
    0
}

/// The name and the value of an output that `output_owner` made.
fn output_fields(db: &Db, output: salsa::Detached<OwnedOutput<'static>, Db>) -> (u32, u32) {
    salsa::with_session(db, |session| {
        let output = session.attach::<OwnedOutput<'static>>(output).unwrap();
        let output = session.slotted(output);
        (
            OwnedOutput::name_in(output, session),
            OwnedOutput::value_in(output, session),
        )
    })
    .unwrap()
}

/// What the state input holds.
fn bits_of(db: &Db) -> u32 {
    salsa::with_session(db, |session| {
        State::bits_in(State::get_in(session).unwrap(), session)
    })
    .unwrap()
}

fn new_db(bits: u32) -> Db {
    let db = Db::default();
    make!(&db, State, bits);
    make!(&db, Order, false);
    db
}

fn diagnostics(db: &Db) -> Vec<u32> {
    accumulated!(db, root, Diagnostic)
        .iter()
        .map(|d| d.0)
        .collect()
}

/// Saves a database and ends it, so that the one restored from the save is the only storage of its type alive.
fn save_closing(mut db: Db) -> String {
    save(&mut db)
}

fn save(db: &mut Db) -> String {
    salsa::PersistenceExt::verify_persisted_memos(db);
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(db)).unwrap()
}

fn restore(text: &str) -> Db {
    let mut db = Db::default();
    salsa::PersistenceExt::deserialize(&mut db, &mut serde_json::Deserializer::from_str(text))
        .unwrap();
    db
}

#[test]
fn accumulator_codecs_do_not_shadow_serde_methods() {
    use serde::{Deserialize, Serialize};

    let mut bytes = Vec::new();
    Diagnostic::serialize(&Diagnostic(7), &mut serde_json::Serializer::new(&mut bytes)).unwrap();
    let value = Diagnostic::deserialize(&mut serde_json::Deserializer::from_slice(&bytes)).unwrap();
    assert_eq!(value, Diagnostic(7));
}

#[test]
fn restore_reuses_contributions_in_execution_order_with_dag_deduplication() {
    let db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    let mut db = restore(&save_closing(db));
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
    singleton!(&db, Order).set_reversed(&mut db).to(true);
    assert_eq!(diagnostics(&db), [99, 1, 11, 0, 10]);
    assert_eq!(*db.executed.lock().unwrap(), ["root"]);
}

#[test]
fn custom_payloads_decode_once_on_first_accumulated_read() {
    let db = new_db(3);
    ask!(&db, root);
    let mut db = restore(&save_closing(db));
    DECODED.with(|count| count.set(0));
    ask!(&db, root);
    diagnostics(&db);
    let again = save(&mut db);
    DECODED.with(|count| assert_eq!(count.get(), 0));
    for _ in 0..2 {
        assert_eq!(
            accumulated!(&db, root, Opaque)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            [0, 1]
        );
    }
    DECODED.with(|count| assert_eq!(count.get(), 2));
    assert_eq!(save(&mut db), again);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn codec_errors_report_the_read_call_site_through_tracked_helpers() {
    #[track_caller]
    fn inner(session: &salsa::Session<'_, '_, Db>) -> salsa::AccumulatorReadError {
        root::try_accumulated_in::<Opaque, _>(session)
            .err()
            .unwrap()
    }

    #[track_caller]
    fn outer(session: &salsa::Session<'_, '_, Db>) -> salsa::AccumulatorReadError {
        inner(session)
    }

    fn untracked(session: &salsa::Session<'_, '_, Db>) -> (salsa::AccumulatorReadError, u32) {
        let line = line!() + 1;
        let error = outer(session);
        (error, line)
    }

    let db = new_db(3);
    ask!(&db, root);
    let db = restore(&save_closing(db));
    REJECT_DECODE.set(Some(1));
    let errors = salsa::with_session(&db, |session| {
        let direct_line = line!() + 1;
        let direct = root::try_accumulated_in::<Opaque, _>(session)
            .err()
            .unwrap();
        let forwarded_line = line!() + 1;
        let forwarded = outer(session);
        let (bounded, bounded_line) = untracked(session);
        [
            (direct, direct_line),
            (forwarded, forwarded_line),
            (bounded, bounded_line),
        ]
    })
    .unwrap();
    REJECT_DECODE.set(None);

    for (error, line) in errors {
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(error.location().column() > 0);
        assert!(
            format!("{:?}", eyre::Report::new(error)).contains(&format!("{}:{line}:", file!()))
        );
    }
}

#[test]
fn infallible_reads_preserve_typed_codec_errors_and_tracked_call_sites() {
    use std::error::Error;

    #[track_caller]
    fn inner<'db>(
        session: &salsa::Session<'db, '_, Db>,
        key: Key<'db>,
        keyed: bool,
    ) -> Vec<&'db Opaque> {
        if keyed {
            leaf::accumulated_in::<Opaque, _>(session, session.adopt(key).unwrap())
        } else {
            root::accumulated_in::<Opaque, _>(session)
        }
    }

    #[track_caller]
    fn outer<'db>(
        session: &salsa::Session<'db, '_, Db>,
        key: Key<'db>,
        keyed: bool,
    ) -> Vec<&'db Opaque> {
        inner(session, key, keyed)
    }

    fn untracked<'db>(
        session: &salsa::Session<'db, '_, Db>,
        key: Key<'db>,
        keyed: bool,
        line: &Cell<u32>,
    ) -> Vec<&'db Opaque> {
        line.set(line!() + 1);
        outer(session, key, keyed)
    }

    let db = new_db(3);
    ask!(&db, root);
    let db = restore(&save_closing(db));
    let key = new_key(&db, 1);
    REJECT_DECODE.set(Some(1));
    let mut failures = vec![];
    for keyed in [false, true] {
        for mode in 0..3 {
            let line = Cell::new(0);
            let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                salsa::with_session(&db, |session| match mode {
                    0 if keyed => {
                        line.set(line!() + 1);
                        leaf::accumulated_in::<Opaque, _>(session, session.adopt(key).unwrap())
                    }
                    0 => {
                        line.set(line!() + 1);
                        root::accumulated_in::<Opaque, _>(session)
                    }
                    1 => {
                        line.set(line!() + 1);
                        outer(session, key, keyed)
                    }
                    _ => untracked(session, key, keyed, &line),
                })
            }))
            .err()
            .expect("the infallible wrapper must propagate the failed read");
            failures.push((failure, line.get()));
        }
    }
    REJECT_DECODE.set(None);

    for (failure, line) in failures {
        let error = failure
            .downcast::<salsa::AccumulatorReadError>()
            .expect("the codec error must remain typed rather than becoming a string");
        assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
    }
    assert_eq!(try_accumulated!(&db, root, Opaque).unwrap().len(), 2);
}

#[test]
fn fallible_reads_return_codec_errors_without_poisoning_payloads() {
    let mut db = new_db(3);
    ask!(&db, root);
    let saved = save(&mut db);
    drop(db);
    let mut db = restore(&saved);
    DECODED.set(0);
    REJECT_DECODE.set(Some(1));
    let result = try_accumulated!(&db, root, Opaque);
    REJECT_DECODE.set(None);
    let error = result
        .err()
        .expect("the second contributor's codec rejects its payload");
    assert!(matches!(
        &error,
        salsa::AccumulatorReadError::Decode {
            accumulator: "Opaque",
            ..
        }
    ));
    assert!(
        std::error::Error::source(&error)
            .unwrap()
            .is::<rmp_serde::decode::Error>()
    );
    assert!(error.to_string().contains("test codec refused to decode"));
    assert_eq!(DECODED.get(), 2);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert_eq!(save(&mut db), saved);
    assert_eq!(
        try_accumulated!(&db, root, Opaque)
            .unwrap()
            .iter()
            .map(|value| value.0)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    // The successful first contributor was retained; only the failure retries.
    assert_eq!(DECODED.get(), 3);
    assert_eq!(try_accumulated!(&db, root, Opaque).unwrap().len(), 2);
    assert_eq!(DECODED.get(), 3);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn failed_encoding_returns_a_save_error_and_keeps_live_contributions() {
    let mut db = new_db(3);
    ask!(&db, root);
    let saved = save(&mut db);
    REJECT_ENCODE.set(true);
    let result = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db));
    REJECT_ENCODE.set(false);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("test codec refused to encode")
    );
    assert_eq!(try_accumulated!(&db, root, Opaque).unwrap().len(), 2);
    assert_eq!(save(&mut db), saved);
}

#[test]
fn typed_saves_preserve_accumulator_codec_errors_in_live_and_retained_memos() {
    #[track_caller]
    fn attempt(db: &mut Db, segmented: bool) -> salsa::SaveError {
        if segmented {
            salsa::PersistenceExt::try_save_segments(db, &mut Encode).unwrap_err()
        } else {
            salsa::PersistenceExt::try_serialize(db, &mut serde_json::Serializer::new(Vec::new()))
                .unwrap_err()
        }
    }

    for retained in [false, true] {
        let mut db = new_db(if retained { 0 } else { 1 });
        ask!(&db, leaf, new_key(&db, 0));
        if retained {
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, State).set_bits(&mut db).to(1);
            ask!(&db, leaf, new_key(&db, 0));
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, State).set_bits(&mut db).to(0);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            ask!(&db, leaf, new_key(&db, 0));
        }
        db.executed.lock().unwrap().clear();
        for segmented in [false, true] {
            REJECT_ENCODE.set(true);
            let line = line!() + 1;
            let error = attempt(&mut db, segmented);
            REJECT_ENCODE.set(false);
            assert_eq!(
                error.kind(),
                salsa::SaveErrorKind::Accumulator {
                    accumulator: "Opaque"
                }
            );
            assert_eq!(error.location().file(), file!());
            assert_eq!(error.location().line(), line);
            assert!(
                std::error::Error::source(&error)
                    .unwrap()
                    .is::<rmp_serde::encode::Error>()
            );
            assert!(
                format!("{:?}", eyre::Report::new(error)).contains("test codec refused to encode")
            );
        }
        // The failure leaves the live memo or held variant available for retry.
        let saved = save(&mut db);
        assert!(db.executed.lock().unwrap().is_empty());
        drop(db);
        let mut restored = restore(&saved);
        if retained {
            singleton!(&restored, State).set_bits(&mut restored).to(1);
        }
        assert_eq!(
            try_accumulated!(&restored, leaf, Opaque, new_key(&restored, 0)).unwrap()[0].0,
            0
        );
        assert!(restored.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn typed_saves_keep_accumulator_bytes_identical_and_restored_payloads_lazy() {
    let mut db = new_db(3);
    ask!(&db, root);
    let legacy_json = save(&mut db);
    let legacy_binary = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    ENCODED.set(0);
    let mut json = Vec::new();
    salsa::PersistenceExt::try_serialize(&mut db, &mut serde_json::Serializer::new(&mut json))
        .unwrap();
    assert_eq!(json, legacy_json.as_bytes());
    assert_eq!(
        ENCODED.get(),
        2,
        "encode each contributor once, without preflight encoding"
    );
    let mut binary = Vec::new();
    salsa::PersistenceExt::try_serialize(&mut db, &mut rmp_serde::Serializer::new(&mut binary))
        .unwrap();
    assert_eq!(binary, legacy_binary);

    drop(db);
    let mut restored = restore(&legacy_json);
    ENCODED.set(0);
    DECODED.set(0);
    json.clear();
    salsa::PersistenceExt::try_serialize(
        &mut restored,
        &mut serde_json::Serializer::new(&mut json),
    )
    .unwrap();
    assert_eq!(json, legacy_json.as_bytes());
    assert_eq!(ENCODED.get(), 0);
    assert_eq!(DECODED.get(), 0);
    assert!(restored.executed.lock().unwrap().is_empty());
}

#[test]
fn malformed_payloads_return_decode_errors_without_reexecuting_queries() {
    let mut db = new_db(3);
    ask!(&db, root);
    let saved = save(&mut db);
    // Replace the first leaf's Opaque(0) sequence with an invalid marker or
    // truncated data, preserving the snapshot's field and ingredient ordering.
    let offsets: Vec<_> = saved
        .match_indices("\"accumulated\":{")
        .filter_map(|(start, _)| {
            let payloads = &saved[start..];
            let end = payloads.find('}').unwrap();
            payloads[..end].find("[145,0]").map(|offset| start + offset)
        })
        .collect();
    assert_eq!(offsets.len(), 1);
    drop(db);
    for (payload, has_io_source) in [("[193]", false), ("[]", true)] {
        let mut malformed = saved.clone();
        malformed.replace_range(offsets[0]..offsets[0] + "[145,0]".len(), payload);
        let db = restore(&malformed);
        for _ in 0..2 {
            let error = try_accumulated!(&db, root, Opaque).err().unwrap();
            assert!(matches!(
                &error,
                salsa::AccumulatorReadError::Decode {
                    accumulator: "Opaque",
                    ..
                }
            ));
            let report = eyre::Report::new(error);
            let io = report
                .chain()
                .find_map(|error| error.downcast_ref::<std::io::Error>());
            assert_eq!(io.is_some(), has_io_source);
            if let Some(io) = io {
                assert_eq!(io.kind(), std::io::ErrorKind::UnexpectedEof);
            }
        }
        assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn concurrent_restored_reads_share_one_decoded_payload_per_contributor() {
    let mut db = new_db(3);
    ask!(&db, root);
    let saved = save(&mut db);
    drop(db);
    let mut db = restore(&saved);
    let readers = 8;
    let barrier = Arc::new(std::sync::Barrier::new(readers));
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..readers)
            .map(|_| {
                let db = db.clone();
                let barrier = barrier.clone();
                scope.spawn(move || {
                    DECODED.with(|count| count.set(0));
                    barrier.wait();
                    let values = try_accumulated!(&db, root, Opaque).unwrap();
                    assert_eq!(values.iter().map(|v| v.0).collect::<Vec<_>>(), [0, 1]);
                    let addresses: Vec<_> = values
                        .iter()
                        .map(|v| *v as *const Opaque as usize)
                        .collect();
                    (addresses, DECODED.with(Cell::get))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(
        results
            .iter()
            .all(|(addresses, _)| *addresses == results[0].0)
    );
    assert_eq!(results.iter().map(|(_, decoded)| decoded).sum::<usize>(), 2);
    assert!(db.executed.lock().unwrap().is_empty());
    assert_eq!(save(&mut db), saved);
}

#[salsa::tracked(persist, returns(copy))]
fn interruptible<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("interruptible");
    let bits = State::bits_in(State::get_in(query).unwrap(), query);
    leaf::in_query(query, Key::new_in(query, 0).key());
    Diagnostic(bits).accumulate_in(query);
    Opaque(bits).accumulate_in(query);
    match bits {
        u32::MAX => panic!("interrupted after accumulating"),
        value if value == u32::MAX - 1 => {
            std::panic::resume_unwind(Box::new(salsa::Cancelled::Local));
        }
        _ => 0,
    }
}

#[test]
fn failed_executions_do_not_publish_partial_contributions_or_poison_restored_memos() {
    for previous in [false, true] {
        for failure in [u32::MAX, u32::MAX - 1] {
            let mut db = new_db(failure);
            if previous {
                singleton!(&db, State).set_bits(&mut db).to(0);
                assert_eq!(accumulated!(&db, interruptible, Diagnostic).len(), 1);
                db = restore(&save_closing(db));
                singleton!(&db, State).set_bits(&mut db).to(failure);
            }
            let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                accumulated!(&db, interruptible, Diagnostic);
            }));
            assert!(failed.is_err());

            // Saving must not publish the failed execution's partial map. Do
            // not verify here: verification would retry the failing query.
            let text =
                serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
            drop(db);
            let mut db = restore(&text);
            singleton!(&db, State).set_bits(&mut db).to(1);
            assert_eq!(
                accumulated!(&db, interruptible, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [1, 0, 10]
            );
            let db = restore(&save_closing(db));
            assert_eq!(
                accumulated!(&db, interruptible, Opaque)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [1, 0]
            );
            assert!(db.executed.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn unread_payloads_survive_repeated_saves() {
    let mut db = new_db(3);
    ask!(&db, root);
    let first = save(&mut db);
    drop(db);
    let mut db = restore(&first);
    let second = save(&mut db);
    assert_eq!(first, second);
    drop(db);
    let db = restore(&second);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn restored_summaries_follow_diagnostic_changes_when_return_values_backdate() {
    let db = new_db(0);
    assert_eq!(diagnostics(&db), [99]);
    let mut db = restore(&save_closing(db));
    for bits in [3, 1, 0, 2] {
        singleton!(&db, State).set_bits(&mut db).to(bits);
        ask!(&db, leaf, new_key(&db, 0));
        ask!(&db, leaf, new_key(&db, 1));
        db.executed.lock().unwrap().clear();
        let report = db.certify_unchanged_memos();
        assert!(report.certified >= 2, "{report:?}");
        let mut expected = vec![99];
        for n in 0..2 {
            if bits & (1 << n) != 0 {
                expected.extend([n, n + 10]);
            }
        }
        assert_eq!(diagnostics(&db), expected);
        assert!(db.executed.lock().unwrap().is_empty());
        db = restore(&save_closing(db));
        assert_eq!(diagnostics(&db), expected);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn mixed_codecs_refresh_only_the_child_without_a_codec() {
    let db = new_db(1);
    ask!(&db, mixed);
    let mut db = restore(&save_closing(db));
    assert_eq!(
        accumulated!(&db, mixed, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [88]
    );
    assert_eq!(
        accumulated!(&db, mixed, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [7]
    );
    assert_eq!(*db.executed.lock().unwrap(), ["plain_leaf"]);
    singleton!(&db, State).set_bits(&mut db).to(0);
    assert!(accumulated!(&db, mixed, TransientDiagnostic).is_empty());
}

#[test]
fn transparent_contributor_links_restore_without_replay() {
    let db = new_db(3);
    ask!(&db, flattened);
    let db = restore(&save_closing(db));
    assert_eq!(
        accumulated!(&db, flattened, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [0, 10, 1, 11]
    );
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn saving_forwarded_contributors_does_not_require_idle_interned_keys_to_be_current() {
    let mut db = new_db(3);
    ask!(&db, keyed_forwarded);
    db.synthetic_write(salsa::Durability::LOW);
    // Neither this key nor its forwarding query is persisted or enumerated by
    // the save. Inspecting the contributor graph must tolerate its idle key.
    let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    drop(db);
    let mut db = restore(&text);
    assert_eq!(
        accumulated!(&db, keyed_forwarded, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [0, 10]
    );
    assert!(db.executed.lock().unwrap().is_empty());
    singleton!(&db, State).set_bits(&mut db).to(0);
    assert!(accumulated!(&db, keyed_forwarded, Diagnostic).is_empty());
}

#[test]
fn unordered_restored_sets_cannot_stand_in_for_ordered_contributor_links() {
    let mut db = new_db(3);
    ask!(&db, flattened);
    let mut saved = SegmentSnapshot::save(&mut db);
    let (_, text) = saved
        .parts
        .iter_mut()
        .find(|(s, _)| s.name == "flattened")
        .unwrap();
    let mut entries: OrderedEntries = serde_json::from_str(text).unwrap();
    let memo = &mut entries.0.last_mut().unwrap().1;
    let origin = memo["revisions"]["origin"]["SharedDerived"]
        .as_array_mut()
        .unwrap();
    assert!(!origin[0].as_array().unwrap().is_empty());
    assert!(!origin[1].as_array().unwrap().is_empty());
    // Older flattened origins kept just the value sets. Restoring or saving one
    // unread must demand replay rather than invent order from set members.
    origin[1] = serde_json::json!([]);
    *text = serde_json::to_string(&entries).unwrap();
    drop(db);
    let direct = saved.restore();
    assert_eq!(
        accumulated!(&direct, flattened, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [0, 10, 1, 11]
    );
    drop(direct);
    let mut db = saved.restore();
    let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    assert!(db.executed.lock().unwrap().is_empty());
    drop(db);
    let db = restore(&text);
    assert_eq!(
        accumulated!(&db, flattened, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [0, 10, 1, 11]
    );
    assert_eq!(*db.executed.lock().unwrap(), ["flattened", "transient"]);
}

#[test]
fn missing_restored_contributor_links_replay_in_every_restore_api() {
    for format in 0..4 {
        for bits in [0, 3] {
            for reversed in [false, true] {
                for partial in [false, true] {
                    let mut source = new_db(bits);
                    singleton!(&source, Order)
                        .set_reversed(&mut source)
                        .to(reversed);
                    ask!(&source, variant_forwarded);
                    let mut saved = SegmentSnapshot::save(&mut source);
                    let (_, text) = saved
                        .parts
                        .iter_mut()
                        .find(|(s, _)| s.name == "variant_forwarded")
                        .unwrap();
                    let mut entries: OrderedEntries = serde_json::from_str(text).unwrap();
                    let links =
                        entries.0.last_mut().unwrap().1["revisions"]["origin"]["SharedDerived"][1]
                            .as_array_mut()
                            .unwrap();
                    assert!(links.len() > 1);
                    links.truncate(usize::from(partial));
                    *text = serde_json::to_string(&entries).unwrap();

                    DECODED.set(0);
                    drop(source);
                    let mut db = saved.restore_via(format);
                    assert_eq!(DECODED.get(), 0);
                    assert!(db.executed.lock().unwrap().is_empty());
                    for current in [bits, 3 - bits, bits] {
                        if bits_of(&db) != current {
                            singleton!(&db, State).set_bits(&mut db).to(current);
                        }
                        let mut expected = vec![90];
                        if current != 0 {
                            expected.extend(if reversed {
                                [1, 11, 0, 10]
                            } else {
                                [0, 10, 1, 11]
                            });
                        }
                        assert_eq!(
                            try_accumulated!(&db, variant_forwarded, Diagnostic)
                                .unwrap()
                                .iter()
                                .map(|d| d.0)
                                .collect::<Vec<_>>(),
                            expected,
                            "format={format}, bits={current}, reversed={reversed}, partial={partial}"
                        );
                        assert_eq!(DECODED.get(), 0, "unrelated codecs stay lazy");
                        assert_eq!(
                            db.executed
                                .lock()
                                .unwrap()
                                .iter()
                                .filter(|&&q| q == "variant_forwarded")
                                .count(),
                            1,
                            "rebuild order once; backdated child changes keep the parent reusable"
                        );
                    }
                    // A repaired graph remains reusable after another save.
                    let db = SegmentSnapshot::save_closing(db).restore_via(format);
                    let mut expected = vec![90];
                    if bits != 0 {
                        expected.extend(if reversed {
                            [1, 11, 0, 10]
                        } else {
                            [0, 10, 1, 11]
                        });
                    }
                    assert_eq!(
                        accumulated!(&db, variant_forwarded, Diagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        expected
                    );
                    assert_eq!(ask!(&db, variant_forwarded), reversed);
                    assert!(db.executed.lock().unwrap().is_empty());
                }
            }
        }
    }
}

#[test]
fn forwarded_contributors_preserve_order_deduplication_and_lazy_codecs_across_resaves() {
    for reversed in [false, true] {
        let mut db = new_db(3);
        singleton!(&db, Order).set_reversed(&mut db).to(reversed);
        let expected = if reversed {
            vec![90, 1, 11, 0, 10]
        } else {
            vec![90, 0, 10, 1, 11]
        };
        assert_eq!(
            accumulated!(&db, forwarded, Diagnostic)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            expected
        );
        let mut db = restore(&save_closing(db));
        ENCODED.set(0);
        DECODED.set(0);
        // Save unread maps twice, including a binary round trip: neither the
        // value sets nor the ordered contributor lane may replace the other.
        let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
        drop(db);
        let mut db = Db::default();
        salsa::PersistenceExt::deserialize(
            &mut db,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap();
        let db = SegmentSnapshot::save_closing(db).restore();
        assert_eq!(ENCODED.get(), 0);
        assert_eq!(DECODED.get(), 0);
        assert_eq!(
            accumulated!(&db, forwarded, Diagnostic)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            expected
        );
        assert_eq!(
            accumulated!(&db, forwarded, Opaque)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            if reversed { vec![1, 0] } else { vec![0, 1] }
        );
        assert_eq!(DECODED.get(), 2);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn forwarded_summaries_follow_backdated_values_without_reexecuting_parents() {
    for certify in [false, true] {
        for before in [0, 3] {
            let db = new_db(before);
            ask!(&db, forwarded);
            let mut db = restore(&save_closing(db));
            assert_eq!(ask!(&db, forwarded), 0);
            assert!(db.executed.lock().unwrap().is_empty());
            for bits in [3, 0, 2, 1] {
                change_diagnostics_without_changing_parent_values(&mut db, bits, certify);
                let mut expected = vec![90];
                for n in 0..2 {
                    if bits & (1 << n) != 0 {
                        expected.extend([n, n + 10]);
                    }
                }
                assert_eq!(
                    accumulated!(&db, forwarded, Diagnostic)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert!(db.executed.lock().unwrap().is_empty());
                db = SegmentSnapshot::save_closing(db).restore();
                assert_eq!(
                    accumulated!(&db, forwarded, Diagnostic)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert!(db.executed.lock().unwrap().is_empty());
            }
        }
    }
}

#[test]
fn forwarding_value_dependencies_still_invalidate_execution_order() {
    let db = new_db(3);
    ask!(&db, forwarded);
    let mut db = restore(&save_closing(db));
    singleton!(&db, Order).set_reversed(&mut db).to(true);
    assert_eq!(
        accumulated!(&db, forwarded, Diagnostic)
            .iter()
            .map(|v| v.0)
            .collect::<Vec<_>>(),
        [90, 1, 11, 0, 10]
    );
    assert_eq!(
        *db.executed.lock().unwrap(),
        ["forwarded", "forwarding", "transient"]
    );
}

#[test]
fn native_side_outputs_restore_without_replay_and_can_start_accumulating() {
    for bits in [0, 3] {
        let db = new_db(bits);
        ask!(&db, unsaved_parent);
        let mut db = restore(&save_closing(db));
        let expected = if bits == 0 {
            vec![]
        } else {
            vec![50, 0, 10, 1, 11]
        };
        assert_eq!(
            accumulated!(&db, unsaved_parent, Diagnostic)
                .iter()
                .map(|v| v.0)
                .collect::<Vec<_>>(),
            expected
        );
        if bits == 0 {
            assert!(db.executed.lock().unwrap().is_empty());
            singleton!(&db, State).set_bits(&mut db).to(3);
            assert_eq!(
                accumulated!(&db, unsaved_parent, Diagnostic)
                    .iter()
                    .map(|v| v.0)
                    .collect::<Vec<_>>(),
                [50, 0, 10, 1, 11]
            );
            assert!(db.executed.lock().unwrap().contains(&"unsaved_producer"));
        } else {
            assert!(db.executed.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn untracked_forwarding_queries_keep_the_replay_requirement() {
    let db = new_db(3);
    ask!(&db, untracked_parent);
    let db = restore(&save_closing(db));
    assert_eq!(accumulated!(&db, untracked_parent, Diagnostic).len(), 4);
    assert!(
        db.executed
            .lock()
            .unwrap()
            .contains(&"untracked_forwarding")
    );
}

#[test]
fn forwarding_queries_with_specified_outputs_preserve_persisted_contributors() {
    let db = new_db(3);
    ask!(&db, outputs_parent);
    let db = restore(&save_closing(db));
    assert_eq!(accumulated!(&db, outputs_parent, Diagnostic).len(), 4);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn value_fingerprint_cutoffs_cannot_hide_new_contributions_in_forwarding_queries() {
    let db = new_db(0);
    assert!(salsa::PersistenceExt::register_cutoff(
        &db,
        "cutoff_producer",
        "producer_fingerprint"
    ));
    ask!(&db, cutoff_parent);
    ask!(&db, producer_fingerprint, singleton!(&db, State));
    let mut db = restore(&save_closing(db));
    singleton!(&db, State).set_bits(&mut db).to(3);
    // Its value fingerprint stays zero while the unsaved query starts producing
    // diagnostics. Its separate contribution record must still refresh.
    assert_eq!(
        accumulated!(&db, cutoff_parent, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [50, 0, 10, 1, 11]
    );
}

#[test]
fn a_partially_serialized_map_replays_before_exposing_any_values() {
    let db = new_db(3);
    ask!(&db, mixed_own);
    let mut db = restore(&save_closing(db));
    // A second save must not turn the partial map into a valid memo.
    let second = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    assert!(db.executed.lock().unwrap().is_empty());
    drop(db);
    let db = restore(&second);
    assert_eq!(
        accumulated!(&db, mixed_own, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [80]
    );
    assert_eq!(
        accumulated!(&db, mixed_own, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [3]
    );
    assert_eq!(*db.executed.lock().unwrap(), ["mixed_own"]);
}

#[test]
fn saving_stale_memos_preserves_diagnostic_invalidation() {
    let mut db = new_db(0);
    assert_eq!(diagnostics(&db), [99]);
    singleton!(&db, State).set_bits(&mut db).to(3);
    // Save without verifying: restored contributors must still notice the edit,
    // even though every query's return value remains zero.
    let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    drop(db);
    let db = restore(&text);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
}

#[test]
fn durability_watermarks_preserve_contributors_through_backdating_and_resaves() {
    for format in 0..4 {
        for before in [0, 3] {
            for reversed in [false, true] {
                let mut db = new_db(before);
                singleton!(&db, State)
                    .set_bits(&mut db)
                    .with_durability(salsa::Durability::HIGH)
                    .to(before);
                singleton!(&db, Order).set_reversed(&mut db).to(reversed);
                ask!(&db, forwarded);
                db = SegmentSnapshot::save_closing(db).restore_via(format);
                for bits in [before, 3 - before, before, 1, 0] {
                    if bits_of(&db) != bits {
                        singleton!(&db, State)
                            .set_bits(&mut db)
                            .with_durability(salsa::Durability::HIGH)
                            .to(bits);
                    }
                    DECODED.set(0);
                    let mut expected = vec![90];
                    for n in if reversed { [1, 0] } else { [0, 1] } {
                        if bits & (1 << n) != 0 {
                            expected.extend([n, n + 10]);
                        }
                    }
                    assert_eq!(
                        try_accumulated!(&db, forwarded, Diagnostic)
                            .unwrap()
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        expected,
                        "format={format}, before={before}, bits={bits}, reversed={reversed}"
                    );
                    assert_eq!(DECODED.get(), 0);
                    assert!(
                        !db.executed.lock().unwrap().contains(&"forwarded"),
                        "equal-valued children backdate independently of their contributions"
                    );
                    db = SegmentSnapshot::save_closing(db).restore_via(format);
                    assert_eq!(
                        accumulated!(&db, forwarded, Diagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        expected
                    );
                    assert!(db.executed.lock().unwrap().is_empty());
                }
            }
        }
    }
}

#[test]
fn restored_durability_summaries_cannot_hide_new_native_contributions_in_variants() {
    for format in 0..4 {
        let mut db = new_db(0);
        singleton!(&db, State)
            .set_bits(&mut db)
            .with_durability(salsa::Durability::HIGH)
            .to(0);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        assert!(ask!(&db, scalar_variant));
        db = SegmentSnapshot::save_closing(db).restore_via(format);
        // The initially empty native producer's high-durability input has become
        // a summary. It cannot supply an exact fingerprint for variant reuse.
        capture_restored_variant(&mut db, |db| ask!(db, scalar_variant), "scalar_variant");
        singleton!(&db, State)
            .set_bits(&mut db)
            .with_durability(salsa::Durability::HIGH)
            .to(1);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert_eq!(
            accumulated!(&db, scalar_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 88]
        );
        assert!(db.executed.lock().unwrap().contains(&"scalar_variant"));
        // The populated native producer has a persistent argument identity;
        // preserve its diagnostics independently of its unsaved return value.
        db = SegmentSnapshot::save_closing(db).restore_via(format);
        assert_eq!(
            accumulated!(&db, scalar_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 88]
        );
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[test]
fn forwarding_variants_keep_the_captured_order_and_refresh_contributions() {
    for restart in [false, true] {
        for before in [0, 3] {
            let mut db = new_db(before);
            assert!(!ask!(&db, variant_forwarded));
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            assert!(ask!(&db, variant_forwarded));
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, Order).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            assert!(!ask!(&db, variant_forwarded));
            if restart {
                // Serialize while the live forwarding graph has the opposite
                // order. A variant must retain the graph captured under true.
                db = restore(&save_closing(db));
                db = SegmentSnapshot::save_closing(db).restore();
            }
            for (turn, bits) in [before, 3 - before, before, 1].into_iter().enumerate() {
                salsa::Database::record_memo_layer(&mut db);
                if bits_of(&db) != bits {
                    singleton!(&db, State).set_bits(&mut db).to(bits);
                }
                singleton!(&db, Order).set_reversed(&mut db).to(true);
                db.executed.lock().unwrap().clear();
                DECODED.set(0);
                assert!(ask!(&db, variant_forwarded));
                assert_eq!(DECODED.get(), 0, "value reads leave codecs lazy");
                let mut expected = vec![90];
                for n in [1, 0] {
                    if bits & (1 << n) != 0 {
                        expected.extend([n, n + 10]);
                    }
                }
                assert_eq!(
                    accumulated!(&db, variant_forwarded, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                let expected_opaque: Vec<_> = [1, 0]
                    .into_iter()
                    .filter(|n| bits & (1 << n) != 0)
                    .collect();
                assert_eq!(
                    accumulated!(&db, variant_forwarded, Opaque)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    expected_opaque
                );
                let decoded = DECODED.get();
                if restart && turn == 0 {
                    assert_eq!(decoded, expected_opaque.len());
                }
                assert_eq!(
                    accumulated!(&db, variant_forwarded, Opaque).len(),
                    expected_opaque.len()
                );
                assert_eq!(DECODED.get(), decoded, "payloads decode only once");
                let executed = db.executed.lock().unwrap();
                assert!(!executed.contains(&"variant_forwarded"), "{executed:?}");
                drop(executed);
                // Keep the reused variant again, including its refreshed input
                // summary, rather than accidentally reusing its old bytes.
                salsa::PersistenceExt::keep_variants(&db);
                singleton!(&db, Order).set_reversed(&mut db).to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db);
                assert!(!ask!(&db, variant_forwarded));
                if restart {
                    db = restore(&save_closing(db));
                }
            }
        }
    }
}

// `query` was restored under true. Isolate that restored memo in a layer,
// record a replacement, and capture the restored memo after swapping it back.
// Its shared sets must survive; executing it again would test an ordinary origin.
fn capture_restored_variant(db: &mut Db, query: impl Fn(&Db) -> bool, name: &str) {
    salsa::Database::record_memo_layer(db);
    singleton!(db, Order).set_reversed(db).to(false);
    assert!(!query(db));
    let false_layer = salsa::Database::end_memo_layer(db);
    let restored_layer = salsa::Database::swap_memo_layer(db, false_layer);

    salsa::Database::record_memo_layer(db);
    singleton!(db, Order).set_reversed(db).to(true);
    assert!(query(db));
    let _computed_layer = salsa::Database::swap_memo_layer(db, restored_layer);
    db.executed.lock().unwrap().clear();
    DECODED.set(0);
    assert!(query(db));
    assert!(!db.executed.lock().unwrap().contains(&name));
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db);
    assert_eq!(
        *db.executed.lock().unwrap(),
        executed,
        "capture runs nothing"
    );
    assert_eq!(DECODED.get(), 0, "capture leaves accumulator codecs lazy");
    singleton!(db, Order).set_reversed(db).to(false);
    let _layer = salsa::Database::end_memo_layer(db);
    assert!(!query(db));
}

#[test]
fn variants_capture_restored_sets_without_reconstructing_the_contributor_order() {
    for segmented in [false, true] {
        for bits in [0, 3] {
            let mut db = new_db(bits);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            assert!(ask!(&db, variant_restored));
            db = if segmented {
                SegmentSnapshot::save_closing(db).restore()
            } else {
                restore(&save_closing(db))
            };

            capture_restored_variant(&mut db, |db| ask!(db, variant_restored), "variant_restored");

            // Child return values stay equal as their contributions change.
            // Refresh the captured result in memory and after saving it again.
            for (restart, current_bits) in [(false, bits), (true, 3 - bits), (true, bits)] {
                if restart {
                    db = restore(&save_closing(db));
                }
                salsa::Database::record_memo_layer(&mut db);
                if bits_of(&db) != current_bits {
                    singleton!(&db, State).set_bits(&mut db).to(current_bits);
                }
                singleton!(&db, Order).set_reversed(&mut db).to(true);
                db.executed.lock().unwrap().clear();
                DECODED.set(0);
                assert!(ask!(&db, variant_restored));
                assert_eq!(DECODED.get(), 0);
                let expected = if current_bits == 0 {
                    vec![90]
                } else {
                    vec![90, 1, 11, 0, 10]
                };
                assert_eq!(
                    accumulated!(&db, variant_restored, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                let opaque = accumulated!(&db, variant_restored, Opaque);
                assert_eq!(
                    opaque.iter().map(|d| d.0).collect::<Vec<_>>(),
                    if current_bits == 0 {
                        vec![]
                    } else {
                        vec![1, 0]
                    }
                );
                let executed = db.executed.lock().unwrap();
                assert!(
                    !executed.contains(&"variant_restored"),
                    "segmented={segmented}, bits={bits}, current_bits={current_bits}, restart={restart}: {executed:?}"
                );
                drop(executed);
                salsa::PersistenceExt::keep_variants(&db);
                singleton!(&db, Order).set_reversed(&mut db).to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db);
                assert!(!ask!(&db, variant_restored));
            }
        }
    }
}

#[test]
fn restored_variant_sets_keep_scalar_reads_of_initially_empty_producers() {
    for restart in [false, true] {
        let mut db = new_db(0);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        assert!(ask!(&db, scalar_variant));
        let mut db = SegmentSnapshot::save_closing(db).restore();
        capture_restored_variant(&mut db, |db| ask!(db, scalar_variant), "scalar_variant");
        if restart {
            db = restore(&save_closing(db));
        }
        // Prove capture retained a usable variant before testing its invalidation.
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, scalar_variant));
        assert!(!db.executed.lock().unwrap().contains(&"scalar_variant"));
        salsa::PersistenceExt::keep_variants(&db);
        singleton!(&db, Order).set_reversed(&mut db).to(false);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        assert!(!ask!(&db, scalar_variant));

        singleton!(&db, State).set_bits(&mut db).to(1);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        // Its return value stays true, but reusing the captured variant must
        // not hide the formerly empty producer's new contribution.
        assert!(ask!(&db, scalar_variant));
        assert_eq!(
            accumulated!(&db, scalar_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 88]
        );
        assert!(db.executed.lock().unwrap().contains(&"scalar_variant"));
    }
}

fn capture_native_variant(db: &mut Db) {
    assert!(!ask!(db, native_variant));
    salsa::Database::record_memo_layer(db);
    singleton!(db, Order).set_reversed(db).to(true);
    assert!(ask!(db, native_variant));
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db);
    assert_eq!(*db.executed.lock().unwrap(), executed);
    singleton!(db, Order).set_reversed(db).to(false);
    let _layer = salsa::Database::end_memo_layer(db);
    assert!(!ask!(db, native_variant));
}

#[test]
fn variants_keep_native_producer_identity_order_and_payloads_without_codecs() {
    for bits in [1, 3] {
        let mut db = new_db(bits);
        capture_native_variant(&mut db);
        for pass in 0..2 {
            if pass == 1 {
                // Saving must omit the native-only variant without evicting
                // it from the live database or encoding its unsaved producers.
                if bits == 1 {
                    let _snapshot = save(&mut db);
                } else {
                    let _snapshot = SegmentSnapshot::save(&mut db);
                }
            }
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(&db, native_variant));
            let executed = db.executed.lock().unwrap().clone();
            assert!(
                executed.is_empty(),
                "reuse retained native headers: {executed:?}"
            );
            assert_eq!(
                accumulated!(&db, native_variant, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                if bits == 1 {
                    vec![90, 0, 10, 60]
                } else {
                    vec![90, 61, 1, 11, 0, 10, 60]
                }
            );
            assert_eq!(
                accumulated!(&db, native_variant, Opaque)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                if bits == 1 {
                    vec![0, 60]
                } else {
                    vec![61, 1, 0, 60]
                }
            );
            assert_eq!(
                accumulated!(&db, native_variant, TransientDiagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                if bits == 1 { vec![60] } else { vec![61, 60] }
            );
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, Order).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            assert!(!ask!(&db, native_variant));
        }
    }
}

#[test]
fn native_producer_variants_fall_back_to_replay_after_restart() {
    for format in ["json", "binary", "segments"] {
        let mut db = new_db(3);
        capture_native_variant(&mut db);
        let mut db = match format {
            "json" => restore(&save_closing(db)),
            "binary" => {
                salsa::PersistenceExt::verify_persisted_memos(&db);
                let bytes =
                    rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
                drop(db);
                let mut restored = Db::default();
                salsa::PersistenceExt::deserialize(
                    &mut restored,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
                restored
            }
            _ => SegmentSnapshot::save_closing(db).restore(),
        };
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, native_variant));
        assert!(db.executed.lock().unwrap().contains(&"native_variant"));
        assert_eq!(
            accumulated!(&db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 61, 1, 11, 0, 10, 60]
        );
        assert_eq!(
            accumulated!(&db, native_variant, TransientDiagnostic).len(),
            2
        );
    }
}

#[test]
fn native_variants_observe_producers_starting_and_stopping_accumulation() {
    for bits in [0, 3] {
        let mut db = new_db(1);
        capture_native_variant(&mut db);
        singleton!(&db, State).set_bits(&mut db).to(bits);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, native_variant));
        assert!(db.executed.lock().unwrap().contains(&"native_variant"));
        assert_eq!(
            accumulated!(&db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            if bits == 0 {
                vec![90]
            } else {
                vec![90, 61, 1, 11, 0, 10, 60]
            }
        );
        assert_eq!(
            accumulated!(&db, native_variant, TransientDiagnostic).len(),
            if bits == 0 { 0 } else { 2 }
        );
    }
}

#[test]
fn variants_keep_untracked_reads_conservative_and_output_owners_native() {
    for restart in [false, true] {
        for (n, query) in [(1, "untracked_forwarding"), (2, "forwarding_with_outputs")] {
            let mut db = new_db(3);
            assert!(!ask!(&db, guarded_variant, new_key(&db, n)));
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            assert!(ask!(&db, guarded_variant, new_key(&db, n)));
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, Order).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            if restart {
                db = restore(&save_closing(db));
            }
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(&db, guarded_variant, new_key(&db, n)));
            let actual = accumulated!(&db, guarded_variant, Diagnostic, new_key(&db, n));
            assert_eq!(actual.len(), 4);
            assert_eq!(
                db.executed.lock().unwrap().contains(&"guarded_variant"),
                n == 1 || restart,
                "{query}: untracked reads require replay; native outputs allow live reuse (restart={restart})"
            );
        }
    }
}

#[test]
fn variants_refresh_native_tracked_and_specified_outputs_without_reexecuting_the_parent() {
    for bits in [0, 3] {
        let mut db = new_db(bits);
        capture_side_output_variant(&mut db);

        for evict in [false, true] {
            if evict {
                db.values_in_memory(true, false, &["side_output_producer"], &mut |_, _| {});
            }
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(&db, side_output_variant));
            assert!(
                !db.executed.lock().unwrap().contains(&"side_output_variant"),
                "reuse the parent while refreshing native output owners"
            );
            check_side_output_variant(&db, bits);
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, Order).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            assert!(!ask!(&db, side_output_variant));
        }

        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        check_side_output_variant(&db, bits);
        assert!(!db.executed.lock().unwrap().contains(&"side_output_variant"));
        // Reused parents must preserve the producer's output-validation path
        // when ordinary verification visits its native tuple in later revisions.
        for bits in [3 - bits, bits, 3 - bits] {
            singleton!(&db, State).set_bits(&mut db).to(bits);
            check_side_output_variant(&db, bits);
        }
    }
}

fn capture_output_owner(db: &mut Db, mode: u32) {
    assert!(!ask!(db, output_owner, new_key(db, mode)).0);
    salsa::Database::record_memo_layer(db);
    singleton!(db, Order).set_reversed(db).to(true);
    assert!(ask!(db, output_owner, new_key(db, mode)).0);
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db);
    assert_eq!(
        *db.executed.lock().unwrap(),
        executed,
        "capture runs nothing"
    );
    singleton!(db, Order).set_reversed(db).to(false);
    let _layer = salsa::Database::end_memo_layer(db);
    let (reversed, output) = ask!(db, output_owner, new_key(db, mode));
    assert!(!reversed);
    assert_eq!(output_fields(db, output), (0, 7));
}

fn check_output_owner(db: &Db, mode: u32, bits: u32) {
    let (reversed, output) = ask!(db, output_owner, new_key(db, mode));
    assert!(reversed);
    assert_eq!(
        output_fields(db, output),
        (u32::from(mode == 2), if mode == 1 { 8 } else { 7 })
    );
    if mode == 3 {
        let specified = salsa::with_session(db, |session| {
            let output = session.attach::<OwnedOutput<'static>>(output).unwrap();
            owned_specified::in_session(session, output)
        })
        .unwrap();
        assert_eq!(specified, 1);
    }
    assert_eq!(
        accumulated!(db, output_owner, Diagnostic, new_key(db, mode))
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        if bits == 0 {
            vec![90]
        } else {
            vec![90, 1, 11, 0, 10]
        }
    );
    assert_eq!(
        accumulated!(db, output_owner, TransientDiagnostic, new_key(db, mode))
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        match mode {
            0 => vec![91, 107],
            1 => vec![91, 108],
            4 => vec![],
            _ => vec![91],
        }
    );
}

#[test]
fn live_output_owner_variants_require_unchanged_fields_and_ownership() {
    for bits in [0, 3] {
        for mode in 0..=6 {
            let mut db = new_db(bits);
            salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
                &mut db,
            );
            for segmented in [false, true] {
                capture_output_owner(&mut db, mode);
                if segmented {
                    let _snapshot = SegmentSnapshot::save(&mut db);
                } else {
                    let _snapshot = save(&mut db);
                }
                singleton!(&db, Order).set_reversed(&mut db).to(true);
                db.executed.lock().unwrap().clear();
                check_output_owner(&db, mode, bits);
                assert_eq!(
                    db.executed.lock().unwrap().contains(&"output_owner"),
                    !matches!(mode, 0 | 4),
                    "mode {mode}: only unchanged owned outputs permit reuse"
                );
                singleton!(&db, Order).set_reversed(&mut db).to(false);
            }
            // Reused ownership must survive subsequent ordinary invalidation.
            singleton!(&db, State).set_bits(&mut db).to(3 - bits);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            check_output_owner(&db, mode, 3 - bits);
        }
    }
}

#[test]
fn output_guards_keep_identical_identities_separate_between_creators() {
    let mut db = new_db(0);
    salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(&mut db);
    let read = |db: &Db, mode| {
        let (_, output) = ask!(db, output_owner, new_key(db, mode));
        (output.id(), output_fields(db, output).1)
    };
    let stable = read(&db, 0);
    let changing = read(&db, 1);
    assert_ne!(stable.0, changing.0);
    assert_eq!(stable.1, changing.1);

    salsa::Database::record_memo_layer(&mut db);
    singleton!(&db, Order).set_reversed(&mut db).to(true);
    assert_eq!(read(&db, 0).1, 7);
    assert_eq!(read(&db, 1).1, 8);
    salsa::PersistenceExt::keep_variants(&db);
    singleton!(&db, Order).set_reversed(&mut db).to(false);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    assert_eq!(read(&db, 0), stable);
    assert_eq!(read(&db, 1), changing);

    singleton!(&db, Order).set_reversed(&mut db).to(true);
    db.executed.lock().unwrap().clear();
    let stable_db = db.clone();
    let changing_db = db.clone();
    // Both creators use the same struct identity and ingredient. A read of the
    // unchanged output must neither admit the other creator's stale fields nor
    // lock those fields against its necessary fallback execution.
    std::thread::scope(|scope| {
        let unchanged = scope.spawn(move || read(&stable_db, 0));
        let changed = scope.spawn(move || read(&changing_db, 1));
        assert_eq!(unchanged.join().unwrap(), stable);
        assert_eq!(changed.join().unwrap(), (changing.0, 8));
    });
    assert_eq!(
        db.executed
            .lock()
            .unwrap()
            .iter()
            .filter(|&&query| query == "output_owner")
            .count(),
        1,
        "only the creator whose fields changed must execute"
    );
}

#[test]
fn restored_output_owner_variants_reuse_persisted_field_guards() {
    for format in ["json", "binary", "segments"] {
        for mode in [0, 4] {
            let mut db = new_db(3);
            salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
                &mut db,
            );
            capture_output_owner(&mut db, mode);
            let mut db = match format {
                "json" => restore(&save_closing(db)),
                "binary" => {
                    salsa::PersistenceExt::verify_persisted_memos(&db);
                    let bytes =
                        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
                    drop(db);
                    let mut restored = Db::default();
                    salsa::PersistenceExt::deserialize(
                        &mut restored,
                        &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                    )
                    .unwrap();
                    restored
                }
                _ => SegmentSnapshot::save_closing(db).restore(),
            };
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            check_output_owner(&db, mode, 3);
            assert_eq!(
                db.executed.lock().unwrap().contains(&"output_owner"),
                mode == 0,
                "{format}: native diagnostic payloads require replay; saved output guards permit reuse"
            );
        }
    }
}

#[test]
fn output_owner_variants_reattach_ownership_after_retirement() {
    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    for spill in [false, true] {
        for mode in [0, 4] {
            common::set_spill_store(
                spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
            );
            let mut db = new_db(3);
            salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
                &mut db,
            );
            salsa::register_query_ownership::<output_owner, Db>(&mut db, leaf_owner).unwrap();
            let owners = [singleton!(&db, State).as_id()];
            salsa::activate_owner_roots(&mut db, &owners);
            capture_output_owner(&mut db, mode);

            let report = salsa::retire_owned_values(&mut db, &owners);
            assert_eq!(report.released, usize::from(spill));
            assert_eq!(report.retained, usize::from(!spill));
            salsa::activate_owner_roots(&mut db, &owners);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            check_output_owner(&db, mode, 3);
            assert!(!db.executed.lock().unwrap().contains(&"output_owner"));
            assert_eq!(salsa::owner_index_stats(&mut db).memberships, 1);

            let report = salsa::retire_owned_values(&mut db, &owners);
            assert_eq!(report.released, usize::from(spill));
            assert_eq!(report.retained, usize::from(!spill));
            salsa::activate_owner_roots(&mut db, &owners);
            singleton!(&db, State).set_bits(&mut db).to(0);
            check_output_owner(&db, mode, 0);
        }
    }
}

fn capture_side_output_variant(db: &mut Db) {
    assert!(!ask!(db, side_output_variant));
    salsa::Database::record_memo_layer(db);
    singleton!(db, Order).set_reversed(db).to(true);
    assert!(ask!(db, side_output_variant));
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db);
    assert_eq!(
        *db.executed.lock().unwrap(),
        executed,
        "capture runs nothing"
    );
    singleton!(db, Order).set_reversed(db).to(false);
    let _layer = salsa::Database::end_memo_layer(db);
    assert!(!ask!(db, side_output_variant));
}

fn check_side_output_variant(db: &Db, bits: u32) {
    assert!(ask!(db, side_output_variant));
    assert_eq!(
        accumulated!(db, side_output_variant, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        if bits == 0 {
            vec![90]
        } else {
            vec![90, 61, 0, 10, 1, 11, 60]
        }
    );
    assert_eq!(
        accumulated!(db, side_output_variant, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        if bits == 0 { vec![] } else { vec![61, 60] }
    );
    for n in 0..2 {
        let (scratch_n, specified) = salsa::with_session(db, |session| {
            let key = session.detach(session.adopt(new_key(db, n)).unwrap());
            let scratch = side_output_producer::in_session(session, key, 0);
            let scratch = session.attach::<Scratch<'static>>(scratch).unwrap();
            (
                *Scratch::n_in(session.slotted(scratch), session),
                specified_output::in_session(session, scratch),
            )
        })
        .unwrap();
        assert_eq!(scratch_n, 60 + n);
        assert_eq!(specified, bits + n);
    }
}

#[test]
fn restored_variants_replay_native_output_owners_and_their_diagnostics() {
    for format in ["json", "binary", "segments"] {
        for bits in [0, 3] {
            let mut db = new_db(bits);
            capture_side_output_variant(&mut db);
            let mut db = match format {
                "json" => restore(&save_closing(db)),
                "binary" => {
                    salsa::PersistenceExt::verify_persisted_memos(&db);
                    let bytes =
                        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
                    drop(db);
                    let mut restored = Db::default();
                    salsa::PersistenceExt::deserialize(
                        &mut restored,
                        &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                    )
                    .unwrap();
                    restored
                }
                _ => SegmentSnapshot::save_closing(db).restore(),
            };
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            check_side_output_variant(&db, bits);
            assert!(
                db.executed.lock().unwrap().contains(&"side_output_variant"),
                "{format}: native output owners must be recreated after restart"
            );
            singleton!(&db, State).set_bits(&mut db).to(3 - bits);
            check_side_output_variant(&db, 3 - bits);
        }
    }
}

#[test]
fn cutoff_variants_retain_empty_and_nonempty_native_producers() {
    for native_own in [false, true] {
        for bits in [0, 3] {
            for segmented in [false, true] {
                let mut db = new_db(bits);
                assert!(salsa::PersistenceExt::register_cutoff(
                    &db,
                    "cutoff_producer",
                    "producer_fingerprint",
                ));
                let query = |db: &Db| {
                    if native_own {
                        ask!(db, native_guarded_variant, new_key(db, 3))
                    } else {
                        ask!(db, guarded_variant, new_key(db, 3))
                    }
                };
                assert!(!query(&db));
                ask!(&db, producer_fingerprint, singleton!(&db, State));
                salsa::Database::record_memo_layer(&mut db);
                singleton!(&db, Order).set_reversed(&mut db).to(true);
                assert!(query(&db));
                let executed = db.executed.lock().unwrap().clone();
                salsa::PersistenceExt::keep_variants(&db);
                assert_eq!(
                    *db.executed.lock().unwrap(),
                    executed,
                    "capture runs nothing"
                );
                singleton!(&db, Order).set_reversed(&mut db).to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db);
                assert!(!query(&db));

                for _ in 0..2 {
                    // Even an initially empty cutoff producer needs a native
                    // identity: its fingerprint cannot carry future diagnostics.
                    if segmented {
                        let _snapshot = SegmentSnapshot::save(&mut db);
                    } else {
                        let _snapshot = save(&mut db);
                    }
                    salsa::Database::record_memo_layer(&mut db);
                    singleton!(&db, Order).set_reversed(&mut db).to(true);
                    db.executed.lock().unwrap().clear();
                    assert!(query(&db));
                    let actual = if native_own {
                        accumulated!(&db, native_guarded_variant, Diagnostic, new_key(&db, 3))
                    } else {
                        accumulated!(&db, guarded_variant, Diagnostic, new_key(&db, 3))
                    };
                    assert_eq!(
                        actual.iter().map(|d| d.0).collect::<Vec<_>>(),
                        if bits == 0 {
                            vec![]
                        } else {
                            vec![50, 0, 10, 1, 11]
                        }
                    );
                    if native_own {
                        assert_eq!(
                            accumulated!(
                                &db,
                                native_guarded_variant,
                                TransientDiagnostic,
                                new_key(&db, 3)
                            )
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                            [80]
                        );
                    }
                    let executed = db.executed.lock().unwrap().clone();
                    assert!(!executed.contains(&"guarded_variant"), "{executed:?}");
                    assert!(
                        !executed.contains(&"native_guarded_variant"),
                        "{executed:?}"
                    );
                    salsa::PersistenceExt::keep_variants(&db);
                    singleton!(&db, Order).set_reversed(&mut db).to(false);
                    let _layer = salsa::Database::end_memo_layer(&mut db);
                    assert!(!query(&db));
                }

                // Exact native reads, rather than the equal value fingerprint,
                // must invalidate a candidate when accumulation starts or stops.
                singleton!(&db, State)
                    .set_bits(&mut db)
                    .to(if bits == 0 { 3 } else { 0 });
                singleton!(&db, Order).set_reversed(&mut db).to(true);
                db.executed.lock().unwrap().clear();
                assert!(query(&db));
                let actual = if native_own {
                    accumulated!(&db, native_guarded_variant, Diagnostic, new_key(&db, 3))
                } else {
                    accumulated!(&db, guarded_variant, Diagnostic, new_key(&db, 3))
                };
                assert_eq!(
                    actual.iter().map(|d| d.0).collect::<Vec<_>>(),
                    if bits == 0 {
                        vec![50, 0, 10, 1, 11]
                    } else {
                        vec![]
                    }
                );
                let executed = db.executed.lock().unwrap().clone();
                assert!(
                    executed.contains(&if native_own {
                        "native_guarded_variant"
                    } else {
                        "guarded_variant"
                    }),
                    "{executed:?}"
                );
            }
        }
    }
}

#[test]
fn cutoff_variants_reuse_after_restart_in_all_snapshot_formats() {
    for format in ["json", "binary", "segments"] {
        for bits in [0, 3] {
            let mut db = new_db(bits);
            assert!(salsa::PersistenceExt::register_cutoff(
                &db,
                "cutoff_producer",
                "producer_fingerprint",
            ));
            assert!(!ask!(&db, guarded_variant, new_key(&db, 3)));
            ask!(&db, producer_fingerprint, singleton!(&db, State));
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            assert!(ask!(&db, guarded_variant, new_key(&db, 3)));
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, Order).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            let mut db = match format {
                "json" => restore(&save_closing(db)),
                "binary" => {
                    salsa::PersistenceExt::verify_persisted_memos(&db);
                    let bytes =
                        rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
                    drop(db);
                    let mut restored = Db::default();
                    salsa::PersistenceExt::deserialize(
                        &mut restored,
                        &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                    )
                    .unwrap();
                    restored
                }
                _ => SegmentSnapshot::save_closing(db).restore(),
            };
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(&db, guarded_variant, new_key(&db, 3)));
            assert_eq!(
                accumulated!(&db, guarded_variant, Diagnostic, new_key(&db, 3))
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                if bits == 0 {
                    vec![]
                } else {
                    vec![50, 0, 10, 1, 11]
                }
            );
            assert!(!db.executed.lock().unwrap().contains(&"guarded_variant"));
        }
    }
}

#[test]
fn variants_reuse_their_own_payloads_without_codecs() {
    for segmented in [false, true] {
        let mut db = new_db(0);
        ask!(&db, mixed_own);
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, State).set_bits(&mut db).to(1);
        ask!(&db, mixed_own);
        let executed = db.executed.lock().unwrap().clone();
        salsa::PersistenceExt::keep_variants(&db);
        assert_eq!(*db.executed.lock().unwrap(), executed);
        singleton!(&db, State).set_bits(&mut db).to(0);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        ask!(&db, mixed_own);

        for _ in 0..2 {
            // Both codecs and native payloads must stay with the retained memo
            // across saves and repeated memo-layer swaps.
            if segmented {
                let _snapshot = SegmentSnapshot::save(&mut db);
            } else {
                let _snapshot = save(&mut db);
            }
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, State).set_bits(&mut db).to(1);
            db.executed.lock().unwrap().clear();
            assert_eq!(ask!(&db, mixed_own), 0);
            assert_eq!(accumulated!(&db, mixed_own, Diagnostic), [&Diagnostic(80)]);
            assert_eq!(
                accumulated!(&db, mixed_own, TransientDiagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [1]
            );
            assert!(
                db.executed.lock().unwrap().is_empty(),
                "reuse the native payloads"
            );
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, State).set_bits(&mut db).to(0);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            ask!(&db, mixed_own);
        }

        let mut db = if segmented {
            SegmentSnapshot::save_closing(db).restore()
        } else {
            restore(&save_closing(db))
        };
        singleton!(&db, State).set_bits(&mut db).to(1);
        assert_eq!(
            accumulated!(&db, mixed_own, TransientDiagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [1]
        );
        assert!(db.executed.lock().unwrap().contains(&"mixed_own"));
    }
}

#[test]
fn native_own_payload_variants_refresh_forwarded_children() {
    for restart in [false, true] {
        let mut db = new_db(1);
        let key = new_key(&db, 4);
        assert!(!ask!(&db, guarded_variant, key));
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        assert!(ask!(&db, guarded_variant, new_key(&db, 4)));
        salsa::PersistenceExt::keep_variants(&db);
        singleton!(&db, Order).set_reversed(&mut db).to(false);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        if restart {
            db = restore(&save_closing(db));
        }
        singleton!(&db, State).set_bits(&mut db).to(3);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, guarded_variant, new_key(&db, 4)));
        assert_eq!(
            accumulated!(&db, guarded_variant, Diagnostic, new_key(&db, 4))
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [1, 11, 0, 10]
        );
        assert_eq!(
            accumulated!(&db, guarded_variant, TransientDiagnostic, new_key(&db, 4))
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [80]
        );
        assert_eq!(
            db.executed.lock().unwrap().contains(&"guarded_variant"),
            restart
        );
    }
}

#[test]
fn native_own_payloads_do_not_bypass_variant_graph_validation() {
    for restart in [false, true] {
        for n in 0..4 {
            let mut db = new_db(if n == 3 { 0 } else { 3 });
            if n == 3 {
                assert!(salsa::PersistenceExt::register_cutoff(
                    &db,
                    "cutoff_producer",
                    "producer_fingerprint"
                ));
                ask!(&db, producer_fingerprint, singleton!(&db, State));
            }
            assert!(!ask!(&db, native_guarded_variant, new_key(&db, n)));
            salsa::Database::record_memo_layer(&mut db);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            assert!(ask!(&db, native_guarded_variant, new_key(&db, n)));
            salsa::PersistenceExt::keep_variants(&db);
            singleton!(&db, Order).set_reversed(&mut db).to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db);
            if restart {
                db = restore(&save_closing(db));
            }
            singleton!(&db, State).set_bits(&mut db).to(3);
            singleton!(&db, Order).set_reversed(&mut db).to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(&db, native_guarded_variant, new_key(&db, n)));
            assert_eq!(
                accumulated!(&db, native_guarded_variant, Diagnostic, new_key(&db, n))
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                if n == 3 {
                    vec![50, 0, 10, 1, 11]
                } else {
                    vec![0, 10, 1, 11]
                }
            );
            assert_eq!(
                accumulated!(
                    &db,
                    native_guarded_variant,
                    TransientDiagnostic,
                    new_key(&db, n)
                )
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
                [80]
            );
            assert_eq!(
                db.executed
                    .lock()
                    .unwrap()
                    .contains(&"native_guarded_variant"),
                n != 2 || restart,
                "native payloads must not bypass graph validation (n={n}, restart={restart})"
            );
        }
    }
}

#[test]
fn native_own_variants_preserve_starting_and_stopping_accumulation() {
    let mut db = new_db(0);
    ask!(&db, plain_leaf);
    salsa::Database::record_memo_layer(&mut db);
    singleton!(&db, State).set_bits(&mut db).to(1);
    ask!(&db, plain_leaf);
    salsa::PersistenceExt::keep_variants(&db);
    singleton!(&db, State).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    assert!(accumulated!(&db, plain_leaf, TransientDiagnostic).is_empty());

    salsa::Database::record_memo_layer(&mut db);
    singleton!(&db, State).set_bits(&mut db).to(1);
    db.executed.lock().unwrap().clear();
    assert_eq!(
        accumulated!(&db, plain_leaf, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [7]
    );
    assert!(db.executed.lock().unwrap().is_empty());
    salsa::PersistenceExt::keep_variants(&db);
    singleton!(&db, State).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    assert!(accumulated!(&db, plain_leaf, TransientDiagnostic).is_empty());
    singleton!(&db, State).set_bits(&mut db).to(2);
    assert_eq!(accumulated!(&db, plain_leaf, TransientDiagnostic).len(), 1);
    singleton!(&db, State).set_bits(&mut db).to(0);
    assert!(accumulated!(&db, plain_leaf, TransientDiagnostic).is_empty());
}

#[test]
fn forwarding_variants_still_observe_initially_empty_unsaved_producers() {
    for restart in [false, true] {
        let mut db = new_db(0);
        assert!(!ask!(&db, guarded_variant, new_key(&db, 0)));
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        assert!(ask!(&db, guarded_variant, new_key(&db, 0)));
        salsa::PersistenceExt::keep_variants(&db);
        singleton!(&db, Order).set_reversed(&mut db).to(false);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        if restart {
            db = restore(&save_closing(db));
        }
        singleton!(&db, State).set_bits(&mut db).to(3);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, guarded_variant, new_key(&db, 0)));
        assert_eq!(
            accumulated!(&db, guarded_variant, Diagnostic, new_key(&db, 0))
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [50, 0, 10, 1, 11],
        );
        let executed = db.executed.lock().unwrap();
        assert!(executed.contains(&"guarded_variant"), "{executed:?}");
        assert!(executed.contains(&"unsaved_producer"), "{executed:?}");
    }
}

#[test]
fn variants_cannot_drop_their_own_persistable_contributions() {
    let mut db = new_db(0);
    ask!(&db, leaf, new_key(&db, 0));
    salsa::Database::record_memo_layer(&mut db);
    singleton!(&db, State).set_bits(&mut db).to(1);
    assert_eq!(
        accumulated!(&db, leaf, Diagnostic, new_key(&db, 0)).len(),
        2
    );
    salsa::PersistenceExt::keep_variants(&db);
    singleton!(&db, State).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    assert!(accumulated!(&db, leaf, Diagnostic, new_key(&db, 0)).is_empty());
    // A value-only variant would return zero here but lose the contributions
    // when rebuilding its dependency data, despite their persistence codecs.
    singleton!(&db, State).set_bits(&mut db).to(1);
    db.executed.lock().unwrap().clear();
    assert_eq!(
        accumulated!(&db, leaf, Diagnostic, new_key(&db, 0)).len(),
        2
    );
    assert!(db.executed.lock().unwrap().is_empty(), "reuse the variant");
    let mut db = restore(&save_closing(db));
    singleton!(&db, State).set_bits(&mut db).to(0);
    assert!(accumulated!(&db, leaf, Diagnostic, new_key(&db, 0)).is_empty());
}

#[test]
fn restored_variants_keep_custom_payloads_lazy() {
    let mut db = new_db(0);
    ask!(&db, leaf, new_key(&db, 0));
    salsa::Database::record_memo_layer(&mut db);
    singleton!(&db, State).set_bits(&mut db).to(1);
    ask!(&db, leaf, new_key(&db, 0));
    salsa::PersistenceExt::keep_variants(&db);
    singleton!(&db, State).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);

    let db = restore(&save_closing(db));
    let mut db = restore(&save_closing(db));
    DECODED.with(|count| count.set(0));
    singleton!(&db, State).set_bits(&mut db).to(1);
    ask!(&db, leaf, new_key(&db, 0));
    assert_eq!(
        accumulated!(&db, leaf, Diagnostic, new_key(&db, 0)).len(),
        2
    );
    DECODED.with(|count| assert_eq!(count.get(), 0));
    for _ in 0..2 {
        let values = accumulated!(&db, leaf, Opaque, new_key(&db, 0));
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].0, 0);
    }
    DECODED.with(|count| assert_eq!(count.get(), 1));
    assert!(db.executed.lock().unwrap().is_empty(), "reuse the variant");
}

#[test]
fn variants_preserve_the_contributor_graph_and_refresh_empty_summaries() {
    for restart in [false, true] {
        let mut db = new_db(0);
        assert_eq!(diagnostics(&db), [99]);
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        assert_eq!(diagnostics(&db), [99]);
        salsa::PersistenceExt::keep_variants(&db);
        singleton!(&db, Order).set_reversed(&mut db).to(false);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        if restart {
            db = restore(&save_closing(db));
        }

        // Every child still returns zero, but its previously empty side outputs
        // change. A parent's matching variant must keep the original ordered
        // graph, refresh children, and recompute its accumulator summary.
        singleton!(&db, State).set_bits(&mut db).to(3);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert_eq!(diagnostics(&db), [99, 1, 11, 0, 10]);
        assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);

        let mut db = restore(&save_closing(db));
        assert_eq!(diagnostics(&db), [99, 1, 11, 0, 10]);
        assert!(db.executed.lock().unwrap().is_empty());
        singleton!(&db, State).set_bits(&mut db).to(0);
        assert_eq!(diagnostics(&db), [99]);
        assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
    }
}

#[derive(Default)]
struct Store(Mutex<HashMap<salsa::SpillKey, Vec<u8>>>);

impl salsa::SpillStore for Store {
    fn put(&self, key: salsa::SpillKey, bytes: &[u8]) {
        self.0.lock().unwrap().insert(key, bytes.to_vec());
    }

    fn get(&self, key: salsa::SpillKey) -> Option<Vec<u8>> {
        self.0.lock().unwrap().get(&key).cloned()
    }
}

#[derive(Default)]
struct UnavailableStore {
    data: Store,
    unavailable: AtomicBool,
    reads: AtomicUsize,
}

impl salsa::SpillStore for UnavailableStore {
    fn put(&self, key: salsa::SpillKey, bytes: &[u8]) {
        self.data.put(key, bytes);
    }

    fn get(&self, key: salsa::SpillKey) -> Option<Vec<u8>> {
        self.data.get(key)
    }

    fn try_get(
        &self,
        key: salsa::SpillKey,
    ) -> Result<Option<Vec<u8>>, Box<dyn std::error::Error + Send + Sync>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.unavailable.load(Ordering::SeqCst) {
            Err(Box::new(std::io::Error::from_raw_os_error(13)))
        } else {
            Ok(self.get(key))
        }
    }
}

#[test]
fn diagnostic_reads_do_not_restore_spilled_return_values() {
    let _guard = STORE_FIXTURE.lock().unwrap();
    let _reset = ResetStore;
    let store = Arc::new(UnavailableStore::default());
    common::set_spill_store(Some(store.clone()));
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.spill_persisted().written > 0);
    db.executed.lock().unwrap().clear();
    store.unavailable.store(true, Ordering::SeqCst);

    assert_eq!(
        try_accumulated!(&db, root, Diagnostic)
            .unwrap()
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [99, 0, 10, 1, 11]
    );
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
    let error = salsa::SpillError::catch(|| ask!(&db, root)).unwrap_err();
    assert!(matches!(error.kind(), salsa::SpillErrorKind::Read));
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert_eq!(ask!(&db, inspect_diagnostics), 5);
    assert_eq!(
        accumulated!(&db, inspect_diagnostics, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [99, 0, 10, 1, 11],
        "a diagnostic read inside a query must retain its native contributor edge"
    );
    store.unavailable.store(false, Ordering::SeqCst);
    assert_eq!(ask!(&db, root), 0);
    assert_eq!(*db.executed.lock().unwrap(), ["inspect_diagnostics"]);
}

// The store is process-wide; only these lifecycle tests install one.
static STORE_FIXTURE: Mutex<()> = Mutex::new(());

struct ResetStore;
impl Drop for ResetStore {
    fn drop(&mut self) {
        common::set_spill_store(None);
    }
}

#[test]
fn spilled_values_keep_diagnostics_through_restore_and_backdating() {
    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    common::set_spill_store(Some(Arc::new(Store::default())));
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    db.executed.lock().unwrap().clear();
    assert_eq!(db.spill_persisted().written, 4);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());

    let mut db = restore(&save_closing(db));
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
    db.spill_persisted();
    singleton!(&db, State).set_bits(&mut db).to(0);
    assert_eq!(diagnostics(&db), [99]);
    assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
    let db = restore(&save_closing(db));
    assert_eq!(diagnostics(&db), [99]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn evicting_return_values_preserves_contributions_without_reexecution() {
    let mut db = new_db(3);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    db.executed.lock().unwrap().clear();
    db.values_in_memory(true, true, &["leaf"], &mut |_, _| {});
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());
    db.values_in_memory(true, true, &[], &mut |_, _| {});
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert!(db.executed.lock().unwrap().is_empty());

    singleton!(&db, State).set_bits(&mut db).to(0);
    db.values_in_memory(true, true, &[], &mut |_, _| {});
    assert_eq!(diagnostics(&db), [99]);
    let db = restore(&save_closing(db));
    assert_eq!(diagnostics(&db), [99]);
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn reused_native_variants_validate_argument_tuples_in_later_revisions() {
    let mut db = new_db(3);
    capture_native_variant(&mut db);
    singleton!(&db, Order).set_reversed(&mut db).to(true);
    db.executed.lock().unwrap().clear();
    assert!(ask!(&db, native_variant));
    assert!(!db.executed.lock().unwrap().contains(&"native_variant"));

    // The original tuple validation edges cannot be fingerprinted and were
    // bypassed at capture. They must still precede retained native query links
    // when ordinary verification visits those memos in a later revision.
    for bits in [0, 3, 0] {
        singleton!(&db, State).set_bits(&mut db).to(bits);
        assert_eq!(
            accumulated!(&db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            if bits == 0 {
                vec![90]
            } else {
                vec![90, 61, 1, 11, 0, 10, 60]
            }
        );
        assert_eq!(
            accumulated!(&db, native_variant, TransientDiagnostic).len(),
            if bits == 0 { 0 } else { 2 }
        );
    }
}

#[test]
fn native_variants_reuse_evicted_producer_headers_without_reexecution() {
    let mut db = new_db(3);
    capture_native_variant(&mut db);
    for _ in 0..2 {
        db.values_in_memory(true, false, &["native_producer"], &mut |_, _| {});
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, native_variant));
        let executed = db.executed.lock().unwrap().clone();
        assert!(
            executed.is_empty(),
            "reuse evicted native headers: {executed:?}"
        );
        assert_eq!(
            accumulated!(&db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 61, 1, 11, 0, 10, 60]
        );
        assert_eq!(
            accumulated!(&db, native_variant, TransientDiagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [61, 60]
        );
        salsa::PersistenceExt::keep_variants(&db);
        singleton!(&db, Order).set_reversed(&mut db).to(false);
        let _layer = salsa::Database::end_memo_layer(&mut db);
        assert!(!ask!(&db, native_variant));
    }
}

fn leaf_owner(db: &impl Needs, _key: salsa::Id) -> salsa::QueryOwnership {
    use salsa::plumbing::AsId;
    salsa::QueryOwnership::owned([singleton!(db, State).as_id()])
}

#[test]
fn native_output_owners_reenter_after_variant_retirement() {
    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    for spill in [false, true] {
        common::set_spill_store(
            spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
        );
        let mut db = new_db(3);
        salsa::register_query_ownership::<side_output_variant, Db>(&mut db, leaf_owner).unwrap();
        salsa::register_query_ownership::<side_output_producer, Db>(&mut db, leaf_owner).unwrap();
        let owners = [singleton!(&db, State).as_id()];
        salsa::activate_owner_roots(&mut db, &owners);
        capture_side_output_variant(&mut db);

        let report = salsa::retire_owned_values(&mut db, &owners);
        assert_eq!(report.released, if spill { 3 } else { 2 });
        assert_eq!(report.retained, if spill { 0 } else { 1 });
        salsa::activate_owner_roots(&mut db, &owners);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        check_side_output_variant(&db, 3);
        assert!(
            !db.executed.lock().unwrap().contains(&"side_output_variant"),
            "reuse the parent while recreating retired output owners (spill={spill})"
        );
        // All recreated native owners and the reused parent must participate in
        // another retirement, even though the parent itself did not execute.
        assert_eq!(salsa::owner_index_stats(&mut db).memberships, 3);
        let report = salsa::retire_owned_values(&mut db, &owners);
        assert_eq!(report.released, if spill { 3 } else { 2 });
        assert_eq!(report.retained, if spill { 0 } else { 1 });
        salsa::activate_owner_roots(&mut db, &owners);
        singleton!(&db, State).set_bits(&mut db).to(0);
        check_side_output_variant(&db, 0);
    }
}

#[test]
fn native_variant_reuse_reattaches_ownership_after_retirement() {
    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    for spill in [false, true] {
        common::set_spill_store(
            spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
        );
        let mut db = new_db(3);
        salsa::register_query_ownership::<native_variant, Db>(&mut db, leaf_owner).unwrap();
        salsa::register_query_ownership::<native_producer, Db>(&mut db, leaf_owner).unwrap();
        let owners = [singleton!(&db, State).as_id()];
        salsa::activate_owner_roots(&mut db, &owners);
        capture_native_variant(&mut db);

        let report = salsa::retire_owned_values(&mut db, &owners);
        assert_eq!(report.released, if spill { 3 } else { 2 });
        assert_eq!(report.retained, if spill { 0 } else { 1 });
        salsa::activate_owner_roots(&mut db, &owners);
        singleton!(&db, Order).set_reversed(&mut db).to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(&db, native_variant));
        assert!(
            !db.executed.lock().unwrap().contains(&"native_variant"),
            "reuse the kept parent while recreating retired native producers"
        );
        assert_eq!(
            accumulated!(&db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 61, 1, 11, 0, 10, 60]
        );
        assert_eq!(
            accumulated!(&db, native_variant, TransientDiagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [61, 60]
        );
        // Header reuse reconstructs no native return values, so only the
        // parent's scalar payload has a RAM ownership membership. Fetching
        // the native values must recreate and attach both payloads normally.
        assert_eq!(salsa::owner_index_stats(&mut db).memberships, 1);
        salsa::with_session(&db, |session| {
            let key = session.detach(session.adopt(new_key(&db, 0)).unwrap());
            native_producer::in_session(session, key, 0);
        })
        .unwrap();
        salsa::with_session(&db, |session| {
            let key = session.detach(session.adopt(new_key(&db, 1)).unwrap());
            native_producer::in_session(session, key, 0);
        })
        .unwrap();
        assert_eq!(salsa::owner_index_stats(&mut db).memberships, 3);
        let report = salsa::retire_owned_values(&mut db, &owners);
        assert_eq!(report.released, if spill { 3 } else { 2 });
        assert_eq!(report.retained, if spill { 0 } else { 1 });

        salsa::activate_owner_roots(&mut db, &owners);
        singleton!(&db, State).set_bits(&mut db).to(0);
        assert_eq!(
            accumulated!(&db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90]
        );
        assert!(accumulated!(&db, native_variant, TransientDiagnostic).is_empty());
    }
}

#[test]
fn retiring_owned_values_preserves_native_contributions_and_reentry() {
    use salsa::plumbing::AsId;

    let _guard = STORE_FIXTURE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _reset = ResetStore;
    // Persistent values are retained without a store, or spilled with one.
    for spill in [false, true] {
        common::set_spill_store(
            spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
        );
        let mut db = new_db(3);
        salsa::register_query_ownership::<leaf, Db>(&mut db, leaf_owner).unwrap();
        let owners = [singleton!(&db, State).as_id()];
        salsa::activate_owner_roots(&mut db, &owners);
        assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
        db.executed.lock().unwrap().clear();
        let report = salsa::retire_owned_values(&mut db, &owners);
        assert_eq!(report.released, if spill { 2 } else { 0 });
        assert_eq!(report.retained, if spill { 0 } else { 2 });
        salsa::activate_owner_roots(&mut db, &owners);
        assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
        assert!(db.executed.lock().unwrap().is_empty());
        // Accumulated reads only need child metadata. Fetch the return values
        // themselves before expecting their RAM ownership links to reattach.
        ask!(&db, leaf, new_key(&db, 0));
        ask!(&db, leaf, new_key(&db, 1));
        assert_eq!(salsa::owner_index_stats(&mut db).memberships, 2);
        singleton!(&db, State).set_bits(&mut db).to(0);
        assert_eq!(diagnostics(&db), [99]);
        let db = restore(&save_closing(db));
        assert_eq!(diagnostics(&db), [99]);
        assert!(db.executed.lock().unwrap().is_empty());
    }
}

#[salsa::tracked(persist, returns(copy), cycle_fn = recover_cycle, cycle_initial = initial_cycle)]
fn cyclic<'db, 'b>(
    query: &salsa::Query<'db, 'b, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> u32 {
    Diagnostic(42).accumulate_in(query);
    if State::bits_in(State::get_in(query).unwrap(), query) == 0 {
        0
    } else {
        let n = *Key::n_in(query.slotted(key), query);
        *cyclic::in_query(query, Key::new_in(query, 1 - n).key())
    }
}

fn initial_cycle(_db: &impl Needs, _id: salsa::Id, _last: Option<&u32>, _key: Key<'_>) -> u32 {
    0
}

fn recover_cycle(
    _db: &impl Needs,
    _cycle: &salsa::Cycle,
    _last: &u32,
    value: u32,
    _key: Key<'_>,
) -> u32 {
    value
}

#[test]
fn restore_preserves_upstreams_rejection_of_accumulators_in_fixpoint_cycles() {
    for restart in [false, true] {
        let mut db = new_db(0);
        assert_eq!(
            accumulated!(&db, cyclic, Diagnostic, new_key(&db, 0)).len(),
            1
        );
        if restart {
            db = restore(&save_closing(db));
            assert_eq!(
                accumulated!(&db, cyclic, Diagnostic, new_key(&db, 0)).len(),
                1
            );
        }
        singleton!(&db, State).set_bits(&mut db).to(1);
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            accumulated!(&db, cyclic, Diagnostic, new_key(&db, 0));
        }))
        .expect_err("persistence must not bypass native cycle restrictions");
        let message = panic
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| panic.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert!(
            message.contains("doesn't support accumulated values"),
            "{message}"
        );
    }
}

#[test]
fn segmented_snapshots_restore_accumulators_without_replay() {
    let mut db = new_db(3);
    ask!(&db, root);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        &mut db,
        &mut MsgpackSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .unwrap();
    let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
    drop(db);
    let mut db = Db::default();
    for (index, bytes) in segments {
        salsa::PersistenceExt::restore_segment(
            &mut db,
            &header,
            index,
            &mut rmp_serde::Deserializer::new(bytes.as_slice()),
        )
        .unwrap();
    }
    salsa::PersistenceExt::finish_segments(&mut db, header);
    assert_eq!(diagnostics(&db), [99, 0, 10, 1, 11]);
    assert_eq!(
        accumulated!(&db, root, Opaque)
            .iter()
            .map(|v| v.0)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn binary_snapshots_preserve_payloads_and_summaries() {
    let mut db = new_db(3);
    ask!(&db, root);
    let bytes = rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db)).unwrap();
    drop(db);
    let mut restored = Db::default();
    salsa::PersistenceExt::deserialize(
        &mut restored,
        &mut rmp_serde::Deserializer::new(bytes.as_slice()),
    )
    .unwrap();
    assert_eq!(diagnostics(&restored), [99, 0, 10, 1, 11]);
    assert!(restored.executed.lock().unwrap().is_empty());
}

#[test]
fn atomic_restores_preserve_live_diagnostics_on_failure_and_keep_incoming_payloads_lazy() {
    let mut source = new_db(3);
    assert_eq!(diagnostics(&source), [99, 0, 10, 1, 11]);
    let text = save(&mut source);
    drop(source);
    let mut target = new_db(0);
    assert_eq!(diagnostics(&target), [99]);
    target.executed.lock().unwrap().clear();
    salsa::PersistenceExt::try_deserialize(
        &mut target,
        &mut serde_json::Deserializer::from_str(&text[..text.len() - 1]),
    )
    .unwrap_err();
    assert_eq!(diagnostics(&target), [99]);
    assert!(target.executed.lock().unwrap().is_empty());
    DECODED.set(0);
    salsa::PersistenceExt::try_deserialize(
        &mut target,
        &mut serde_json::Deserializer::from_str(&text),
    )
    .unwrap();
    assert_eq!(DECODED.get(), 0);
    assert_eq!(diagnostics(&target), [99, 0, 10, 1, 11]);
    assert_eq!(
        accumulated!(&target, root, Opaque)
            .iter()
            .map(|value| value.0)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert_eq!(DECODED.get(), 2);
    assert!(target.executed.lock().unwrap().is_empty());
    singleton!(&target, State).set_bits(&mut target).to(0);
    assert_eq!(diagnostics(&target), [99]);
}

#[test]
fn atomic_segmented_restores_preserve_native_diagnostics_without_replay() {
    let mut source = new_db(3);
    ask!(&source, root);
    let mut header = Vec::new();
    let mut segments = Vec::new();
    salsa::PersistenceExt::save_segments(
        &mut source,
        &mut MsgpackSink {
            header: &mut header,
            segments: &mut segments,
        },
    )
    .unwrap();
    drop(source);
    let mut target = new_db(0);
    assert_eq!(diagnostics(&target), [99]);
    target.executed.lock().unwrap().clear();
    let mut txn =
        salsa::PersistenceExt::begin_restore(&mut target, rmp_serde::from_slice(&header).unwrap())
            .unwrap();
    for (index, bytes) in &segments {
        txn.restore_segment(*index, &mut rmp_serde::Deserializer::new(&bytes[..]))
            .unwrap();
    }
    txn.commit().unwrap();
    assert_eq!(diagnostics(&target), [99, 0, 10, 1, 11]);
    assert!(target.executed.lock().unwrap().is_empty());
}

struct SegmentSnapshot {
    header: String,
    parts: Vec<(salsa::Segment, String)>,
}

impl SegmentSnapshot {
    fn restore_via(&self, format: usize) -> Db {
        if format == 0 {
            return self.restore();
        }
        let mut db = Db::default();
        match format {
            1 => {
                let header = serde_json::from_str(&self.header).unwrap();
                for (segment, text) in &self.parts {
                    salsa::PersistenceExt::restore_segment(
                        &mut db,
                        &header,
                        segment.index,
                        &mut serde_json::Deserializer::from_str(text),
                    )
                    .unwrap();
                }
                salsa::PersistenceExt::finish_segments(&mut db, header);
            }
            2 | 3 => {
                let text = self.monolithic_json();
                let mut de = serde_json::Deserializer::from_str(&text);
                if format == 2 {
                    salsa::PersistenceExt::deserialize(&mut db, &mut de).unwrap();
                } else {
                    salsa::PersistenceExt::try_deserialize(&mut db, &mut de).unwrap();
                }
            }
            _ => unreachable!(),
        }
        db
    }

    // Keep each segment's raw JSON, including its entry order, so the same
    // incomplete contributor graph reaches the monolithic restore unchanged.
    fn monolithic_json(&self) -> String {
        let header: serde_json::Value = serde_json::from_str(&self.header).unwrap();
        let ingredients = self
            .parts
            .iter()
            .map(|(segment, text)| format!("\"{}\":{text}", segment.index))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{"format":{},"runtime":{},"pages":{},"ingredients":{{{ingredients}}}}}"#,
            header["format"], header["runtime"], header["pages"]
        )
    }

    fn save(db: &mut Db) -> Self {
        salsa::PersistenceExt::verify_persisted_memos(db);
        let mut header = String::new();
        let mut parts = Vec::new();
        salsa::PersistenceExt::try_save_segments(
            db,
            &mut JsonSink {
                header: &mut header,
                parts: &mut parts,
            },
        )
        .unwrap();
        Self { header, parts }
    }

    /// Saves a database and ends it, so that what is restored from the save is the only storage of its type alive.
    fn save_closing(mut db: Db) -> Self {
        Self::save(&mut db)
    }

    fn restore(&self) -> Db {
        let mut db = Db::default();
        let mut txn = salsa::PersistenceExt::begin_restore(
            &mut db,
            serde_json::from_str(&self.header).unwrap(),
        )
        .unwrap();
        for (segment, text) in &self.parts {
            txn.restore_segment(segment.index, &mut serde_json::Deserializer::from_str(text))
                .unwrap();
        }
        txn.commit().unwrap();
        db
    }

    fn part(&self, name: &str) -> &(salsa::Segment, String) {
        self.parts.iter().find(|(s, _)| s.name == name).unwrap()
    }
}

// Preserve ingredient entry order: its universe and set table precede its memos.
struct OrderedEntries(Vec<(String, serde_json::Value)>);

impl<'de> serde::Deserialize<'de> for OrderedEntries {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Entries;
        impl<'de> serde::de::Visitor<'de> for Entries {
            type Value = OrderedEntries;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("ordered ingredient entries")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<Self::Value, M::Error> {
                let mut entries = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    entries.push(entry);
                }
                Ok(OrderedEntries(entries))
            }
        }
        de.deserialize_map(Entries)
    }
}

impl serde::Serialize for OrderedEntries {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = ser.serialize_map(Some(self.0.len()))?;
        for (key, value) in &self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

fn change_diagnostics_without_changing_parent_values(db: &mut Db, bits: u32, certify: bool) {
    singleton!(db, State).set_bits(db).to(bits);
    ask!(db, leaf, new_key(db, 0));
    ask!(db, leaf, new_key(db, 1));
    db.executed.lock().unwrap().clear();
    if certify {
        assert!(db.certify_unchanged_memos().certified > 0);
    } else {
        salsa::PersistenceExt::verify_persisted_memos(db);
    }
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn diagnostic_summary_changes_invalidate_unchanged_segment_claims() {
    for certify in [false, true] {
        for (before, after) in [(0, 3), (3, 0)] {
            let mut db = new_db(before);
            ask!(&db, branch);
            let saved = SegmentSnapshot::save(&mut db);
            drop(db);
            let mut db = saved.restore();
            change_diagnostics_without_changing_parent_values(&mut db, after, certify);
            let changed = SegmentSnapshot::save(&mut db);
            let (segment, bytes) = changed.part("branch");
            assert_ne!(bytes, &saved.part("branch").1);
            assert!(
                !segment.unchanged,
                "a changed accumulator summary must be saved"
            );
            drop(db);
            let db = changed.restore();
            let expected = if after == 0 {
                vec![]
            } else {
                vec![0, 10, 1, 11]
            };
            assert_eq!(
                accumulated!(&db, branch, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(db.executed.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn chunk_reuse_does_not_restore_an_old_accumulator_summary() {
    for certify in [false, true] {
        for (before, after) in [(0, 3), (3, 0), (3, 1)] {
            let mut db = new_db(before);
            ask!(&db, branch);
            let saved = SegmentSnapshot::save(&mut db);
            let (segment, text) = saved.part("branch");
            let entries: OrderedEntries = serde_json::from_str(text).unwrap();
            assert_eq!(entries.0.len(), 3, "tables and the parent memo");
            let plan = vec![salsa::PlannedChunk {
                first_key: entries.0[0].0.clone(),
                entries: entries.0.len() as u64,
                keys: salsa::key_digest(entries.0.iter().map(|(key, _)| key.as_str())),
            }];
            drop(db);
            let mut db = saved.restore();
            change_diagnostics_without_changing_parent_values(&mut db, after, certify);
            salsa::PersistenceExt::set_chunk_plan(&mut db, vec![(segment.index, plan)]);
            let mut changed = SegmentSnapshot::save(&mut db);
            let (_, text) = changed
                .parts
                .iter_mut()
                .find(|(s, _)| s.name == "branch")
                .unwrap();
            let mut next: OrderedEntries = serde_json::from_str(text).unwrap();
            let reused = next
                .0
                .iter()
                .any(|(key, _)| key.starts_with(salsa::REUSED_PREFIX));
            if before == 0 || after == 0 {
                assert!(
                    !reused,
                    "the parent summary changed, despite an equal return value"
                );
            } else {
                assert!(reused, "unchanged summaries should still allow chunk reuse");
                // The snapshot consumer substitutes the previous chunk's entries.
                next.0 = entries.0;
                *text = serde_json::to_string(&next).unwrap();
            }
            drop(db);
            let db = changed.restore();
            let expected = match after {
                0 => vec![],
                1 => vec![0, 10],
                _ => vec![0, 10, 1, 11],
            };
            assert_eq!(
                accumulated!(&db, branch, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                expected
            );
            assert!(db.executed.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn keyed_invalidations_refresh_diagnostics_without_executing_equal_valued_parents() {
    for touch_scope in [false, true] {
        for certify in [false, true] {
            let db = new_db(0);
            ask!(&db, keyed_branch);
            let mut db = SegmentSnapshot::save_closing(db).restore();
            for (bits, n, expected) in [
                (1, 0, vec![20]),
                (3, 1, vec![20, 21]),
                (2, 0, vec![21]),
                (0, 1, vec![]),
            ] {
                db.executed.lock().unwrap().clear();
                singleton!(&db, State).set_bits(&mut db).to(bits);
                if touch_scope {
                    let scope = if n == 0 {
                        singleton!(&db, State).as_id()
                    } else {
                        singleton!(&db, Order).as_id()
                    };
                    salsa::keyed::touch_all(&db, scope);
                } else {
                    salsa::keyed::touch(
                        &db,
                        salsa::with_session(&db, |session| Key::new_in(session, n).key().id())
                            .unwrap(),
                    );
                }
                // Refresh only the changed contributor before certification.
                // Its return value backdates, but the diagnostic summary must not.
                salsa::with_session(&db, |session| {
                    keyed_leaf::in_session(session, Key::new_in(session, n).key())
                })
                .unwrap();
                if certify {
                    assert!(db.certify_unchanged_memos().certified > 0);
                }
                assert_eq!(
                    accumulated!(&db, keyed_branch, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(
                    *db.executed.lock().unwrap(),
                    [if n == 0 {
                        "keyed_leaf_0"
                    } else {
                        "keyed_leaf_1"
                    }],
                    "neither the other scope nor the backdated parent should execute"
                );
                db = SegmentSnapshot::save_closing(db).restore();
                assert_eq!(
                    accumulated!(&db, keyed_branch, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert!(db.executed.lock().unwrap().is_empty());
            }
        }
    }
}

#[test]
fn memo_layer_swaps_keep_diagnostics_with_their_contributors() {
    for restart in [false, true] {
        let mut db = new_db(1);
        assert_eq!(diagnostics(&db), [99, 0, 10]);
        if restart {
            db = SegmentSnapshot::save_closing(db).restore();
        }
        salsa::Database::record_memo_layer(&mut db);
        singleton!(&db, State).set_bits(&mut db).to(2);
        assert_eq!(diagnostics(&db), [99, 1, 11]);
        singleton!(&db, State).set_bits(&mut db).to(1);
        let mut layer = salsa::Database::end_memo_layer(&mut db);
        assert!(!layer.is_empty());
        assert_eq!(diagnostics(&db), [99, 0, 10]);

        for bits in [2, 1, 2, 1] {
            singleton!(&db, State).set_bits(&mut db).to(bits);
            layer = salsa::Database::swap_memo_layer(&mut db, layer);
            db.executed.lock().unwrap().clear();
            let expected = if bits == 1 {
                vec![99, 0, 10]
            } else {
                vec![99, 1, 11]
            };
            assert_eq!(diagnostics(&db), expected);
            assert!(
                db.executed
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|query| *query == "leaf")
            );
        }
        // A layer is bound to its storage, so what is saved and restored is the database as the loop leaves it (the last bits were 1).
        let saved = SegmentSnapshot::save_closing(db);
        let restored = saved.restore();
        assert_eq!(diagnostics(&restored), [99, 0, 10]);
        assert!(restored.executed.lock().unwrap().is_empty());
    }
}

#[salsa::tracked(returns(copy))]
fn diagnostic_history_creator<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("diagnostic_history_creator");
    let bits = State::bits_in(State::get_in(query).unwrap(), query);
    OwnedOutput::new_in(query, bits, bits);
    Opaque(bits).accumulate_in(query);
    0
}

#[salsa::tracked(persist, returns(copy))]
fn diagnostic_history_root<'db, 'b>(query: &salsa::Query<'db, 'b, impl Needs>) -> u32 {
    query.db().record("diagnostic_history_root");
    State::bits_in(State::get_in(query).unwrap(), query)
        + *diagnostic_history_creator::in_query(query)
}

fn diagnostic_history() -> Db {
    let mut db = new_db(0);
    ask!(&db, diagnostic_history_root);
    salsa::Database::record_memo_layer(&mut db);
    singleton!(&db, State).set_bits(&mut db).to(1);
    ask!(&db, diagnostic_history_root);
    salsa::PersistenceExt::keep_variants(&db);
    singleton!(&db, State).set_bits(&mut db).to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db);
    ask!(&db, diagnostic_history_root);
    singleton!(&db, State).set_bits(&mut db).to(2);
    ask!(&db, diagnostic_history_root);
    db.executed.lock().unwrap().clear();
    db
}

#[test]
fn historical_snapshot_encoding_preserves_typed_errors_and_call_sites() {
    #[track_caller]
    fn attempt(db: &mut Db) -> salsa::SaveError {
        // Isolate the parent segment: the failing payload is owned by its
        // historical graph, not by the native creator's live/retained memos.
        salsa::PersistenceExt::try_save_segments(db, &mut EncodeRoot).unwrap_err()
    }
    for adopted in [false, true] {
        let mut db = diagnostic_history();
        if adopted {
            singleton!(&db, State).set_bits(&mut db).to(1);
            assert_eq!(ask!(&db, diagnostic_history_root), 1);
        }
        REJECT_ENCODE.set(true);
        let line = line!() + 1;
        let error = attempt(&mut db);
        REJECT_ENCODE.set(false);
        assert_eq!(
            error.kind(),
            salsa::SaveErrorKind::Accumulator {
                accumulator: "Opaque"
            }
        );
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(
            std::error::Error::source(&error)
                .unwrap()
                .is::<rmp_serde::encode::Error>()
        );
        assert!(format!("{:?}", eyre::Report::new(error)).contains("test codec refused to encode"));
        assert!(db.executed.lock().unwrap().is_empty());
        // Retry both encoding and reading after the failed save.
        save(&mut db);
        singleton!(&db, State).set_bits(&mut db).to(1);
        assert_eq!(accumulated!(&db, diagnostic_history_root, Opaque)[0].0, 1);
    }
}

#[test]
fn historical_snapshot_decoding_preserves_typed_errors_and_call_sites() {
    #[track_caller]
    fn read(session: &salsa::Session<'_, '_, Db>, adopted: bool) -> salsa::AccumulatorReadError {
        if adopted {
            diagnostic_history_root::try_accumulated_in::<Opaque, _>(session)
                .err()
                .unwrap()
        } else {
            diagnostic_history_creator::try_accumulated_in::<Opaque, _>(session)
                .err()
                .unwrap()
        }
    }
    for adopted in [false, true] {
        let db = diagnostic_history();
        let mut restored = restore(&save_closing(db));
        singleton!(&restored, State).set_bits(&mut restored).to(1);
        if adopted {
            assert_eq!(ask!(&restored, diagnostic_history_root), 1);
        }
        REJECT_DECODE.set(Some(1));
        let (error, line) = salsa::with_session(&restored, |session| {
            let line = line!() + 1;
            let error = read(session, adopted);
            (error, line)
        })
        .unwrap();
        REJECT_DECODE.set(None);
        assert_eq!(error.location().file(), file!());
        assert_eq!(error.location().line(), line);
        assert!(
            std::error::Error::source(&error)
                .unwrap()
                .is::<rmp_serde::decode::Error>()
        );
        assert!(restored.executed.lock().unwrap().is_empty());
        assert_eq!(
            accumulated!(&restored, diagnostic_history_root, Opaque)[0].0,
            1
        );
        assert!(restored.executed.lock().unwrap().is_empty());
    }
}

/// Serializes the header and each ingredient to MessagePack, to find out whether it can be.
struct Encode;

impl salsa::SegmentSink for Encode {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, part: &T) -> Result<(), Self::Error> {
        rmp_serde::to_vec(part).map(|_| ())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        _: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        rmp_serde::to_vec(part).map(|_| ())
    }
}

/// Collects the header and each ingredient as MessagePack.
struct MsgpackSink<'a> {
    header: &'a mut Vec<u8>,
    segments: &'a mut Vec<(u32, Vec<u8>)>,
}

impl salsa::SegmentSink for MsgpackSink<'_> {
    type Error = rmp_serde::encode::Error;

    fn header<T: serde::Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        *self.header = rmp_serde::to_vec(value)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.segments
            .push((segment.index, rmp_serde::to_vec(value)?));
        Ok(())
    }
}

/// Collects the header and each ingredient as JSON text.
struct JsonSink<'a> {
    header: &'a mut String,
    parts: &'a mut Vec<(salsa::Segment, String)>,
}

impl salsa::SegmentSink for JsonSink<'_> {
    type Error = serde_json::Error;

    fn header<T: serde::Serialize>(&mut self, value: &T) -> Result<(), Self::Error> {
        *self.header = serde_json::to_string(value)?;
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        value: &T,
    ) -> Result<(), Self::Error> {
        self.parts.push((segment, serde_json::to_string(value)?));
        Ok(())
    }
}

/// Serializes only the ingredient of the history root, which is the one that fails.
struct EncodeRoot;

impl salsa::SegmentSink for EncodeRoot {
    type Error = serde_json::Error;

    fn header<T: serde::Serialize>(&mut self, _: &T) -> Result<(), Self::Error> {
        Ok(())
    }

    fn segment<T: serde::Serialize>(
        &mut self,
        segment: salsa::Segment,
        part: &T,
    ) -> Result<(), Self::Error> {
        if segment.name == "diagnostic_history_root" {
            serde_json::to_vec(part)?;
        }
        Ok(())
    }
}
