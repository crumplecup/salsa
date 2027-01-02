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
//! # Values kept across revisions
//!
//! Salsa keeps tracked and interned fields and memoized query results after the database borrow
//! that produced them has ended, so each of them is `'static`: a salsa struct is kept as a
//! [`Detached`], a lifetime-free id typed by the database it names, and opened again in a session
//! with `attach`.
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
#[cfg(feature = "persistence")]
mod error_sizes;
mod event;
mod existence;
mod failed;
pub mod frozen;
mod generation;
mod layout;
mod reading;

#[cfg(feature = "persistence")]
mod restore;
#[cfg(feature = "persistence")]
mod restoring;
pub use frozen::{Frozen, NoInteriorMutability};
#[cfg(feature = "persistence")]
pub use restoring::Restoring;
#[cfg(feature = "persistence")]
mod save;
#[cfg(feature = "persistence")]
mod variants;
mod wishing_tree;
#[cfg(feature = "persistence")]
pub use certify::CertifyReport;
mod flatten;
#[cfg(feature = "persistence")]
mod stamps;
#[cfg(feature = "persistence")]
pub use flatten::{RunBuilder, Runs};
mod statistics;
pub use statistics::Statistics;
#[cfg(all(feature = "persistence", feature = "statistics"))]
pub use statistics::save_phases;
#[cfg(feature = "statistics")]
pub use statistics::{
    FetchCounts, edges_expanded, flatten_breadth, input_writes, last_forgotten, revisions_started,
};
pub use tracked_struct::dead_reads;
mod at_slot;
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
mod leaf;
mod memo_ingredient_indices;
mod outside;
#[cfg(feature = "persistence")]
mod ownership;
#[cfg(feature = "persistence")]
mod persist;
mod return_mode;
mod revision;
#[cfg(feature = "persistence")]
pub mod rows;
#[cfg(feature = "persistence")]
pub use persist::{Holds, Loading, Persist, Saving, Serde};
mod pinned;
mod round;
mod runtime;
mod salsa_struct;
#[cfg(feature = "persistence")]
mod save_shape;
mod scratch;
mod session;
#[cfg(feature = "persistence")]
mod set_table;
pub mod storage_layout;
#[cfg(feature = "persistence")]
pub use save_shape::{Packing, Rows, SaveShape, set_packing, set_rows};
mod spill;
mod storage;
mod sync;
mod table;
mod task;
mod tracing;
mod tracked_struct;
mod zalsa;
mod zalsa_local;

#[cfg(feature = "persistence")]
mod nonce;

#[cfg(feature = "macros")]
pub use salsa_macros::{Immutable, Supertype, accumulator, db, input, interned, tracked};

#[cfg(all(feature = "macros", feature = "persistence"))]
pub use salsa_macros::Persist;

#[cfg(feature = "salsa_unstable")]
pub use self::database::{IngredientInfo, PageInfo};

pub use self::spill::{NoSpill, SpillKey, SpillStore};
#[cfg(feature = "persistence")]
pub use self::spill::{
    SpillError, SpillErrorKind, SpillReport, SpillWriteError, SpillWriteErrorKind, SpilledQuery,
};

/// Keep at most `cap` values of each query that evicts the least recently used (0 to keep what
/// each is marked with), at the next eviction.
pub fn cap_lru_capacities<Db: Database>(outside: &mut Outside<Db>, db: &mut Db, cap: usize) {
    db.zalsa_mut(outside).limits_mut().cap = cap;
}

/// Keep every value of every query that has a capacity, or (`false`) keep what each is marked with again.
///
/// For a program that is not an editor: it has no reason to drop a value while it has the memory, and each value it drops and then
/// needs is computed again. Takes effect at the next eviction.
pub fn lift_lru_capacities<Db: Database>(outside: &mut Outside<Db>, db: &mut Db, lifted: bool) {
    let limits = db.zalsa_mut(outside).limits_mut();
    if std::mem::replace(&mut limits.lifted, lifted) != lifted {
        crate::tracing::diag!(INFO, target: "salsa::eviction",
            lifted,
            "the LRU of each query now {}",
            if lifted { "keeps every value" } else { "keeps what it is marked with" }
        );
    }
}

/// Say what the program is doing around an eviction, so that the events of the values it drops
/// name it (empty for nothing).
pub fn set_eviction_label<Db: Database>(outside: &mut Outside<Db>, db: &mut Db, label: &str) {
    label.clone_into(&mut db.zalsa_mut(outside).limits_mut().label);
}

#[cfg(feature = "accumulator")]
pub use self::accumulator::{Accumulator, AccumulatorReadError};
pub use self::active_query::Backtrace;
pub use self::cancelled::Cancelled;
pub use self::failed::{CycleFound, Exhausted, Failed, Reason, Stopped, Unmet, Unsupported};
pub use self::round::Provisional;
pub use self::zalsa::Has;

#[cfg(feature = "persistence")]
pub use self::chunks::{PlannedChunk, REUSED_PREFIX, key_digest};
pub use self::cycle::Cycle;
#[cfg(feature = "salsa_unstable")]
pub use self::database::MemoryUsageExt;
#[cfg(feature = "persistence")]
pub use self::database::PersistenceExt;
#[cfg(feature = "persistence")]
pub use self::database::{
    CompleteRestore, ExpectedSegment, Measure, RestoreStep, RestoreTransaction, Segment,
    SegmentHeader, SegmentKind, SegmentSink,
};
pub use self::database::{Database, Exclusive, Identity, ScratchExt, Sole};
pub use self::database_impl::DatabaseImpl;
pub use self::durability::{Changeable, Durability, NeverChanges};
pub use self::event::{Event, EventKind, EventSink, NoEvents, TraceEvents};
pub use self::existence::Existence;
pub(crate) use self::existence::Gone;
pub use self::id::Id;
pub use self::input::setter::Setter;
pub use self::input::singleton::SingletonMade;
pub use self::key::DatabaseKeyIndex;
pub use self::outside::Outside;
#[cfg(feature = "persistence")]
pub use self::ownership::{
    OwnerIndexLayout, OwnerIndexStats, OwnerRetirementError, OwnerRetirementReport,
    OwnershipRegistrationError, QueryOwnership, activate_owner_roots, is_owner_root,
    owner_index_layout, owner_index_stats, register_query_ownership, retire_owned_values,
    try_retire_owned_values,
};
pub use self::pinned::{Pinned, Pinning};
#[cfg(feature = "persistence")]
pub use self::restore::{
    DependencyRestoreError, RestoreError, RestoreErrorKind, RestoreStateError,
};
pub use self::return_mode::SalsaAsDeref;
pub use self::return_mode::SalsaAsRef;
pub use self::revision::Revision;
pub use self::runtime::{Raised, Runtime};
#[cfg(feature = "persistence")]
pub use self::save::{SaveError, SaveErrorKind};
pub use self::scratch::{HasScratch, Scratch};
pub use self::session::{
    Anyone, Asks, AttachError, Branded, By, Detached, Is, Made, Maker, Member, Movement, Outer,
    Owns, Query, Reading, Role, Running, Seared, Session, Slotted, UnknownStruct, with_movement,
};
pub use self::storage::{Storage, StorageHandle};
#[cfg(feature = "persistence")]
pub use self::variants::{KeptResults, kept_results};
pub use self::zalsa::IngredientIndex;
#[cfg(feature = "persistence")]
pub use self::zalsa::Restoration;
#[cfg(feature = "persistence")]
pub use self::zalsa::{MemoLayer, MemoLayerSwapError};
pub use self::zalsa_local::CancellationToken;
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

    pub use crate::failed::{Returns, Stopped};

    #[cfg(feature = "accumulator")]
    pub use salsa_macro_rules::setup_accumulator_impl;
    pub use salsa_macro_rules::{
        fetched_expression, fetched_ty, gate_accumulated, macro_if, maybe_default,
        maybe_default_tt, return_mode_expression, return_mode_ty, setup_input_struct,
        setup_interned_struct, setup_tracked_fn, setup_tracked_struct, unexpected_cycle_recovery,
    };

    #[cfg(feature = "accumulator")]
    pub use crate::accumulator::Accumulator;
    #[cfg(feature = "persistence")]
    pub use crate::blob::Form;
    pub use crate::cycle::CycleRecoveryStrategy;
    #[cfg(feature = "persistence")]
    pub use crate::database::live_struct_ids;
    pub use crate::database::{Database, current_revision};
    pub use crate::debug_with::DebugWith;
    pub use crate::durability::Durability;
    pub use crate::event::NoEvents;
    pub use crate::existence::Gone;
    pub use crate::id::{Arm, AsId, FromMinted, FromTagIn, Id, MAX_ARMS, Tagged};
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
    pub use crate::leaf::Class;
    pub use crate::memo_ingredient_indices::IngredientIndices;
    pub use crate::pinned::{ReleaseIn, Unpinned};
    pub use crate::revision::{AtomicRevision, Revision};
    pub use crate::runtime::{Runtime, Stamp, stamp};
    pub use crate::salsa_struct::{
        CanBeGone, Detachable, Fate, FateOf, Immortal, InDb, Mortal, OpensFrom, ResolveIn,
        SalsaStructInDb, SlotStruct, VariantOf, assert_supertype_no_overlap,
    };
    #[cfg(feature = "persistence")]
    pub use crate::save::SaveContext;
    pub mod round {
        pub use crate::round::{Cells, Lap, Made, Unsettled};
    }
    pub use crate::scratch::{HasScratch, ScratchCell};
    pub use crate::session::{
        Anyone, Asks, Branded, By, Held, Keyed, Made, Member, Outer, Owns, Query, Registered, Role,
        Running, Seared, Session, Slotted,
    };
    pub use crate::spill::NoSpill;
    pub use crate::storage::{HasStorage, Storage};
    pub use crate::storage_layout::{
        Construct, Either, HasJars, Headed, IngredientSet, Jars, Layout, Pair, SlotOf, Universal,
        Wire, Wired, Wires,
    };
    pub use crate::table::column::{Many, MemoLane, One, Shape, SlotGuard};
    pub use crate::tracked_struct::{TrackedStructInDb, Updated, update_field};
    #[cfg(feature = "persistence")]
    pub use crate::variants::{KeepPass, KeepWork};
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::MemoMutation;
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::MemoReader;
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::OwnMemo;
    pub use crate::zalsa::{
        CurrentRevision, HasJar, IngredientIndex, JarKind, StoresJar, Zalsa, ZalsaDatabase,
    };
    #[cfg(feature = "persistence")]
    pub use crate::zalsa::{ExclusiveMemo, ExclusiveMemos, MemoInspection};
    pub use crate::zalsa_local::{DbLocal, Local, Runs, Top, Walking, Walks, ZalsaLocal};

    #[cfg(feature = "persistence")]
    pub use serde;

    #[cfg(feature = "persistence")]
    pub use crate::persist::dispatch as persist_dispatch;
    #[cfg(feature = "persistence")]
    pub use crate::persist::{Holds, Persist};
    #[cfg(feature = "persistence")]
    pub use crate::rows::{RowReader, RowWriter};

    /// What a value says of the slots it holds: the trait is here so that what the macros write names it whatever the features are.
    #[cfg(not(feature = "persistence"))]
    pub trait Holds {
        fn handle(&mut self, id: crate::Id);
        fn pinned(&mut self, id: crate::Id);
    }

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
        pub use crate::input::setter::{SetterImpl, SetterKey};
        pub use crate::input::singleton::{NotSingleton, Singleton, SingletonChoice};
        pub use crate::input::{
            Configuration, HasBuilder, IngredientImpl, JarImpl, Resolved, Struct, Value, Writable,
            Written,
        };
    }

    pub mod interned {
        pub use crate::interned::{
            Configuration, IngredientImpl, JarImpl, ReleasesPins, Resolved, Value,
        };
    }

    pub mod function {
        #[cfg(feature = "salsa_unstable")]
        pub use crate::function::Sieve;
        pub use crate::function::{Configuration, IngredientImpl, Inputs, Memo, Run, Valued};
        pub use crate::function::{EvictionPolicy, HasCapacity, Lru, NoopEviction};
        pub use crate::function::{NoRecovery, Recovers, Recovery};
    }

    pub mod tracked_struct {
        pub use crate::tracked_struct::tracked_field::FieldIngredientImpl;
        pub use crate::tracked_struct::{Configuration, IngredientImpl, JarImpl, Resolved, Value};
    }
}
