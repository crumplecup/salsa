//! A dependency on one key of something that holds many, with the revision each key last changed in.
//!
//! A field of a tracked struct is one dependency however many things it holds: a reader of a module's scope
//! depends on the whole scope, and a name added to it makes every reader run again, the ones that looked up
//! another name included. A keyed dependency is on one key. The code that makes the thing says which keys it
//! changed ([`touch`]), and a reader says which key it read ([`read`]), found or not: a key that is not there is
//! a key like any other, and it changes when the key is added. What is stored is a revision per key that was ever
//! touched; nothing is stored for a key that never was, and nothing is stored per reader.
//!
//! A key is read under a scope (the crate whose module it names, say). When what changed in a scope is not known, as
//! when its map is made with no map before it to say it against, [`touch_all`] says that every key of that scope
//! changed, and no key of another does.

use std::fmt;

use crate::function::VerifyResult;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::ingredient::{Ingredient, Location};
use crate::zalsa::{IngredientIndex, JarKind, Zalsa};
use crate::zalsa_local::QueryEdge;
use crate::{Database, DatabaseKeyIndex, Durability, Id, Revision};

/// How many keyed reads, and how many keys were touched, in this process: what a region of a run says it did.
static READS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static TOUCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many keyed reads have been made and how many keys touched, in this process.
pub fn counts() -> (u64, u64) {
    (
        READS.load(std::sync::atomic::Ordering::Relaxed),
        TOUCHES.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// What is known of the keys.
#[derive(Default)]
struct Table {
    /// The revision each touched key changed in.
    changed: FxHashMap<Id, Revision>,
    /// The scope each key was read under.
    scope_of: FxHashMap<Id, Id>,
    /// The kind each key was read as, for those read as one (see [`read_of`]): what says what the key holds.
    kind_of: FxHashMap<Id, u32>,
    /// The revision every key of a scope changed in at the latest, whatever `changed` says.
    floors: FxHashMap<Id, Revision>,
}

impl Table {
    /// The revision `key` last changed in: the start for a key that never was touched, and not before the floor of
    /// its scope.
    fn changed_at(&self, key: Id) -> Revision {
        let touched = self
            .changed
            .get(&key)
            .copied()
            .unwrap_or_else(Revision::start);
        let floor = self
            .scope_of
            .get(&key)
            .and_then(|scope| self.floors.get(scope))
            .copied()
            .unwrap_or_else(Revision::start);
        touched.max(floor)
    }

    fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.scope_of.is_empty() && self.floors.is_empty()
    }
}

/// The revision each key last changed in. A key is an [`Id`] the caller chose (an interned value's, say).
pub struct KeyedIngredient {
    index: IngredientIndex,
    table: std::sync::RwLock<Table>,
    /// Whether a key was touched, or a floor raised, since the state this was restored from was restored (or ever,
    /// if it was not restored): what a save of it would hold is then not what that state holds.
    changed_since_restore: std::sync::atomic::AtomicBool,
}

thread_local! {
    /// How many describers are running on this thread.
    static DESCRIBING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// How many queries this process has run while a describer was saying what a key holds, which none may: the one comparing holds its claim, and what a describer
/// asks for can be the query being computed (a cycle), or ask for it.
static DESCRIBER_EXECUTIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many queries this process has run while a describer was saying what a key holds, which
/// none may. Nonzero means some describer runs queries.
pub fn describer_executions() -> u64 {
    DESCRIBER_EXECUTIONS.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "persistence")]
struct Describing;

#[cfg(feature = "persistence")]
impl Describing {
    fn enter() -> Self {
        DESCRIBING.with(|depth| depth.set(depth.get() + 1));
        Self
    }
}

#[cfg(feature = "persistence")]
impl Drop for Describing {
    fn drop(&mut self) {
        DESCRIBING.with(|depth| depth.set(depth.get() - 1));
    }
}

/// A query is about to run: said, and counted, if a describer asked for it.
#[inline]
pub(crate) fn said_if_describing(query: &'static str) {
    if DESCRIBING.with(std::cell::Cell::get) > 0 {
        say_describer_ran(query);
    }
}

#[cold]
#[inline(never)]
fn say_describer_ran(query: &'static str) {
    DESCRIBER_EXECUTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    crate::tracing::diag!(ERROR, target: "salsa::variants", query, "a describer of keys ran a query: a describer reads what owns the keys and runs nothing");
}

/// A number for what a key, read under a scope, holds now: for a key that nothing holds too.
#[cfg(feature = "persistence")]
pub(crate) type Describer<Db> =
    dyn Fn(&Db, crate::zalsa_local::Local<'_, '_, Db>, Id, Id) -> Option<u64> + Send + Sync;

/// For each kind of key, what says a number for what a key holds now (see `PersistenceExt::describe_keys`).
#[cfg(feature = "persistence")]
pub(crate) type Describers<Db> = std::sync::RwLock<FxHashMap<u32, std::sync::Arc<Describer<Db>>>>;

/// One entry of what is saved.
#[cfg(feature = "persistence")]
#[derive(serde::Serialize, serde::Deserialize)]
struct Entry {
    /// The revision a key changed in, or a scope's floor.
    revision: Revision,
    /// The scope of a key (the bits of its id); 0 for a floor.
    scope: u64,
    /// The kind it was read as; 0 for none.
    #[serde(default)]
    kind: u32,
}

impl KeyedIngredient {
    pub(crate) fn new(index: IngredientIndex) -> Self {
        Self {
            index,
            table: std::sync::RwLock::new(Table::default()),
            changed_since_restore: std::sync::atomic::AtomicBool::new(false),
        }
    }

    #[cfg(feature = "persistence")]
    pub(crate) fn describe<Db: Database>(
        zalsa: &Zalsa<Db>,
        kind: u32,
        describer: std::sync::Arc<Describer<Db>>,
    ) {
        zalsa
            .describers
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(kind, describer);
    }

    /// A number for what `key` holds now, as the owner of its kind says it: `None` when no owner does.
    #[cfg(feature = "persistence")]
    fn holds<Db: Database>(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        key: Id,
    ) -> Option<u64> {
        let (scope, kind) = {
            let table = self.table();
            (*table.scope_of.get(&key)?, *table.kind_of.get(&key)?)
        };
        let describer = db
            .zalsa()
            .describers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&kind)
            .cloned()?;
        let _describing = Describing::enter();
        describer(db, zalsa_local, scope, key)
    }

    fn of<Db: Database>(zalsa: &Zalsa<Db>) -> &Self {
        zalsa.universal().keyed()
    }

    fn table(&self) -> std::sync::RwLockReadGuard<'_, Table> {
        self.table
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn changed_at(&self, key: Id) -> Revision {
        self.table().changed_at(key)
    }

    /// The revision `key`, read under `scope`, last changed in. The scope is remembered the first time.
    fn read(&self, scope: Id, key: Id) -> Revision {
        {
            let table = self.table();
            if table.scope_of.get(&key) == Some(&scope) {
                return table.changed_at(key);
            }
        }
        let mut table = self
            .table
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        table.scope_of.insert(key, scope);
        table.changed_at(key)
    }

    fn raise_floor(&self, scope: Id, revision: Revision) {
        self.changed_since_restore
            .store(true, std::sync::atomic::Ordering::Release);
        let mut table = self
            .table
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let floor = table.floors.entry(scope).or_insert(revision);
        *floor = (*floor).max(revision);
    }

    fn touch(&self, key: Id, revision: Revision) {
        self.changed_since_restore
            .store(true, std::sync::atomic::Ordering::Release);
        let mut table = self
            .table
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let at = table.changed.entry(key).or_insert(revision);
        *at = (*at).max(revision);
    }
}

/// [`read`], saying what kind of key it is: the owner of the kind says what such a key holds (see `Database::describe_keys`), so that a result that read it can be kept by
/// what it held. A key is not a slot of the database and need not be one: its kind is not found from it.
pub fn read_of<Db: Database, M, P: crate::Role>(
    query: &mut crate::Query<'_, '_, '_, Db, M, P>,
    kind: u32,
    scope: Id,
    key: Id,
    durability: Durability,
) {
    let ingredient = KeyedIngredient::of(query.db().zalsa());
    let said = ingredient.table().kind_of.get(&key) == Some(&kind);
    if !said {
        ingredient
            .table
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .kind_of
            .insert(key, kind);
        ingredient
            .changed_since_restore
            .store(true, std::sync::atomic::Ordering::Release);
    }
    read(query, scope, key, durability);
}

/// Say that the running query read `key` under `scope`, whether it is there or not, and that what it read has the
/// `durability` of what holds it.
pub fn read<Db: Database, M, P: crate::Role>(
    query: &mut crate::Query<'_, '_, '_, Db, M, P>,
    scope: Id,
    key: Id,
    durability: Durability,
) {
    READS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let zalsa = query.zalsa();
    let zalsa_local = query.state_mut();
    let ingredient = KeyedIngredient::of(zalsa);
    zalsa_local.report_tracked_read_simple(
        DatabaseKeyIndex::new(ingredient.index, key),
        durability,
        ingredient.read(scope, key),
    );
}

/// While alive, what the thread reads is not recorded as a dependency of the running query. It holds the session for as long, and
/// lends it to what reads: the scope is closed when it ends, however it ends.
struct Unrecorded<'a, 's, 'b, 'q, Db: Database, P: crate::Role> {
    session: &'a mut crate::Session<'s, 'b, 'q, Db, P>,
}

impl<Db: Database, P: crate::Role> Drop for Unrecorded<'_, '_, '_, '_, Db, P> {
    fn drop(&mut self) {
        self.session.state_mut().close_unrecorded();
    }
}

/// Runs `read`, which only reads fields, without the running query depending on what it reads. A reader that does
/// this says what it depends on instead, with [`read`]. Nothing that runs a query belongs inside it: what such a
/// query read would not be recorded either.
///
/// It also says the lowest durability of the fields read, which is the durability of what the reader depends on.
///
/// What reads is given the session, which it reads fields in: the session is held by the scope, so nothing else reads in it
/// meanwhile.
pub fn unrecorded<'s, 'b, 'q, R, Db: Database, P: crate::Role>(
    session: &mut crate::Session<'s, 'b, 'q, Db, P>,
    read: impl FnOnce(&mut crate::Session<'s, 'b, 'q, Db, P>) -> R,
) -> (R, Durability) {
    session.state_mut().open_unrecorded();
    let scope = Unrecorded { session };
    let read = read(&mut *scope.session);
    let durability = scope.session.state().unrecorded_durability();
    drop(scope);
    (read, durability)
}

/// Say that `key` changed in the current revision: it was added, removed or given another value.
pub fn touch<Db: Database>(db: &Db, key: Id) {
    TOUCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let zalsa = db.zalsa();
    KeyedIngredient::of(zalsa).touch(key, zalsa.current_revision());
}

/// Say that every key read under `scope` changed in the current revision, because what changed is not known: there is
/// no map to say it against, as for a crate made for the first time or after a restore. No key of another scope
/// changed.
pub fn touch_all<Db: Database>(db: &Db, scope: Id) {
    let zalsa = db.zalsa();
    KeyedIngredient::of(zalsa).raise_floor(scope, zalsa.current_revision());
}

/// The revision `key` last changed in, as a reader of it would find it.
pub fn changed_at<Db: Database>(db: &Db, key: Id) -> Revision {
    KeyedIngredient::of(db.zalsa()).changed_at(key)
}

impl<Db: Database> Ingredient<Db> for KeyedIngredient {
    #[cfg(feature = "persistence")]
    type Kept = ();

    type Accumulated = ();

    type Unfinished = ();

    type Lane = ();

    type Key = crate::table::column::Erased;

    #[cfg(feature = "persistence")]
    type Slots = ();

    #[cfg(feature = "persistence")]
    fn take_kept_fields(&self) {}

    #[cfg(feature = "persistence")]
    fn take_slots(&self) {}

    #[cfg(feature = "persistence")]
    fn collect_minimum_serialized_edges(
        &self,
        reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        flattener: &mut crate::flatten::EdgeFlattener,
    ) -> bool {
        self.collect_edges(reader, edge, serialized_edges, flattener);
        true
    }

    fn flatten_cycle_head_dependencies(
        &self,
        zalsa: &Zalsa<Db>,
        _round: Option<&crate::round::Round<'_, Db>>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) -> bool {
        self.flatten_cycle_head(zalsa, id, flattened_input_outputs, seen);
        true
    }

    #[cfg(feature = "persistence")]
    fn fingerprint(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        input: Id,
    ) -> Option<u64> {
        self.holds(db, zalsa_local, input)
    }

    fn location(&self) -> &'static Location {
        &const {
            Location {
                file: file!(),
                line: line!(),
            }
        }
    }

    fn ingredient_index(&self) -> IngredientIndex {
        self.index
    }

    fn maybe_changed_after(
        &self,
        _db: &Db,
        _zalsa_local: crate::zalsa_local::Local<'_, '_, Db>,
        input: Id<Self::Key>,
        revision: Revision,
    ) -> VerifyResult {
        VerifyResult::changed_if(self.changed_at(input) > revision)
    }

    fn fmt_index(&self, index: Id, fmt: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(fmt, "keyed({index:?})")
    }

    fn debug_name(&self) -> &'static str {
        "keyed"
    }

    fn is_persistable(&self) -> bool {
        true
    }

    /// A state that is saved says the revision of every key that changed, so that a memo that was out of date when
    /// it was saved is found out of date when it is restored. Nothing is saved while no key changed.
    fn should_serialize(&self, _zalsa: &Zalsa<Db>) -> bool {
        !self.table().is_empty()
    }

    #[cfg(feature = "persistence")]
    fn serialize<'db, S: serde::Serializer>(
        &'db self,
        _inspection: crate::zalsa::IngredientInspection<'db, Db>,
        _form: crate::blob::Form,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        // A map, as every ingredient is, sorted by its keys so that a state saved again is the same whatever order the
        // table is in: `k:` and the bits of a key for a key, `f:` and the bits of a scope for its floor.
        let saved: std::collections::BTreeMap<String, Entry> = {
            let table = self.table();
            let keys = table.scope_of.iter().map(|(key, scope)| {
                let revision = table
                    .changed
                    .get(key)
                    .copied()
                    .unwrap_or_else(Revision::start);
                (
                    format!("k:{:016x}", key.as_bits()),
                    Entry {
                        revision,
                        scope: scope.as_bits(),
                        kind: table.kind_of.get(key).copied().unwrap_or(0),
                    },
                )
            });
            let floors = table.floors.iter().map(|(scope, revision)| {
                (
                    format!("f:{:016x}", scope.as_bits()),
                    Entry {
                        revision: *revision,
                        scope: 0,
                        kind: 0,
                    },
                )
            });
            keys.chain(floors).collect()
        };
        serde::Serialize::serialize(&saved, serializer)
    }

    #[cfg(feature = "persistence")]
    fn deserialize<'de, D: serde::Deserializer<'de>>(
        &mut self,
        _zalsa: crate::zalsa::Decoding<'_, Db>,
        deserializer: D,
    ) -> Result<crate::restore::Restored, D::Error> {
        use serde::de::Error as _;
        let saved: std::collections::BTreeMap<String, Entry> =
            serde::Deserialize::deserialize(deserializer)?;
        let table = self
            .table
            .get_mut()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *table = Table::default();
        for (name, entry) in saved {
            let bits = |text: &str| {
                u64::from_str_radix(text, 16)
                    .map_err(|_| D::Error::custom(format!("a keyed entry named {name}")))
            };
            if let Some(key) = name.strip_prefix("k:") {
                let key = crate::restore::refused!(crate::restore::restored_id(bits(key)?));
                table.scope_of.insert(
                    key,
                    crate::restore::refused!(crate::restore::restored_id(entry.scope)),
                );
                if entry.kind != 0 {
                    table.kind_of.insert(key, entry.kind);
                }
                if entry.revision > Revision::start() {
                    table.changed.insert(key, entry.revision);
                }
            } else if let Some(scope) = name.strip_prefix("f:") {
                table.floors.insert(
                    crate::restore::refused!(crate::restore::restored_id(bits(scope)?)),
                    entry.revision,
                );
            }
        }
        Ok(Ok(()))
    }

    fn jar_kind(&self) -> JarKind {
        JarKind::Struct
    }

    #[cfg(feature = "persistence")]
    fn keys_are_slots(&self) -> bool {
        false
    }

    #[cfg(feature = "persistence")]
    fn field_changed_at(&self, _zalsa: &Zalsa<Db>, id: Id) -> Option<Revision> {
        Some(self.changed_at(id))
    }
}

impl KeyedIngredient {
    #[cfg(feature = "persistence")]
    fn collect_edges<Db: Database>(
        &self,
        _reader: &crate::zalsa::MemoReader<'_, Db>,
        edge: QueryEdge,
        serialized_edges: &mut FxIndexSet<QueryEdge>,
        _flattener: &mut crate::flatten::EdgeFlattener,
    ) {
        serialized_edges.insert(edge);
    }

    fn flatten_cycle_head<Db: Database>(
        &self,
        _zalsa: &Zalsa<Db>,
        id: Id,
        flattened_input_outputs: &mut FxIndexSet<QueryEdge>,
        _seen: &mut FxHashSet<DatabaseKeyIndex>,
    ) {
        flattened_input_outputs.insert(QueryEdge::input(DatabaseKeyIndex::new(self.index, id)));
    }
}

#[cfg(feature = "persistence")]
impl<Db: Database> crate::ingredient::PersistIngredient<Db> for KeyedIngredient {
    fn unchanged_since_restore(&self) -> bool {
        !self
            .changed_since_restore
            .load(std::sync::atomic::Ordering::Acquire)
    }
    fn mark_restored(&self) {
        self.changed_since_restore
            .store(false, std::sync::atomic::Ordering::Release);
    }
    fn copy_restore_configuration(&self, _target: &mut Self) {}
}

impl fmt::Debug for KeyedIngredient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyedIngredient")
            .field("index", &self.index)
            .finish()
    }
}
