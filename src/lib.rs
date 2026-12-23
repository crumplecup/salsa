//! A framework for writing incremental, on-demand computations.
//!
//! # Choosing a Salsa construct
//!
//! - [`input`] structs hold mutable state supplied from outside Salsa.
//! - [`tracked`] structs represent derived entities owned by one query invocation.
//! - [`interned`] structs canonicalize immutable values for structural equality and sharing.
//! - [`tracked`] functions are memoized computations. They record the queries and fields read by
//!   their body and act as incremental invalidation boundaries.
//! - [`accumulator`] values are auxiliary outputs, such as diagnostics, that do not participate in
//!   a tracked function's main result.
//! - [`Supertype`] enums let one tracked function accept several different Salsa struct types as
//!   its key.
//!
//! # Salsa structs
//!
//! Input, tracked, and interned structs are the three kinds of Salsa struct. All three are compact,
//! [`Copy`] handles whose fields live in the database, but they intentionally use different notions
//! of identity, equality, and ownership:
//!
//! | Kind | How identity is assigned | Lifecycle |
//! |------|--------------------------|-----------|
//! | [Input](#input-structs) | Each constructor call creates a distinct identity | Lives until the database is dropped |
//! | [Tracked](#tracked-structs) | Producing query, identity fields, and occurrence | Owned by the producing query |
//! | [Interned](#interned-structs) | All field values; equal fields share an identity | Shared; low-durability values may be reclaimed |
//!
//! The generated [`Eq`] and [`Hash`] implementations compare the compact ID for every kind of Salsa
//! struct: two handles are equal exactly when they have the same Salsa identity. What differs is how
//! Salsa assigns and preserves that identity.
//!
//! ## Input structs
//!
//! An [`input`] struct represents mutable state supplied from outside the incremental computation,
//! such as the contents of a file. Inputs are the roots from which tracked computations read.
//!
//! ### Identity
//!
//! Every constructor call creates a distinct input identity. Two inputs with equal field values are
//! therefore unequal, while updating a field preserves the input's identity.
//!
//! Dependencies are recorded per field. If a query reads only `file.text(db)`, changing another
//! field does not invalidate that query. A setter always records its field as changed; Salsa does
//! not compare the old and new values first. Each field also has a [`Durability`]. If a revision
//! changes only lower-durability inputs, Salsa can skip validating queries that depend exclusively
//! on higher-durability inputs.
//!
//! ### Lifecycle
//!
//! An input handle has no `'db` parameter and can be copied across revisions. It must still be used
//! with the database in which it was created. The input's data and memo entries keyed by it remain
//! in that database until it is dropped; dropping every copy of the handle does not delete the
//! input.
//!
//! References returned by field getters are tied to an immutable database borrow. They cannot
//! overlap the mutable borrow required to call a setter and begin a new revision.
//!
//! See [input structs in the Salsa book] for examples of declaring, reading, and updating inputs,
//! and the [durability reference] for choosing a durability.
//!
//! ## Tracked structs
//!
//! A [`tracked`] struct represents a derived entity created while a tracked function executes. It
//! is a good fit for intermediate values whose identity belongs to one computation rather than
//! being shared structurally across the entire database.
//!
//! ### Identity
//!
//! A tracked struct's identity consists of its producing query invocation, the values of every
//! field not marked `#[tracked]`, and its occurrence among structs with the same identity created
//! by that invocation. Equal-looking structs created by different queries, by different query
//! keys, or twice by one invocation are distinct.
//!
//! When the producing query re-executes, Salsa matches newly created structs with the previous
//! execution. Recreating the same identities in the same order preserves their IDs.
//!
//! A field marked `#[tracked]` is excluded from identity. When an entity is matched across
//! executions, Salsa compares the old and new field values with [`PartialEq`] and replaces the
//! stored value when they differ. Only queries that read a changed tracked field are invalidated;
//! reading an identity field depends on the entity as a whole.
//!
//! ### Lifecycle
//!
//! A tracked handle carries a `'db` lifetime tied to an immutable database borrow, so it cannot be
//! used across the mutable borrow that starts a new revision. The handle must be obtained again in
//! a later revision even when Salsa preserves the entity's identity.
//!
//! Tracked structs are outputs owned by their producing query. Validating that query also validates
//! its outputs. When it re-executes, any previous tracked struct that is not recreated becomes
//! stale; Salsa reclaims it and may reuse its storage.
//!
//! See [tracked structs in the Salsa book] for examples of tracked entities in an incremental IR.
//!
//! ## Interned structs
//!
//! An [`interned`] struct canonicalizes an immutable set of field values. Interning is useful when
//! every occurrence of equal field values should share one database-wide identity, regardless of
//! where or how often those values are created. Comparing the resulting handles is then a cheap ID
//! comparison.
//!
//! ### Identity
//!
//! The complete set of fields determines an interned struct's identity. Interning the same field
//! values again in the same revision returns the same handle and shares the stored data, regardless
//! of which query performs the interning. Once interned, comparing two values is a cheap ID
//! comparison.
//!
//! This database-wide sharing requires coordination through the interner. Prefer a tracked struct
//! when the value is a derived entity owned by one query and does not need structural sharing.
//!
//! ### Lifecycle
//!
//! By default, an interned handle carries a `'db` lifetime tied to an immutable database borrow and
//! cannot be used across a new revision. Create or retrieve the value again to obtain a handle for
//! the new revision.
//!
//! Salsa may reclaim a low-durability interned value after it has not been used for the number of
//! active revisions configured by the `revisions` option, which defaults to `3`. Reclaiming reuses
//! its slot with a new ID generation so dependencies on the old value are invalidated. Values with
//! higher durability are not reclaimed; `revisions = usize::MAX` disables reclamation for the
//! interned type.
//!
//! See [interned structs in the Salsa book] for examples of canonicalizing names and other values.
//!
//! # Return modes
//!
//! Salsa struct field getters and tracked functions return references by default. The
//! `#[returns(MODE)]` field attribute and `returns(MODE)` tracked-function option select another
//! mode:
//!
//! - `ref` returns a reference to the stored field or memoized result. This is the default.
//! - `clone` returns an owned clone.
//! - `copy` returns an owned copy.
//! - `deref` uses [`Deref`] and returns a reference to its `Target`.
//! - `as_ref` uses [`SalsaAsRef`].
//! - `as_deref` uses [`SalsaAsDeref`].
//!
//! Owned results can outlive the database borrow if their types permit it. Borrowed results are
//! tied to the immutable database borrow and cannot be used across a revision in which Salsa may
//! replace or reclaim the stored value.
//!
//! See [returning references in the Salsa book] for examples on fields and tracked functions.
//!
//! # Tracked functions and memoized values
//!
//! A [`tracked`] function is identified by the function and its non-database arguments. Those
//! arguments select a memoized query but are not themselves dependencies: dependencies arise only
//! when the body reads a Salsa field or calls another tracked function.
//!
//! A function without non-database arguments has one query key and one memoized result in each
//! database. A function with one non-database argument uses that Salsa struct's ID directly as its
//! query key. With multiple arguments, every call first interns the argument tuple to obtain a
//! synthetic Salsa ID. This extra interning step lets Salsa use the tuple as a query key; the
//! arguments' [`Eq`] and [`Hash`] implementations determine whether two calls resolve to the same
//! ID and memo.
//!
//! If a query's dependencies have not changed, Salsa reuses its memoized result. After
//! re-execution, Salsa compares the old and new results with [`PartialEq`]. If they are equal, Salsa
//! preserves the memo's previous "changed at" revision. This optimization is called [backdating];
//! it prevents invalidation from propagating to dependents when the result has not changed. The
//! `no_eq` option disables this comparison.
//!
//! A memo stores one current result, not a history. By default, each key that remains in the
//! database retains its result. Re-execution may update or replace the value; reclaiming the key or
//! dropping the database removes it. The `lru` option additionally evicts least-recently-used
//! results at the start of a new revision, but retains their memo entries so a later call can
//! recompute the value. With `salsa_unstable`, the `eviction` option also lets a tracked
//! function opt into SIEVE. See [cache tuning] for details.
//!
//! The [return mode](#return-modes) controls whether callers receive an owned result or borrow it
//! from the memo.
//!
//! See [tracked functions in the Salsa book] for an introduction, the [red-green algorithm] for the
//! full validation model, and [cache tuning] for controlling memo retention.
//!
//! ## Specifying results
//!
//! The `specify` option supports queries with both an on-demand incremental implementation and a
//! batch implementation. The tracked function defines how to compute one result on demand. A
//! query that creates many tracked structs can instead compute their results together and call
//! `FUNCTION::specify(db, key, value)` for each one, avoiding the per-key implementation when those
//! results are later requested. It can also provide special results for built-in entities or model
//! a value initialized after a tracked struct is created.
//!
//! A specifiable function must take exactly one non-database argument, and that argument must be a
//! tracked struct, not an input or interned struct. `specify` must be called during the same tracked
//! query invocation that created the key. Salsa records the specified memo as an output of that
//! creating query, so validating or re-executing the creator also validates or replaces the
//! specified result. The `specify` and `lru` options cannot currently be combined.
//!
//! See [specifying query results in the Salsa book] for an example.
//!
//! # Accumulators
//!
//! An [`accumulator`] is a side channel for auxiliary outputs such as diagnostics. Accumulated
//! values are stored with a memoized query execution but do not participate in the query's return
//! value or result equality. Adding or removing one therefore does not by itself make the query's
//! main result change. Values can only be accumulated while a tracked function is executing;
//! attempting to accumulate outside one panics.
//!
//! Calling a tracked function's generated `accumulated` method first brings the query up to date,
//! then returns references to values emitted by that query and its transitive callees. The
//! references are tied to the database borrow. If the query re-executes, its new accumulated values
//! replace the previous set; if Salsa reuses the memo, the existing values remain available without
//! rerunning the function body.
//!
//! See [accumulators in the Salsa book] for a complete diagnostic-reporting example.
//!
//! # Supertypes
//!
//! A [`Supertype`] enum is a heterogeneous Salsa-struct key. It lets one tracked function operate
//! on several input, tracked, or interned struct types. Salsa uses the wrapped struct's ID directly
//! as the query key, while its concrete Salsa struct type determines the enum variant. Without a
//! supertype, the query must be duplicated for every concrete type or callers must convert every
//! value into some other common Salsa struct.
//!
//! The enum must be nonempty. Each variant must contain exactly one unnamed field wrapping a Salsa
//! struct or another `Supertype`; nesting supertypes can build larger groups from smaller ones. A
//! concrete Salsa struct must be reachable through only one variant, ensuring that Salsa can
//! determine the variant unambiguously from the wrapped ID.
//!
//! A supertype has no storage of its own, so its validity and lifecycle follow the wrapped value.
//!
//! The [Salsa book](https://salsa-rs.github.io/salsa) develops these constructs as part of a
//! complete incremental program. Its chapter on the [`'db` database lifetime] explains why tracked
//! and interned values cannot cross revisions.
//!
//! # Values retained across revisions
//!
//! Salsa retains tracked and interned fields and memoized query results after the database borrow
//! that produced them has ended. [`SalsaValue`] marks types whose database lifetime can safely be
//! replaced with `'static` for storage and restored when the value is accessed. The derive checks
//! this through the value's fields.
//!
//! A `'static` field type is accepted without a `SalsaValue` implementation. Custom field types
//! that carry the database lifetime should normally derive `SalsaValue`. See its safety
//! documentation before implementing it manually or exempting a field from the generated checks.
//!
//! [`Deref`]: std::ops::Deref
//! [`Hash`]: std::hash::Hash
//! [`'db` database lifetime]: https://salsa-rs.github.io/salsa/plumbing/db_lifetime.html
//! [accumulators in the Salsa book]: https://salsa-rs.github.io/salsa/tutorial/accumulators.html
//! [backdating]: https://salsa-rs.github.io/salsa/reference/algorithm.html#backdating-sometimes-we-can-be-smarter
//! [cache tuning]: https://salsa-rs.github.io/salsa/tuning.html#cache-eviction-lru
//! [durability reference]: https://salsa-rs.github.io/salsa/reference/durability.html
//! [input structs in the Salsa book]: https://salsa-rs.github.io/salsa/overview.html#inputs
//! [interned structs in the Salsa book]: https://salsa-rs.github.io/salsa/overview.html#interned-structs
//! [red-green algorithm]: https://salsa-rs.github.io/salsa/reference/algorithm.html
//! [returning references in the Salsa book]: https://salsa-rs.github.io/salsa/tutorial/parser.html#the-returnscopy-annotation
//! [specifying query results in the Salsa book]: https://salsa-rs.github.io/salsa/overview.html#specify-the-result-of-tracked-functions-for-particular-structs
//! [tracked functions in the Salsa book]: https://salsa-rs.github.io/salsa/overview.html#tracked-functions
//! [tracked structs in the Salsa book]: https://salsa-rs.github.io/salsa/overview.html#tracked-structs

#![deny(clippy::undocumented_unsafe_blocks)]
#![forbid(unsafe_op_in_unsafe_fn)]

/// Runs a unit test's body. Under shuttle, salsa's synchronization is shuttle's, which works only inside an
/// execution, so the body is run in one; otherwise it is run directly.
#[cfg(test)]
pub(crate) fn in_execution(test: impl Fn() + Send + Sync + 'static) {
    #[cfg(shuttle)]
    shuttle::check_dfs(test, Some(1));
    #[cfg(not(shuttle))]
    test();
}

#[cfg(test)]
extern crate self as salsa;

mod accumulated_cells;
#[cfg(feature = "accumulator")]
mod accumulator;
mod active_query;
mod attach;
#[cfg(feature = "persistence")]
mod blob;
mod cancelled;
#[cfg(feature = "persistence")]
mod certify;
#[cfg(feature = "persistence")]
mod chunks;
mod cycle;
mod database;
mod database_impl;
mod durability;
mod erasure;
#[cfg(feature = "persistence")]
mod error_sizes;
mod event;
mod existence;
pub mod frozen;
mod generation;
mod layout;
#[cfg(feature = "rustc_type_ir")]
mod marker;
#[cfg(feature = "triomphe")]
mod pinned;
#[cfg(feature = "persistence")]
mod restore;
#[cfg(feature = "persistence")]
mod restoring;
mod uncollected;
pub use erasure::{Erasure, Family};
pub use frozen::{Frozen, NoInteriorMutability};
#[cfg(feature = "rustc_type_ir")]
pub use marker::Marker;
#[cfg(feature = "triomphe")]
pub use pinned::{Pinned, Shared, Unheld, is_pinned, retain as retain_entry};
#[cfg(feature = "persistence")]
pub use restoring::Restoring;
pub use uncollected::Uncollected;
#[cfg(feature = "persistence")]
mod save;
#[cfg(feature = "persistence")]
mod variants;
#[cfg(feature = "persistence")]
pub use certify::CertifyReport;
mod flatten;
#[cfg(feature = "persistence")]
mod stamps;
#[cfg(feature = "persistence")]
pub use flatten::{RunBuilder, Runs};
mod statistics;
#[cfg(feature = "persistence")]
pub use statistics::save_phases;
#[cfg(all(feature = "statistics", feature = "persistence"))]
pub use statistics::set_positions_scanned;
#[cfg(feature = "statistics")]
pub use statistics::{
    FetchCounts, deep_unchanged_by_ingredient, deep_verification_outcomes, deep_verifications,
    deep_verifications_by_durability, deep_verifications_by_ingredient, edges_expanded,
    fetches_by_ingredient, flatten_breadth, hits_by_reader, hits_by_site, input_writes,
    last_forgotten, persisted_executions, reads_by_ingredient, revisions_started,
    set_verifications, stale_by_cause,
};
pub use tracked_struct::dead_reads;
#[cfg(feature = "persistence")]
pub mod container;
mod debug_with;
mod function;
mod hash;
mod id;
mod ingredient;
mod ingredient_at;
mod ingredient_cache;
mod input;
mod interned;
mod key;
#[cfg(feature = "persistence")]
pub mod keyed;
mod memo_ingredient_indices;
#[cfg(feature = "persistence")]
mod ownership;
#[cfg(feature = "persistence")]
mod persist;
mod return_mode;
mod revision;
#[cfg(feature = "persistence")]
pub mod rows;
#[cfg(feature = "persistence")]
pub use persist::{Loading, Persist, Saving, Serde};
mod runtime;
mod salsa_struct;
mod salsa_value;
mod scratch;
mod session;
#[cfg(feature = "persistence")]
mod set_table;
pub mod storage_layout;
mod trace;
#[cfg(feature = "persistence")]
#[doc(hidden)]
pub use set_table::set_packing;
mod spill;
mod storage;
mod sync;
mod table;
mod tracing;
mod tracked_struct;
mod zalsa;
mod zalsa_local;

mod nonce;

#[cfg(feature = "macros")]
pub use salsa_macros::{
    Immutable, Retained, SalsaValue, Supertype, accumulator, db, input, interned, tracked,
};

#[cfg(all(feature = "macros", feature = "persistence"))]
pub use salsa_macros::Persist;

#[cfg(feature = "salsa_unstable")]
pub use self::database::{IngredientInfo, PageInfo};

pub use self::spill::{NoSpill, SpillKey, SpillStore, Swappable};
#[cfg(feature = "persistence")]
pub use self::spill::{
    SpillError, SpillErrorKind, SpillReport, SpillWriteError, SpillWriteErrorKind, SpilledQuery,
};

/// Keep at most `cap` values of each query that evicts the least recently used (0 to keep what
/// each is marked with), at the next eviction.
pub fn cap_lru_capacities(cap: usize) {
    crate::function::cap_capacities(cap);
}

/// Keep every value of every query that has a capacity, or (`false`) keep what each is marked with again.
pub fn lift_lru_capacities(lifted: bool) {
    crate::function::lift_capacities(lifted);
}

static EVICTION_LABEL: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Say what the program is doing around an eviction, so that the events of the values it drops
/// name it (empty for nothing).
pub fn set_eviction_label(label: &str) {
    if let Ok(mut current) = EVICTION_LABEL.lock() {
        label.clone_into(&mut current);
    }
}

pub(crate) fn eviction_label(ingredient: &str) -> String {
    match EVICTION_LABEL.lock() {
        Ok(label) if !label.is_empty() => format!("{label} {ingredient}"),
        _ => ingredient.to_owned(),
    }
}

#[cfg(feature = "accumulator")]
pub use self::accumulator::{Accumulator, AccumulatorReadError};
pub use self::active_query::{Backtrace, current_query_inputs, current_query_inputs_in_order};
pub use self::cancelled::Cancelled;
pub use self::zalsa::Has;

#[cfg(feature = "persistence")]
pub use self::chunks::{PlannedChunk, REUSED_PREFIX, key_digest};
pub use self::cycle::Cycle;
#[cfg(feature = "salsa_unstable")]
pub use self::database::MemoryUsageExt;
#[cfg(feature = "persistence")]
pub use self::database::PersistenceExt;
pub use self::database::{Database, Exclusive, ScratchExt, Sole};
#[cfg(feature = "persistence")]
pub use self::database::{
    Measure, RestoreTransaction, Segment, SegmentHeader, SegmentKind, SegmentSink,
};
pub use self::database_impl::DatabaseImpl;
pub use self::durability::Durability;
pub use self::event::{Event, EventKind, EventSink, NoEvents, TraceEvents};
pub use self::existence::Existence;
pub(crate) use self::existence::Gone;
pub use self::id::Id;
pub use self::input::setter::Setter;
pub use self::key::DatabaseKeyIndex;
#[cfg(feature = "persistence")]
pub use self::keyed::describer_executions;
#[cfg(feature = "persistence")]
pub use self::ownership::{
    OwnerIndexLayout, OwnerIndexStats, OwnerRetirementError, OwnerRetirementReport,
    OwnershipRegistrationError, QueryOwnership, activate_owner_roots, is_owner_root,
    owner_index_layout, owner_index_stats, register_query_ownership, retire_owned_values,
    try_retire_owned_values,
};
#[cfg(feature = "persistence")]
pub use self::restore::{
    DependencyRestoreError, RestoreError, RestoreErrorKind, RestoreStateError,
};
pub use self::return_mode::SalsaAsDeref;
pub use self::return_mode::SalsaAsRef;
pub use self::revision::Revision;
pub use self::runtime::Runtime;
pub use self::salsa_value::{Retained, SalsaValue};
#[cfg(feature = "persistence")]
pub use self::save::{SaveError, SaveErrorKind};
pub use self::scratch::{HasScratch, Scratch};
pub use self::session::{
    AttachError, Branded, Detached, Made, Movement, NoQueryRunning, OtherStorage, Query, Seared,
    Session, Slotted, UnknownStruct, with_movement, with_query, with_session,
};
pub use self::storage::{Storage, StorageHandle};
pub use self::trace::{Handle, Trace, Tracer};
#[cfg(feature = "persistence")]
pub use self::variants::{KeptResults, kept_results};
pub use self::zalsa::IngredientIndex;
#[cfg(feature = "persistence")]
pub use self::zalsa::{MemoLayer, MemoLayerSwapError};
pub use self::zalsa_local::CancellationToken;
pub use crate::attach::{attach, attach_allow_change, attached_nonce, with_attached_local};
pub use crate::interned::{HashEqLike, Lookup};

pub mod prelude {
    #[cfg(feature = "accumulator")]
    pub use crate::accumulator::Accumulator;
    pub use crate::{Database, Setter};
}

/// Internal names used by salsa macros.
///
/// # WARNING
///
/// The contents of this module are NOT subject to semver.
#[doc(hidden)]
pub mod plumbing {
    pub use std::any::TypeId;
    pub use std::option::Option::{self, None, Some};
    pub use std::result::Result;

    pub use crate::statistics::note_site;

    #[cfg(feature = "accumulator")]
    pub use salsa_macro_rules::setup_accumulator_impl;
    pub use salsa_macro_rules::{
        gate_accumulated, macro_if, maybe_default, maybe_default_tt, return_mode_expression,
        return_mode_ty, setup_input_struct, setup_interned_struct, setup_tracked_fn,
        setup_tracked_struct, unexpected_cycle_recovery,
    };

    pub use crate::SalsaValue;
    #[cfg(feature = "accumulator")]
    pub use crate::accumulator::Accumulator;
    pub use crate::attach::{attach, attach_query, attached_nonce, with_attached_local};
    pub use crate::cycle::CycleRecoveryStrategy;
    #[cfg(feature = "persistence")]
    pub use crate::database::live_struct_ids;
    pub use crate::database::{Database, current_revision};
    pub use crate::debug_with::DebugWith;
    pub use crate::durability::Durability;
    pub use crate::erasure::dispatch::{Dispatch as ErasureDispatch, Fallback as ErasureFallback};
    pub use crate::erasure::{
        Erasure, Erasures, Family, InternedFieldsOf, OutputOf, TrackedFieldsOf,
    };
    pub use crate::event::NoEvents;
    pub use crate::existence::Gone;
    pub use crate::id::{AsId, FromId, FromIdWithDb, Id};
    #[cfg(feature = "persistence")]
    pub use crate::ingredient::OwnZalsa;
    #[cfg(feature = "persistence")]
    #[cfg(feature = "persistence")]
    pub use crate::ingredient::PersistIngredient;
    pub use crate::ingredient::TrackedFnJar;
    pub use crate::ingredient::{Ingredient, Jar, Location};
    pub use crate::ingredient_cache::Bound;
    pub use crate::interned::{HashEqLike, Lookup};
    pub use crate::key::DatabaseKeyIndex;
    pub use crate::memo_ingredient_indices::IngredientIndices;
    pub use crate::revision::{AtomicRevision, Revision};
    pub use crate::runtime::{Runtime, Stamp, stamp};
    pub use crate::salsa_struct::{
        CanBeGone, Detachable, Fate, FateOf, Immortal, InDb, Mortal, ResolveIn, SalsaStructInDb,
        SlotStruct, assert_supertype_no_overlap,
    };
    pub use crate::salsa_value::Retained;
    pub use crate::salsa_value::helper::{
        Dispatch as SalsaValueDispatch, Fallback as SalsaValueFallback, assert_salsa_value,
    };
    #[cfg(feature = "persistence")]
    pub use crate::save::SaveContext;
    pub use crate::scratch::{HasScratch, ScratchCell};
    pub use crate::session::{
        Branded, KeyedFn, Made, Query, Registered, Seared, Session, Slotted, TrackedFn,
    };
    pub use crate::spill::NoSpill;
    pub use crate::storage::{HasStorage, Storage};
    pub use crate::storage_layout::{
        Construct, HasJars, Headed, IngredientSet, Jars, Layout, Pair, Universal, Wire, Wired,
        Wires,
    };
    pub use crate::table::column::{Many, One, Shape, SlotGuard};
    pub use crate::trace::dispatch::{Dispatch as TraceDispatch, Fallback as TraceFallback};
    pub use crate::trace::{Trace, Tracer};
    pub use crate::tracked_struct::{TrackedStructInDb, update_field};
    #[cfg(feature = "persistence")]
    pub use crate::variants::{KeepPass, KeepWork};
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::MemoMutation;
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::MemoReader;
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::OwnMemo;
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::{ExclusiveMemo, ExclusiveMemos, MemoInspection};
    pub use crate::zalsa::{HasJar, IngredientIndex, JarKind, StoresJar, Zalsa, ZalsaDatabase};
    pub use crate::zalsa_local::{DbLocal, ZalsaLocal};

    #[cfg(feature = "persistence")]
    pub use serde;

    #[cfg(feature = "persistence")]
    pub use crate::persist::dispatch as persist_dispatch;
    #[cfg(feature = "persistence")]
    pub use crate::rows::{RowReader, RowWriter};

    /// The context of a save and of a restore, which a build with no persistence has none of: the types are here so that what the macros
    /// write names them whatever the features are.
    #[cfg(not(feature = "persistence"))]
    pub struct RowWriter<'t>(std::marker::PhantomData<&'t ()>);

    #[cfg(not(feature = "persistence"))]
    pub struct RowReader<'t>(std::marker::PhantomData<&'t ()>);

    // A stub for `serde` used when persistence is disabled.
    //
    // We provide dummy types to avoid detecting features during macro expansion.
    #[cfg(not(feature = "persistence"))]
    pub mod serde {
        pub mod ser {
            pub trait Error: Sized {
                fn custom<T: core::fmt::Display>(message: T) -> Self;
            }
        }

        pub mod de {
            pub trait Error: Sized {
                fn custom<T: core::fmt::Display>(message: T) -> Self;
            }
        }

        pub trait Serializer {
            type Ok;
            type Error: ser::Error;
        }

        pub trait Deserializer<'de> {
            type Ok;
            type Error: de::Error;
        }
    }

    #[cfg(feature = "accumulator")]
    pub mod accumulator {
        #[cfg(feature = "persistence")]
        pub use crate::accumulator::{AccumulatorCodec, AccumulatorCodecImpl};
        pub use crate::accumulator::{IngredientImpl, JarImpl};
    }

    pub mod input {
        pub use crate::input::input_field::FieldIngredientImpl;
        pub use crate::input::setter::SetterImpl;
        pub use crate::input::singleton::{NotSingleton, Singleton};
        pub use crate::input::{
            Configuration, HasBuilder, IngredientImpl, JarImpl, Resolved, Struct, Value,
        };
    }

    pub mod interned {
        pub use crate::interned::{Configuration, IngredientImpl, JarImpl, Resolved, Value};
    }

    pub mod function {
        #[cfg(feature = "salsa_unstable")]
        pub use crate::function::Sieve;
        pub use crate::function::{Configuration, IngredientImpl, Inputs, Memo, Run};
        pub use crate::function::{EvictionPolicy, HasCapacity, Lru, NoopEviction};
        pub use crate::function::{NoRecovery, Recovers, Recovery};
    }

    pub mod tracked_struct {
        pub use crate::tracked_struct::tracked_field::FieldIngredientImpl;
        pub use crate::tracked_struct::{Configuration, IngredientImpl, JarImpl, Resolved, Value};
    }
}
