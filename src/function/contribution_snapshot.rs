//! Immutable historical contributions, independent of a creator's live outputs.
//!
//! The graph owns shared payloads, never live memo pointers. Validation compares
//! the external reads of the entire computation. Fields made inside that graph
//! are consequences of those reads, rather than requirements on today's fields.

use std::sync::Arc;

use crate::accumulator::accumulated_map::AccumulatedMap;
use crate::function::accumulator_graph::AccumulatorGraph;
use crate::function::memo::MemoHeader;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::zalsa_local::{QueryEdge, QueryOriginRef};
use crate::{Database, DatabaseKeyIndex, Id};

#[derive(Debug)]
pub(crate) struct ContributionSnapshot {
    root: Arc<Node>,
    reads: Box<[(DatabaseKeyIndex, u64)]>,
    // Generation guards for live argument identities without codecs.
    native_keys: Box<[DatabaseKeyIndex]>,
    persistable: bool,
}

/// One query's contribution, shared by every snapshot whose graph contains the query: a result that reads another holds the same node
/// as the other result does, so a chain of results is a chain of nodes, not a copy of the chain for each.
struct Node {
    key: DatabaseKeyIndex,
    accumulated: Option<Arc<AccumulatedMap>>,
    inputs: Box<[Arc<Node>]>,
}

impl std::fmt::Debug for Node {
    // The inputs by key: printing them whole would print the shared graph once for every path to a node.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node")
            .field("key", &self.key)
            .field("accumulated", &self.accumulated)
            .field(
                "inputs",
                &self.inputs.iter().map(|node| node.key).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Drop for Node {
    // Freeing a chain of shared nodes one level deeper for each node would overflow the stack for a long chain.
    fn drop(&mut self) {
        let mut pending = std::mem::take(&mut self.inputs).into_vec();
        while let Some(child) = pending.pop() {
            if let Ok(mut node) = Arc::try_unwrap(child) {
                pending.extend(std::mem::take(&mut node.inputs));
            }
        }
    }
}

impl Node {
    /// Whether two graphs are the same: keys and shape. A node that both share is the same without looking below it.
    fn same_graph(first: &Arc<Node>, second: &Arc<Node>) -> bool {
        let mut seen = FxHashSet::<(*const Node, *const Node)>::default();
        let mut pending = vec![(first, second)];
        while let Some((first, second)) = pending.pop() {
            if Arc::ptr_eq(first, second) || !seen.insert((Arc::as_ptr(first), Arc::as_ptr(second)))
            {
                continue;
            }
            if first.key != second.key || first.inputs.len() != second.inputs.len() {
                return false;
            }
            pending.extend(first.inputs.iter().zip(second.inputs.iter()));
        }
        true
    }

    /// The nodes of a graph once each by key, in the order they were reached from the root, with the numbers of their inputs. The
    /// first node of a key stands for it, as in the saved form of a graph.
    fn flatten(root: &Arc<Node>) -> (Vec<&Node>, Vec<Vec<usize>>) {
        let mut nodes = vec![&**root];
        let mut indices = FxHashMap::default();
        indices.insert(root.key, 0);
        let mut inputs = Vec::new();
        let mut at = 0;
        while let Some(&node) = nodes.get(at) {
            let mut numbers = FxIndexSet::default();
            for child in &node.inputs {
                let number = *indices.entry(child.key).or_insert_with(|| {
                    nodes.push(&**child);
                    nodes.len() - 1
                });
                numbers.insert(number);
            }
            inputs.push(numbers.into_iter().collect());
            at += 1;
        }
        (nodes, inputs)
    }
}

// Read equality identifies retained variants. Payloads need neither Clone nor Eq.
impl PartialEq for ContributionSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.reads == other.reads
            && self.native_keys == other.native_keys
            && Node::same_graph(&self.root, &other.root)
    }
}
impl Eq for ContributionSnapshot {}

/// What a pass learned about one query that results read: its node, and what a snapshot that contains it has to take from it.
struct Built {
    node: Arc<Node>,
    basis: Basis,
    /// The queries it reads that have nodes of their own, in the order of its inputs.
    children: Box<[DatabaseKeyIndex]>,
    /// Whether it and everything below it can be saved.
    persistable: bool,
    /// Whether it or anything below it made a tracked struct, which is what makes a snapshot worth having.
    has_outputs: bool,
}

enum Basis {
    /// Read from the query's own memo in this pass: what it reads that is not a query, the structs it made and its native identity.
    Live {
        leaves: Box<[DatabaseKeyIndex]>,
        owned: Box<[Id]>,
        native: Box<[DatabaseKeyIndex]>,
    },
    /// A snapshot it already held that still matches: its graph is taken whole, and what it reads with it.
    Imported(Arc<ContributionSnapshot>),
}

/// The nodes that the snapshots of one pass share. The memo of a query is read once for the pass, however many results read the query,
/// and the table is dropped with the pass: what a memo showed in one pass is not a fact about the next.
#[derive(Default)]
pub(crate) struct SnapshotTable {
    built: std::sync::Mutex<FxHashMap<DatabaseKeyIndex, Option<Built>>>,
    headers: std::sync::atomic::AtomicU64,
}

impl SnapshotTable {
    /// How many memos were read to build nodes: one for each query that results read, however many of them did.
    pub(crate) fn headers(&self) -> u64 {
        self.headers.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// A query whose reads have not all been given nodes yet.
struct Open {
    key: DatabaseKeyIndex,
    scan: Scan,
    next: usize,
}

/// What one memo says, before its queries have nodes.
struct Scan {
    children: Vec<DatabaseKeyIndex>,
    leaves: FxIndexSet<DatabaseKeyIndex>,
    native: FxIndexSet<DatabaseKeyIndex>,
    owned: Vec<Id>,
    accumulated: Option<Arc<AccumulatedMap>>,
    persistable: bool,
}

enum Scanned {
    Imported(Built),
    Live(Scan),
}

impl SnapshotTable {
    /// Reads the memo of `key` and takes a node for it, or says what it holds if it has one already.
    fn scan(
        &self,
        db: &dyn Database,
        pass: &crate::variants::KeepPass,
        key: DatabaseKeyIndex,
        header: &MemoHeader,
    ) -> Option<Scanned> {
        let zalsa = db.zalsa();
        if !header.is_verified_at(zalsa.current_revision())
            || header.was_cycle_participant()
            || header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            || !matches!(header.origin(), QueryOriginRef::Derived(_))
            || header.origin().outputs().next().is_some()
        {
            return None;
        }
        if let Some(snapshot) = header
            .revisions
            .contribution_snapshot()
            .filter(|snapshot| snapshot.matches_in(db, pass))
        {
            // A reused child owns historical descendants whose live memo
            // slots may now belong to another execution. Import its graph,
            // rather than consulting those slots or replaying its creators.
            if snapshot.root.key != key {
                return None;
            }
            return Some(Scanned::Imported(Built {
                node: Arc::clone(&snapshot.root),
                persistable: snapshot.persistable,
                has_outputs: true,
                basis: Basis::Imported(Arc::clone(snapshot)),
                children: Box::new([]),
            }));
        }
        self.headers
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(key.key_index()));
        let mut persistable = key_ingredient.is_persistable();
        let mut leaves = FxIndexSet::default();
        let mut native = FxIndexSet::default();
        if key_ingredient.answers_without_a_revision() {
            let identity =
                DatabaseKeyIndex::new(key_ingredient.ingredient_index(), key.key_index());
            if key_ingredient.is_persistable() {
                leaves.insert(identity);
            } else {
                native.insert(identity);
            }
        }
        let owned = header
            .revisions
            .tracked_struct_ids()
            .iter()
            .map(|(_, id)| *id)
            .collect();
        let mut children = FxIndexSet::default();
        // Explicit contributor order precedes unordered scalar sets.
        let mut pending: Vec<_> = header
            .revisions
            .accumulator_origin()
            .inputs()
            .map(QueryEdge::input)
            .collect();
        pending.extend(header.origin().edges().iter());
        pending.reverse();
        let mut sets = FxHashSet::default();
        while let Some(edge) = pending.pop() {
            if edge.is_watermark() {
                return None;
            }
            if let Some(set) = edge.restored_set() {
                if sets.insert(set.number()) {
                    pending.extend(crate::flatten::shared_set(set).edges().rev());
                }
                continue;
            }
            let child = edge.key();
            if zalsa
                .lookup_ingredient(child.ingredient_index())
                .as_function()
                .is_some()
            {
                children.insert(child);
            } else {
                leaves.insert(child);
            }
        }
        let accumulated = header.revisions.shared_accumulated();
        persistable &= accumulated.as_ref().is_none_or(|map| map.is_persistable());
        Some(Scanned::Live(Scan {
            children: children.into_iter().collect(),
            leaves,
            native,
            owned,
            accumulated,
            persistable,
        }))
    }

    /// Gives the query a node once the queries it reads have theirs.
    fn finish(built: &FxHashMap<DatabaseKeyIndex, Option<Built>>, open: Open) -> Option<Built> {
        let Open { key, scan, .. } = open;
        let mut inputs = Vec::with_capacity(scan.children.len());
        let mut persistable = scan.persistable;
        let mut has_outputs = !scan.owned.is_empty();
        for child in &scan.children {
            let Some(Some(child)) = built.get(child) else {
                return None;
            };
            inputs.push(Arc::clone(&child.node));
            persistable &= child.persistable;
            has_outputs |= child.has_outputs;
        }
        Some(Built {
            node: Arc::new(Node {
                key,
                accumulated: scan.accumulated,
                inputs: inputs.into(),
            }),
            basis: Basis::Live {
                leaves: scan.leaves.into_iter().collect(),
                owned: scan.owned.into(),
                native: scan.native.into_iter().collect(),
            },
            children: scan.children.into(),
            persistable,
            has_outputs,
        })
    }

    /// Makes sure `root` and everything it reads have nodes in the table, or that the table says they cannot. Walks with its own stack:
    /// a chain of results as long as a program has queries must not be as deep as the stack.
    fn resolve(
        &self,
        built: &mut FxHashMap<DatabaseKeyIndex, Option<Built>>,
        db: &dyn Database,
        pass: &crate::variants::KeepPass,
        root: DatabaseKeyIndex,
        header: &MemoHeader,
    ) -> Option<()> {
        if let Some(entry) = built.get(&root) {
            return entry.as_ref().map(|_| ());
        }
        let mut stack: Vec<Open> = Vec::new();
        let mut next = Some((root, header));
        loop {
            if let Some((key, header)) = next.take() {
                match self.scan(db, pass, key, header) {
                    Some(Scanned::Imported(imported)) => {
                        built.insert(key, Some(imported));
                    }
                    Some(Scanned::Live(scan)) => {
                        stack.push(Open { key, scan, next: 0 });
                    }
                    None => return Self::fail(built, &stack, key),
                }
            }
            let Some(open) = stack.last_mut() else {
                return Some(());
            };
            while let Some(&child) = open.scan.children.get(open.next) {
                match built.get(&child) {
                    Some(Some(_)) => open.next += 1,
                    Some(None) => return Self::fail(built, &stack, child),
                    None => {
                        // A query that is being given a node and is read again by what it reads: a cycle, which has no graph.
                        if stack.iter().any(|open| open.key == child) {
                            return Self::fail(built, &stack, child);
                        }
                        let Some(child_header) = AccumulatorGraph::current_header(db, child) else {
                            return Self::fail(built, &stack, child);
                        };
                        next = Some((child, child_header));
                        break;
                    }
                }
            }
            if next.is_some() {
                continue;
            }
            let Some(done) = stack.pop() else {
                return Some(());
            };
            let key = done.key;
            match Self::finish(built, done) {
                Some(node) => {
                    built.insert(key, Some(node));
                }
                None => return Self::fail(built, &stack, key),
            }
            if stack.is_empty() {
                return Some(());
            }
        }
    }

    /// Records that `key`, and every query that was waiting on it, has no node.
    fn fail(
        built: &mut FxHashMap<DatabaseKeyIndex, Option<Built>>,
        stack: &[Open],
        key: DatabaseKeyIndex,
    ) -> Option<()> {
        built.insert(key, None);
        for open in stack {
            built.insert(open.key, None);
        }
        None
    }

    fn capture(
        &self,
        db: &dyn Database,
        pass: &crate::variants::KeepPass,
        root: DatabaseKeyIndex,
        header: &MemoHeader,
    ) -> Option<Arc<ContributionSnapshot>> {
        let zalsa = db.zalsa();
        let mut built = self
            .built
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.resolve(&mut built, db, pass, root, header)?;
        let root_built = built.get(&root)?.as_ref()?;
        // Existing contributor links suffice for graphs with no created fields.
        if !root_built.has_outputs {
            return None;
        }
        // What the snapshot has to read is what everything in its graph reads, in the order that the graph is reached.
        let mut leaves = FxIndexSet::default();
        let mut owned = FxHashSet::<Id>::default();
        let mut native_keys = FxIndexSet::default();
        let mut queue = vec![root_built];
        let mut reached = FxHashSet::default();
        reached.insert(root);
        let mut at = 0;
        while let Some(&entry) = queue.get(at) {
            at += 1;
            match &entry.basis {
                Basis::Live {
                    leaves: own_leaves,
                    owned: own_owned,
                    native,
                } => {
                    leaves.extend(own_leaves.iter().copied());
                    owned.extend(own_owned.iter().copied());
                    native_keys.extend(native.iter().copied());
                    for &child in &entry.children {
                        if reached.insert(child) {
                            queue.push(built.get(&child)?.as_ref()?);
                        }
                    }
                }
                Basis::Imported(snapshot) => {
                    native_keys.extend(snapshot.native_keys.iter().copied());
                    leaves.extend(snapshot.reads.iter().map(|&(key, _)| key));
                }
            }
        }
        let mut reads = Vec::new();
        for key in leaves {
            if zalsa.is_field_of_tracked_struct(key) && owned.contains(&key.key_index()) {
                continue;
            }
            let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
            if ingredient.answers_without_a_revision() && !ingredient.is_persistable() {
                native_keys.insert(key);
            } else {
                reads.push((key, pass.fingerprint(db, key)?));
            }
        }
        let persistable = root_built.persistable && native_keys.is_empty();
        Some(Arc::new(ContributionSnapshot {
            root: Arc::clone(&root_built.node),
            reads: reads.into(),
            native_keys: native_keys.into_iter().collect(),
            persistable,
        }))
    }
}

impl ContributionSnapshot {
    pub(crate) fn capture(
        db: &dyn Database,
        root: DatabaseKeyIndex,
        header: &MemoHeader,
        pass: &crate::variants::KeepPass,
    ) -> Option<Arc<Self>> {
        if let Some(snapshot) = header
            .revisions
            .contribution_snapshot()
            .filter(|snapshot| snapshot.matches_in(db, pass))
        {
            return Some(snapshot.clone());
        }
        pass.snapshots().capture(db, pass, root, header)
    }

    pub(crate) fn reads(&self) -> impl Iterator<Item = (DatabaseKeyIndex, u64)> + '_ {
        self.reads.iter().copied()
    }

    pub(crate) fn validate_root(
        &self,
        expected: DatabaseKeyIndex,
    ) -> Result<(), crate::DependencyRestoreError> {
        if self.root.key == expected {
            Ok(())
        } else {
            Err(crate::DependencyRestoreError::InvalidContributionGraph {
                reason: "root does not match its memo key",
            })
        }
    }

    pub(crate) fn native_keys(&self) -> &[DatabaseKeyIndex] {
        &self.native_keys
    }

    pub(crate) fn is_persistable(&self) -> bool {
        self.persistable
    }

    pub(crate) fn matches(&self, db: &dyn Database) -> bool {
        self.matches_in(db, &crate::variants::KeepPass::begin())
    }

    /// As [`Self::matches`], taking the numbers of what it read from the pass that has them.
    pub(crate) fn matches_in(&self, db: &dyn Database, pass: &crate::variants::KeepPass) -> bool {
        self.native_keys
            .iter()
            .all(|&key| AccumulatorGraph::validate_key(db, key))
            && self
                .reads
                .iter()
                .all(|&(key, held)| pass.fingerprint(db, key) == Some(held))
    }

    #[track_caller]
    pub(crate) fn extend<'a, A: crate::Accumulator>(
        &'a self,
        accumulator: crate::IngredientIndex,
        visited: &mut FxHashSet<DatabaseKeyIndex>,
        output: &mut Vec<&'a A>,
    ) -> Result<(), crate::AccumulatorReadError> {
        let mut pending = vec![&self.root];
        while let Some(node) = pending.pop() {
            if !visited.insert(node.key) {
                continue;
            }
            if let Some(map) = &node.accumulated {
                map.extend_with_accumulated(accumulator, output)?;
            }
            pending.extend(node.inputs.iter().rev());
        }
        Ok(())
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn allocation_size(&self) -> usize {
        // The nodes that this snapshot keeps alive, though other snapshots share them.
        let (nodes, _) = Node::flatten(&self.root);
        std::mem::size_of_val(self.reads.as_ref())
            + nodes
                .iter()
                .map(|node| {
                    std::mem::size_of::<Node>() + std::mem::size_of_val(node.inputs.as_ref())
                })
                .sum::<usize>()
    }
}

#[derive(serde::Deserialize)]
struct SavedNode {
    key: DatabaseKeyIndex,
    accumulated: Option<Arc<AccumulatedMap>>,
    inputs: Box<[usize]>,
}

impl<'de> serde::Deserialize<'de> for ContributionSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Saved {
            nodes: Box<[SavedNode]>,
            reads: Box<[(DatabaseKeyIndex, u64)]>,
            native_keys: Box<[DatabaseKeyIndex]>,
            persistable: bool,
        }
        let invalid = |reason| {
            crate::restore::dependency_error(
                crate::DependencyRestoreError::InvalidContributionGraph { reason },
            )
        };
        let saved = Saved::deserialize(deserializer)?;
        let mut keys = FxHashSet::default();
        if saved.nodes.is_empty()
            || !saved.native_keys.is_empty()
            || !saved.persistable
            || saved.nodes.iter().any(|node| {
                !keys.insert(node.key)
                    || node.inputs.iter().any(|&index| index >= saved.nodes.len())
            })
        {
            return Err(invalid(
                "empty graph, duplicate keys, invalid reference, or native data",
            ));
        }
        let mut reachable = FxHashSet::default();
        let mut work = vec![0];
        while let Some(index) = work.pop() {
            if reachable.insert(index) {
                work.extend(saved.nodes[index].inputs.iter().copied());
            }
        }
        if reachable.len() != saved.nodes.len()
            || saved.nodes.iter().any(|node| {
                let mut children = FxHashSet::default();
                node.inputs.iter().any(|child| !children.insert(child))
            })
        {
            return Err(invalid("unreachable node or duplicate input"));
        }
        // Reject cycles before constructing the traversable graph. The order that
        // nodes are found in is the order to build them in: inputs first.
        let mut remaining: Vec<_> = saved.nodes.iter().map(|node| node.inputs.len()).collect();
        let mut parents = vec![Vec::new(); saved.nodes.len()];
        for (parent, node) in saved.nodes.iter().enumerate() {
            for &child in &node.inputs {
                parents[child].push(parent);
            }
        }
        let mut pending: Vec<_> = remaining
            .iter()
            .enumerate()
            .filter_map(|(i, &n)| (n == 0).then_some(i))
            .collect();
        let mut order = Vec::with_capacity(saved.nodes.len());
        while let Some(child) = pending.pop() {
            order.push(child);
            for &parent in &parents[child] {
                remaining[parent] -= 1;
                if remaining[parent] == 0 {
                    pending.push(parent);
                }
            }
        }
        if order.len() != saved.nodes.len() {
            return Err(invalid("cycle"));
        }
        let mut built: Vec<Option<Arc<Node>>> = vec![None; saved.nodes.len()];
        for index in order {
            let node = &saved.nodes[index];
            let inputs = node
                .inputs
                .iter()
                .map(|&input| built.get(input).cloned().flatten())
                .collect::<Option<Box<[_]>>>()
                .ok_or_else(|| invalid("input built after its user"))?;
            built[index] = Some(Arc::new(Node {
                key: node.key,
                accumulated: node.accumulated.clone(),
                inputs,
            }));
        }
        let root = built
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| invalid("no root"))?;
        Ok(Self {
            root,
            reads: saved.reads,
            native_keys: saved.native_keys,
            persistable: true,
        })
    }
}

/// Keep the save context through nested payload encoding, so foreign codec
/// errors reach the public typed save boundary with their original sources.
pub(crate) struct SnapshotForSave<'a> {
    snapshot: Arc<ContributionSnapshot>,
    errors: Option<&'a crate::save::SaveContext>,
}

impl<'a> SnapshotForSave<'a> {
    pub(crate) fn new(
        snapshot: Arc<ContributionSnapshot>,
        errors: Option<&'a crate::save::SaveContext>,
    ) -> Self {
        Self { snapshot, errors }
    }
}

impl serde::Serialize for SnapshotForSave<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct SavedNode<'a> {
            key: DatabaseKeyIndex,
            accumulated: Option<
                crate::accumulator::accumulated_map::persistence::SerializeAccumulatedMap<'a>,
            >,
            inputs: &'a [usize],
        }
        #[derive(serde::Serialize)]
        struct Saved<'a> {
            nodes: Vec<SavedNode<'a>>,
            reads: &'a [(DatabaseKeyIndex, u64)],
            native_keys: &'a [DatabaseKeyIndex],
            persistable: bool,
        }
        let snapshot = &self.snapshot;
        let (nodes, inputs) = Node::flatten(&snapshot.root);
        Saved {
            nodes: nodes
                .iter()
                .zip(&inputs)
                .map(|(node, inputs)| SavedNode {
                    key: node.key,
                    accumulated: node
                        .accumulated
                        .as_ref()
                        .map(|map| map.for_save(self.errors)),
                    inputs,
                })
                .collect(),
            reads: &snapshot.reads,
            native_keys: &snapshot.native_keys,
            persistable: snapshot.persistable,
        }
        .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn restored_graphs_validate_structure_before_construction() {
        let key = |n| DatabaseKeyIndex::new(crate::IngredientIndex::new(0), Id::from_bits(n));
        let node = |n, inputs| json!({"key": key(n), "accumulated": null, "inputs": inputs});
        let graph =
            |nodes| json!({"nodes": nodes, "reads": [], "native_keys": [], "persistable": true});
        // A shared descendant is valid and contributes once, despite two paths.
        let valid = graph(vec![node(1, vec![1, 2]), node(2, vec![2]), node(3, vec![])]);
        let restored = serde_json::from_value::<ContributionSnapshot>(valid.clone()).unwrap();
        assert!(restored.validate_root(key(1)).is_ok());
        assert!(matches!(
            restored.validate_root(key(2)),
            Err(crate::DependencyRestoreError::InvalidContributionGraph { .. })
        ));
        let malformed = [
            graph(vec![]),
            graph(vec![node(1, vec![1])]), // Out of range.
            graph(vec![node(1, vec![0])]), // Self cycle.
            graph(vec![node(1, vec![1]), node(2, vec![0])]),
            graph(vec![node(1, vec![1]), node(1, vec![])]), // Duplicate keys.
            graph(vec![node(1, vec![1, 1]), node(2, vec![])]),
            graph(vec![node(1, vec![]), node(2, vec![])]), // Unreachable.
            {
                let mut native = valid.clone();
                native["native_keys"] = json!([key(4)]);
                native
            },
            {
                let mut native = valid;
                native["persistable"] = json!(false);
                native
            },
        ];
        for saved in malformed {
            let line = line!() + 1;
            let context = crate::restore::RestoreContext::enter();
            let result = serde_json::from_value::<ContributionSnapshot>(saved);
            let error = context.finish(result).unwrap_err();
            assert!(matches!(
                error.kind(),
                crate::RestoreErrorKind::Dependency(
                    crate::DependencyRestoreError::InvalidContributionGraph { .. }
                )
            ));
            assert!(
                std::error::Error::source(&error)
                    .unwrap()
                    .is::<crate::DependencyRestoreError>()
            );
            assert_eq!(error.location().file(), file!());
            assert_eq!(error.location().line(), line);
        }
    }
}
