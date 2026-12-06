//! Immutable historical contributions, independent of a creator's live outputs.
//!
//! The graph owns shared payloads, never live memo pointers. Validation compares
//! the external reads of the entire computation. Fields made inside that graph
//! are consequences of those reads, rather than requirements on today's fields.

use std::sync::Arc;

use crate::accumulator::accumulated_map::AccumulatedMap;
use crate::database::RawDatabase;
use crate::function::accumulator_graph::AccumulatorGraph;
use crate::function::memo::MemoHeader;
use crate::hash::{FxHashMap, FxHashSet, FxIndexSet};
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryOriginRef};
use crate::{DatabaseKeyIndex, Id};

#[derive(Debug)]
pub(crate) struct ContributionSnapshot {
    nodes: Box<[Node]>,
    reads: Box<[(DatabaseKeyIndex, u64)]>,
    // Generation guards for live argument identities without codecs.
    native_keys: Box<[DatabaseKeyIndex]>,
    persistable: bool,
}

#[derive(Debug, serde::Deserialize)]
struct Node {
    key: DatabaseKeyIndex,
    accumulated: Option<Arc<AccumulatedMap>>,
    inputs: Box<[usize]>,
}

// Read equality identifies retained variants. Payloads need neither Clone nor Eq.
impl PartialEq for ContributionSnapshot {
    fn eq(&self, other: &Self) -> bool {
        self.reads == other.reads
            && self.native_keys == other.native_keys
            && self
                .nodes
                .iter()
                .map(|n| (n.key, &n.inputs))
                .eq(other.nodes.iter().map(|n| (n.key, &n.inputs)))
    }
}
impl Eq for ContributionSnapshot {}

impl ContributionSnapshot {
    pub(crate) fn capture(
        zalsa: &Zalsa,
        db: RawDatabase<'_>,
        root: DatabaseKeyIndex,
        header: &MemoHeader,
    ) -> Option<Arc<Self>> {
        if let Some(snapshot) = header
            .revisions
            .contribution_snapshot()
            .filter(|snapshot| snapshot.matches(zalsa, db))
        {
            return Some(snapshot.clone());
        }
        #[derive(Clone, Copy)]
        enum Source<'a> {
            Header(DatabaseKeyIndex, &'a MemoHeader),
            Snapshot(&'a ContributionSnapshot, usize),
        }
        let mut sources = vec![Source::Header(root, header)];
        let mut indices = FxHashMap::default();
        indices.insert(root, 0);
        let mut nodes = Vec::new();
        let mut leaves = FxIndexSet::default();
        let mut owned = FxHashSet::<Id>::default();
        let mut native_keys = FxIndexSet::default();
        let mut persistable = true;
        let mut has_outputs = false;
        let mut at = 0;
        while at < sources.len() {
            let (key, header) = match sources[at] {
                Source::Header(key, header) => (key, header),
                Source::Snapshot(snapshot, index) => {
                    let node = &snapshot.nodes[index];
                    let inputs = node
                        .inputs
                        .iter()
                        .map(|&child| {
                            let key = snapshot.nodes[child].key;
                            *indices.entry(key).or_insert_with(|| {
                                let index = sources.len();
                                sources.push(Source::Snapshot(snapshot, child));
                                index
                            })
                        })
                        .collect();
                    nodes.push(Node {
                        key: node.key,
                        accumulated: node.accumulated.clone(),
                        inputs,
                    });
                    at += 1;
                    continue;
                }
            };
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
                .filter(|snapshot| snapshot.matches(zalsa, db))
            {
                // A reused child owns historical descendants whose live memo
                // slots may now belong to another execution. Import its graph,
                // rather than consulting those slots or replaying its creators.
                if snapshot.nodes[0].key != key {
                    return None;
                }
                persistable &= snapshot.persistable;
                native_keys.extend(snapshot.native_keys.iter().copied());
                leaves.extend(snapshot.reads.iter().map(|&(key, _)| key));
                has_outputs = true;
                sources[at] = Source::Snapshot(snapshot, 0);
                continue;
            }
            let key_ingredient = zalsa.lookup_ingredient(zalsa.ingredient_index(key.key_index()));
            persistable &= key_ingredient.is_persistable();
            if key_ingredient.answers_without_a_revision() {
                let identity =
                    DatabaseKeyIndex::new(key_ingredient.ingredient_index(), key.key_index());
                if key_ingredient.is_persistable() {
                    leaves.insert(identity);
                } else {
                    native_keys.insert(identity);
                }
            }
            for (_, id) in header.revisions.tracked_struct_ids() {
                owned.insert(*id);
                has_outputs = true;
            }
            let mut inputs = FxIndexSet::default();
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
                let ingredient = zalsa.lookup_ingredient(child.ingredient_index());
                if let Some(function) = ingredient.as_function() {
                    if !AccumulatorGraph::validate_key(zalsa, db, child) {
                        return None;
                    }
                    if !function
                        .memo(zalsa, child.key_index())?
                        .header()
                        .is_verified_at(zalsa.current_revision())
                    {
                        crate::function::maybe_changed_after::running_nothing(|| {
                            // SAFETY: The key was checked in this database above.
                            unsafe {
                                ingredient.maybe_changed_after(
                                    zalsa,
                                    db,
                                    child.key_index(),
                                    zalsa.current_revision(),
                                );
                            }
                        });
                    }
                    let index = match indices.get(&child) {
                        Some(&index) => index,
                        None => {
                            let index = sources.len();
                            indices.insert(child, index);
                            sources.push(Source::Header(
                                child,
                                function.memo(zalsa, child.key_index())?.header(),
                            ));
                            index
                        }
                    };
                    inputs.insert(index);
                } else {
                    leaves.insert(child);
                }
            }
            let accumulated = header.revisions.shared_accumulated();
            persistable &= accumulated.as_ref().is_none_or(|map| map.is_persistable());
            nodes.push(Node {
                key,
                accumulated,
                inputs: inputs.into_iter().collect(),
            });
            at += 1;
        }
        // Existing contributor links suffice for graphs with no created fields.
        if !has_outputs {
            return None;
        }
        let mut reads = Vec::new();
        for key in leaves {
            let base = zalsa.lookup_ingredient(zalsa.ingredient_index(key.key_index()));
            if base.is_tracked_struct() && owned.contains(&key.key_index()) {
                continue;
            }
            let ingredient = zalsa.lookup_ingredient(key.ingredient_index());
            if ingredient.answers_without_a_revision() && !ingredient.is_persistable() {
                native_keys.insert(key);
            } else {
                reads.push((key, ingredient.fingerprint(zalsa, db, key.key_index())?));
            }
        }
        persistable &= native_keys.is_empty();
        Some(Arc::new(Self {
            nodes: nodes.into(),
            reads: reads.into(),
            native_keys: native_keys.into_iter().collect(),
            persistable,
        }))
    }

    pub(crate) fn reads(&self) -> impl Iterator<Item = (DatabaseKeyIndex, u64)> + '_ {
        self.reads.iter().copied()
    }

    pub(crate) fn validate_root(
        &self,
        expected: DatabaseKeyIndex,
    ) -> Result<(), crate::DependencyRestoreError> {
        if self.nodes[0].key == expected {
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

    pub(crate) fn matches(&self, zalsa: &Zalsa, db: RawDatabase<'_>) -> bool {
        self.native_keys
            .iter()
            .all(|&key| AccumulatorGraph::validate_key(zalsa, db, key))
            && self.reads.iter().all(|&(key, held)| {
                zalsa.lookup_ingredient(key.ingredient_index()).fingerprint(
                    zalsa,
                    db,
                    key.key_index(),
                ) == Some(held)
            })
    }

    #[track_caller]
    pub(crate) fn extend<'a, A: crate::Accumulator>(
        &'a self,
        accumulator: crate::IngredientIndex,
        visited: &mut FxHashSet<DatabaseKeyIndex>,
        output: &mut Vec<&'a A>,
    ) -> Result<(), crate::AccumulatorReadError> {
        let mut pending = vec![0];
        while let Some(index) = pending.pop() {
            let node = &self.nodes[index];
            if !visited.insert(node.key) {
                continue;
            }
            if let Some(map) = &node.accumulated {
                map.extend_with_accumulated(accumulator, output)?;
            }
            pending.extend(node.inputs.iter().rev().copied());
        }
        Ok(())
    }

    #[cfg(feature = "salsa_unstable")]
    pub(crate) fn allocation_size(&self) -> usize {
        std::mem::size_of_val(self.nodes.as_ref())
            + std::mem::size_of_val(self.reads.as_ref())
            + self
                .nodes
                .iter()
                .map(|node| std::mem::size_of_val(node.inputs.as_ref()))
                .sum::<usize>()
    }
}

impl<'de> serde::Deserialize<'de> for ContributionSnapshot {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Saved {
            nodes: Box<[Node]>,
            reads: Box<[(DatabaseKeyIndex, u64)]>,
            native_keys: Box<[DatabaseKeyIndex]>,
            persistable: bool,
        }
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
            return Err(crate::restore::dependency_error(
                crate::DependencyRestoreError::InvalidContributionGraph {
                    reason: "empty graph, duplicate keys, invalid reference, or native data",
                },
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
            return Err(crate::restore::dependency_error(
                crate::DependencyRestoreError::InvalidContributionGraph {
                    reason: "unreachable node or duplicate input",
                },
            ));
        }
        // Reject cycles before constructing the traversable graph.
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
        let mut count = 0;
        while let Some(child) = pending.pop() {
            count += 1;
            for &parent in &parents[child] {
                remaining[parent] -= 1;
                if remaining[parent] == 0 {
                    pending.push(parent);
                }
            }
        }
        if count != saved.nodes.len() {
            return Err(crate::restore::dependency_error(
                crate::DependencyRestoreError::InvalidContributionGraph { reason: "cycle" },
            ));
        }
        Ok(Self {
            nodes: saved.nodes,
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
        Saved {
            nodes: snapshot
                .nodes
                .iter()
                .map(|node| SavedNode {
                    key: node.key,
                    accumulated: node
                        .accumulated
                        .as_ref()
                        .map(|map| map.for_save(self.errors)),
                    inputs: &node.inputs,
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
