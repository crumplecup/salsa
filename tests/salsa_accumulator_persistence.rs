#![recursion_limit = "512"]
#![cfg(all(feature = "persistence", feature = "accumulator"))]

//! Persist native contributions without replacing their query graph or weakening
//! backdating, execution order, or DAG deduplication.

mod common;
#[path = "common/process.rs"]
mod process;
#[path = "common/transaction.rs"]
mod transaction;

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
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Diagnostic(u32);

// Custom codecs do not require serde implementations on the accumulated type.
#[salsa::accumulator(persist(serialize = encode_opaque, deserialize = decode_opaque))]
#[derive(Clone)]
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
#[derive(Clone)]
struct TransientDiagnostic(u32);

trait TestDb: Database {
    fn record(&self, query: &'static str);
}

#[salsa::db(jars(State, Order, Diagnostic, Opaque, TransientDiagnostic, Key<'static>, Scratch<'static>, OwnedOutput<'static>, TransientKey<'static>, leaf, branch, keyed_leaf, keyed_branch, root, inspect_diagnostics, transient, flattened, forwarding, forwarded, variant_forwarded, variant_order, summary_forwarding, variant_restored, scalar_forwarding, scalar_variant, native_producer, native_forwarding, native_variant, guarded_variant, native_guarded_variant, unsaved_producer, unsaved_parent, cutoff_producer, producer_fingerprint, cutoff_parent, untracked_forwarding, untracked_parent, forwarding_with_outputs, specified_output, side_output_producer, side_output_variant, owned_specified, observe_output, output_owner, outputs_parent, keyed_forwarding, keyed_forwarded, plain_leaf, mixed, mixed_own, interruptible, cyclic, diagnostic_history_creator, diagnostic_history_root), spill(common::GlobalSpill))]
#[derive(Clone)]
struct Db {
    storage: Storage<Self>,
    executed: Arc<Mutex<Vec<&'static str>>>,
}

impl Db {
    fn open() -> (Self, salsa::Outside<Self>) {
        let (storage, outside) = salsa::Storage::open();
        (
            Self {
                storage,
                executed: Default::default(),
            },
            outside,
        )
    }
}

impl Database for Db {}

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

/// A new struct, whose handle is not wanted.
macro_rules! make {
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

/// What a session lent, kept after it.
fn copies<A: Clone>(lent: Vec<&A>) -> Vec<A> {
    lent.into_iter().cloned().collect()
}

/// What a query accumulated, read in a session of the database.
macro_rules! accumulated {
    ($outside:expr, $db:expr, $query:ident, $A:ty) => {
        $outside
            .session($db, |session| {
                copies($query::accumulated_in::<$A, _>(session).unwrap())
            })
            .unwrap()
    };
    ($outside:expr, $db:expr, $query:ident, $A:ty, $a:expr) => {{
        let a = $a;
        $outside
            .session($db, |session| {
                copies(
                    $query::accumulated_in::<$A, _>(session, session.attach(a).unwrap()).unwrap(),
                )
            })
            .unwrap()
    }};
}

/// What a query accumulated, or the error that reading a payload gave.
macro_rules! try_accumulated {
    ($outside:expr, $db:expr, $query:ident, $A:ty) => {
        $outside
            .session($db, |session| {
                $query::accumulated_in::<$A, _>(session).map(copies)
            })
            .unwrap()
    };
    ($outside:expr, $db:expr, $query:ident, $A:ty, $a:expr) => {{
        let a = $a;
        $outside
            .session($db, |session| {
                $query::accumulated_in::<$A, _>(session, session.attach(a).unwrap()).map(copies)
            })
            .unwrap()
    }};
}

/// The interned key of a number, as the database holds it.
fn new_key(outside: &mut salsa::Outside<Db>, db: &Db, n: u32) -> salsa::Detached<Key<'static>, Db> {
    outside
        .session(db, |session| {
            let made = Key::new_in(session, n).key();
            session.detach(made)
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
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("leaf");
    let n = *Key::n_in(query.slotted(key), query);
    if State::bits_in(State::get_in(query).unwrap(), query) & (1 << n) != 0 {
        Diagnostic(n).accumulate_in(query);
        Diagnostic(n + 10).accumulate_in(query);
        Opaque(n).accumulate_in(query);
    }
    Ok(0)
}

#[salsa::tracked(persist, returns(copy))]
fn branch<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("branch");
    Ok(*{
        let arg = Key::new_in(query, 0).key();
        leaf::in_query(query, arg)
    }? + *{
        let arg = Key::new_in(query, 1).key();
        leaf::in_query(query, arg)
    }?)
}

#[salsa::tracked(persist, returns(copy))]
fn keyed_leaf<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    let n = *Key::n_in(query.slotted(key), query);
    query.db().record(if n == 0 {
        "keyed_leaf_0"
    } else {
        "keyed_leaf_1"
    });
    let (bits, durability) = {
        let arg = |query: &mut _| State::bits_in(State::get_in(query).unwrap(), query);
        salsa::keyed::unrecorded(query, arg)
    };
    let scope = if n == 0 {
        State::get_in(query).unwrap().id()
    } else {
        Order::get_in(query).unwrap().id()
    };
    salsa::keyed::read(query, scope, key.id(), durability);
    if bits & (1 << n) != 0 {
        Diagnostic(n + 20).accumulate_in(query);
    }
    Ok(0)
}

#[salsa::tracked(persist, returns(copy))]
fn keyed_branch<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("keyed_branch");
    Ok(*{
        let arg = Key::new_in(query, 0).key();
        keyed_leaf::in_query(query, arg)
    }? + *{
        let arg = Key::new_in(query, 1).key();
        keyed_leaf::in_query(query, arg)
    }?)
}

#[salsa::tracked(persist, returns(copy))]
fn root<'db, 'b>(query: &mut salsa::Query<'db, 'b, '_, impl Needs>) -> Result<u32, salsa::Stopped> {
    query.db().record("root");
    Diagnostic(99).accumulate_in(query);
    // Call order decides contribution order.
    Ok(
        if Order::reversed_in(Order::get_in(query).unwrap(), query) {
            let leaf = *{
                let arg = Key::new_in(query, 1).key();
                leaf::in_query(query, arg)
            }?;
            leaf + *branch::in_query(query)?
        } else {
            let branch = *branch::in_query(query)?;
            branch
                + *{
                    let arg = Key::new_in(query, 1).key();
                    leaf::in_query(query, arg)
                }?
        },
    )
}

#[salsa::tracked(returns(copy))]
fn inspect_diagnostics<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<usize, salsa::Stopped> {
    query.db().record("inspect_diagnostics");
    Ok(root::accumulated_in::<Diagnostic, _>(query).unwrap().len())
}

#[salsa::tracked(returns(copy))]
fn transient<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("transient");
    Ok(*branch::in_query(query)?)
}

#[salsa::tracked(persist, returns(copy))]
fn flattened<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("flattened");
    Ok(*transient::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("forwarding");
    // Call order decides contribution order.
    Ok(
        if Order::reversed_in(Order::get_in(query).unwrap(), query) {
            let leaf = *{
                let arg = Key::new_in(query, 1).key();
                leaf::in_query(query, arg)
            }?;
            leaf + *transient::in_query(query)?
        } else {
            let transient = *transient::in_query(query)?;
            transient
                + *{
                    let arg = Key::new_in(query, 1).key();
                    leaf::in_query(query, arg)
                }?
        },
    )
}

#[salsa::tracked(persist, returns(copy))]
fn forwarded<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("forwarded");
    Diagnostic(90).accumulate_in(query);
    Ok(*forwarding::in_query(query)? + *flattened::in_query(query)?)
}

// Its value changes with the order, so returning a kept result is observable
// independently of the equal-valued diagnostic producers below it.
#[salsa::tracked(persist, returns(copy))]
fn variant_forwarded<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("variant_forwarded");
    Diagnostic(90).accumulate_in(query);
    forwarding::in_query(query)?;
    Ok(Order::reversed_in(Order::get_in(query).unwrap(), query))
}

#[salsa::tracked(persist, returns(copy))]
fn variant_order<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    Ok(Order::reversed_in(Order::get_in(query).unwrap(), query))
}

#[salsa::tracked(returns(copy))]
fn summary_forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    let reversed = *variant_order::in_query(query)?;
    if reversed {
        {
            let arg = Key::new_in(query, 1).key();
            leaf::in_query(query, arg)
        }?;
        branch::in_query(query)?;
    } else {
        branch::in_query(query)?;
        {
            let arg = Key::new_in(query, 1).key();
            leaf::in_query(query, arg)
        }?;
    }
    Ok(reversed)
}

#[salsa::tracked(persist, returns(copy))]
fn variant_restored<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("variant_restored");
    Diagnostic(90).accumulate_in(query);
    Ok(*summary_forwarding::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn scalar_forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    let reversed = *variant_order::in_query(query)?;
    let changed = State::bits_in(State::get_in(query).unwrap(), query) != 0;
    if changed {
        Diagnostic(88).accumulate_in(query);
    }
    Ok(reversed)
}

#[salsa::tracked(persist, returns(copy))]
fn scalar_variant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("scalar_variant");
    Diagnostic(90).accumulate_in(query);
    Ok(*scalar_forwarding::in_query(query)?)
}

// Neither the return value nor the generated multi-argument tuple has a codec.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NativeValue;

#[salsa::tracked(returns(copy))]
fn native_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Detached<Key<'static>, Db>,
    offset: u32,
) -> Result<NativeValue, salsa::Stopped> {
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
    forwarding::in_query(query)?;
    Ok(NativeValue)
}

#[salsa::tracked(returns(copy))]
fn native_forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    {
        let arg = {
            let made = Key::new_in(query, 0).key();
            query.detach(made)
        };
        native_producer::in_query(query, arg, 0)
    }?;
    {
        let arg = {
            let made = Key::new_in(query, 1).key();
            query.detach(made)
        };
        native_producer::in_query(query, arg, 0)
    }?;
    Ok(0)
}

#[salsa::tracked(persist, returns(copy))]
fn native_variant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("native_variant");
    Diagnostic(90).accumulate_in(query);
    let reversed = Order::reversed_in(Order::get_in(query).unwrap(), query);
    if reversed {
        {
            let arg = {
                let made = Key::new_in(query, 1).key();
                query.detach(made)
            };
            native_producer::in_query(query, arg, 0)
        }?;
        native_forwarding::in_query(query)?;
    } else {
        native_forwarding::in_query(query)?;
        {
            let arg = {
                let made = Key::new_in(query, 1).key();
                query.detach(made)
            };
            native_producer::in_query(query, arg, 0)
        }?;
    }
    Ok(reversed)
}

#[salsa::tracked(persist, returns(copy))]
fn guarded_variant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("guarded_variant");
    match *Key::n_in(query.slotted(key), query) {
        0 => *unsaved_producer::in_query(query)?,
        1 => *untracked_forwarding::in_query(query)?,
        2 => *forwarding_with_outputs::in_query(query)?,
        3 => *{
            let arg = State::get_in(query).unwrap().key();
            cutoff_producer::in_query(query, arg)
        }?,
        4 => {
            TransientDiagnostic(80).accumulate_in(query);
            *forwarding::in_query(query)?
        }
        _ => unreachable!(),
    };
    Ok(Order::reversed_in(Order::get_in(query).unwrap(), query))
}

// A native own payload must not mask an unsupported child graph. Payload and
// contributor replay are separate requirements even when only one is reported.
#[salsa::tracked(persist, returns(copy))]
fn native_guarded_variant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("native_guarded_variant");
    TransientDiagnostic(80).accumulate_in(query);
    match *Key::n_in(query.slotted(key), query) {
        0 => {
            query.report_untracked_read();
            *transient::in_query(query)?
        }
        1 => *untracked_forwarding::in_query(query)?,
        2 => *forwarding_with_outputs::in_query(query)?,
        3 => *{
            let arg = State::get_in(query).unwrap().key();
            cutoff_producer::in_query(query, arg)
        }?,
        _ => unreachable!(),
    };
    Ok(Order::reversed_in(Order::get_in(query).unwrap(), query))
}

#[salsa::tracked(returns(copy))]
fn unsaved_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("unsaved_producer");
    if State::bits_in(State::get_in(query).unwrap(), query) != 0 {
        Diagnostic(50).accumulate_in(query);
    }
    Ok(*transient::in_query(query)?)
}

#[salsa::tracked(persist, returns(copy))]
fn unsaved_parent<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("unsaved_parent");
    Ok(*unsaved_producer::in_query(query)?)
}

#[salsa::tracked(returns(copy))]
fn cutoff_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    state: salsa::Branded<'db, 'b, State>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("cutoff_producer");
    if State::bits_in(query.slotted(state), query) != 0 {
        Diagnostic(50).accumulate_in(query);
    }
    Ok(*transient::in_query(query)?)
}

#[salsa::tracked(persist, returns(copy))]
fn producer_fingerprint<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    state: salsa::Branded<'db, 'b, State>,
) -> Result<u32, salsa::Stopped> {
    Ok(*cutoff_producer::in_query(query, state)?)
}

#[salsa::tracked(persist, returns(copy))]
fn cutoff_parent<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("cutoff_parent");
    Ok(*{
        let arg = State::get_in(query).unwrap().key();
        cutoff_producer::in_query(query, arg)
    }?)
}

#[salsa::tracked(returns(copy))]
fn untracked_forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("untracked_forwarding");
    query.report_untracked_read();
    Ok(*transient::in_query(query)?)
}

#[salsa::tracked(persist, returns(copy))]
fn untracked_parent<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("untracked_parent");
    Ok(*untracked_forwarding::in_query(query)?)
}

#[salsa::tracked]
struct Scratch<'db> {
    n: u32,
}

#[salsa::tracked(returns(copy))]
fn forwarding_with_outputs<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("forwarding_with_outputs");
    let scratch = Scratch::new_in(query, 0);
    specified_output::specify_in(query, scratch, 1);
    Ok(*transient::in_query(query)?)
}

#[salsa::tracked(specify, returns(copy))]
fn specified_output<'db, 'b>(
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _scratch: salsa::Branded<'db, 'b, Scratch<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

#[salsa::tracked(returns(copy))]
fn side_output_producer<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Detached<Key<'static>, Db>,
    offset: u32,
) -> Result<salsa::Detached<Scratch<'static>, Db>, salsa::Stopped> {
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
    let scratch = specified_output::specify_in(query, scratch, bits + n);
    if bits & (1 << n) != 0 {
        Diagnostic(base + n).accumulate_in(query);
        TransientDiagnostic(base + n).accumulate_in(query);
    }
    transient::in_query(query)?;
    Ok(query.detach(scratch.key()))
}

#[salsa::tracked(persist, returns(copy))]
fn side_output_variant<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<bool, salsa::Stopped> {
    query.db().record("side_output_variant");
    Diagnostic(90).accumulate_in(query);
    let reversed = Order::reversed_in(Order::get_in(query).unwrap(), query);
    for n in if reversed { [1, 0] } else { [0, 1] } {
        {
            let arg = {
                let made = Key::new_in(query, n).key();
                query.detach(made)
            };
            side_output_producer::in_query(query, arg, 0)
        }?;
    }
    Ok(reversed)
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
    _query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    _output: salsa::Branded<'db, 'b, OwnedOutput<'db>>,
) -> Result<u32, salsa::Stopped> {
    Ok(0)
}

#[salsa::tracked(returns(copy))]
fn observe_output<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    output: salsa::Branded<'db, 'b, OwnedOutput<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("observe_output");
    TransientDiagnostic(100 + OwnedOutput::value_in(query.slotted(output), query))
        .accumulate_in(query);
    Ok(0)
}

#[salsa::tracked(persist, returns(copy))]
fn output_owner<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<(bool, salsa::Detached<OwnedOutput<'static>, Db>), salsa::Stopped> {
    query.db().record("output_owner");
    let mode = *Key::n_in(query.slotted(key), query);
    let reversed = Order::reversed_in(Order::get_in(query).unwrap(), query);
    Diagnostic(90).accumulate_in(query);
    // Exercise both codec-free and fully persistable own contributions.
    if mode != 4 {
        TransientDiagnostic(91).accumulate_in(query);
    }
    if reversed {
        {
            let arg = Key::new_in(query, 1).key();
            leaf::in_query(query, arg)
        }?;
        transient::in_query(query)?;
    } else {
        transient::in_query(query)?;
        {
            let arg = Key::new_in(query, 1).key();
            leaf::in_query(query, arg)
        }?;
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
    let output_slot = output.slotted();
    if mode == 3 {
        owned_specified::specify_in(query, output, u32::from(reversed));
    }
    if matches!(mode, 0 | 1) {
        observe_output::in_query(query, output_slot.key())?;
    }
    Ok((reversed, query.detach(output_slot.key())))
}

#[salsa::tracked(persist, returns(copy))]
fn outputs_parent<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("outputs_parent");
    Ok(*forwarding_with_outputs::in_query(query)?)
}

#[salsa::interned]
struct TransientKey<'db> {
    n: u32,
}

#[salsa::tracked(returns(copy))]
fn keyed_forwarding<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    key: salsa::Branded<'db, 'b, TransientKey<'db>>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("keyed_forwarding");
    let n = *TransientKey::n_in(query.slotted(key), query);
    Ok(*{
        let arg = Key::new_in(query, n).key();
        leaf::in_query(query, arg)
    }?)
}

#[salsa::tracked(persist, returns(copy))]
fn keyed_forwarded<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("keyed_forwarded");
    Ok(*{
        let arg = TransientKey::new_in(query, 0).key();
        keyed_forwarding::in_query(query, arg)
    }?)
}

#[salsa::tracked(persist, returns(copy))]
fn plain_leaf<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("plain_leaf");
    if State::bits_in(State::get_in(query).unwrap(), query) != 0 {
        TransientDiagnostic(7).accumulate_in(query);
    }
    Ok(0)
}

#[salsa::tracked(persist, returns(copy))]
fn mixed<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("mixed");
    Diagnostic(88).accumulate_in(query);
    Ok(*plain_leaf::in_query(query)?)
}

#[salsa::tracked(persist, returns(copy))]
fn mixed_own<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("mixed_own");
    Diagnostic(80).accumulate_in(query);
    TransientDiagnostic(State::bits_in(State::get_in(query).unwrap(), query)).accumulate_in(query);
    Ok(0)
}

/// The name and the value of an output that `output_owner` made.
fn output_fields(
    outside: &mut salsa::Outside<Db>,
    db: &Db,
    output: salsa::Detached<OwnedOutput<'static>, Db>,
) -> (u32, u32) {
    outside
        .session(db, |session| {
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
fn bits_of(outside: &mut salsa::Outside<Db>, db: &Db) -> u32 {
    outside
        .session(db, |session| {
            State::bits_in(State::get_in(session).unwrap(), session)
        })
        .unwrap()
}

fn new_db(bits: u32) -> (Db, salsa::Outside<Db>) {
    let (db, mut outside) = Db::open();
    make!(outside, &db, State, bits);
    make!(outside, &db, Order, false);
    (db, outside)
}

fn diagnostics(outside: &mut salsa::Outside<Db>, db: &Db) -> Vec<u32> {
    accumulated!(outside, db, root, Diagnostic)
        .iter()
        .map(|d| d.0)
        .collect()
}

/// Saves a database and ends it, so that the one restored from the save is the only storage of its type alive.
fn save_closing(outside: &mut salsa::Outside<Db>, mut db: Db) -> String {
    save(outside, &mut db)
}

fn save(outside: &mut salsa::Outside<Db>, db: &mut Db) -> String {
    salsa::PersistenceExt::verify_persisted_memos(db, outside);
    serde_json::to_string(&salsa::PersistenceExt::as_serialize(db, outside)).unwrap()
}

fn restore(text: &str) -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = Db::open();
    salsa::PersistenceExt::deserialize(
        &mut db,
        &mut outside,
        &mut serde_json::Deserializer::from_str(text),
    )
    .unwrap();
    (db, outside)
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
    process::across_restart(
        "restore_reuses_contributions_in_execution_order_with_dag_deduplication",
        || {
            let (db, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            assert!(db.executed.lock().unwrap().is_empty());
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            assert_eq!(diagnostics(&mut outside, &db), [99, 1, 11, 0, 10]);
            assert_eq!(*db.executed.lock().unwrap(), ["root"]);
        },
    );
}

#[test]
fn custom_payloads_decode_once_on_first_accumulated_read() {
    process::across_restart(
        "custom_payloads_decode_once_on_first_accumulated_read",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, root);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            DECODED.with(|count| count.set(0));
            ask!(outside, &db, root);
            diagnostics(&mut outside, &db);
            let again = save(&mut outside, &mut db);
            DECODED.with(|count| assert_eq!(count.get(), 0));
            for _ in 0..2 {
                assert_eq!(
                    accumulated!(outside, &db, root, Opaque)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    [0, 1]
                );
            }
            DECODED.with(|count| assert_eq!(count.get(), 2));
            assert_eq!(save(&mut outside, &mut db), again);
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn codec_errors_report_the_read_call_site_through_tracked_helpers() {
    #[track_caller]
    fn inner(
        session: &mut salsa::Session<'_, '_, '_, Db, salsa::Outer>,
    ) -> salsa::AccumulatorReadError {
        root::accumulated_in::<Opaque, _>(session).err().unwrap()
    }

    #[track_caller]
    fn outer(
        session: &mut salsa::Session<'_, '_, '_, Db, salsa::Outer>,
    ) -> salsa::AccumulatorReadError {
        inner(session)
    }

    fn untracked(
        session: &mut salsa::Session<'_, '_, '_, Db, salsa::Outer>,
    ) -> (salsa::AccumulatorReadError, u32) {
        let line = line!() + 1;
        let error = outer(session);
        (error, line)
    }

    process::across_restart(
        "codec_errors_report_the_read_call_site_through_tracked_helpers",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, root);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            REJECT_DECODE.set(Some(1));
            let errors = outside
                .session(&db, |session| {
                    let direct_line = line!() + 1;
                    let direct = root::accumulated_in::<Opaque, _>(session).err().unwrap();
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
                    format!("{:?}", eyre::Report::new(error))
                        .contains(&format!("{}:{line}:", file!()))
                );
            }
        },
    );
}

#[test]
fn accumulator_reads_return_codec_errors_with_tracked_call_sites() {
    use std::error::Error;

    #[track_caller]
    fn inner<'q, 'db>(
        session: &mut salsa::Session<'db, '_, 'q, Db, salsa::Outer>,
        key: salsa::Detached<Key<'static>, Db>,
        keyed: bool,
    ) -> Result<Vec<&'q Opaque>, salsa::AccumulatorReadError> {
        if keyed {
            let key = session.attach(key).unwrap();
            leaf::accumulated_in::<Opaque, _>(session, key)
        } else {
            root::accumulated_in::<Opaque, _>(session)
        }
    }

    #[track_caller]
    fn outer<'q, 'db>(
        session: &mut salsa::Session<'db, '_, 'q, Db, salsa::Outer>,
        key: salsa::Detached<Key<'static>, Db>,
        keyed: bool,
    ) -> Result<Vec<&'q Opaque>, salsa::AccumulatorReadError> {
        inner(session, key, keyed)
    }

    fn untracked<'q, 'db>(
        session: &mut salsa::Session<'db, '_, 'q, Db, salsa::Outer>,
        key: salsa::Detached<Key<'static>, Db>,
        keyed: bool,
        line: &Cell<u32>,
    ) -> Result<Vec<&'q Opaque>, salsa::AccumulatorReadError> {
        line.set(line!() + 1);
        outer(session, key, keyed)
    }

    process::across_restart(
        "accumulator_reads_return_codec_errors_with_tracked_call_sites",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, root);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            let key = new_key(&mut outside, &db, 1);
            REJECT_DECODE.set(Some(1));
            let mut failures = vec![];
            for keyed in [false, true] {
                for mode in 0..3 {
                    let line = Cell::new(0);
                    let failure = outside
                        .session(&db, |session| {
                            match mode {
                                0 if keyed => {
                                    line.set(line!() + 1);
                                    leaf::accumulated_in::<Opaque, _>(
                                        session,
                                        session.attach(key).unwrap(),
                                    )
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
                            }
                            .map(drop)
                        })
                        .unwrap()
                        .expect_err("the codec rejects the saved contributions");
                    failures.push((failure, line.get()));
                }
            }
            REJECT_DECODE.set(None);

            for (error, line) in failures {
                assert!(error.source().unwrap().is::<rmp_serde::decode::Error>());
                assert_eq!(error.location().file(), file!());
                assert_eq!(error.location().line(), line);
            }
            assert_eq!(
                try_accumulated!(outside, &db, root, Opaque).unwrap().len(),
                2
            );
        },
    );
}

#[test]
fn fallible_reads_return_codec_errors_without_poisoning_payloads() {
    process::across_restart(
        "fallible_reads_return_codec_errors_without_poisoning_payloads",
        || {
            let (mut db, mut outside) = new_db(3);
            ask!(outside, &db, root);

            save(&mut outside, &mut db)
        },
        |saved: String| {
            let (mut db, mut outside) = restore(&saved);
            DECODED.set(0);
            REJECT_DECODE.set(Some(1));
            let result = try_accumulated!(outside, &db, root, Opaque);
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
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            assert_eq!(save(&mut outside, &mut db), saved);
            assert_eq!(
                try_accumulated!(outside, &db, root, Opaque)
                    .unwrap()
                    .iter()
                    .map(|value| value.0)
                    .collect::<Vec<_>>(),
                [0, 1]
            );
            // The successful first contributor was retained; only the failure retries.
            assert_eq!(DECODED.get(), 3);
            assert_eq!(
                try_accumulated!(outside, &db, root, Opaque).unwrap().len(),
                2
            );
            assert_eq!(DECODED.get(), 3);
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn failed_encoding_returns_a_save_error_and_keeps_live_contributions() {
    let (mut db, mut outside) = new_db(3);
    ask!(outside, &db, root);
    let saved = save(&mut outside, &mut db);
    REJECT_ENCODE.set(true);
    let result = serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside));
    REJECT_ENCODE.set(false);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("test codec refused to encode")
    );
    assert_eq!(
        try_accumulated!(outside, &db, root, Opaque).unwrap().len(),
        2
    );
    assert_eq!(save(&mut outside, &mut db), saved);
}

#[test]
fn typed_saves_preserve_accumulator_codec_errors_in_live_and_retained_memos() {
    #[track_caller]
    fn attempt(outside: &mut salsa::Outside<Db>, db: &mut Db, segmented: bool) -> salsa::SaveError {
        if segmented {
            salsa::PersistenceExt::try_save_segments(db, outside, &mut Encode).unwrap_err()
        } else {
            salsa::PersistenceExt::try_serialize(
                db,
                outside,
                &mut serde_json::Serializer::new(Vec::new()),
            )
            .unwrap_err()
        }
    }

    process::each(
        "typed_saves_preserve_accumulator_codec_errors_in_live_and_retained_memos",
        &[false, true],
        |&retained| {
            process::across_restart(
                "typed_saves_preserve_accumulator_codec_errors_in_live_and_retained_memos",
                || {
                    let (mut db, mut outside) = new_db(if retained { 0 } else { 1 });
                    ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
                    if retained {
                        salsa::Database::record_memo_layer(&mut db, &mut outside);
                        let hoisted0 = singleton!(outside, &db, State);
                        State::set_bits(&mut outside, hoisted0, &mut db)
                            .unwrap()
                            .to(1);
                        ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
                        salsa::PersistenceExt::keep_variants(&db, &mut outside);
                        let hoisted0 = singleton!(outside, &db, State);
                        State::set_bits(&mut outside, hoisted0, &mut db)
                            .unwrap()
                            .to(0);
                        let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                        ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
                    }
                    db.executed.lock().unwrap().clear();
                    for segmented in [false, true] {
                        REJECT_ENCODE.set(true);
                        let line = line!() + 1;
                        let error = attempt(&mut outside, &mut db, segmented);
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
                            format!("{:?}", eyre::Report::new(error))
                                .contains("test codec refused to encode")
                        );
                    }
                    // The failure leaves the live memo or held variant available for retry.
                    let saved = save(&mut outside, &mut db);
                    assert!(db.executed.lock().unwrap().is_empty());
                    saved
                },
                |saved: String| {
                    let (mut restored, mut outside) = restore(&saved);
                    if retained {
                        let hoisted0 = singleton!(outside, &restored, State);
                        State::set_bits(&mut outside, hoisted0, &mut restored)
                            .unwrap()
                            .to(1);
                    }
                    assert_eq!(
                        try_accumulated!(
                            outside,
                            &restored,
                            leaf,
                            Opaque,
                            new_key(&mut outside, &restored, 0)
                        )
                        .unwrap()[0]
                            .0,
                        0
                    );
                    assert!(restored.executed.lock().unwrap().is_empty());
                },
            );
        },
    );
}

#[test]
fn typed_saves_keep_accumulator_bytes_identical_and_restored_payloads_lazy() {
    process::across_restart(
        "typed_saves_keep_accumulator_bytes_identical_and_restored_payloads_lazy",
        || {
            let (mut db, mut outside) = new_db(3);
            ask!(outside, &db, root);
            let legacy_json = save(&mut outside, &mut db);
            let legacy_binary =
                rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                    .unwrap();
            ENCODED.set(0);
            let mut json = Vec::new();
            salsa::PersistenceExt::try_serialize(
                &mut db,
                &mut outside,
                &mut serde_json::Serializer::new(&mut json),
            )
            .unwrap();
            assert_eq!(json, legacy_json.as_bytes());
            assert_eq!(
                ENCODED.get(),
                2,
                "encode each contributor once, without preflight encoding"
            );
            let mut binary = Vec::new();
            salsa::PersistenceExt::try_serialize(
                &mut db,
                &mut outside,
                &mut rmp_serde::Serializer::new(&mut binary),
            )
            .unwrap();
            assert_eq!(binary, legacy_binary);

            legacy_json
        },
        |legacy_json: String| {
            let (mut restored, mut outside) = restore(&legacy_json);
            ENCODED.set(0);
            DECODED.set(0);
            let mut json = Vec::new();
            salsa::PersistenceExt::try_serialize(
                &mut restored,
                &mut outside,
                &mut serde_json::Serializer::new(&mut json),
            )
            .unwrap();
            assert_eq!(json, legacy_json.as_bytes());
            assert_eq!(ENCODED.get(), 0);
            assert_eq!(DECODED.get(), 0);
            assert!(restored.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn malformed_payloads_return_decode_errors_without_reexecuting_queries() {
    process::each(
        "malformed_payloads_return_decode_errors_without_reexecuting_queries",
        &[("[193]", false), ("[]", true)],
        |&(payload, has_io_source)| {
            process::across_restart(
                "malformed_payloads_return_decode_errors_without_reexecuting_queries",
                || {
                    let (mut db, mut outside) = new_db(3);
                    ask!(outside, &db, root);
                    save(&mut outside, &mut db)
                },
                |saved: String| {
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
                    let mut malformed = saved.clone();
                    malformed.replace_range(offsets[0]..offsets[0] + "[145,0]".len(), payload);
                    let (db, mut outside) = restore(&malformed);
                    for _ in 0..2 {
                        let error = try_accumulated!(outside, &db, root, Opaque).err().unwrap();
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
                    assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
                    assert!(db.executed.lock().unwrap().is_empty());
                },
            );
        },
    );
}

#[test]
fn concurrent_restored_reads_share_one_decoded_payload_per_contributor() {
    process::across_restart(
        "concurrent_restored_reads_share_one_decoded_payload_per_contributor",
        || {
            let (mut db, mut outside) = new_db(3);
            ask!(outside, &db, root);

            save(&mut outside, &mut db)
        },
        |saved: String| {
            let (mut db, mut outside) = restore(&saved);
            let readers = 8;
            let barrier = Arc::new(std::sync::Barrier::new(readers));
            let results = std::thread::scope(|scope| {
                let handles: Vec<_> = (0..readers)
                    .map(|_| {
                        let db = db.clone();
                        let mut outside = outside.another();
                        let barrier = barrier.clone();
                        scope.spawn(move || {
                            DECODED.with(|count| count.set(0));
                            barrier.wait();
                            let addresses: Vec<_> = outside
                                .session(&db, |session| {
                                    let values =
                                        root::accumulated_in::<Opaque, _>(session).unwrap();
                                    assert_eq!(
                                        values.iter().map(|v| v.0).collect::<Vec<_>>(),
                                        [0, 1]
                                    );
                                    values
                                        .into_iter()
                                        .map(|v| std::ptr::from_ref(v) as usize)
                                        .collect()
                                })
                                .unwrap();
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
            assert_eq!(save(&mut outside, &mut db), saved);
        },
    );
}

#[salsa::tracked(persist, returns(copy))]
fn interruptible<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("interruptible");
    let bits = State::bits_in(State::get_in(query).unwrap(), query);
    {
        let arg = Key::new_in(query, 0).key();
        leaf::in_query(query, arg)
    }?;
    Diagnostic(bits).accumulate_in(query);
    Opaque(bits).accumulate_in(query);
    Ok(match bits {
        u32::MAX => panic!("interrupted after accumulating"),
        value if value == u32::MAX - 1 => {
            std::panic::resume_unwind(Box::new(salsa::Cancelled::Local));
        }
        _ => 0,
    })
}

#[test]
fn failed_executions_do_not_publish_partial_contributions_or_poison_restored_memos() {
    const TEST: &str =
        "failed_executions_do_not_publish_partial_contributions_or_poison_restored_memos";
    let mut params = Vec::new();
    for previous in [false, true] {
        for failure in [u32::MAX, u32::MAX - 1] {
            params.push((previous, failure));
        }
    }
    process::each(TEST, &params, |&(previous, failure)| {
        // The processes: one that makes the database (and, when there was a previous run, saves it for the one that fails), one that fails
        // and saves what is left, one that restores that and runs the query, and one that restores what that saved.
        let stages = if previous { 4 } else { 3 };
        process::across_restarts::<String>(TEST, stages, |stage, saved| {
            let stage = stage + usize::from(!previous);
            let (mut db, mut outside) = match &saved {
                None => new_db(failure),
                Some(text) => restore(text),
            };
            match stage {
                0 => {
                    let hoisted0 = singleton!(outside, &db, State);
                    State::set_bits(&mut outside, hoisted0, &mut db)
                        .unwrap()
                        .to(0);
                    assert_eq!(
                        accumulated!(outside, &db, interruptible, Diagnostic).len(),
                        1
                    );
                    save_closing(&mut outside, db)
                }
                1 => {
                    if previous {
                        let hoisted0 = singleton!(outside, &db, State);
                        State::set_bits(&mut outside, hoisted0, &mut db)
                            .unwrap()
                            .to(failure);
                    }
                    let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        accumulated!(outside, &db, interruptible, Diagnostic);
                    }));
                    assert!(failed.is_err());

                    // Saving must not publish the failed execution's partial map. Do
                    // not verify here: verification would retry the failing query.
                    serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                        &mut db,
                        &mut outside,
                    ))
                    .unwrap()
                }
                2 => {
                    let hoisted0 = singleton!(outside, &db, State);
                    State::set_bits(&mut outside, hoisted0, &mut db)
                        .unwrap()
                        .to(1);
                    assert_eq!(
                        accumulated!(outside, &db, interruptible, Diagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        [1, 0, 10]
                    );
                    save_closing(&mut outside, db)
                }
                _ => {
                    assert_eq!(
                        accumulated!(outside, &db, interruptible, Opaque)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        [1, 0]
                    );
                    assert!(db.executed.lock().unwrap().is_empty());
                    String::new()
                }
            }
        });
    });
}

#[test]
fn unread_payloads_survive_repeated_saves() {
    // Three processes: the first makes and saves, the second restores and saves what it restored, the third restores that.
    let first = process::across_restarts::<Vec<String>>(
        "unread_payloads_survive_repeated_saves",
        3,
        |stage, saved| match stage {
            0 => {
                let (mut db, mut outside) = new_db(3);
                ask!(outside, &db, root);
                vec![save(&mut outside, &mut db)]
            }
            1 => {
                let mut saved = saved.unwrap();
                let (mut db, mut outside) = restore(&saved[0]);
                saved.push(save(&mut outside, &mut db));
                saved
            }
            _ => {
                let saved = saved.unwrap();
                let (db, mut outside) = restore(&saved[1]);
                assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
                assert!(db.executed.lock().unwrap().is_empty());
                saved
            }
        },
    );
    assert_eq!(first[0], first[1]);
}

#[test]
fn restored_summaries_follow_diagnostic_changes_when_return_values_backdate() {
    // One process for the first save, one for each change after it, and one for what the last save holds: each restores what the one
    // before saved, and checks that the diagnostics are those of the change before.
    const CHANGES: [u32; 4] = [3, 1, 0, 2];
    fn expected(bits: u32) -> Vec<u32> {
        let mut expected = vec![99];
        for n in 0..2 {
            if bits & (1 << n) != 0 {
                expected.extend([n, n + 10]);
            }
        }
        expected
    }
    process::across_restarts::<String>(
        "restored_summaries_follow_diagnostic_changes_when_return_values_backdate",
        2 + CHANGES.len(),
        |stage, text| {
            let Some(text) = text else {
                let (db, mut outside) = new_db(0);
                assert_eq!(diagnostics(&mut outside, &db), [99]);
                return save_closing(&mut outside, db);
            };
            let (mut db, mut outside) = restore(&text);
            if stage >= 2 {
                assert_eq!(diagnostics(&mut outside, &db), expected(CHANGES[stage - 2]));
                assert!(db.executed.lock().unwrap().is_empty());
            }
            let Some(&bits) = CHANGES.get(stage - 1) else {
                return String::new();
            };
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(bits);
            ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
            ask!(outside, &db, leaf, new_key(&mut outside, &db, 1));
            db.executed.lock().unwrap().clear();
            let report = db.certify_unchanged_memos(&mut outside);
            assert!(report.certified >= 2, "{report:?}");
            assert_eq!(diagnostics(&mut outside, &db), expected(bits));
            assert!(db.executed.lock().unwrap().is_empty());
            save_closing(&mut outside, db)
        },
    );
}

#[test]
fn mixed_codecs_refresh_only_the_child_without_a_codec() {
    process::across_restart(
        "mixed_codecs_refresh_only_the_child_without_a_codec",
        || {
            let (db, mut outside) = new_db(1);
            ask!(outside, &db, mixed);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            assert_eq!(
                accumulated!(outside, &db, mixed, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [88]
            );
            assert_eq!(
                accumulated!(outside, &db, mixed, TransientDiagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [7]
            );
            assert_eq!(*db.executed.lock().unwrap(), ["plain_leaf"]);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            assert!(accumulated!(outside, &db, mixed, TransientDiagnostic).is_empty());
        },
    );
}

#[test]
fn transparent_contributor_links_restore_without_replay() {
    process::across_restart(
        "transparent_contributor_links_restore_without_replay",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, flattened);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            assert_eq!(
                accumulated!(outside, &db, flattened, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [0, 10, 1, 11]
            );
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn saving_forwarded_contributors_does_not_require_idle_interned_keys_to_be_current() {
    process::across_restart(
        "saving_forwarded_contributors_does_not_require_idle_interned_keys_to_be_current",
        || {
            let (mut db, mut outside) = new_db(3);
            ask!(outside, &db, keyed_forwarded);
            db.synthetic_write(&mut outside, salsa::Changeable::LOW);
            // Neither this key nor its forwarding query is persisted or enumerated by
            // the save. Inspecting the contributor graph must tolerate its idle key.

            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            assert_eq!(
                accumulated!(outside, &db, keyed_forwarded, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [0, 10]
            );
            assert!(db.executed.lock().unwrap().is_empty());
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            assert!(accumulated!(outside, &db, keyed_forwarded, Diagnostic).is_empty());
        },
    );
}

#[test]
fn unordered_restored_sets_cannot_stand_in_for_ordered_contributor_links() {
    // Four processes: the first saves segments and makes the older shape of one; the second restores that and checks what it reads; the
    // third restores it again and saves what that holds as text; the fourth restores the text.
    process::across_restarts::<Saved>(
        "unordered_restored_sets_cannot_stand_in_for_ordered_contributor_links",
        4,
        |stage, saved| match stage {
            0 => {
                let (mut db, mut outside) = new_db(3);
                ask!(outside, &db, flattened);
                let mut saved = SegmentSnapshot::save(&mut outside, &mut db);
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
                Saved::Segments(saved)
            }
            1 => {
                let saved = saved.unwrap();
                let (direct, mut outside) = saved.restore();
                assert_eq!(
                    accumulated!(outside, &direct, flattened, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [0, 10, 1, 11]
                );
                saved
            }
            2 => {
                let (mut db, mut outside) = saved.unwrap().restore();
                let text = serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                    &mut db,
                    &mut outside,
                ))
                .unwrap();
                assert!(db.executed.lock().unwrap().is_empty());
                Saved::Text(text)
            }
            _ => {
                let (db, mut outside) = saved.unwrap().restore();
                assert_eq!(
                    accumulated!(outside, &db, flattened, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [0, 10, 1, 11]
                );
                assert_eq!(*db.executed.lock().unwrap(), ["flattened", "transient"]);
                Saved::Text(String::new())
            }
        },
    );
}

#[test]
fn missing_restored_contributor_links_replay_in_every_restore_api() {
    const TEST: &str = "missing_restored_contributor_links_replay_in_every_restore_api";
    let mut params = Vec::new();
    for format in 0..4 {
        for bits in [0, 3] {
            for reversed in [false, true] {
                for partial in [false, true] {
                    params.push((format, bits, reversed, partial));
                }
            }
        }
    }
    process::each(TEST, &params, |&(format, bits, reversed, partial)| {
        // The process that makes and tampers with the save, the one that restores it in `format` and saves it again, and the one that
        // restores the repaired graph.
        process::across_restarts::<SegmentSnapshot>(TEST, 3, |stage, snapshot| match stage {
            0 => {
                let (mut source, mut outside) = new_db(bits);
                let hoisted0 = singleton!(outside, &source, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut source)
                    .unwrap()
                    .to(reversed);
                ask!(outside, &source, variant_forwarded);
                let mut saved = SegmentSnapshot::save(&mut outside, &mut source);
                let (_, text) = saved
                    .parts
                    .iter_mut()
                    .find(|(s, _)| s.name == "variant_forwarded")
                    .unwrap();
                let mut entries: OrderedEntries = serde_json::from_str(text).unwrap();
                let links = entries.0.last_mut().unwrap().1["revisions"]["origin"]["SharedDerived"]
                    [1]
                .as_array_mut()
                .unwrap();
                assert!(links.len() > 1);
                links.truncate(usize::from(partial));
                *text = serde_json::to_string(&entries).unwrap();
                saved
            }
            1 => {
                DECODED.set(0);
                let (mut db, mut outside) = snapshot.unwrap().restore_via(format);
                assert_eq!(DECODED.get(), 0);
                assert!(db.executed.lock().unwrap().is_empty());
                for current in [bits, 3 - bits, bits] {
                    if bits_of(&mut outside, &db) != current {
                        let hoisted0 = singleton!(outside, &db, State);
                        State::set_bits(&mut outside, hoisted0, &mut db)
                            .unwrap()
                            .to(current);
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
                        try_accumulated!(outside, &db, variant_forwarded, Diagnostic)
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
                SegmentSnapshot::save_closing(&mut outside, db)
            }
            _ => {
                // A repaired graph remains reusable after another save.
                let (db, mut outside) = snapshot.unwrap().restore_via(format);
                let mut expected = vec![90];
                if bits != 0 {
                    expected.extend(if reversed {
                        [1, 11, 0, 10]
                    } else {
                        [0, 10, 1, 11]
                    });
                }
                assert_eq!(
                    accumulated!(outside, &db, variant_forwarded, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(ask!(outside, &db, variant_forwarded), reversed);
                assert!(db.executed.lock().unwrap().is_empty());
                SegmentSnapshot {
                    header: String::new(),
                    parts: Vec::new(),
                }
            }
        });
    });
}

#[test]
fn forwarded_contributors_preserve_order_deduplication_and_lazy_codecs_across_resaves() {
    const TEST: &str =
        "forwarded_contributors_preserve_order_deduplication_and_lazy_codecs_across_resaves";
    process::each(TEST, &[false, true], |&reversed| {
        let expected = if reversed {
            vec![90, 1, 11, 0, 10]
        } else {
            vec![90, 0, 10, 1, 11]
        };
        // Four processes: what is made and saved as text, what that is restored and saved again in binary, what that is restored and saved
        // again as segments, and what that is restored: none of the restores encodes or decodes a payload.
        process::across_restarts::<Saved>(TEST, 4, |stage, saved| match stage {
            0 => {
                let (mut db, mut outside) = new_db(3);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(reversed);
                assert_eq!(
                    accumulated!(outside, &db, forwarded, Diagnostic)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                Saved::text(&mut outside, db)
            }
            1 => {
                let (mut db, mut outside) = saved.unwrap().restore();
                ENCODED.set(0);
                DECODED.set(0);
                // Save unread maps twice, including a binary round trip: neither the
                // value sets nor the ordered contributor lane may replace the other.
                let bytes =
                    rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                        .unwrap();
                assert_eq!((ENCODED.get(), DECODED.get()), (0, 0));
                Saved::Binary(bytes)
            }
            2 => {
                let (db, mut outside) = saved.unwrap().restore();
                assert_eq!((ENCODED.get(), DECODED.get()), (0, 0));
                Saved::segments(&mut outside, db)
            }
            _ => {
                let (db, mut outside) = saved.unwrap().restore();
                assert_eq!(ENCODED.get(), 0);
                assert_eq!(DECODED.get(), 0);
                assert_eq!(
                    accumulated!(outside, &db, forwarded, Diagnostic)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert_eq!(
                    accumulated!(outside, &db, forwarded, Opaque)
                        .iter()
                        .map(|v| v.0)
                        .collect::<Vec<_>>(),
                    if reversed { vec![1, 0] } else { vec![0, 1] }
                );
                assert_eq!(DECODED.get(), 2);
                assert!(db.executed.lock().unwrap().is_empty());
                Saved::Text(String::new())
            }
        });
    });
}

#[test]
fn forwarded_summaries_follow_backdated_values_without_reexecuting_parents() {
    const TEST: &str = "forwarded_summaries_follow_backdated_values_without_reexecuting_parents";
    const CHANGES: [u32; 4] = [3, 0, 2, 1];
    fn expected(bits: u32) -> Vec<u32> {
        let mut expected = vec![90];
        for n in 0..2 {
            if bits & (1 << n) != 0 {
                expected.extend([n, n + 10]);
            }
        }
        expected
    }
    let diagnostics = |outside: &mut salsa::Outside<Db>, db: &Db| {
        accumulated!(outside, db, forwarded, Diagnostic)
            .iter()
            .map(|v| v.0)
            .collect::<Vec<_>>()
    };
    let mut params = Vec::new();
    for certify in [false, true] {
        for before in [0, 3] {
            params.push((certify, before));
        }
    }
    process::each(TEST, &params, |&(certify, before)| {
        // One process makes and saves; the next restores that, and each of the others restores what the one before saved as segments, checks
        // what the change before it left, and makes the next; the last only checks.
        process::across_restarts::<Saved>(TEST, 2 + CHANGES.len(), |stage, saved| {
            let Some(saved) = saved else {
                let (db, mut outside) = new_db(before);
                ask!(outside, &db, forwarded);
                return Saved::text(&mut outside, db);
            };
            let (mut db, mut outside) = saved.restore();
            if stage == 1 {
                assert_eq!(ask!(outside, &db, forwarded), 0);
                assert!(db.executed.lock().unwrap().is_empty());
            } else {
                assert_eq!(diagnostics(&mut outside, &db), expected(CHANGES[stage - 2]));
                assert!(db.executed.lock().unwrap().is_empty());
            }
            let Some(&bits) = CHANGES.get(stage - 1) else {
                return Saved::Text(String::new());
            };
            change_diagnostics_without_changing_parent_values(&mut outside, &mut db, bits, certify);
            assert_eq!(diagnostics(&mut outside, &db), expected(bits));
            assert!(db.executed.lock().unwrap().is_empty());
            Saved::segments(&mut outside, db)
        });
    });
}

#[test]
fn forwarding_value_dependencies_still_invalidate_execution_order() {
    process::across_restart(
        "forwarding_value_dependencies_still_invalidate_execution_order",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, forwarded);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            assert_eq!(
                accumulated!(outside, &db, forwarded, Diagnostic)
                    .iter()
                    .map(|v| v.0)
                    .collect::<Vec<_>>(),
                [90, 1, 11, 0, 10]
            );
            assert_eq!(
                *db.executed.lock().unwrap(),
                ["forwarded", "forwarding", "transient"]
            );
        },
    );
}

#[test]
fn native_side_outputs_restore_without_replay_and_can_start_accumulating() {
    let mut params = Vec::new();
    for bits in [0, 3] {
        params.push(bits);
    }
    process::each(
        "native_side_outputs_restore_without_replay_and_can_start_accumulating",
        &params,
        |&bits| {
            process::across_restart(
                "native_side_outputs_restore_without_replay_and_can_start_accumulating",
                || {
                    let (db, mut outside) = new_db(bits);
                    ask!(outside, &db, unsaved_parent);
                    save_closing(&mut outside, db)
                },
                |text: String| {
                    let (mut db, mut outside) = restore(&text);
                    let expected = if bits == 0 {
                        vec![]
                    } else {
                        vec![50, 0, 10, 1, 11]
                    };
                    assert_eq!(
                        accumulated!(outside, &db, unsaved_parent, Diagnostic)
                            .iter()
                            .map(|v| v.0)
                            .collect::<Vec<_>>(),
                        expected
                    );
                    if bits == 0 {
                        assert!(db.executed.lock().unwrap().is_empty());
                        let hoisted0 = singleton!(outside, &db, State);
                        State::set_bits(&mut outside, hoisted0, &mut db)
                            .unwrap()
                            .to(3);
                        assert_eq!(
                            accumulated!(outside, &db, unsaved_parent, Diagnostic)
                                .iter()
                                .map(|v| v.0)
                                .collect::<Vec<_>>(),
                            [50, 0, 10, 1, 11]
                        );
                        assert!(db.executed.lock().unwrap().contains(&"unsaved_producer"));
                    } else {
                        assert!(db.executed.lock().unwrap().is_empty());
                    }
                },
            );
        },
    );
}

#[test]
fn untracked_forwarding_queries_keep_the_replay_requirement() {
    process::across_restart(
        "untracked_forwarding_queries_keep_the_replay_requirement",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, untracked_parent);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            assert_eq!(
                accumulated!(outside, &db, untracked_parent, Diagnostic).len(),
                4
            );
            assert!(
                db.executed
                    .lock()
                    .unwrap()
                    .contains(&"untracked_forwarding")
            );
        },
    );
}

#[test]
fn forwarding_queries_with_specified_outputs_preserve_persisted_contributors() {
    process::across_restart(
        "forwarding_queries_with_specified_outputs_preserve_persisted_contributors",
        || {
            let (db, mut outside) = new_db(3);
            ask!(outside, &db, outputs_parent);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            assert_eq!(
                accumulated!(outside, &db, outputs_parent, Diagnostic).len(),
                4
            );
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn value_fingerprint_cutoffs_cannot_hide_new_contributions_in_forwarding_queries() {
    process::across_restart(
        "value_fingerprint_cutoffs_cannot_hide_new_contributions_in_forwarding_queries",
        || {
            let (mut db, mut outside) = new_db(0);
            assert!(salsa::PersistenceExt::register_cutoff(
                &mut db,
                &mut outside,
                "cutoff_producer",
                "producer_fingerprint"
            ));
            ask!(outside, &db, cutoff_parent);
            ask!(
                outside,
                &db,
                producer_fingerprint,
                singleton!(outside, &db, State)
            );
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(3);
            // Its value fingerprint stays zero while the unsaved query starts producing
            // diagnostics. Its separate contribution record must still refresh.
            assert_eq!(
                accumulated!(outside, &db, cutoff_parent, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [50, 0, 10, 1, 11]
            );
        },
    );
}

#[test]
fn a_partially_serialized_map_replays_before_exposing_any_values() {
    // Three processes: the first makes and saves, the second restores that and saves what it holds, the third restores that.
    process::across_restarts::<String>(
        "a_partially_serialized_map_replays_before_exposing_any_values",
        3,
        |stage, text| match stage {
            0 => {
                let (db, mut outside) = new_db(3);
                ask!(outside, &db, mixed_own);
                save_closing(&mut outside, db)
            }
            1 => {
                let (mut db, mut outside) = restore(&text.unwrap());
                // A second save must not turn the partial map into a valid memo.
                let second = serde_json::to_string(&salsa::PersistenceExt::as_serialize(
                    &mut db,
                    &mut outside,
                ))
                .unwrap();
                assert!(db.executed.lock().unwrap().is_empty());
                second
            }
            _ => {
                let (db, mut outside) = restore(&text.unwrap());
                assert_eq!(
                    accumulated!(outside, &db, mixed_own, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [80]
                );
                assert_eq!(
                    accumulated!(outside, &db, mixed_own, TransientDiagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [3]
                );
                assert_eq!(*db.executed.lock().unwrap(), ["mixed_own"]);
                String::new()
            }
        },
    );
}

#[test]
fn saving_stale_memos_preserves_diagnostic_invalidation() {
    process::across_restart(
        "saving_stale_memos_preserves_diagnostic_invalidation",
        || {
            let (mut db, mut outside) = new_db(0);
            assert_eq!(diagnostics(&mut outside, &db), [99]);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(3);
            // Save without verifying: restored contributors must still notice the edit,
            // even though every query's return value remains zero.

            serde_json::to_string(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside))
                .unwrap()
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
        },
    );
}

#[test]
fn durability_watermarks_preserve_contributors_through_backdating_and_resaves() {
    const TEST: &str = "durability_watermarks_preserve_contributors_through_backdating_and_resaves";
    let mut params = Vec::new();
    for format in 0..4 {
        for before in [0, 3] {
            for reversed in [false, true] {
                params.push((format, before, reversed));
            }
        }
    }
    process::each(TEST, &params, |&(format, before, reversed)| {
        let bits_at = |turn: usize| [before, 3 - before, before, 1, 0][turn];
        let expected = |bits: u32| {
            let mut expected = vec![90];
            for n in if reversed { [1, 0] } else { [0, 1] } {
                if bits & (1 << n) != 0 {
                    expected.extend([n, n + 10]);
                }
            }
            expected
        };
        // The first process makes it; each of the others restores what the one before saved, checks what the turn before left, and goes on
        // to its own turn.
        restarts(
            TEST,
            &[Way::Segments(format); 6],
            || {
                let (mut db, mut outside) = new_db(before);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .with_durability(salsa::Durability::HIGH)
                    .to(before);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(reversed);
                ask!(outside, &db, forwarded);
                (db, outside)
            },
            |step, outside, db| {
                if step == 0 {
                    return;
                }
                let bits = bits_at(step - 1);
                if bits_of(outside, db) != bits {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db)
                        .unwrap()
                        .with_durability(salsa::Durability::HIGH)
                        .to(bits);
                }
                DECODED.set(0);
                assert_eq!(
                    try_accumulated!(outside, db, forwarded, Diagnostic)
                        .unwrap()
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected(bits),
                    "format={format}, before={before}, bits={bits}, reversed={reversed}"
                );
                assert_eq!(DECODED.get(), 0);
                assert!(
                    !db.executed.lock().unwrap().contains(&"forwarded"),
                    "equal-valued children backdate independently of their contributions"
                );
            },
            |step, outside, db| {
                if step == 0 {
                    return;
                }
                assert_eq!(
                    accumulated!(outside, db, forwarded, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected(bits_at(step - 1))
                );
                assert!(db.executed.lock().unwrap().is_empty());
            },
        );
    });
}

#[test]
fn restored_durability_summaries_cannot_hide_new_native_contributions_in_variants() {
    const TEST: &str =
        "restored_durability_summaries_cannot_hide_new_native_contributions_in_variants";
    process::each(TEST, &[0, 1, 2, 3], |&format| {
        restarts(
            TEST,
            &[Way::Segments(format); 2],
            || {
                let (mut db, mut outside) = new_db(0);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .with_durability(salsa::Durability::HIGH)
                    .to(0);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(outside, &db, scalar_variant));
                (db, outside)
            },
            |step, outside, db| {
                if step == 1 {
                    // The initially empty native producer's high-durability input has become
                    // a summary. It cannot supply an exact fingerprint for variant reuse.
                    capture_restored_variant(
                        outside,
                        db,
                        |outside, db| ask!(outside, db, scalar_variant),
                        "scalar_variant",
                    );
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db)
                        .unwrap()
                        .with_durability(salsa::Durability::HIGH)
                        .to(1);
                    let hoisted0 = singleton!(outside, db, Order);
                    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                    db.executed.lock().unwrap().clear();
                    assert_eq!(
                        accumulated!(outside, db, scalar_variant, Diagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        [90, 88]
                    );
                    assert!(db.executed.lock().unwrap().contains(&"scalar_variant"));
                }
            },
            |step, outside, db| {
                if step == 1 {
                    // The populated native producer has a persistent argument identity;
                    // preserve its diagnostics independently of its unsaved return value.
                    assert_eq!(
                        accumulated!(outside, db, scalar_variant, Diagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        [90, 88]
                    );
                    assert!(db.executed.lock().unwrap().is_empty());
                }
            },
        );
    });
}

#[test]
fn forwarding_variants_keep_the_captured_order_and_refresh_contributions() {
    const TEST: &str = "forwarding_variants_keep_the_captured_order_and_refresh_contributions";
    let mut params = Vec::new();
    for restart in [false, true] {
        for before in [0, 3] {
            params.push((restart, before));
        }
    }
    process::each(TEST, &params, |&(restart, before)| {
        let make = || {
            let (mut db, mut outside) = new_db(before);
            assert!(!ask!(outside, &db, variant_forwarded));
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            assert!(ask!(outside, &db, variant_forwarded));
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            assert!(!ask!(outside, &db, variant_forwarded));
            (db, outside)
        };
        let turn = |outside: &mut salsa::Outside<Db>, db: &mut Db, turn: usize| {
            let bits = [before, 3 - before, before, 1][turn];
            salsa::Database::record_memo_layer(db, outside);
            if bits_of(outside, db) != bits {
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(bits);
            }
            let hoisted0 = singleton!(outside, db, Order);
            Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
            db.executed.lock().unwrap().clear();
            DECODED.set(0);
            assert!(ask!(outside, db, variant_forwarded));
            assert_eq!(DECODED.get(), 0, "value reads leave codecs lazy");
            let mut expected = vec![90];
            for n in [1, 0] {
                if bits & (1 << n) != 0 {
                    expected.extend([n, n + 10]);
                }
            }
            assert_eq!(
                accumulated!(outside, db, variant_forwarded, Diagnostic)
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
                accumulated!(outside, db, variant_forwarded, Opaque)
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
                accumulated!(outside, db, variant_forwarded, Opaque).len(),
                expected_opaque.len()
            );
            assert_eq!(DECODED.get(), decoded, "payloads decode only once");
            let executed = db.executed.lock().unwrap();
            assert!(!executed.contains(&"variant_forwarded"), "{executed:?}");
            drop(executed);
            // Keep the reused variant again, including its refreshed input
            // summary, rather than accidentally reusing its old bytes.
            salsa::PersistenceExt::keep_variants(db, outside);
            let hoisted0 = singleton!(outside, db, Order);
            Order::set_reversed(outside, hoisted0, db)
                .unwrap()
                .to(false);
            let _layer = salsa::Database::end_memo_layer(db, outside);
            assert!(!ask!(outside, db, variant_forwarded));
        };
        if restart {
            // Serialize while the live forwarding graph has the opposite order. A variant must retain the graph captured under true. Then
            // each turn is in a process of its own, restored from the one before.
            restarts(
                TEST,
                &[
                    Way::Text,
                    Way::Segments(0),
                    Way::Text,
                    Way::Text,
                    Way::Text,
                    Way::Text,
                ],
                make,
                |step, outside, db| {
                    if step >= 2 {
                        turn(outside, db, step - 2);
                    }
                },
                |_, _, _| {},
            );
        } else {
            let (mut db, mut outside) = make();
            for n in 0..4 {
                turn(&mut outside, &mut db, n);
            }
        }
    });
}

// `query` was restored under true. Isolate that restored memo in a layer,
// record a replacement, and capture the restored memo after swapping it back.
// Its shared sets must survive; executing it again would test an ordinary origin.
fn capture_restored_variant(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    query: impl Fn(&mut salsa::Outside<Db>, &Db) -> bool,
    name: &str,
) {
    salsa::Database::record_memo_layer(db, outside);
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db)
        .unwrap()
        .to(false);
    assert!(!query(outside, db));
    let false_layer = salsa::Database::end_memo_layer(db, outside);
    let restored_layer = salsa::Database::swap_memo_layer(db, outside, false_layer);

    salsa::Database::record_memo_layer(db, outside);
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
    assert!(query(outside, db));
    let _computed_layer = salsa::Database::swap_memo_layer(db, outside, restored_layer);
    db.executed.lock().unwrap().clear();
    DECODED.set(0);
    assert!(query(outside, db));
    assert!(!db.executed.lock().unwrap().contains(&name));
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db, outside);
    assert_eq!(
        *db.executed.lock().unwrap(),
        executed,
        "capture runs nothing"
    );
    assert_eq!(DECODED.get(), 0, "capture leaves accumulator codecs lazy");
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db)
        .unwrap()
        .to(false);
    let _layer = salsa::Database::end_memo_layer(db, outside);
    assert!(!query(outside, db));
}

#[test]
fn variants_capture_restored_sets_without_reconstructing_the_contributor_order() {
    const TEST: &str =
        "variants_capture_restored_sets_without_reconstructing_the_contributor_order";
    let mut params = Vec::new();
    for segmented in [false, true] {
        for bits in [0, 3] {
            params.push((segmented, bits));
        }
    }
    process::each(TEST, &params, |&(segmented, bits)| {
        // The first process makes it. The second restores it (as segments or as a text) and captures; each of the other two restores what
        // the one before saved, and refreshes the captured result after saving it again.
        let way = if segmented {
            Way::Segments(0)
        } else {
            Way::Text
        };
        let turns = [(false, bits), (true, 3 - bits), (true, bits)];
        restarts(
            TEST,
            &[way, Way::Text, Way::Text],
            || {
                let (mut db, mut outside) = new_db(bits);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(outside, &db, variant_restored));
                (db, outside)
            },
            |_, _, _| {},
            |step, outside, db| {
                if step == 0 {
                    capture_restored_variant(
                        outside,
                        db,
                        |outside, db| ask!(outside, db, variant_restored),
                        "variant_restored",
                    );
                }
                // Child return values stay equal as their contributions change.
                // Refresh the captured result in memory and after saving it again.
                let (restart, current_bits) = turns[step];
                salsa::Database::record_memo_layer(db, outside);
                if bits_of(outside, db) != current_bits {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db)
                        .unwrap()
                        .to(current_bits);
                }
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                db.executed.lock().unwrap().clear();
                DECODED.set(0);
                assert!(ask!(outside, db, variant_restored));
                assert_eq!(DECODED.get(), 0);
                let expected = if current_bits == 0 {
                    vec![90]
                } else {
                    vec![90, 1, 11, 0, 10]
                };
                assert_eq!(
                    accumulated!(outside, db, variant_restored, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                let opaque = accumulated!(outside, db, variant_restored, Opaque);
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
                salsa::PersistenceExt::keep_variants(db, outside);
                let hoisted0 = singleton!(outside, db, Order);
                Order::set_reversed(outside, hoisted0, db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(db, outside);
                assert!(!ask!(outside, db, variant_restored));
            },
        );
    });
}

#[test]
fn restored_variant_sets_keep_scalar_reads_of_initially_empty_producers() {
    const TEST: &str = "restored_variant_sets_keep_scalar_reads_of_initially_empty_producers";
    process::each(TEST, &[false, true], |&restart| {
        let rest = |outside: &mut salsa::Outside<Db>, db: &mut Db| {
            // Prove capture retained a usable variant before testing its invalidation.
            salsa::Database::record_memo_layer(db, outside);
            let hoisted0 = singleton!(outside, db, Order);
            Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(outside, db, scalar_variant));
            assert!(!db.executed.lock().unwrap().contains(&"scalar_variant"));
            salsa::PersistenceExt::keep_variants(db, outside);
            let hoisted0 = singleton!(outside, db, Order);
            Order::set_reversed(outside, hoisted0, db)
                .unwrap()
                .to(false);
            let _layer = salsa::Database::end_memo_layer(db, outside);
            assert!(!ask!(outside, db, scalar_variant));

            let hoisted0 = singleton!(outside, db, State);
            State::set_bits(outside, hoisted0, db).unwrap().to(1);
            let hoisted0 = singleton!(outside, db, Order);
            Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
            db.executed.lock().unwrap().clear();
            // Its return value stays true, but reusing the captured variant must
            // not hide the formerly empty producer's new contribution.
            assert!(ask!(outside, db, scalar_variant));
            assert_eq!(
                accumulated!(outside, db, scalar_variant, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [90, 88]
            );
            assert!(db.executed.lock().unwrap().contains(&"scalar_variant"));
        };
        let ways: &[Way] = if restart {
            &[Way::Segments(0), Way::Text]
        } else {
            &[Way::Segments(0)]
        };
        restarts(
            TEST,
            ways,
            || {
                let (mut db, mut outside) = new_db(0);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(outside, &db, scalar_variant));
                (db, outside)
            },
            |_, _, _| {},
            |step, outside, db| {
                if step == 0 {
                    capture_restored_variant(
                        outside,
                        db,
                        |outside, db| ask!(outside, db, scalar_variant),
                        "scalar_variant",
                    );
                }
                if step + 1 == ways.len() {
                    rest(outside, db);
                }
            },
        );
    });
}

fn capture_native_variant(outside: &mut salsa::Outside<Db>, db: &mut Db) {
    assert!(!ask!(outside, db, native_variant));
    salsa::Database::record_memo_layer(db, outside);
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
    assert!(ask!(outside, db, native_variant));
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db, outside);
    assert_eq!(*db.executed.lock().unwrap(), executed);
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db)
        .unwrap()
        .to(false);
    let _layer = salsa::Database::end_memo_layer(db, outside);
    assert!(!ask!(outside, db, native_variant));
}

#[test]
fn variants_keep_native_producer_identity_order_and_payloads_without_codecs() {
    let mut params = Vec::new();
    for bits in [1, 3] {
        params.push(bits);
    }
    process::each(
        "variants_keep_native_producer_identity_order_and_payloads_without_codecs",
        &params,
        |&bits| {
            let (mut db, mut outside) = new_db(bits);
            capture_native_variant(&mut outside, &mut db);
            for pass in 0..2 {
                if pass == 1 {
                    // Saving must omit the native-only variant without evicting
                    // it from the live database or encoding its unsaved producers.
                    if bits == 1 {
                        let _snapshot = save(&mut outside, &mut db);
                    } else {
                        let _snapshot = SegmentSnapshot::save(&mut outside, &mut db);
                    }
                }
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(outside, &db, native_variant));
                let executed = db.executed.lock().unwrap().clone();
                assert!(
                    executed.is_empty(),
                    "reuse retained native headers: {executed:?}"
                );
                assert_eq!(
                    accumulated!(outside, &db, native_variant, Diagnostic)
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
                    accumulated!(outside, &db, native_variant, Opaque)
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
                    accumulated!(outside, &db, native_variant, TransientDiagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    if bits == 1 { vec![60] } else { vec![61, 60] }
                );
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                assert!(!ask!(outside, &db, native_variant));
            }
        },
    );
}

#[test]
fn native_producer_variants_fall_back_to_replay_after_restart() {
    const TEST: &str = "native_producer_variants_fall_back_to_replay_after_restart";
    process::each(TEST, &["json", "binary", "segments"], |&format| {
        through(
            TEST,
            Some(Way::named(format)),
            || {
                let (mut db, mut outside) = new_db(3);
                capture_native_variant(&mut outside, &mut db);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(outside, &db, native_variant));
                assert!(db.executed.lock().unwrap().contains(&"native_variant"));
                assert_eq!(
                    accumulated!(outside, &db, native_variant, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [90, 61, 1, 11, 0, 10, 60]
                );
                assert_eq!(
                    accumulated!(outside, &db, native_variant, TransientDiagnostic).len(),
                    2
                );
            },
        );
    });
}

#[test]
fn native_variants_observe_producers_starting_and_stopping_accumulation() {
    let mut params = Vec::new();
    for bits in [0, 3] {
        params.push(bits);
    }
    process::each(
        "native_variants_observe_producers_starting_and_stopping_accumulation",
        &params,
        |&bits| {
            let (mut db, mut outside) = new_db(1);
            capture_native_variant(&mut outside, &mut db);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(bits);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(outside, &db, native_variant));
            assert!(db.executed.lock().unwrap().contains(&"native_variant"));
            assert_eq!(
                accumulated!(outside, &db, native_variant, Diagnostic)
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
                accumulated!(outside, &db, native_variant, TransientDiagnostic).len(),
                if bits == 0 { 0 } else { 2 }
            );
        },
    );
}

#[test]
fn variants_keep_untracked_reads_conservative_and_output_owners_native() {
    const TEST: &str = "variants_keep_untracked_reads_conservative_and_output_owners_native";
    let mut params = Vec::new();
    for restart in [false, true] {
        for (n, query) in [(1, "untracked_forwarding"), (2, "forwarding_with_outputs")] {
            params.push((restart, n, query));
        }
    }
    process::each(TEST, &params, |&(restart, n, query)| {
        through(
            TEST,
            restart.then_some(Way::Text),
            || {
                let (mut db, mut outside) = new_db(3);
                assert!(!ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, n)
                ));
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, n)
                ));
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, n)
                ));
                let actual = accumulated!(
                    outside,
                    &db,
                    guarded_variant,
                    Diagnostic,
                    new_key(&mut outside, &db, n)
                );
                assert_eq!(actual.len(), 4);
                assert_eq!(
                    db.executed.lock().unwrap().contains(&"guarded_variant"),
                    n == 1 || restart,
                    "{query}: untracked reads require replay; native outputs allow live reuse (restart={restart})"
                );
            },
        );
    });
}

#[test]
fn variants_refresh_native_tracked_and_specified_outputs_without_reexecuting_the_parent() {
    let mut params = Vec::new();
    for bits in [0, 3] {
        params.push(bits);
    }
    process::each(
        "variants_refresh_native_tracked_and_specified_outputs_without_reexecuting_the_parent",
        &params,
        |&bits| {
            let (mut db, mut outside) = new_db(bits);
            capture_side_output_variant(&mut outside, &mut db);

            for evict in [false, true] {
                if evict {
                    db.values_in_memory(
                        &mut outside,
                        true,
                        false,
                        &["side_output_producer"],
                        &mut |_, _| {},
                    );
                }
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(outside, &db, side_output_variant));
                assert!(
                    !db.executed.lock().unwrap().contains(&"side_output_variant"),
                    "reuse the parent while refreshing native output owners"
                );
                check_side_output_variant(&mut outside, &db, bits);
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                assert!(!ask!(outside, &db, side_output_variant));
            }

            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.executed.lock().unwrap().clear();
            check_side_output_variant(&mut outside, &db, bits);
            assert!(!db.executed.lock().unwrap().contains(&"side_output_variant"));
            // Reused parents must preserve the producer's output-validation path
            // when ordinary verification visits its native tuple in later revisions.
            for bits in [3 - bits, bits, 3 - bits] {
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(bits);
                check_side_output_variant(&mut outside, &db, bits);
            }
        },
    );
}

fn capture_output_owner(outside: &mut salsa::Outside<Db>, db: &mut Db, mode: u32) {
    assert!(!ask!(outside, db, output_owner, new_key(outside, db, mode)).0);
    salsa::Database::record_memo_layer(db, outside);
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
    assert!(ask!(outside, db, output_owner, new_key(outside, db, mode)).0);
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db, outside);
    assert_eq!(
        *db.executed.lock().unwrap(),
        executed,
        "capture runs nothing"
    );
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db)
        .unwrap()
        .to(false);
    let _layer = salsa::Database::end_memo_layer(db, outside);
    let (reversed, output) = ask!(outside, db, output_owner, new_key(outside, db, mode));
    assert!(!reversed);
    assert_eq!(output_fields(outside, db, output), (0, 7));
}

fn check_output_owner(outside: &mut salsa::Outside<Db>, db: &Db, mode: u32, bits: u32) {
    let (reversed, output) = ask!(outside, db, output_owner, new_key(outside, db, mode));
    assert!(reversed);
    assert_eq!(
        output_fields(outside, db, output),
        (u32::from(mode == 2), if mode == 1 { 8 } else { 7 })
    );
    if mode == 3 {
        let specified = outside
            .session(db, |session| {
                let output = session.attach::<OwnedOutput<'static>>(output).unwrap();
                owned_specified::in_session(session, output).unwrap()
            })
            .unwrap();
        assert_eq!(specified, 1);
    }
    assert_eq!(
        accumulated!(
            outside,
            db,
            output_owner,
            Diagnostic,
            new_key(outside, db, mode)
        )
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
        accumulated!(
            outside,
            db,
            output_owner,
            TransientDiagnostic,
            new_key(outside, db, mode)
        )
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
    let mut params = Vec::new();
    for bits in [0, 3] {
        for mode in 0..=6 {
            params.push((bits, mode));
        }
    }
    process::each(
        "live_output_owner_variants_require_unchanged_fields_and_ownership",
        &params,
        |&(bits, mode)| {
            let (mut db, mut outside) = new_db(bits);
            salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
                &mut db,
                &mut outside,
            );
            for segmented in [false, true] {
                capture_output_owner(&mut outside, &mut db, mode);
                if segmented {
                    let _snapshot = SegmentSnapshot::save(&mut outside, &mut db);
                } else {
                    let _snapshot = save(&mut outside, &mut db);
                }
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                check_output_owner(&mut outside, &db, mode, bits);
                assert_eq!(
                    db.executed.lock().unwrap().contains(&"output_owner"),
                    !matches!(mode, 0 | 4),
                    "mode {mode}: only unchanged owned outputs permit reuse"
                );
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
            }
            // Reused ownership must survive subsequent ordinary invalidation.
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(3 - bits);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            check_output_owner(&mut outside, &db, mode, 3 - bits);
        },
    );
}

#[test]
fn output_guards_keep_identical_identities_separate_between_creators() {
    let (mut db, mut outside) = new_db(0);
    salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
        &mut db,
        &mut outside,
    );
    let read = |outside: &mut salsa::Outside<Db>, db: &Db, mode| {
        let (_, output) = ask!(outside, db, output_owner, new_key(outside, db, mode));
        (output.id(), output_fields(outside, db, output).1)
    };
    let stable = read(&mut outside, &db, 0);
    let changing = read(&mut outside, &db, 1);
    assert_ne!(stable.0, changing.0);
    assert_eq!(stable.1, changing.1);

    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = singleton!(outside, &db, Order);
    Order::set_reversed(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(true);
    assert_eq!(read(&mut outside, &db, 0).1, 7);
    assert_eq!(read(&mut outside, &db, 1).1, 8);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = singleton!(outside, &db, Order);
    Order::set_reversed(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(false);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    assert_eq!(read(&mut outside, &db, 0), stable);
    assert_eq!(read(&mut outside, &db, 1), changing);

    let hoisted0 = singleton!(outside, &db, Order);
    Order::set_reversed(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(true);
    db.executed.lock().unwrap().clear();
    let stable_db = db.clone();
    let changing_db = db.clone();
    // Both creators use the same struct identity and ingredient. A read of the
    // unchanged output must neither admit the other creator's stale fields nor
    // lock those fields against its necessary fallback execution.
    std::thread::scope(|scope| {
        let mut stable_outside = outside.another();
        let mut changing_outside = outside.another();
        let unchanged = scope.spawn(move || read(&mut stable_outside, &stable_db, 0));
        let changed = scope.spawn(move || read(&mut changing_outside, &changing_db, 1));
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
    const TEST: &str = "restored_output_owner_variants_reuse_persisted_field_guards";
    let mut params = Vec::new();
    for format in ["json", "binary", "segments"] {
        for mode in [0, 4] {
            params.push((format, mode));
        }
    }
    process::each(TEST, &params, |&(format, mode)| {
        through(
            TEST,
            Some(Way::named(format)),
            || {
                let (mut db, mut outside) = new_db(3);
                salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
                    &mut db,
                    &mut outside,
                );
                capture_output_owner(&mut outside, &mut db, mode);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                check_output_owner(&mut outside, &db, mode, 3);
                assert_eq!(
                    db.executed.lock().unwrap().contains(&"output_owner"),
                    mode == 0,
                    "{format}: native diagnostic payloads require replay; saved output guards permit reuse"
                );
            },
        );
    });
}

#[test]
fn output_owner_variants_reattach_ownership_after_retirement() {
    let mut params = Vec::new();
    for spill in [false, true] {
        for mode in [0, 4] {
            params.push((spill, mode));
        }
    }
    process::each(
        "output_owner_variants_reattach_ownership_after_retirement",
        &params,
        |&(spill, mode)| {
            let _guard = STORE_FIXTURE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _reset = ResetStore;
            common::set_spill_store(
                spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
            );
            let (mut db, mut outside) = new_db(3);
            salsa::PersistenceExt::keep_fields_over_layers::<OwnedOutput<'static>, (u32, u32)>(
                &mut db,
                &mut outside,
            );
            salsa::register_query_ownership::<output_owner, Db>(&mut outside, &mut db, leaf_owner)
                .unwrap();
            let owners = [singleton!(outside, &db, State).id()];
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            capture_output_owner(&mut outside, &mut db, mode);

            let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
            assert_eq!(report.released, usize::from(spill));
            assert_eq!(report.retained, usize::from(!spill));
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.executed.lock().unwrap().clear();
            check_output_owner(&mut outside, &db, mode, 3);
            assert!(!db.executed.lock().unwrap().contains(&"output_owner"));
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                1
            );

            let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
            assert_eq!(report.released, usize::from(spill));
            assert_eq!(report.retained, usize::from(!spill));
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            check_output_owner(&mut outside, &db, mode, 0);
        },
    );
}

fn capture_side_output_variant(outside: &mut salsa::Outside<Db>, db: &mut Db) {
    assert!(!ask!(outside, db, side_output_variant));
    salsa::Database::record_memo_layer(db, outside);
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
    assert!(ask!(outside, db, side_output_variant));
    let executed = db.executed.lock().unwrap().clone();
    salsa::PersistenceExt::keep_variants(db, outside);
    assert_eq!(
        *db.executed.lock().unwrap(),
        executed,
        "capture runs nothing"
    );
    let hoisted0 = singleton!(outside, db, Order);
    Order::set_reversed(outside, hoisted0, db)
        .unwrap()
        .to(false);
    let _layer = salsa::Database::end_memo_layer(db, outside);
    assert!(!ask!(outside, db, side_output_variant));
}

fn check_side_output_variant(outside: &mut salsa::Outside<Db>, db: &Db, bits: u32) {
    assert!(ask!(outside, db, side_output_variant));
    assert_eq!(
        accumulated!(outside, db, side_output_variant, Diagnostic)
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
        accumulated!(outside, db, side_output_variant, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        if bits == 0 { vec![] } else { vec![61, 60] }
    );
    for n in 0..2 {
        let (scratch_n, specified) = outside
            .session(db, |session| {
                let made = Key::new_in(session, n).key();
                let key = session.detach(made);
                let scratch = side_output_producer::in_session(session, key, 0).unwrap();
                let scratch = session.attach::<Scratch<'static>>(scratch).unwrap();
                (
                    *Scratch::n_in(session.slotted(scratch), session),
                    specified_output::in_session(session, scratch).unwrap(),
                )
            })
            .unwrap();
        assert_eq!(scratch_n, 60 + n);
        assert_eq!(specified, bits + n);
    }
}

#[test]
fn restored_variants_replay_native_output_owners_and_their_diagnostics() {
    const TEST: &str = "restored_variants_replay_native_output_owners_and_their_diagnostics";
    let mut params = Vec::new();
    for format in ["json", "binary", "segments"] {
        for bits in [0, 3] {
            params.push((format, bits));
        }
    }
    process::each(TEST, &params, |&(format, bits)| {
        through(
            TEST,
            Some(Way::named(format)),
            || {
                let (mut db, mut outside) = new_db(bits);
                capture_side_output_variant(&mut outside, &mut db);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                check_side_output_variant(&mut outside, &db, bits);
                assert!(
                    db.executed.lock().unwrap().contains(&"side_output_variant"),
                    "{format}: native output owners must be recreated after restart"
                );
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(3 - bits);
                check_side_output_variant(&mut outside, &db, 3 - bits);
            },
        );
    });
}

#[test]
fn cutoff_variants_retain_empty_and_nonempty_native_producers() {
    let mut params = Vec::new();
    for native_own in [false, true] {
        for bits in [0, 3] {
            for segmented in [false, true] {
                params.push((native_own, bits, segmented));
            }
        }
    }
    process::each(
        "cutoff_variants_retain_empty_and_nonempty_native_producers",
        &params,
        |&(native_own, bits, segmented)| {
            let (mut db, mut outside) = new_db(bits);
            assert!(salsa::PersistenceExt::register_cutoff(
                &mut db,
                &mut outside,
                "cutoff_producer",
                "producer_fingerprint",
            ));
            let query = |outside: &mut salsa::Outside<Db>, db: &Db| {
                if native_own {
                    ask!(outside, db, native_guarded_variant, new_key(outside, db, 3))
                } else {
                    ask!(outside, db, guarded_variant, new_key(outside, db, 3))
                }
            };
            assert!(!query(&mut outside, &db));
            ask!(
                outside,
                &db,
                producer_fingerprint,
                singleton!(outside, &db, State)
            );
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            assert!(query(&mut outside, &db));
            let executed = db.executed.lock().unwrap().clone();
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            assert_eq!(
                *db.executed.lock().unwrap(),
                executed,
                "capture runs nothing"
            );
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(false);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            assert!(!query(&mut outside, &db));

            for _ in 0..2 {
                // Even an initially empty cutoff producer needs a native
                // identity: its fingerprint cannot carry future diagnostics.
                if segmented {
                    let _snapshot = SegmentSnapshot::save(&mut outside, &mut db);
                } else {
                    let _snapshot = save(&mut outside, &mut db);
                }
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(query(&mut outside, &db));
                let actual = if native_own {
                    accumulated!(
                        outside,
                        &db,
                        native_guarded_variant,
                        Diagnostic,
                        new_key(&mut outside, &db, 3)
                    )
                } else {
                    accumulated!(
                        outside,
                        &db,
                        guarded_variant,
                        Diagnostic,
                        new_key(&mut outside, &db, 3)
                    )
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
                            outside,
                            &db,
                            native_guarded_variant,
                            TransientDiagnostic,
                            new_key(&mut outside, &db, 3)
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
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                assert!(!query(&mut outside, &db));
            }

            // Exact native reads, rather than the equal value fingerprint,
            // must invalidate a candidate when accumulation starts or stops.
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(if bits == 0 { 3 } else { 0 });
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.executed.lock().unwrap().clear();
            assert!(query(&mut outside, &db));
            let actual = if native_own {
                accumulated!(
                    outside,
                    &db,
                    native_guarded_variant,
                    Diagnostic,
                    new_key(&mut outside, &db, 3)
                )
            } else {
                accumulated!(
                    outside,
                    &db,
                    guarded_variant,
                    Diagnostic,
                    new_key(&mut outside, &db, 3)
                )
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
        },
    );
}

#[test]
fn cutoff_variants_reuse_after_restart_in_all_snapshot_formats() {
    const TEST: &str = "cutoff_variants_reuse_after_restart_in_all_snapshot_formats";
    let mut params = Vec::new();
    for format in ["json", "binary", "segments"] {
        for bits in [0, 3] {
            params.push((format, bits));
        }
    }
    process::each(TEST, &params, |&(format, bits)| {
        through(
            TEST,
            Some(Way::named(format)),
            || {
                let (mut db, mut outside) = new_db(bits);
                assert!(salsa::PersistenceExt::register_cutoff(
                    &mut db,
                    &mut outside,
                    "cutoff_producer",
                    "producer_fingerprint",
                ));
                assert!(!ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 3)
                ));
                ask!(
                    outside,
                    &db,
                    producer_fingerprint,
                    singleton!(outside, &db, State)
                );
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 3)
                ));
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 3)
                ));
                assert_eq!(
                    accumulated!(
                        outside,
                        &db,
                        guarded_variant,
                        Diagnostic,
                        new_key(&mut outside, &db, 3)
                    )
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
            },
        );
    });
}

#[test]
fn variants_reuse_their_own_payloads_without_codecs() {
    const TEST: &str = "variants_reuse_their_own_payloads_without_codecs";
    let mut params = Vec::new();
    for segmented in [false, true] {
        params.push(segmented);
    }
    process::each(TEST, &params, |&segmented| {
        through(
            TEST,
            Some(if segmented {
                Way::Segments(0)
            } else {
                Way::Text
            }),
            || {
                let (mut db, mut outside) = new_db(0);
                ask!(outside, &db, mixed_own);
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(1);
                ask!(outside, &db, mixed_own);
                let executed = db.executed.lock().unwrap().clone();
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                assert_eq!(*db.executed.lock().unwrap(), executed);
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(0);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                ask!(outside, &db, mixed_own);

                for _ in 0..2 {
                    // Both codecs and native payloads must stay with the retained memo
                    // across saves and repeated memo-layer swaps.
                    if segmented {
                        let _snapshot = SegmentSnapshot::save(&mut outside, &mut db);
                    } else {
                        let _snapshot = save(&mut outside, &mut db);
                    }
                    salsa::Database::record_memo_layer(&mut db, &mut outside);
                    let hoisted0 = singleton!(outside, &db, State);
                    State::set_bits(&mut outside, hoisted0, &mut db)
                        .unwrap()
                        .to(1);
                    db.executed.lock().unwrap().clear();
                    assert_eq!(ask!(outside, &db, mixed_own), 0);
                    assert_eq!(
                        accumulated!(outside, &db, mixed_own, Diagnostic),
                        [Diagnostic(80)]
                    );
                    assert_eq!(
                        accumulated!(outside, &db, mixed_own, TransientDiagnostic)
                            .iter()
                            .map(|d| d.0)
                            .collect::<Vec<_>>(),
                        [1]
                    );
                    assert!(
                        db.executed.lock().unwrap().is_empty(),
                        "reuse the native payloads"
                    );
                    salsa::PersistenceExt::keep_variants(&db, &mut outside);
                    let hoisted0 = singleton!(outside, &db, State);
                    State::set_bits(&mut outside, hoisted0, &mut db)
                        .unwrap()
                        .to(0);
                    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                    ask!(outside, &db, mixed_own);
                }

                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(1);
                assert_eq!(
                    accumulated!(outside, &db, mixed_own, TransientDiagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    [1]
                );
                assert!(db.executed.lock().unwrap().contains(&"mixed_own"));
            },
        );
    });
}

#[test]
fn native_own_payload_variants_refresh_forwarded_children() {
    const TEST: &str = "native_own_payload_variants_refresh_forwarded_children";
    let mut params = Vec::new();
    for restart in [false, true] {
        params.push(restart);
    }
    process::each(TEST, &params, |&restart| {
        through(
            TEST,
            restart.then_some(Way::Text),
            || {
                let (mut db, mut outside) = new_db(1);
                let key = new_key(&mut outside, &db, 4);
                assert!(!ask!(outside, &db, guarded_variant, key));
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 4)
                ));
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(3);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 4)
                ));
                assert_eq!(
                    accumulated!(
                        outside,
                        &db,
                        guarded_variant,
                        Diagnostic,
                        new_key(&mut outside, &db, 4)
                    )
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                    [1, 11, 0, 10]
                );
                assert_eq!(
                    accumulated!(
                        outside,
                        &db,
                        guarded_variant,
                        TransientDiagnostic,
                        new_key(&mut outside, &db, 4)
                    )
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                    [80]
                );
                assert_eq!(
                    db.executed.lock().unwrap().contains(&"guarded_variant"),
                    restart
                );
            },
        );
    });
}

#[test]
fn native_own_payloads_do_not_bypass_variant_graph_validation() {
    const TEST: &str = "native_own_payloads_do_not_bypass_variant_graph_validation";
    let mut params = Vec::new();
    for restart in [false, true] {
        for n in 0..4 {
            params.push((restart, n));
        }
    }
    process::each(TEST, &params, |&(restart, n)| {
        through(
            TEST,
            restart.then_some(Way::Text),
            || {
                let (mut db, mut outside) = new_db(if n == 3 { 0 } else { 3 });
                if n == 3 {
                    assert!(salsa::PersistenceExt::register_cutoff(
                        &mut db,
                        &mut outside,
                        "cutoff_producer",
                        "producer_fingerprint"
                    ));
                    ask!(
                        outside,
                        &db,
                        producer_fingerprint,
                        singleton!(outside, &db, State)
                    );
                }
                assert!(!ask!(
                    outside,
                    &db,
                    native_guarded_variant,
                    new_key(&mut outside, &db, n)
                ));
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(
                    outside,
                    &db,
                    native_guarded_variant,
                    new_key(&mut outside, &db, n)
                ));
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(3);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(
                    outside,
                    &db,
                    native_guarded_variant,
                    new_key(&mut outside, &db, n)
                ));
                assert_eq!(
                    accumulated!(
                        outside,
                        &db,
                        native_guarded_variant,
                        Diagnostic,
                        new_key(&mut outside, &db, n)
                    )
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
                        outside,
                        &db,
                        native_guarded_variant,
                        TransientDiagnostic,
                        new_key(&mut outside, &db, n)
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
            },
        );
    });
}

#[test]
fn native_own_variants_preserve_starting_and_stopping_accumulation() {
    let (mut db, mut outside) = new_db(0);
    ask!(outside, &db, plain_leaf);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    ask!(outside, &db, plain_leaf);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    assert!(accumulated!(outside, &db, plain_leaf, TransientDiagnostic).is_empty());

    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    db.executed.lock().unwrap().clear();
    assert_eq!(
        accumulated!(outside, &db, plain_leaf, TransientDiagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [7]
    );
    assert!(db.executed.lock().unwrap().is_empty());
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    assert!(accumulated!(outside, &db, plain_leaf, TransientDiagnostic).is_empty());
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(2);
    assert_eq!(
        accumulated!(outside, &db, plain_leaf, TransientDiagnostic).len(),
        1
    );
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    assert!(accumulated!(outside, &db, plain_leaf, TransientDiagnostic).is_empty());
}

#[test]
fn forwarding_variants_still_observe_initially_empty_unsaved_producers() {
    const TEST: &str = "forwarding_variants_still_observe_initially_empty_unsaved_producers";
    let mut params = Vec::new();
    for restart in [false, true] {
        params.push(restart);
    }
    process::each(TEST, &params, |&restart| {
        through(
            TEST,
            restart.then_some(Way::Text),
            || {
                let (mut db, mut outside) = new_db(0);
                assert!(!ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 0)
                ));
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 0)
                ));
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                (db, outside)
            },
            |mut db, mut outside| {
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(3);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                db.executed.lock().unwrap().clear();
                assert!(ask!(
                    outside,
                    &db,
                    guarded_variant,
                    new_key(&mut outside, &db, 0)
                ));
                assert_eq!(
                    accumulated!(
                        outside,
                        &db,
                        guarded_variant,
                        Diagnostic,
                        new_key(&mut outside, &db, 0)
                    )
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                    [50, 0, 10, 1, 11],
                );
                let executed = db.executed.lock().unwrap();
                assert!(executed.contains(&"guarded_variant"), "{executed:?}");
                assert!(executed.contains(&"unsaved_producer"), "{executed:?}");
            },
        );
    });
}

#[test]
fn variants_cannot_drop_their_own_persistable_contributions() {
    process::across_restart(
        "variants_cannot_drop_their_own_persistable_contributions",
        || {
            let (mut db, mut outside) = new_db(0);
            ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            assert_eq!(
                accumulated!(
                    outside,
                    &db,
                    leaf,
                    Diagnostic,
                    new_key(&mut outside, &db, 0)
                )
                .len(),
                2
            );
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            assert!(
                accumulated!(
                    outside,
                    &db,
                    leaf,
                    Diagnostic,
                    new_key(&mut outside, &db, 0)
                )
                .is_empty()
            );
            // A value-only variant would return zero here but lose the contributions
            // when rebuilding its dependency data, despite their persistence codecs.
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            db.executed.lock().unwrap().clear();
            assert_eq!(
                accumulated!(
                    outside,
                    &db,
                    leaf,
                    Diagnostic,
                    new_key(&mut outside, &db, 0)
                )
                .len(),
                2
            );
            assert!(db.executed.lock().unwrap().is_empty(), "reuse the variant");
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (mut db, mut outside) = restore(&text);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            assert!(
                accumulated!(
                    outside,
                    &db,
                    leaf,
                    Diagnostic,
                    new_key(&mut outside, &db, 0)
                )
                .is_empty()
            );
        },
    );
}

#[test]
fn restored_variants_keep_custom_payloads_lazy() {
    restarts(
        "restored_variants_keep_custom_payloads_lazy",
        &[Way::Text, Way::Text],
        || {
            let (mut db, mut outside) = new_db(0);
            ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
            salsa::Database::record_memo_layer(&mut db, &mut outside);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
            salsa::PersistenceExt::keep_variants(&db, &mut outside);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
            (db, outside)
        },
        |_, _, _| {},
        |step, outside, db| {
            if step == 1 {
                DECODED.with(|count| count.set(0));
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                ask!(outside, db, leaf, new_key(outside, db, 0));
                assert_eq!(
                    accumulated!(outside, db, leaf, Diagnostic, new_key(outside, db, 0)).len(),
                    2
                );
                DECODED.with(|count| assert_eq!(count.get(), 0));
                for _ in 0..2 {
                    let values = accumulated!(outside, db, leaf, Opaque, new_key(outside, db, 0));
                    assert_eq!(values.len(), 1);
                    assert_eq!(values[0].0, 0);
                }
                DECODED.with(|count| assert_eq!(count.get(), 1));
                assert!(db.executed.lock().unwrap().is_empty(), "reuse the variant");
            }
        },
    );
}

#[test]
fn variants_preserve_the_contributor_graph_and_refresh_empty_summaries() {
    const TEST: &str = "variants_preserve_the_contributor_graph_and_refresh_empty_summaries";
    process::each(TEST, &[false, true], |&restart| {
        // The hop that every run has is the one before the end; a run that restarts early has one more at the start.
        let ways: &[Way] = if restart {
            &[Way::Text, Way::Text]
        } else {
            &[Way::Text]
        };
        let last = ways.len() - 1;
        restarts(
            TEST,
            ways,
            || {
                let (mut db, mut outside) = new_db(0);
                assert_eq!(diagnostics(&mut outside, &db), [99]);
                salsa::Database::record_memo_layer(&mut db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(true);
                assert_eq!(diagnostics(&mut outside, &db), [99]);
                salsa::PersistenceExt::keep_variants(&db, &mut outside);
                let hoisted0 = singleton!(outside, &db, Order);
                Order::set_reversed(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(false);
                let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
                (db, outside)
            },
            |step, outside, db| {
                if step == last {
                    // Every child still returns zero, but its previously empty side outputs
                    // change. A parent's matching variant must keep the original ordered
                    // graph, refresh children, and recompute its accumulator summary.
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(3);
                    let hoisted0 = singleton!(outside, db, Order);
                    Order::set_reversed(outside, hoisted0, db).unwrap().to(true);
                    db.executed.lock().unwrap().clear();
                    assert_eq!(diagnostics(outside, db), [99, 1, 11, 0, 10]);
                    assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
                }
            },
            |step, outside, db| {
                if step == last {
                    assert_eq!(diagnostics(outside, db), [99, 1, 11, 0, 10]);
                    assert!(db.executed.lock().unwrap().is_empty());
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(0);
                    assert_eq!(diagnostics(outside, db), [99]);
                    assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
                }
            },
        );
    });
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
    let (mut db, mut outside) = new_db(3);
    assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
    assert!(db.spill_persisted(&mut outside).written > 0);
    db.executed.lock().unwrap().clear();
    store.unavailable.store(true, Ordering::SeqCst);

    assert_eq!(
        try_accumulated!(outside, &db, root, Diagnostic)
            .unwrap()
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [99, 0, 10, 1, 11]
    );
    assert_eq!(store.reads.load(Ordering::SeqCst), 0);
    let error = salsa::SpillError::catch(std::panic::AssertUnwindSafe(|| ask!(outside, &db, root)))
        .unwrap_err();
    assert!(matches!(error.kind(), salsa::SpillErrorKind::Read));
    assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
    assert_eq!(ask!(outside, &db, inspect_diagnostics), 5);
    assert_eq!(
        accumulated!(outside, &db, inspect_diagnostics, Diagnostic)
            .iter()
            .map(|d| d.0)
            .collect::<Vec<_>>(),
        [99, 0, 10, 1, 11],
        "a diagnostic read inside a query must retain its native contributor edge"
    );
    store.unavailable.store(false, Ordering::SeqCst);
    assert_eq!(ask!(outside, &db, root), 0);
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
    restarts(
        "spilled_values_keep_diagnostics_through_restore_and_backdating",
        &[Way::Text, Way::Text],
        || {
            let (mut db, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            db.executed.lock().unwrap().clear();
            assert_eq!(db.spill_persisted(&mut outside).written, 4);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            assert!(db.executed.lock().unwrap().is_empty());
            (db, outside)
        },
        |_, _, _| {},
        |step, outside, db| {
            if step == 0 {
                assert_eq!(diagnostics(outside, db), [99, 0, 10, 1, 11]);
                assert!(db.executed.lock().unwrap().is_empty());
                db.spill_persisted(outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(0);
                assert_eq!(diagnostics(outside, db), [99]);
                assert_eq!(*db.executed.lock().unwrap(), ["leaf", "leaf"]);
            } else {
                assert_eq!(diagnostics(outside, db), [99]);
                assert!(db.executed.lock().unwrap().is_empty());
            }
        },
    );
}

#[test]
fn evicting_return_values_preserves_contributions_without_reexecution() {
    process::across_restart(
        "evicting_return_values_preserves_contributions_without_reexecution",
        || {
            let (mut db, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            db.executed.lock().unwrap().clear();
            db.values_in_memory(&mut outside, true, true, &["leaf"], &mut |_, _| {});
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            assert!(db.executed.lock().unwrap().is_empty());
            db.values_in_memory(&mut outside, true, true, &[], &mut |_, _| {});
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            assert!(db.executed.lock().unwrap().is_empty());

            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            db.values_in_memory(&mut outside, true, true, &[], &mut |_, _| {});
            assert_eq!(diagnostics(&mut outside, &db), [99]);
            save_closing(&mut outside, db)
        },
        |text: String| {
            let (db, mut outside) = restore(&text);
            assert_eq!(diagnostics(&mut outside, &db), [99]);
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn reused_native_variants_validate_argument_tuples_in_later_revisions() {
    let (mut db, mut outside) = new_db(3);
    capture_native_variant(&mut outside, &mut db);
    let hoisted0 = singleton!(outside, &db, Order);
    Order::set_reversed(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(true);
    db.executed.lock().unwrap().clear();
    assert!(ask!(outside, &db, native_variant));
    assert!(!db.executed.lock().unwrap().contains(&"native_variant"));

    // The original tuple validation edges cannot be fingerprinted and were
    // bypassed at capture. They must still precede retained native query links
    // when ordinary verification visits those memos in a later revision.
    for bits in [0, 3, 0] {
        let hoisted0 = singleton!(outside, &db, State);
        State::set_bits(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(bits);
        assert_eq!(
            accumulated!(outside, &db, native_variant, Diagnostic)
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
            accumulated!(outside, &db, native_variant, TransientDiagnostic).len(),
            if bits == 0 { 0 } else { 2 }
        );
    }
}

#[test]
fn native_variants_reuse_evicted_producer_headers_without_reexecution() {
    let (mut db, mut outside) = new_db(3);
    capture_native_variant(&mut outside, &mut db);
    for _ in 0..2 {
        db.values_in_memory(
            &mut outside,
            true,
            false,
            &["native_producer"],
            &mut |_, _| {},
        );
        salsa::Database::record_memo_layer(&mut db, &mut outside);
        let hoisted0 = singleton!(outside, &db, Order);
        Order::set_reversed(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(true);
        db.executed.lock().unwrap().clear();
        assert!(ask!(outside, &db, native_variant));
        let executed = db.executed.lock().unwrap().clone();
        assert!(
            executed.is_empty(),
            "reuse evicted native headers: {executed:?}"
        );
        assert_eq!(
            accumulated!(outside, &db, native_variant, Diagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [90, 61, 1, 11, 0, 10, 60]
        );
        assert_eq!(
            accumulated!(outside, &db, native_variant, TransientDiagnostic)
                .iter()
                .map(|d| d.0)
                .collect::<Vec<_>>(),
            [61, 60]
        );
        salsa::PersistenceExt::keep_variants(&db, &mut outside);
        let hoisted0 = singleton!(outside, &db, Order);
        Order::set_reversed(&mut outside, hoisted0, &mut db)
            .unwrap()
            .to(false);
        let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
        assert!(!ask!(outside, &db, native_variant));
    }
}

fn leaf_owner(
    session: &mut salsa::Session<'_, '_, '_, Db>,
    _key: salsa::Id,
) -> salsa::QueryOwnership {
    salsa::QueryOwnership::owned([State::get_in(session).unwrap().key().id()])
}

#[test]
fn native_output_owners_reenter_after_variant_retirement() {
    process::each(
        "native_output_owners_reenter_after_variant_retirement",
        &[false, true],
        |&spill| {
            let _guard = STORE_FIXTURE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _reset = ResetStore;
            common::set_spill_store(
                spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
            );
            let (mut db, mut outside) = new_db(3);
            salsa::register_query_ownership::<side_output_variant, Db>(
                &mut outside,
                &mut db,
                leaf_owner,
            )
            .unwrap();
            salsa::register_query_ownership::<side_output_producer, Db>(
                &mut outside,
                &mut db,
                leaf_owner,
            )
            .unwrap();
            let owners = [singleton!(outside, &db, State).id()];
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            capture_side_output_variant(&mut outside, &mut db);

            let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
            assert_eq!(report.released, if spill { 3 } else { 2 });
            assert_eq!(report.retained, if spill { 0 } else { 1 });
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.executed.lock().unwrap().clear();
            check_side_output_variant(&mut outside, &db, 3);
            assert!(
                !db.executed.lock().unwrap().contains(&"side_output_variant"),
                "reuse the parent while recreating retired output owners (spill={spill})"
            );
            // All recreated native owners and the reused parent must participate in
            // another retirement, even though the parent itself did not execute.
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                3
            );
            let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
            assert_eq!(report.released, if spill { 3 } else { 2 });
            assert_eq!(report.retained, if spill { 0 } else { 1 });
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            check_side_output_variant(&mut outside, &db, 0);
        },
    );
}

#[test]
fn native_variant_reuse_reattaches_ownership_after_retirement() {
    process::each(
        "native_variant_reuse_reattaches_ownership_after_retirement",
        &[false, true],
        |&spill| {
            let _guard = STORE_FIXTURE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _reset = ResetStore;
            common::set_spill_store(
                spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
            );
            let (mut db, mut outside) = new_db(3);
            salsa::register_query_ownership::<native_variant, Db>(
                &mut outside,
                &mut db,
                leaf_owner,
            )
            .unwrap();
            salsa::register_query_ownership::<native_producer, Db>(
                &mut outside,
                &mut db,
                leaf_owner,
            )
            .unwrap();
            let owners = [singleton!(outside, &db, State).id()];
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            capture_native_variant(&mut outside, &mut db);

            let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
            assert_eq!(report.released, if spill { 3 } else { 2 });
            assert_eq!(report.retained, if spill { 0 } else { 1 });
            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            let hoisted0 = singleton!(outside, &db, Order);
            Order::set_reversed(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(true);
            db.executed.lock().unwrap().clear();
            assert!(ask!(outside, &db, native_variant));
            assert!(
                !db.executed.lock().unwrap().contains(&"native_variant"),
                "reuse the kept parent while recreating retired native producers"
            );
            assert_eq!(
                accumulated!(outside, &db, native_variant, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [90, 61, 1, 11, 0, 10, 60]
            );
            assert_eq!(
                accumulated!(outside, &db, native_variant, TransientDiagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [61, 60]
            );
            // Header reuse reconstructs no native return values, so only the
            // parent's scalar payload has a RAM ownership membership. Fetching
            // the native values must recreate and attach both payloads normally.
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                1
            );
            outside
                .session(&db, |session| {
                    let made = Key::new_in(session, 0).key();
                    let key = session.detach(made);
                    native_producer::in_session(session, key, 0).unwrap();
                })
                .unwrap();
            outside
                .session(&db, |session| {
                    let made = Key::new_in(session, 1).key();
                    let key = session.detach(made);
                    native_producer::in_session(session, key, 0).unwrap();
                })
                .unwrap();
            assert_eq!(
                salsa::owner_index_stats(&mut outside, &mut db).memberships,
                3
            );
            let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
            assert_eq!(report.released, if spill { 3 } else { 2 });
            assert_eq!(report.retained, if spill { 0 } else { 1 });

            salsa::activate_owner_roots(&mut outside, &mut db, &owners);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(0);
            assert_eq!(
                accumulated!(outside, &db, native_variant, Diagnostic)
                    .iter()
                    .map(|d| d.0)
                    .collect::<Vec<_>>(),
                [90]
            );
            assert!(accumulated!(outside, &db, native_variant, TransientDiagnostic).is_empty());
        },
    );
}

#[test]
fn retiring_owned_values_preserves_native_contributions_and_reentry() {
    const TEST: &str = "retiring_owned_values_preserves_native_contributions_and_reentry";
    // Persistent values are retained without a store, or spilled with one.
    process::each(TEST, &[false, true], |&spill| {
        let _guard = STORE_FIXTURE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _reset = ResetStore;
        common::set_spill_store(
            spill.then(|| Arc::new(Store::default()) as Arc<dyn salsa::SpillStore>),
        );
        through(
            TEST,
            Some(Way::Text),
            || {
                let (mut db, mut outside) = new_db(3);
                salsa::register_query_ownership::<leaf, Db>(&mut outside, &mut db, leaf_owner)
                    .unwrap();
                let owners = [singleton!(outside, &db, State).id()];
                salsa::activate_owner_roots(&mut outside, &mut db, &owners);
                assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
                db.executed.lock().unwrap().clear();
                let report = salsa::retire_owned_values(&mut outside, &mut db, &owners);
                assert_eq!(report.released, if spill { 2 } else { 0 });
                assert_eq!(report.retained, if spill { 0 } else { 2 });
                salsa::activate_owner_roots(&mut outside, &mut db, &owners);
                assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
                assert!(db.executed.lock().unwrap().is_empty());
                // Accumulated reads only need child metadata. Fetch the return values
                // themselves before expecting their RAM ownership links to reattach.
                ask!(outside, &db, leaf, new_key(&mut outside, &db, 0));
                ask!(outside, &db, leaf, new_key(&mut outside, &db, 1));
                assert_eq!(
                    salsa::owner_index_stats(&mut outside, &mut db).memberships,
                    2
                );
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(0);
                assert_eq!(diagnostics(&mut outside, &db), [99]);
                (db, outside)
            },
            |db, mut outside| {
                assert_eq!(diagnostics(&mut outside, &db), [99]);
                assert!(db.executed.lock().unwrap().is_empty());
            },
        );
    });
}

#[salsa::tracked(persist, returns(copy), cycle_fn = recover_cycle, cycle_initial = initial_cycle)]
fn cyclic<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    key: salsa::Branded<'db, 'b, Key<'db>>,
) -> Result<u32, salsa::Stopped> {
    Diagnostic(42).accumulate_in(query);
    Ok(
        if State::bits_in(State::get_in(query).unwrap(), query) == 0 {
            0
        } else {
            let n = *Key::n_in(query.slotted(key), query);
            *{
                let arg = Key::new_in(query, 1 - n).key();
                cyclic::in_query(query, arg)
            }?
        },
    )
}

fn initial_cycle(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last: Option<salsa::Provisional<'_, u32>>,
    _key: Key<'_>,
) -> u32 {
    0
}

fn recover_cycle(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _cycle: &salsa::Cycle,
    _last: salsa::Provisional<'_, u32>,
    value: u32,
    _key: Key<'_>,
) -> u32 {
    value
}

#[test]
fn restore_preserves_upstreams_rejection_of_accumulators_in_fixpoint_cycles() {
    const TEST: &str = "restore_preserves_upstreams_rejection_of_accumulators_in_fixpoint_cycles";
    process::each(TEST, &[false, true], |&restart| {
        through(
            TEST,
            restart.then_some(Way::Text),
            || {
                let (db, mut outside) = new_db(0);
                assert_eq!(
                    accumulated!(
                        outside,
                        &db,
                        cyclic,
                        Diagnostic,
                        new_key(&mut outside, &db, 0)
                    )
                    .len(),
                    1
                );
                (db, outside)
            },
            |mut db, mut outside| {
                if restart {
                    assert_eq!(
                        accumulated!(
                            outside,
                            &db,
                            cyclic,
                            Diagnostic,
                            new_key(&mut outside, &db, 0)
                        )
                        .len(),
                        1
                    );
                }
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(1);
                let key = new_key(&mut outside, &db, 0);
                let failed = outside
                    .session(&db, |session| {
                        cyclic::accumulated_in::<Diagnostic, _>(
                            session,
                            session.attach(key).unwrap(),
                        )
                        .map(copies)
                        .map_err(|error| match error {
                            salsa::AccumulatorReadError::Stopped { stopped, .. } => {
                                session.why(stopped).expect("why it stopped")
                            }
                            other => panic!("{other:?}"),
                        })
                    })
                    .unwrap()
                    .expect_err("persistence must not bypass native cycle restrictions");
                assert!(
                    matches!(
                        failed.reason(),
                        salsa::Reason::Unsupported(unsupported) if unsupported.kind() == salsa::Unmet::Accumulated
                    ),
                    "{failed}"
                );
            },
        );
    });
}

#[test]
fn segmented_snapshots_restore_accumulators_without_replay() {
    process::across_restart(
        "segmented_snapshots_restore_accumulators_without_replay",
        || {
            let (mut db, mut outside) = new_db(3);
            ask!(outside, &db, root);
            let mut header = Vec::new();
            let mut segments = Vec::new();
            salsa::PersistenceExt::save_segments(
                &mut db,
                &mut outside,
                &mut MsgpackSink {
                    header: &mut header,
                    segments: &mut segments,
                },
            )
            .unwrap();
            (header, segments)
        },
        |(header, segments): (Vec<u8>, Vec<(u32, Vec<u8>)>)| {
            let header: salsa::SegmentHeader = rmp_serde::from_slice(&header).unwrap();
            let (mut db, mut outside) = Db::open();
            for (index, bytes) in segments {
                salsa::PersistenceExt::restore_segment(
                    &mut db,
                    &mut outside,
                    &header,
                    index,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
            }
            salsa::PersistenceExt::finish_segments(&mut db, &mut outside, header);
            assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10, 1, 11]);
            assert_eq!(
                accumulated!(outside, &db, root, Opaque)
                    .iter()
                    .map(|v| v.0)
                    .collect::<Vec<_>>(),
                [0, 1]
            );
            assert!(db.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn binary_snapshots_preserve_payloads_and_summaries() {
    process::across_restart(
        "binary_snapshots_preserve_payloads_and_summaries",
        || {
            let (mut db, mut outside) = new_db(3);
            ask!(outside, &db, root);
            rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, &mut outside)).unwrap()
        },
        |bytes: Vec<u8>| {
            let (mut restored, mut outside) = Db::open();
            salsa::PersistenceExt::deserialize(
                &mut restored,
                &mut outside,
                &mut rmp_serde::Deserializer::new(bytes.as_slice()),
            )
            .unwrap();
            assert_eq!(diagnostics(&mut outside, &restored), [99, 0, 10, 1, 11]);
            assert!(restored.executed.lock().unwrap().is_empty());
        },
    );
}

#[test]
fn atomic_restores_preserve_live_diagnostics_on_failure_and_keep_incoming_payloads_lazy() {
    // The source is saved in one process, and restored into a database that already holds something, in another.
    process::across_restart(
        "atomic_restores_preserve_live_diagnostics_on_failure_and_keep_incoming_payloads_lazy",
        || {
            let (mut source, mut outside) = new_db(3);
            assert_eq!(diagnostics(&mut outside, &source), [99, 0, 10, 1, 11]);
            save(&mut outside, &mut source)
        },
        |text: String| {
            let (mut target, mut outside) = new_db(0);
            assert_eq!(diagnostics(&mut outside, &target), [99]);
            target.executed.lock().unwrap().clear();
            salsa::PersistenceExt::try_deserialize(
                &mut target,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&text[..text.len() - 1]),
            )
            .unwrap_err();
            assert_eq!(diagnostics(&mut outside, &target), [99]);
            assert!(target.executed.lock().unwrap().is_empty());
            DECODED.set(0);
            salsa::PersistenceExt::try_deserialize(
                &mut target,
                &mut outside,
                &mut serde_json::Deserializer::from_str(&text),
            )
            .unwrap();
            assert_eq!(DECODED.get(), 0);
            assert_eq!(diagnostics(&mut outside, &target), [99, 0, 10, 1, 11]);
            assert_eq!(
                accumulated!(outside, &target, root, Opaque)
                    .iter()
                    .map(|value| value.0)
                    .collect::<Vec<_>>(),
                [0, 1]
            );
            assert_eq!(DECODED.get(), 2);
            assert!(target.executed.lock().unwrap().is_empty());
            let hoisted0 = singleton!(outside, &target, State);
            State::set_bits(&mut outside, hoisted0, &mut target)
                .unwrap()
                .to(0);
            assert_eq!(diagnostics(&mut outside, &target), [99]);
        },
    );
}

#[test]
fn atomic_segmented_restores_preserve_native_diagnostics_without_replay() {
    process::across_restart(
        "atomic_segmented_restores_preserve_native_diagnostics_without_replay",
        || {
            let (mut source, mut outside) = new_db(3);
            ask!(outside, &source, root);
            let mut header = Vec::new();
            let mut segments = Vec::new();
            salsa::PersistenceExt::save_segments(
                &mut source,
                &mut outside,
                &mut MsgpackSink {
                    header: &mut header,
                    segments: &mut segments,
                },
            )
            .unwrap();
            (header, segments)
        },
        |(header, segments): (Vec<u8>, Vec<(u32, Vec<u8>)>)| {
            let (mut target, mut outside) = new_db(0);
            assert_eq!(diagnostics(&mut outside, &target), [99]);
            target.executed.lock().unwrap().clear();
            let txn = salsa::PersistenceExt::begin_restore(
                &mut target,
                &mut outside,
                rmp_serde::from_slice(&header).unwrap(),
            )
            .unwrap();
            transaction::drive(txn, |expected| {
                let (_, bytes) = segments
                    .iter()
                    .find(|(index, _)| *index == expected.index())
                    .unwrap();
                expected.restore(&mut rmp_serde::Deserializer::new(&bytes[..]))
            })
            .unwrap();
            assert_eq!(diagnostics(&mut outside, &target), [99, 0, 10, 1, 11]);
            assert!(target.executed.lock().unwrap().is_empty());
        },
    );
}

/// What a saved segment says of itself that a test reads: carried with the segment, which a restart does not keep a [`salsa::Segment`] of.
#[derive(serde::Serialize, serde::Deserialize)]
struct Part {
    index: u32,
    name: String,
    unchanged: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SegmentSnapshot {
    header: String,
    parts: Vec<(Part, String)>,
}

/// A database that restarts: `make` in the first process, and then, for each of `ways`, a process that restores what the one before saved
/// (`after(i, db)` checks what the restart `i` gave back), runs `step(i, db)` on it, and saves it again `ways[i]`. The first process runs
/// `step(0, db)` on what it made; the last only restores and checks.
fn restarts(
    test: &str,
    ways: &[Way],
    make: impl Fn() -> (Db, salsa::Outside<Db>),
    step: impl Fn(usize, &mut salsa::Outside<Db>, &mut Db),
    after: impl Fn(usize, &mut salsa::Outside<Db>, &mut Db),
) {
    process::across_restarts::<Saved>(test, ways.len() + 1, |stage, saved| {
        let (mut db, mut outside) = match saved {
            None => make(),
            Some(saved) => {
                let (mut db, mut outside) = saved.restore_by(ways[stage - 1]);
                after(stage - 1, &mut outside, &mut db);
                (db, outside)
            }
        };
        match ways.get(stage) {
            Some(&way) => {
                step(stage, &mut outside, &mut db);
                Saved::by(&mut outside, db, way)
            }
            None => Saved::Text(String::new()),
        }
    });
}

/// One restart or none: `make` in the first process and, when there is a way, `after` on what that is restored as in a new one; with none,
/// on what `make` made.
fn through(
    test: &str,
    way: Option<Way>,
    make: impl Fn() -> (Db, salsa::Outside<Db>),
    after: impl Fn(Db, salsa::Outside<Db>),
) {
    let Some(way) = way else {
        let (db, outside) = make();
        return after(db, outside);
    };
    process::across_restarts::<Saved>(test, 2, |_, saved| match saved {
        None => {
            let (db, mut outside) = make();
            Saved::by(&mut outside, db, way)
        }
        Some(saved) => {
            let (db, outside) = saved.restore_by(way);
            after(db, outside);
            Saved::Text(String::new())
        }
    });
}

/// What one process leaves for the next: the state it saved, as the one test restores it.
#[derive(serde::Serialize, serde::Deserialize)]
enum Saved {
    Text(String),
    Binary(Vec<u8>),
    Segments(SegmentSnapshot),
}

/// How a database is saved and restored across a restart: as one text, or as segments restored in one of the ways of
/// [`SegmentSnapshot::restore_via`].
#[derive(Clone, Copy, Debug)]
enum Way {
    Text,
    /// MessagePack, saved after verifying what is persisted.
    Binary,
    Segments(usize),
}

impl Way {
    /// The ways that the tests that go through a format go through, by the names they have for them.
    fn named(name: &str) -> Self {
        match name {
            "json" => Self::Text,
            "binary" => Self::Binary,
            _ => Self::Segments(0),
        }
    }
}

impl Saved {
    /// The database that ends here, saved `way`.
    fn by(outside: &mut salsa::Outside<Db>, db: Db, way: Way) -> Self {
        match way {
            Way::Text => Self::text(outside, db),
            Way::Binary => {
                let mut db = db;
                salsa::PersistenceExt::verify_persisted_memos(&db, outside);
                Self::Binary(
                    rmp_serde::to_vec(&salsa::PersistenceExt::as_serialize(&mut db, outside))
                        .unwrap(),
                )
            }
            Way::Segments(_) => Self::segments(outside, db),
        }
    }

    /// The database restored `way` in this process from what the process before saved.
    fn restore_by(&self, way: Way) -> (Db, salsa::Outside<Db>) {
        match (self, way) {
            (Self::Segments(snapshot), Way::Segments(format)) => snapshot.restore_via(format),
            _ => self.restore(),
        }
    }

    /// The saved text of a database that ends here.
    fn text(outside: &mut salsa::Outside<Db>, db: Db) -> Self {
        Self::Text(save_closing(outside, db))
    }

    /// The saved segments of a database that ends here.
    fn segments(outside: &mut salsa::Outside<Db>, db: Db) -> Self {
        Self::Segments(SegmentSnapshot::save_closing(outside, db))
    }

    /// The database restored in this process from what the process before saved.
    fn restore(&self) -> (Db, salsa::Outside<Db>) {
        match self {
            Self::Text(text) => restore(text),
            Self::Binary(bytes) => {
                let (mut db, mut outside) = Db::open();
                salsa::PersistenceExt::deserialize(
                    &mut db,
                    &mut outside,
                    &mut rmp_serde::Deserializer::new(bytes.as_slice()),
                )
                .unwrap();
                (db, outside)
            }
            Self::Segments(snapshot) => snapshot.restore(),
        }
    }
}

impl SegmentSnapshot {
    fn restore_via(&self, format: usize) -> (Db, salsa::Outside<Db>) {
        if format == 0 {
            return self.restore();
        }
        let (mut db, mut outside) = Db::open();
        match format {
            1 => {
                let header = serde_json::from_str(&self.header).unwrap();
                for (segment, text) in &self.parts {
                    salsa::PersistenceExt::restore_segment(
                        &mut db,
                        &mut outside,
                        &header,
                        segment.index,
                        &mut serde_json::Deserializer::from_str(text),
                    )
                    .unwrap();
                }
                salsa::PersistenceExt::finish_segments(&mut db, &mut outside, header);
            }
            2 | 3 => {
                let text = self.monolithic_json();
                let mut de = serde_json::Deserializer::from_str(&text);
                if format == 2 {
                    salsa::PersistenceExt::deserialize(&mut db, &mut outside, &mut de).unwrap();
                } else {
                    salsa::PersistenceExt::try_deserialize(&mut db, &mut outside, &mut de).unwrap();
                }
            }
            _ => unreachable!(),
        }
        (db, outside)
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

    fn save(outside: &mut salsa::Outside<Db>, db: &mut Db) -> Self {
        salsa::PersistenceExt::verify_persisted_memos(db, outside);
        let mut header = String::new();
        let mut parts = Vec::new();
        salsa::PersistenceExt::try_save_segments(
            db,
            outside,
            &mut JsonSink {
                header: &mut header,
                parts: &mut parts,
            },
        )
        .unwrap();
        Self { header, parts }
    }

    /// Saves a database and ends it, so that what is restored from the save is the only storage of its type alive.
    fn save_closing(outside: &mut salsa::Outside<Db>, mut db: Db) -> Self {
        Self::save(outside, &mut db)
    }

    fn restore(&self) -> (Db, salsa::Outside<Db>) {
        let (mut db, mut outside) = Db::open();
        let txn = salsa::PersistenceExt::begin_restore(
            &mut db,
            &mut outside,
            serde_json::from_str(&self.header).unwrap(),
        )
        .unwrap();
        transaction::drive(txn, |expected| {
            let (_, text) = self
                .parts
                .iter()
                .find(|(segment, _)| segment.index == expected.index())
                .unwrap();
            expected.restore(&mut serde_json::Deserializer::from_str(text))
        })
        .unwrap();
        (db, outside)
    }

    fn part(&self, name: &str) -> &(Part, String) {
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

fn change_diagnostics_without_changing_parent_values(
    outside: &mut salsa::Outside<Db>,
    db: &mut Db,
    bits: u32,
    certify: bool,
) {
    let hoisted0 = singleton!(outside, db, State);
    State::set_bits(outside, hoisted0, db).unwrap().to(bits);
    ask!(outside, db, leaf, new_key(outside, db, 0));
    ask!(outside, db, leaf, new_key(outside, db, 1));
    db.executed.lock().unwrap().clear();
    if certify {
        assert!(db.certify_unchanged_memos(outside).certified > 0);
    } else {
        salsa::PersistenceExt::verify_persisted_memos(db, outside);
    }
    assert!(db.executed.lock().unwrap().is_empty());
}

#[test]
fn diagnostic_summary_changes_invalidate_unchanged_segment_claims() {
    const TEST: &str = "diagnostic_summary_changes_invalidate_unchanged_segment_claims";
    let mut params = Vec::new();
    for certify in [false, true] {
        for (before, after) in [(0, 3), (3, 0)] {
            params.push((certify, before, after));
        }
    }
    process::each(TEST, &params, |&(certify, before, after)| {
        // The first process saves; the second restores that, changes it, and saves what changed; the third restores that.
        process::across_restarts::<SegmentSnapshot>(TEST, 3, |stage, saved| match stage {
            0 => {
                let (mut db, mut outside) = new_db(before);
                ask!(outside, &db, branch);
                SegmentSnapshot::save(&mut outside, &mut db)
            }
            1 => {
                let saved = saved.unwrap();
                let (mut db, mut outside) = saved.restore();
                change_diagnostics_without_changing_parent_values(
                    &mut outside,
                    &mut db,
                    after,
                    certify,
                );
                let changed = SegmentSnapshot::save(&mut outside, &mut db);
                let (segment, bytes) = changed.part("branch");
                assert_ne!(bytes, &saved.part("branch").1);
                assert!(
                    !segment.unchanged,
                    "a changed accumulator summary must be saved"
                );
                changed
            }
            _ => {
                let saved = saved.unwrap();
                let (db, mut outside) = saved.restore();
                let expected = if after == 0 {
                    vec![]
                } else {
                    vec![0, 10, 1, 11]
                };
                assert_eq!(
                    accumulated!(outside, &db, branch, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert!(db.executed.lock().unwrap().is_empty());
                saved
            }
        });
    });
}

#[test]
fn chunk_reuse_does_not_restore_an_old_accumulator_summary() {
    const TEST: &str = "chunk_reuse_does_not_restore_an_old_accumulator_summary";
    let mut params = Vec::new();
    for certify in [false, true] {
        for (before, after) in [(0, 3), (3, 0), (3, 1)] {
            params.push((certify, before, after));
        }
    }
    process::each(TEST, &params, |&(certify, before, after)| {
        // What the first process saved, and what is planned of it: the plan is of the segment's entries, so each process that needs it
        // reads it from the saved segment.
        let plan_of = |saved: &SegmentSnapshot| {
            let (segment, text) = saved.part("branch");
            let entries: OrderedEntries = serde_json::from_str(text).unwrap();
            assert_eq!(entries.0.len(), 3, "tables and the parent memo");
            let plan = vec![salsa::PlannedChunk {
                first_key: entries.0[0].0.clone(),
                entries: entries.0.len() as u64,
                keys: salsa::key_digest(entries.0.iter().map(|(key, _)| key.as_str())),
            }];
            (segment.index, plan, entries)
        };
        // The first process saves; the second restores that, changes it, and saves what changed; the third restores that.
        process::across_restarts::<SegmentSnapshot>(TEST, 3, |stage, saved| match stage {
            0 => {
                let (mut db, mut outside) = new_db(before);
                ask!(outside, &db, branch);
                SegmentSnapshot::save(&mut outside, &mut db)
            }
            1 => {
                let saved = saved.unwrap();
                let (index, plan, entries) = plan_of(&saved);
                let (mut db, mut outside) = saved.restore();
                change_diagnostics_without_changing_parent_values(
                    &mut outside,
                    &mut db,
                    after,
                    certify,
                );
                salsa::PersistenceExt::set_chunk_plan(&mut db, &mut outside, vec![(index, plan)]);
                let mut changed = SegmentSnapshot::save(&mut outside, &mut db);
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
                changed
            }
            _ => {
                let changed = saved.unwrap();
                let (db, mut outside) = changed.restore();
                let expected = match after {
                    0 => vec![],
                    1 => vec![0, 10],
                    _ => vec![0, 10, 1, 11],
                };
                assert_eq!(
                    accumulated!(outside, &db, branch, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected
                );
                assert!(db.executed.lock().unwrap().is_empty());
                changed
            }
        });
    });
}

#[test]
fn keyed_invalidations_refresh_diagnostics_without_executing_equal_valued_parents() {
    const TEST: &str =
        "keyed_invalidations_refresh_diagnostics_without_executing_equal_valued_parents";
    const CHANGES: [(u32, u32); 4] = [(1, 0), (3, 1), (2, 0), (0, 1)];
    let expected_for = |step: usize| match step {
        0 => vec![20],
        1 => vec![20, 21],
        2 => vec![21],
        _ => vec![],
    };
    let mut params = Vec::new();
    for touch_scope in [false, true] {
        for certify in [false, true] {
            params.push((touch_scope, certify));
        }
    }
    process::each(TEST, &params, |&(touch_scope, certify)| {
        // The first process makes and saves; each of the next four restores what the one before saved, checks what the change before left,
        // and makes the next; the last only checks.
        restarts(
            TEST,
            &[Way::Segments(0); 5],
            || {
                let (db, mut outside) = new_db(0);
                ask!(outside, &db, keyed_branch);
                (db, outside)
            },
            |step, outside, db| {
                if step == 0 {
                    return;
                }
                let (bits, n) = CHANGES[step - 1];
                db.executed.lock().unwrap().clear();
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(bits);
                if touch_scope {
                    let scope = if n == 0 {
                        singleton!(outside, db, State).id()
                    } else {
                        singleton!(outside, db, Order).id()
                    };
                    salsa::keyed::touch_all(db, scope);
                } else {
                    salsa::keyed::touch(
                        db,
                        outside
                            .session(db, |session| Key::new_in(session, n).key().id())
                            .unwrap(),
                    );
                }
                // Refresh only the changed contributor before certification.
                // Its return value backdates, but the diagnostic summary must not.
                outside
                    .session(db, |session| {
                        {
                            let arg = Key::new_in(session, n).key();
                            keyed_leaf::in_session(session, arg)
                        }
                        .unwrap()
                    })
                    .unwrap();
                if certify {
                    assert!(db.certify_unchanged_memos(outside).certified > 0);
                }
                assert_eq!(
                    accumulated!(outside, db, keyed_branch, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected_for(step - 1)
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
            },
            |step, outside, db| {
                if step == 0 {
                    return;
                }
                assert_eq!(
                    accumulated!(outside, db, keyed_branch, Diagnostic)
                        .iter()
                        .map(|d| d.0)
                        .collect::<Vec<_>>(),
                    expected_for(step - 1)
                );
                assert!(db.executed.lock().unwrap().is_empty());
            },
        );
    });
}

#[test]
fn memo_layer_swaps_keep_diagnostics_with_their_contributors() {
    const TEST: &str = "memo_layer_swaps_keep_diagnostics_with_their_contributors";
    process::each(TEST, &[false, true], |&restart| {
        // A run that restarts early has one more restart at the start; both end with the one that restores what the loop leaves.
        let ways: &[Way] = if restart {
            &[Way::Segments(0), Way::Segments(0)]
        } else {
            &[Way::Segments(0)]
        };
        let last = ways.len() - 1;
        restarts(
            TEST,
            ways,
            || {
                let (db, mut outside) = new_db(1);
                assert_eq!(diagnostics(&mut outside, &db), [99, 0, 10]);
                (db, outside)
            },
            |step, outside, db| {
                if step != last {
                    return;
                }
                salsa::Database::record_memo_layer(db, outside);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(2);
                assert_eq!(diagnostics(outside, db), [99, 1, 11]);
                let hoisted0 = singleton!(outside, db, State);
                State::set_bits(outside, hoisted0, db).unwrap().to(1);
                let mut layer = salsa::Database::end_memo_layer(db, outside);
                assert!(!layer.is_empty());
                assert_eq!(diagnostics(outside, db), [99, 0, 10]);

                for bits in [2, 1, 2, 1] {
                    let hoisted0 = singleton!(outside, db, State);
                    State::set_bits(outside, hoisted0, db).unwrap().to(bits);
                    layer = salsa::Database::swap_memo_layer(db, outside, layer);
                    db.executed.lock().unwrap().clear();
                    let expected = if bits == 1 {
                        vec![99, 0, 10]
                    } else {
                        vec![99, 1, 11]
                    };
                    assert_eq!(diagnostics(outside, db), expected);
                    assert!(
                        db.executed
                            .lock()
                            .unwrap()
                            .iter()
                            .all(|query| *query == "leaf")
                    );
                }
            },
            |step, outside, db| {
                if step == last {
                    // A layer is bound to its storage, so what is saved and restored is the database as the loop leaves it (the last bits were 1).
                    assert_eq!(diagnostics(outside, db), [99, 0, 10]);
                    assert!(db.executed.lock().unwrap().is_empty());
                }
            },
        );
    });
}

#[salsa::tracked(returns(copy))]
fn diagnostic_history_creator<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("diagnostic_history_creator");
    let bits = State::bits_in(State::get_in(query).unwrap(), query);
    OwnedOutput::new_in(query, bits, bits);
    Opaque(bits).accumulate_in(query);
    Ok(0)
}

#[salsa::tracked(persist, returns(copy))]
fn diagnostic_history_root<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
) -> Result<u32, salsa::Stopped> {
    query.db().record("diagnostic_history_root");
    Ok(State::bits_in(State::get_in(query).unwrap(), query)
        + *diagnostic_history_creator::in_query(query)?)
}

fn diagnostic_history() -> (Db, salsa::Outside<Db>) {
    let (mut db, mut outside) = new_db(0);
    ask!(outside, &db, diagnostic_history_root);
    salsa::Database::record_memo_layer(&mut db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(1);
    ask!(outside, &db, diagnostic_history_root);
    salsa::PersistenceExt::keep_variants(&db, &mut outside);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(0);
    let _layer = salsa::Database::end_memo_layer(&mut db, &mut outside);
    ask!(outside, &db, diagnostic_history_root);
    let hoisted0 = singleton!(outside, &db, State);
    State::set_bits(&mut outside, hoisted0, &mut db)
        .unwrap()
        .to(2);
    ask!(outside, &db, diagnostic_history_root);
    db.executed.lock().unwrap().clear();
    (db, outside)
}

#[test]
fn historical_snapshot_encoding_preserves_typed_errors_and_call_sites() {
    #[track_caller]
    fn attempt(outside: &mut salsa::Outside<Db>, db: &mut Db) -> salsa::SaveError {
        // Isolate the parent segment: the failing payload is owned by its
        // historical graph, not by the native creator's live/retained memos.
        salsa::PersistenceExt::try_save_segments(db, outside, &mut EncodeRoot).unwrap_err()
    }
    process::each(
        "historical_snapshot_encoding_preserves_typed_errors_and_call_sites",
        &[false, true],
        |&adopted| {
            let (mut db, mut outside) = diagnostic_history();
            if adopted {
                let hoisted0 = singleton!(outside, &db, State);
                State::set_bits(&mut outside, hoisted0, &mut db)
                    .unwrap()
                    .to(1);
                assert_eq!(ask!(outside, &db, diagnostic_history_root), 1);
            }
            REJECT_ENCODE.set(true);
            let line = line!() + 1;
            let error = attempt(&mut outside, &mut db);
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
            assert!(db.executed.lock().unwrap().is_empty());
            // Retry both encoding and reading after the failed save.
            save(&mut outside, &mut db);
            let hoisted0 = singleton!(outside, &db, State);
            State::set_bits(&mut outside, hoisted0, &mut db)
                .unwrap()
                .to(1);
            assert_eq!(
                accumulated!(outside, &db, diagnostic_history_root, Opaque)[0].0,
                1
            );
        },
    );
}

#[test]
fn historical_snapshot_decoding_preserves_typed_errors_and_call_sites() {
    #[track_caller]
    fn read(
        session: &mut salsa::Session<'_, '_, '_, Db, salsa::Outer>,
        adopted: bool,
    ) -> salsa::AccumulatorReadError {
        if adopted {
            diagnostic_history_root::accumulated_in::<Opaque, _>(session)
                .err()
                .unwrap()
        } else {
            diagnostic_history_creator::accumulated_in::<Opaque, _>(session)
                .err()
                .unwrap()
        }
    }
    const TEST: &str = "historical_snapshot_decoding_preserves_typed_errors_and_call_sites";
    process::each(TEST, &[false, true], |&adopted| {
        through(
            TEST,
            Some(Way::Text),
            diagnostic_history,
            |mut restored, mut outside| {
                let hoisted0 = singleton!(outside, &restored, State);
                State::set_bits(&mut outside, hoisted0, &mut restored)
                    .unwrap()
                    .to(1);
                if adopted {
                    assert_eq!(ask!(outside, &restored, diagnostic_history_root), 1);
                }
                REJECT_DECODE.set(Some(1));
                let (error, line) = outside
                    .session(&restored, |session| {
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
                    accumulated!(outside, &restored, diagnostic_history_root, Opaque)[0].0,
                    1
                );
                assert!(restored.executed.lock().unwrap().is_empty());
            },
        );
    });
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
    parts: &'a mut Vec<(Part, String)>,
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
        let part = Part {
            index: segment.index,
            name: segment.name.to_string(),
            unchanged: segment.unchanged,
        };
        self.parts.push((part, serde_json::to_string(value)?));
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
