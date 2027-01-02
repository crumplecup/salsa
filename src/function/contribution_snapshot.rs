//! Immutable historical contributions, independent of a creator's live outputs.
//!
//! The graph owns shared payloads, never live memo pointers. Validation compares
//! the external reads of the entire computation. Fields made inside that graph
//! are consequences of those reads, rather than requirements on today's fields.
//!
//! A query's node says what that query read and made, and is shared by every snapshot whose graph contains the query. What a snapshot
//! reads is what the nodes of its graph read, less the fields of structs that the graph made: that is worked out from the nodes when a
//! snapshot is checked, and not copied into each snapshot as it is made.

use std::sync::Arc;

use crate::accumulator::accumulated_map::AccumulatedMap;
use crate::function::accumulator_graph::AccumulatorGraph;
use crate::function::memo::MemoHeader;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryOriginRef};
use crate::{Database, DatabaseKeyIndex, Id};

/// A value that was read, and the number it had then. No number means that it had none, which matters unless the graph made it.
type Read = (DatabaseKeyIndex, Option<u64>);

pub(crate) struct ContributionSnapshot<Db: crate::storage_layout::HasJars> {
    root: Arc<Node<Db>>,
}

impl<Db: Database> std::fmt::Debug for ContributionSnapshot<Db> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContributionSnapshot")
            .field("root", &self.root)
            .finish()
    }
}

/// What is true of a node and of everything below it.
#[derive(Debug, Clone, Copy)]
struct Below {
    /// Whether all of it can be saved: no native identity, and payloads that have codecs.
    persistable: bool,
    /// Whether any of it made a tracked struct, which is what makes a snapshot worth having.
    has_outputs: bool,
    /// Whether any of it read a value that has no number.
    unnumbered: bool,
}

/// One query's contribution, shared by every snapshot whose graph contains the query: a result that reads another holds the same node
/// as the other result does, so a chain of results is a chain of nodes, not a copy of the chain for each.
struct Node<Db: crate::storage_layout::HasJars> {
    key: DatabaseKeyIndex,
    accumulated: Option<Arc<AccumulatedMap<Db>>>,
    inputs: Box<[Arc<Node<Db>>]>,
    /// What the query read that is not a query, with the number of each when it was read.
    leaves: Box<[Read]>,
    /// The tracked structs the query made.
    owned: Box<[Id]>,
    /// The live identities it read that have no codec: they are checked by generation, and cannot be saved.
    native: Box<[DatabaseKeyIndex]>,
    below: Below,
}

impl<Db: Database> Node<Db> {
    fn new(
        key: DatabaseKeyIndex,
        accumulated: Option<Arc<AccumulatedMap<Db>>>,
        inputs: Box<[Arc<Node<Db>>]>,
        leaves: Box<[Read]>,
        owned: Box<[Id]>,
        native: Box<[DatabaseKeyIndex]>,
        persistable: bool,
    ) -> Self {
        let mut below = Below {
            persistable: persistable && native.is_empty(),
            has_outputs: !owned.is_empty(),
            unnumbered: leaves.iter().any(|&(_, number)| number.is_none()),
        };
        for input in &inputs {
            below.persistable &= input.below.persistable;
            below.has_outputs |= input.below.has_outputs;
            below.unnumbered |= input.below.unnumbered;
        }
        Self {
            key,
            accumulated,
            inputs,
            leaves,
            owned,
            native,
            below,
        }
    }
}

impl<Db: Database> std::fmt::Debug for Node<Db> {
    // The inputs by key: printing them whole would print the shared graph once for every path to a node.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Node<Db>")
            .field("key", &self.key)
            .field("accumulated", &self.accumulated)
            .field(
                "inputs",
                &self.inputs.iter().map(|node| node.key).collect::<Vec<_>>(),
            )
            .field("leaves", &self.leaves)
            .field("owned", &self.owned)
            .field("native", &self.native)
            .finish()
    }
}

impl<Db: crate::storage_layout::HasJars> Drop for Node<Db> {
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

impl<Db: Database> Node<Db> {
    /// Whether two graphs are the same: keys, shape and what was read, but not which structs were made, since a result made again
    /// makes others. A node that both share is the same without looking below it.
    fn same_graph(first: &Arc<Node<Db>>, second: &Arc<Node<Db>>) -> bool {
        let mut seen = FxHashSet::<(*const Node<Db>, *const Node<Db>)>::default();
        let mut pending = vec![(first, second)];
        while let Some((first, second)) = pending.pop() {
            if Arc::ptr_eq(first, second) || !seen.insert((Arc::as_ptr(first), Arc::as_ptr(second)))
            {
                continue;
            }
            if first.key != second.key
                || first.inputs.len() != second.inputs.len()
                || first.leaves != second.leaves
                || first.native != second.native
            {
                return false;
            }
            pending.extend(first.inputs.iter().zip(second.inputs.iter()));
        }
        true
    }

    /// The nodes of a graph once each by key, in the order they are reached from the root. The first node of a key stands for it.
    fn walk(root: &Arc<Node<Db>>) -> Vec<&Node<Db>> {
        let mut nodes = vec![&**root];
        let mut reached = FxHashSet::default();
        reached.insert(root.key);
        let mut at = 0;
        while let Some(&node) = nodes.get(at) {
            at += 1;
            for child in &node.inputs {
                if reached.insert(child.key) {
                    nodes.push(&**child);
                }
            }
        }
        nodes
    }

    /// As [`Self::walk`], with the numbers of the inputs of each node, for the saved form.
    fn flatten(root: &Arc<Node<Db>>) -> (Vec<&Node<Db>>, Vec<Vec<usize>>) {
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
impl<Db: Database> PartialEq for ContributionSnapshot<Db> {
    fn eq(&self, other: &Self) -> bool {
        Node::<Db>::same_graph(&self.root, &other.root)
    }
}
impl<Db: Database> Eq for ContributionSnapshot<Db> {}

/// The nodes that the snapshots of one pass share. The memo of a query is read once for the pass, however many results read the query,
/// and the table is dropped with the pass: what a memo showed in one pass is not a fact about the next.
pub(crate) struct SnapshotTable<Db: crate::Database> {
    nodes: std::sync::Mutex<FxHashMap<DatabaseKeyIndex, Option<Arc<Node<Db>>>>>,
    headers: std::sync::atomic::AtomicU64,
}

impl<Db: Database> Default for SnapshotTable<Db> {
    fn default() -> Self {
        Self {
            nodes: Default::default(),
            headers: Default::default(),
        }
    }
}

impl<Db: Database> SnapshotTable<Db> {
    /// How many memos were read to build nodes: one for each query that results read, however many of them did.
    pub(crate) fn headers(&self) -> u64 {
        self.headers.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// A query whose reads have not all been given nodes yet.
struct Open<Db: crate::Database> {
    key: DatabaseKeyIndex,
    scan: Scan<Db>,
    next: usize,
}

/// What one memo says, before the queries it reads have nodes.
struct Scan<Db: crate::Database> {
    children: Vec<DatabaseKeyIndex>,
    leaves: Vec<Read>,
    native: Vec<DatabaseKeyIndex>,
    owned: Vec<Id>,
    accumulated: Option<Arc<AccumulatedMap<Db>>>,
    persistable: bool,
}

enum Scanned<Db: crate::Database> {
    Imported(Arc<Node<Db>>),
    Live(Scan<Db>),
}

type Nodes<Db> = FxHashMap<DatabaseKeyIndex, Option<Arc<Node<Db>>>>;

impl<Db: Database> SnapshotTable<Db> {
    /// Reads the memo of `key`, or takes the graph of a snapshot it already holds that still matches.
    fn scan(
        &self,
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        pass: &crate::variants::KeepPass<Db>,
        key: DatabaseKeyIndex,
        header: &MemoHeader<Db>,
    ) -> Option<Scanned<Db>> {
        let zalsa = db.zalsa();
        if !header.is_verified_at(zalsa.current_revision())
            || header.was_cycle_participant(zalsa.reading())
            || header
                .revisions
                .out_of_date(std::sync::atomic::Ordering::Acquire)
            || !matches!(header.origin(zalsa.reading()), QueryOriginRef::Derived(_))
            || header.origin(zalsa.reading()).outputs().next().is_some()
        {
            return None;
        }
        if let Some(snapshot) = header
            .revisions
            .contribution_snapshot(zalsa.reading())
            .filter(|snapshot| snapshot.matches_in(db, zalsa_local.reborrow(), pass))
        {
            // A reused child owns historical descendants whose live memo
            // slots may now belong to another execution. Import its graph,
            // rather than consulting those slots or replaying its creators.
            if snapshot.root.key != key {
                return None;
            }
            return Some(Scanned::<Db>::Imported(Arc::clone(&snapshot.root)));
        }
        self.headers
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let key_ingredient = zalsa.owner_of_key(key);
        let mut read = FxIndexSet::default();
        if key_ingredient.answers_without_a_revision() {
            read.insert(DatabaseKeyIndex::new(
                key_ingredient.ingredient_index(),
                key.key_index(),
            ));
        }
        let owned: Vec<Id> = header
            .revisions
            .tracked_struct_ids(zalsa.reading())
            .iter()
            .map(|(_, id)| *id)
            .collect();
        let mut children = FxIndexSet::default();
        // Explicit contributor order precedes unordered scalar sets.
        let mut pending: Vec<_> = header
            .revisions
            .accumulator_origin(zalsa.reading())
            .inputs()
            .map(QueryEdge::input)
            .collect();
        pending.extend(header.origin(zalsa.reading()).edges().iter());
        pending.reverse();
        let mut sets = FxHashSet::default();
        while let Some(edge) = pending.pop() {
            let edge = match edge.dependency() {
                crate::flatten::Dependency::Watermark => return None,
                crate::flatten::Dependency::Set(set) => {
                    if sets.insert(set.number()) {
                        pending.extend(zalsa.restored_set(set)?.edges().rev());
                    }
                    continue;
                }
                crate::flatten::Dependency::Read(edge) => edge,
            };
            let child = edge.key();
            if zalsa.class_of(child.ingredient_index()) == crate::leaf::Class::Query {
                children.insert(child);
            } else {
                read.insert(child);
            }
        }
        let mut leaves = Vec::new();
        let mut native = Vec::new();
        for key in read {
            // A field of a struct that this query made is a consequence of its reads, in any graph that has the query.
            if zalsa.class_of(key.ingredient_index()).is_tracked()
                && owned.contains(&key.key_index())
            {
                continue;
            }
            let ingredient = zalsa.ingredient_at(key.ingredient_index());
            if ingredient.answers_without_a_revision() && !ingredient.is_persistable() {
                native.push(key);
            } else {
                leaves.push((key, pass.fingerprint(db, zalsa_local.reborrow(), key)));
            }
        }
        let accumulated = header.revisions.shared_accumulated(zalsa.reading());
        let persistable = key_ingredient.is_persistable()
            && accumulated.as_ref().is_none_or(|map| map.is_persistable());
        Some(Scanned::<Db>::Live(Scan::<Db> {
            children: children.into_iter().collect(),
            leaves,
            native,
            owned,
            accumulated,
            persistable,
        }))
    }

    /// Gives the query a node once the queries it reads have theirs.
    fn finish(nodes: &Nodes<Db>, open: Open<Db>) -> Option<Arc<Node<Db>>> {
        let Open::<Db> { key, scan, .. } = open;
        let mut inputs = Vec::with_capacity(scan.children.len());
        for child in &scan.children {
            let Some(Some(child)) = nodes.get(child) else {
                return None;
            };
            inputs.push(Arc::clone(child));
        }
        Some(Arc::new(Node::new(
            key,
            scan.accumulated,
            inputs.into(),
            scan.leaves.into(),
            scan.owned.into(),
            scan.native.into(),
            scan.persistable,
        )))
    }

    /// Makes sure `root` and everything it reads have nodes in the table, or that the table says they cannot. Walks with its own stack:
    /// a chain of results as long as a program has queries must not be as deep as the stack.
    fn resolve(
        &self,
        nodes: &mut Nodes<Db>,
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        pass: &crate::variants::KeepPass<Db>,
        root: DatabaseKeyIndex,
        header: &MemoHeader<Db>,
    ) -> Option<()> {
        if let Some(entry) = nodes.get(&root) {
            return entry.as_ref().map(|_| ());
        }
        let mut stack: Vec<Open<Db>> = Vec::new();
        let mut next = Some((root, header));
        loop {
            if let Some((key, header)) = next.take() {
                match self.scan(db, zalsa_local.reborrow(), pass, key, header) {
                    Some(Scanned::<Db>::Imported(node)) => {
                        nodes.insert(key, Some(node));
                    }
                    Some(Scanned::<Db>::Live(scan)) => {
                        stack.push(Open::<Db> { key, scan, next: 0 });
                    }
                    None => return Self::fail(nodes, &stack, key),
                }
            }
            let Some(open) = stack.last_mut() else {
                return Some(());
            };
            while let Some(&child) = open.scan.children.get(open.next) {
                match nodes.get(&child) {
                    Some(Some(_)) => open.next += 1,
                    Some(None) => return Self::fail(nodes, &stack, child),
                    None => {
                        // A query that is being given a node and is read again by what it reads: a cycle, which has no graph.
                        if stack.iter().any(|open| open.key == child) {
                            return Self::fail(nodes, &stack, child);
                        }
                        let Some(child_header) =
                            AccumulatorGraph::current_header(db, zalsa_local.reborrow(), child)
                        else {
                            return Self::fail(nodes, &stack, child);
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
            match Self::finish(nodes, done) {
                Some(node) => {
                    nodes.insert(key, Some(node));
                }
                None => return Self::fail(nodes, &stack, key),
            }
            if stack.is_empty() {
                return Some(());
            }
        }
    }

    /// Records that `key`, and every query that was waiting on it, has no node.
    fn fail(nodes: &mut Nodes<Db>, stack: &[Open<Db>], key: DatabaseKeyIndex) -> Option<()> {
        nodes.insert(key, None);
        for open in stack {
            nodes.insert(open.key, None);
        }
        None
    }

    fn capture(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        pass: &crate::variants::KeepPass<Db>,
        root: DatabaseKeyIndex,
        header: &MemoHeader<Db>,
    ) -> Option<Arc<ContributionSnapshot<Db>>> {
        let mut nodes = self
            .nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.resolve(&mut nodes, db, zalsa_local, pass, root, header)?;
        let root = Arc::clone(nodes.get(&root)?.as_ref()?);
        drop(nodes);
        // Existing contributor links suffice for graphs with no created fields.
        if !root.below.has_outputs {
            return None;
        }
        let snapshot = ContributionSnapshot::<Db> { root };
        // A value that had no number is a requirement of the snapshot unless the graph made it, which only the whole graph can say.
        if snapshot.root.below.unnumbered
            && snapshot
                .reads(db.zalsa())
                .iter()
                .any(|&(_, number)| number.is_none())
        {
            return None;
        }
        Some(Arc::new(snapshot))
    }
}

impl<Db: Database> ContributionSnapshot<Db> {
    pub(crate) fn capture(
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        root: DatabaseKeyIndex,
        header: &MemoHeader<Db>,
        pass: &crate::variants::KeepPass<Db>,
        reading: crate::reading::Reading<'_, Db>,
    ) -> Option<Arc<Self>> {
        if let Some(snapshot) = header
            .revisions
            .contribution_snapshot(reading)
            .filter(|snapshot| snapshot.matches_in(db, zalsa_local.reborrow(), pass))
        {
            return Some(snapshot.clone());
        }
        pass.snapshots()
            .capture(db, zalsa_local, pass, root, header)
    }

    /// What the graph reads: the values its nodes read, less the fields of structs that its nodes made, each once.
    pub(crate) fn reads(&self, zalsa: &Zalsa<Db>) -> Vec<Read> {
        let nodes = Node::<Db>::walk(&self.root);
        let owned: FxHashSet<Id> = nodes
            .iter()
            .flat_map(|node| node.owned.iter().copied())
            .collect();
        let mut seen = FxHashSet::default();
        nodes
            .iter()
            .flat_map(|node| node.leaves.iter().copied())
            .filter(|&(key, _)| {
                !(zalsa.class_of(key.ingredient_index()).is_tracked()
                    && owned.contains(&key.key_index()))
                    && seen.insert(key)
            })
            .collect()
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

    /// Generation guards for live argument identities without codecs.
    pub(crate) fn native_keys(&self) -> Vec<DatabaseKeyIndex> {
        let mut seen = FxHashSet::default();
        Node::<Db>::walk(&self.root)
            .iter()
            .flat_map(|node| node.native.iter().copied())
            .filter(|&key| seen.insert(key))
            .collect()
    }

    pub(crate) fn is_persistable(&self) -> bool {
        self.root.below.persistable
    }

    pub(crate) fn matches<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
    ) -> bool {
        self.matches_in(db, zalsa_local, &crate::variants::KeepPass::begin())
    }

    /// As [`Self::matches`], taking the numbers of what it read from the pass that has them.
    pub(crate) fn matches_in<W: crate::zalsa_local::Walks, T: crate::zalsa_local::Top<Db>>(
        &self,
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Walking<'_, '_, Db, W, T>,
        pass: &crate::variants::KeepPass<Db>,
    ) -> bool {
        self.native_keys()
            .iter()
            .all(|&key| AccumulatorGraph::validate_key(db, key))
            && self.reads(db.zalsa()).iter().all(|&(key, held)| {
                held.is_some() && pass.fingerprint(db, zalsa_local.reborrow(), key) == held
            })
    }

    #[track_caller]
    pub(crate) fn extend<'a, A: crate::Accumulator>(
        &'a self,
        visited: &mut FxHashSet<DatabaseKeyIndex>,
        output: &mut Vec<&'a A>,
    ) -> Result<(), crate::AccumulatorReadError>
    where
        Db: crate::zalsa::StoresJar<crate::accumulator::JarImpl<A>>,
    {
        let mut pending = vec![&self.root];
        while let Some(node) = pending.pop() {
            if !visited.insert(node.key) {
                continue;
            }
            if let Some(map) = &node.accumulated {
                map.extend_with_accumulated(output)?;
            }
            pending.extend(node.inputs.iter().rev());
        }
        Ok(())
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn allocation_size(&self) -> usize {
        // The nodes that this snapshot keeps alive, though other snapshots share them.
        Node::<Db>::walk(&self.root)
            .iter()
            .map(|node| {
                std::mem::size_of::<Node<Db>>()
                    + std::mem::size_of_val(node.inputs.as_ref())
                    + std::mem::size_of_val(node.leaves.as_ref())
                    + std::mem::size_of_val(node.owned.as_ref())
                    + std::mem::size_of_val(node.native.as_ref())
            })
            .sum()
    }
}

#[derive(serde::Deserialize)]
#[serde(bound = "")]
struct SavedNode<Db: crate::Database> {
    key: DatabaseKeyIndex,
    accumulated: Option<Arc<AccumulatedMap<Db>>>,
    inputs: Box<[usize]>,
    leaves: Box<[Read]>,
    owned: Box<[Id]>,
}

/// A contribution graph as a state says it, before it is known to be one: [`SavedSnapshot::restore`] makes it the snapshot that it says, or
/// refuses it, so a snapshot is never made of a graph that has a cycle, a node that nothing reaches, or a reference that is no node.
#[derive(serde::Deserialize)]
#[serde(bound = "")]
pub(crate) struct SavedSnapshot<Db: crate::Database> {
    nodes: Box<[SavedNode<Db>]>,
}

impl<Db: Database> SavedSnapshot<Db> {
    /// The snapshot the graph says, or the way that it is none.
    pub(crate) fn restore(self) -> Result<ContributionSnapshot<Db>, crate::DependencyRestoreError> {
        let invalid = |reason| crate::DependencyRestoreError::InvalidContributionGraph { reason };
        let saved = self;
        let mut keys = FxHashSet::default();
        if saved.nodes.is_empty()
            || saved.nodes.iter().any(|node| {
                !keys.insert(node.key)
                    || node.inputs.iter().any(|&index| index >= saved.nodes.len())
            })
        {
            return Err(invalid("empty graph, duplicate keys, or invalid reference"));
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
        let mut built: Vec<Option<Arc<Node<Db>>>> = vec![None; saved.nodes.len()];
        for index in order {
            let node = &saved.nodes[index];
            let inputs = node
                .inputs
                .iter()
                .map(|&input| built.get(input).cloned().flatten())
                .collect::<Option<Box<[_]>>>()
                .ok_or_else(|| invalid("input built after its user"))?;
            built[index] = Some(Arc::new(Node::new(
                node.key,
                node.accumulated.clone(),
                inputs,
                node.leaves.clone(),
                node.owned.clone(),
                Box::new([]),
                true,
            )));
        }
        let root = built
            .into_iter()
            .next()
            .flatten()
            .ok_or_else(|| invalid("no root"))?;
        Ok(ContributionSnapshot { root })
    }
}

/// Keep the save context through nested payload encoding, so foreign codec
/// errors reach the public typed save boundary with their original sources.
pub(crate) struct SnapshotForSave<'a, Db: crate::Database> {
    snapshot: Arc<ContributionSnapshot<Db>>,
    errors: Option<&'a crate::save::SaveContext>,
}

impl<'a, Db: Database> SnapshotForSave<'a, Db> {
    pub(crate) fn new(
        snapshot: Arc<ContributionSnapshot<Db>>,
        errors: Option<&'a crate::save::SaveContext>,
    ) -> Self {
        Self { snapshot, errors }
    }
}

#[derive(serde::Serialize)]
#[serde(bound = "")]
struct SavingNode<'a, Db: crate::Database> {
    key: DatabaseKeyIndex,
    accumulated:
        Option<crate::accumulator::accumulated_map::persistence::SerializeAccumulatedMap<'a, Db>>,
    inputs: &'a [usize],
    leaves: &'a [Read],
    owned: &'a [Id],
}

#[derive(serde::Serialize)]
#[serde(bound = "")]
struct Saving<'a, Db: crate::Database> {
    nodes: Vec<SavingNode<'a, Db>>,
}

impl<Db: Database> serde::Serialize for SnapshotForSave<'_, Db> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (nodes, inputs) = Node::<Db>::flatten(&self.snapshot.root);
        Saving {
            nodes: nodes
                .iter()
                .zip(&inputs)
                .map(|(node, inputs)| SavingNode {
                    key: node.key,
                    accumulated: node
                        .accumulated
                        .as_ref()
                        .map(|map| map.for_save(self.errors)),
                    inputs,
                    leaves: &node.leaves,
                    owned: &node.owned,
                })
                .collect(),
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
        let node = |n, inputs| json!({"key": key(n), "accumulated": null, "inputs": inputs, "leaves": [], "owned": []});
        let graph = |nodes| json!({ "nodes": nodes });
        // A shared descendant is valid and contributes once, despite two paths.
        let valid = graph(vec![node(1, vec![1, 2]), node(2, vec![2]), node(3, vec![])]);
        let restored = serde_json::from_value::<
            SavedSnapshot<crate::DatabaseImpl<crate::storage_layout::Empty>>,
        >(valid)
        .unwrap()
        .restore()
        .unwrap();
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
        ];
        for saved in malformed {
            let line = line!() + 1;
            let context = crate::restore::RestoreContext::enter();
            let result = serde_json::from_value::<
                SavedSnapshot<crate::DatabaseImpl<crate::storage_layout::Empty>>,
            >(saved)
            .map(|saved| saved.restore().map_err(crate::restore::Refusal::from));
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
