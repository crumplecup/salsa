//! Opt-in semantic ownership of cached query payloads.
//!
//! Resolvers run inside the query frame; retirement uses only native reverse links.
//! A link identifies the exact function and full generational input ID. A publication
//! token prevents deferred destruction of a replaced memo from removing its successor.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::hash::FxHashMap;
use crate::ingredient::TrackedFnJar;
use crate::zalsa::Zalsa;
use crate::{Database, DatabaseKeyIndex, Id, IngredientIndex};

/// Semantic lifetimes represented by the arguments of an opted-in query.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub enum QueryOwnership {
    /// Arguments contain no context-local identities.
    Shared,
    /// All these roots must finish before the payload can retire.
    Owned(Box<[Id]>),
    /// Ownership is not established; preserve the payload.
    Unclassified,
}

impl QueryOwnership {
    /// Deduplicate roots; an empty set describes shared arguments.
    pub fn owned(roots: impl IntoIterator<Item = Id>) -> Self {
        let mut roots: Vec<_> = roots.into_iter().collect();
        roots.sort_unstable_by_key(|id| id.as_bits());
        roots.dedup();
        if roots.is_empty() {
            Self::Shared
        } else {
            Self::Owned(roots.into_boxed_slice())
        }
    }

    fn roots(&self) -> &[Id] {
        match self {
            Self::Owned(roots) => roots,
            _ => &[],
        }
    }
}

/// What says whom the payload of a key belongs to. The host's is given a session by the engine (see [`register_query_ownership`]), as the
/// engine may be in the frame of a query, and this is that host's resolver with the session made for it.
pub(crate) type Resolver<Db> = std::sync::Arc<
    dyn for<'s, 'r> Fn(&Db, crate::zalsa_local::Framed<'s, 'r, Db>, Id) -> QueryOwnership
        + Send
        + Sync,
>;

/// Why an argument resolver was not registered. What the registration is given is checked by the compiler where it can be (the jar is
/// that of a tracked function: [`TrackedFnJar`]); what is left is state of the database, which is said here. (That the query is one of this database is checked too: `StoresJar`.)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnershipRegistrationError {
    /// The query has a resolver already.
    AlreadyRegistered,
}

impl std::fmt::Display for OwnershipRegistrationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::AlreadyRegistered => "the query has an ownership resolver already",
        })
    }
}

impl std::error::Error for OwnershipRegistrationError {}

/// Register an argument resolver against a generated tracked-function jar type.
///
/// Register once, before this query executes (also after restoring a database).
/// Registration is a cache policy change, not a semantic input edit.
/// Resolvers may read argument and location records, but must not run analysis.
pub fn register_query_ownership<
    Query: TrackedFnJar<Db>,
    Db: Database + crate::zalsa::StoresJar<Query>,
>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
    resolver: for<'s, 'b> fn(&mut crate::Session<'s, 'b, '_, Db>, Id) -> QueryOwnership,
) -> Result<(), OwnershipRegistrationError> {
    let zalsa = db.zalsa_mut(outside);
    let ingredient = <Db as crate::zalsa::StoresJar<Query>>::FIRST;
    if zalsa.ownership_resolvers.contains_key(&ingredient) {
        return Err(OwnershipRegistrationError::AlreadyRegistered);
    }
    zalsa.ownership_resolvers.insert(
        ingredient,
        std::sync::Arc::new(move |db: &Db, zalsa_local, id| {
            crate::session::engine_session(db, zalsa_local, |session| resolver(session, id))
        }),
    );
    Ok(())
}

/// Structural index accounting, independent of allocator measurements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OwnerIndexStats {
    pub roots: usize,
    pub live_roots: usize,
    pub buckets: usize,
    pub memberships: usize,
    pub capacity: usize,
    /// Current RAM payloads explicitly classified as shared.
    pub shared: usize,
    /// Current RAM payloads whose ownership could not be established.
    pub unclassified: usize,
}

/// Sizes of the actual ownership metadata types on this build's target.
///
/// These describe representation, not allocator overhead or retained RSS. Hash
/// table control bytes, spare slots, root ID arrays and Arc headers are separate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OwnerIndexLayout {
    pub canonical_record: usize,
    pub root_id: usize,
    pub root_state: usize,
    pub reverse_entry: usize,
    pub index_state: usize,
}

/// Inspect metadata representation without sampling allocations or scanning memos.
pub fn owner_index_layout() -> OwnerIndexLayout {
    OwnerIndexLayout {
        canonical_record: std::mem::size_of::<MemoOwnership>(),
        root_id: std::mem::size_of::<Id>(),
        root_state: std::mem::size_of::<(Id, Root)>(),
        reverse_entry: std::mem::size_of::<(DatabaseKeyIndex, u64)>(),
        index_state: std::mem::size_of::<OwnerIndex>(),
    }
}

#[derive(Default)]
struct Root {
    retired: bool,
    entries: FxHashMap<DatabaseKeyIndex, u64>,
}

#[derive(Default)]
struct IndexState {
    roots: FxHashMap<Id, Root>,
    next_publication: u64,
    shared: usize,
    unclassified: usize,
}

#[derive(Default)]
pub(crate) struct OwnerIndex(Mutex<IndexState>);

impl OwnerIndex {
    pub(crate) fn activate(&self, roots: &[Id]) {
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for &root in roots {
            state.roots.entry(root).or_default().retired = false;
        }
    }

    pub(crate) fn contains(&self, root: Id) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .roots
            .contains_key(&root)
    }

    pub(crate) fn stats(&self) -> OwnerIndexStats {
        let state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        OwnerIndexStats {
            shared: state.shared,
            unclassified: state.unclassified,
            roots: state.roots.len(),
            live_roots: state.roots.values().filter(|root| !root.retired).count(),
            buckets: state
                .roots
                .values()
                .filter(|root| !root.entries.is_empty())
                .count(),
            memberships: state.roots.values().map(|root| root.entries.len()).sum(),
            capacity: state
                .roots
                .values()
                .map(|root| root.entries.capacity())
                .sum(),
        }
    }

    fn attach(self: &Arc<Self>, key: DatabaseKeyIndex, declaration: &QueryOwnership) -> Membership {
        let roots = declaration.roots();
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        state.next_publication = state
            .next_publication
            .checked_add(1)
            .expect("ownership publication token exhausted");
        let token = state.next_publication;
        match declaration {
            QueryOwnership::Shared => state.shared += 1,
            QueryOwnership::Unclassified => state.unclassified += 1,
            _ => {}
        }
        for &root in roots {
            state
                .roots
                .entry(root)
                .or_default()
                .entries
                .insert(key, token);
        }
        Membership {
            index: Arc::downgrade(self),
            key,
            token,
        }
    }

    fn remove(&self, membership: &Membership, declaration: &QueryOwnership) {
        let roots = declaration.roots();
        let mut state = self.0.lock().unwrap_or_else(|p| p.into_inner());
        match declaration {
            QueryOwnership::Shared => state.shared -= 1,
            QueryOwnership::Unclassified => state.unclassified -= 1,
            _ => {}
        }
        for root in roots {
            let Some(root) = state.roots.get_mut(root) else {
                continue;
            };
            if root.entries.get(&membership.key) == Some(&membership.token) {
                root.entries.remove(&membership.key);
                if root.entries.is_empty() {
                    root.entries = FxHashMap::default();
                }
            }
        }
    }
}

struct Membership {
    index: Weak<OwnerIndex>,
    key: DatabaseKeyIndex,
    token: u64,
}

/// Canonical declaration plus ephemeral reverse-link handle, only for opted-in memos.
#[cfg_attr(feature = "persistence", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct MemoOwnership {
    declaration: QueryOwnership,
    #[cfg_attr(feature = "persistence", serde(skip))]
    membership: Mutex<Option<Membership>>,
    #[cfg_attr(feature = "persistence", serde(skip))]
    superseded: AtomicBool,
}

impl std::fmt::Debug for MemoOwnership {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.declaration.fmt(f)
    }
}

impl MemoOwnership {
    pub(crate) fn new(declaration: QueryOwnership) -> Box<Self> {
        let declaration = match declaration {
            QueryOwnership::Owned(roots) => QueryOwnership::owned(roots),
            other => other,
        };
        Box::new(Self {
            declaration,
            membership: Mutex::new(None),
            superseded: AtomicBool::new(false),
        })
    }

    pub(crate) fn attach(&self, index: &Arc<OwnerIndex>, key: DatabaseKeyIndex) {
        let mut membership = self.membership.lock().unwrap_or_else(|p| p.into_inner());
        if membership.is_none() && !self.superseded.load(Ordering::Relaxed) {
            *membership = Some(index.attach(key, &self.declaration));
        }
    }

    pub(crate) fn supersede(&self) {
        self.superseded.store(true, Ordering::Relaxed);
        self.detach();
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn allocation_size(&self) -> usize {
        std::mem::size_of::<Self>() + std::mem::size_of_val(self.declaration.roots())
    }

    pub(crate) fn copy_declaration(&self) -> Box<Self> {
        Self::new(self.declaration.clone())
    }

    pub(crate) fn eligible(&self, index: &OwnerIndex, report: &mut OwnerRetirementReport) -> bool {
        let state = index.0.lock().unwrap_or_else(|p| p.into_inner());
        for root in self.declaration.roots() {
            report.owner_checks += 1;
            if !state.roots.get(root).is_some_and(|root| root.retired) {
                return false;
            }
        }
        !self.declaration.roots().is_empty()
    }

    pub(crate) fn detach(&self) {
        let membership = self
            .membership
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        if let Some(membership) = membership
            && let Some(index) = membership.index.upgrade()
        {
            index.remove(&membership, &self.declaration);
        }
    }
}

impl Drop for MemoOwnership {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Which owners the payload of `key` belongs to, when its query has a resolver.
///
/// Resolvers are registered through `&mut` access to the database, so none is added while a query
/// runs, and a database that registered none pays one check.
#[inline]
pub(crate) fn resolve_ownership<'s, 'r, Db: Database>(
    db: &Db,
    zalsa_local: crate::zalsa_local::Framed<'s, 'r, Db>,
    zalsa: &Zalsa<Db>,
    key: DatabaseKeyIndex,
) -> Option<Box<MemoOwnership>> {
    if zalsa.ownership_resolvers.is_empty() {
        return None;
    }
    resolve_registered_ownership(db, zalsa_local, zalsa, key)
}

fn resolve_registered_ownership<'s, 'r, Db: Database>(
    db: &Db,
    zalsa_local: crate::zalsa_local::Framed<'s, 'r, Db>,
    zalsa: &Zalsa<Db>,
    key: DatabaseKeyIndex,
) -> Option<Box<MemoOwnership>> {
    let resolver = zalsa.ownership_resolvers.get(&key.ingredient_index())?;
    let declaration = resolver(db, zalsa_local, key.key_index());
    let declaration = if declaration
        .roots()
        .iter()
        .all(|root| zalsa.store.owner_index.contains(*root))
    {
        declaration
    } else {
        // An undeclared lifetime must never be silently treated as shared or complete.
        QueryOwnership::Unclassified
    };
    Some(MemoOwnership::new(declaration))
}

/// Register or reactivate roots before any of their queries execute.
/// Does not change the semantic revision or run LRU eviction.
pub fn activate_owner_roots<Db: Database>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
    roots: &[Id],
) {
    db.zalsa_mut(outside).store.owner_index.activate(roots);
}

/// Whether an argument identity is a registered context root (live or completed).
pub fn is_owner_root<Db: Database>(db: &Db, root: Id) -> bool {
    db.zalsa().store.owner_index.contains(root)
}

/// Read structural accounting without invoking queries or changing memo values.
pub fn owner_index_stats<Db: Database>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
) -> OwnerIndexStats {
    let zalsa = db.zalsa_mut_for_inspection(outside);
    // The extra data of memos that were displaced is dropped here, with the ownership it holds: the borrow is exclusive.
    zalsa.store.pools.sweep();
    zalsa.store.owner_index.stats()
}

pub(crate) type Resolvers<Db> = FxHashMap<IngredientIndex, Resolver<Db>>;

/// Work and release counts for one exclusive owner-retirement boundary.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OwnerRetirementReport {
    /// Reverse links visited, including links shared by several completed roots.
    pub visited: usize,
    /// Distinct exact function/key pairs selected.
    pub selected: usize,
    /// Canonical owner states checked, bounded by selected declarations.
    pub owner_checks: usize,
    /// Selected payloads protected by an unfinished owner.
    pub protected: usize,
    /// Current payloads completely released from RAM.
    pub released: usize,
    /// Eligible payloads retained, e.g. missing spill store or non-recomputable origin.
    pub retained: usize,
    /// Eligible memos whose origin or provisional state forbids release.
    pub refused: usize,
    /// Persisted payloads retained because no spill store is configured.
    #[cfg(feature = "persistence")]
    pub spill_unavailable: usize,
    /// Persisted payloads retained after an encoding, write, or flush failure.
    #[cfg(feature = "persistence")]
    pub spill_failed: usize,
    /// All current opted-in payloads protected by an incomplete classifier.
    pub unclassified: usize,
    /// Superseded memo allocations destroyed before current-memo selection.
    pub deferred_released: usize,
    /// Spill activity attributable to these exact memos.
    #[cfg(feature = "persistence")]
    pub spill: crate::SpillReport,
}

/// Why retiring a value failed: only spilling a persisted one can.
#[cfg(feature = "persistence")]
pub(crate) type RetireError = crate::SpillWriteError;
/// Why retiring a value failed: without persistence, nothing is spilled and nothing fails.
#[cfg(not(feature = "persistence"))]
pub(crate) type RetireError = std::convert::Infallible;

/// A retirement boundary that retained persisted payloads after a spill failure.
///
/// Roots have been marked completed and non-persisted values may already have
/// been released. The report describes that work. All selected persisted payloads
/// and their owner links remain resident, so retirement can be retried.
#[derive(Debug)]
pub struct OwnerRetirementError {
    report: Box<OwnerRetirementReport>,
    source: RetireError,
}

impl OwnerRetirementError {
    /// Work completed and payloads retained at this boundary.
    pub fn report(&self) -> &OwnerRetirementReport {
        &self.report
    }

    /// The first spill failure encountered.
    #[cfg(feature = "persistence")]
    pub fn spill_error(&self) -> &crate::SpillWriteError {
        &self.source
    }

    /// The requesting retirement call, forwarded through tracked helpers.
    pub fn location(&self) -> &'static std::panic::Location<'static> {
        #[cfg(feature = "persistence")]
        return self.source.location();
        #[cfg(not(feature = "persistence"))]
        match self.source {}
    }
}

impl std::fmt::Display for OwnerRetirementError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "owner retirement retained persisted payloads at {}",
            self.location()
        )
    }
}

impl std::error::Error for OwnerRetirementError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Complete roots and release their eligible current payloads using only reverse links.
///
/// Holds exclusive database access without changing its semantic revision or running LRU.
/// References to previous values cannot survive this boundary. Re-entry must explicitly
/// reactivate roots before fetching. Unfinished owners always protect shared memberships.
/// Encoding failures retain their payloads for compatibility. Storage failures panic
/// with an [`OwnerRetirementError`] payload; use [`try_retire_owned_values`] for typed errors.
#[track_caller]
pub fn retire_owned_values<Db: Database>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
    roots: &[Id],
) -> OwnerRetirementReport {
    retire_owned_values_impl(outside, db, roots, true)
        .unwrap_or_else(|error| std::panic::panic_any(error))
}

/// Complete roots and retire their values, returning encoding and storage failures.
///
/// All persisted payloads remain resident until the batch flush succeeds. On
/// failure their reverse links remain intact for retry; non-persisted payloads
/// may already have been released. Roots remain completed. Inspect the error's
/// report for work performed and its source chain for the original storage or
/// codec error. Unfinished owners still protect shared payloads.
#[track_caller]
pub fn try_retire_owned_values<Db: Database>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
    roots: &[Id],
) -> Result<OwnerRetirementReport, OwnerRetirementError> {
    retire_owned_values_impl(outside, db, roots, false)
}

#[track_caller]
fn retire_owned_values_impl<Db: Database>(
    outside: &mut crate::Outside<Db>,
    db: &mut Db,
    roots: &[Id],
    ignore_encode_errors: bool,
) -> Result<OwnerRetirementReport, OwnerRetirementError> {
    // Capture before closures used below to construct errors.
    let location = std::panic::Location::caller();
    let zalsa = db.zalsa_mut(outside);
    let mut report = OwnerRetirementReport {
        deferred_released: zalsa.drain_deferred_memos(),
        ..OwnerRetirementReport::default()
    };
    // The extra data of memos that were displaced is dropped here, with the ownership it holds: the borrow is exclusive.
    zalsa.store.pools.sweep();
    let keys = {
        let mut state = zalsa
            .store
            .owner_index
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut keys = crate::hash::FxHashSet::default();
        for root in roots.iter().copied().collect::<crate::hash::FxHashSet<_>>() {
            if let Some(root) = state.roots.get_mut(&root) {
                root.retired = true;
                report.visited += root.entries.len();
                keys.extend(root.entries.keys().copied());
            }
        }
        keys
    };
    report.selected = keys.len();
    #[cfg(feature = "persistence")]
    let (staged, result) = {
        let store = Some(zalsa.spill().clone()).filter(crate::SpillStore::available);
        let mut memos = zalsa.exclusive_memos();
        let mut spills = memos.spills(store.as_ref(), ignore_encode_errors);
        for key in keys {
            spills.retire(key, &mut report);
        }
        (spills.len(), spills.finish())
    };
    #[cfg(not(feature = "persistence"))]
    {
        // Nothing is persisted, so nothing is encoded and nothing can fail.
        let _ = (ignore_encode_errors, location);
        let mut memos = zalsa.exclusive_memos();
        for key in keys {
            memos.retire(key, &mut report);
        }
    }
    report.unclassified = zalsa
        .store
        .owner_index
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .unclassified;
    #[cfg(feature = "persistence")]
    match result {
        Err(error) => {
            report.spill_failed += staged;
            return Err(OwnerRetirementError {
                report: Box::new(report),
                source: error.at(location),
            });
        }
        Ok(committed) => {
            report.retained -= committed.released;
            report.released += committed.released;
            report.spill = committed.report;
        }
    }
    Ok(report)
}
