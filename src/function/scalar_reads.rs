//! What the results of a pass read of queries that are not saved.
//!
//! A result that read a query that is not saved read what that query read, and so on down to what is saved. Those reads are the same
//! for every result that read the query, so they are worked out once for the pass and shared, as a node, by the results.

use std::sync::Arc;

use crate::hash::{FxHashMap, FxHashSet};
use crate::variants::{KeepPass, ReadItem, ReadNode};
use crate::zalsa::Zalsa;
use crate::zalsa_local::{QueryEdge, QueryEdgeKind};
use crate::{Database, DatabaseKeyIndex};

type Nodes = FxHashMap<(DatabaseKeyIndex, bool), Option<Arc<ReadNode>>>;

/// The nodes of one pass: by the query, and whether the results read it through contributors, which changes which of its edges they read.
/// A node says what a memo showed in the pass, and is dropped with it.
#[derive(Default)]
pub(crate) struct ReadTable {
    nodes: std::sync::Mutex<Nodes>,
    built: std::sync::atomic::AtomicU64,
}

impl ReadTable {
    /// How many nodes were built: one for each query that is not saved that results read, however many of them did.
    pub(crate) fn built(&self) -> u64 {
        self.built.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// One thing that was read, before the queries that are not saved among them have nodes.
enum Raw {
    Item(ReadItem),
    /// A query that is not saved, and the edges it has.
    Below(DatabaseKeyIndex, Vec<QueryEdge>),
}

/// A list of edges that is being given nodes for what it read.
struct Open {
    key: Option<DatabaseKeyIndex>,
    items: Vec<Raw>,
    next: usize,
}

impl ReadTable {
    /// What was read by `edges`, in the order it is to be read, with a node for each query that is not saved. `None` if something that was read
    /// can never be kept: a mark of where an earlier read ended, or a query that is its own reader.
    pub(crate) fn items<Db: Database>(
        &self,
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        pass: &KeepPass<Db>,
        through_contributors: bool,
        edges: Vec<QueryEdge>,
    ) -> Option<Vec<ReadItem>> {
        let zalsa = db.zalsa();
        let mut nodes = self
            .nodes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut stack = vec![Open {
            key: None,
            items: Self::scan(
                &nodes,
                zalsa,
                db,
                zalsa_local.reborrow(),
                pass,
                through_contributors,
                edges,
            )?,
            next: 0,
        }];
        // The queries whose reads are being worked out.
        let mut active = FxHashSet::default();
        loop {
            let mut descend = None;
            {
                let open = stack.last_mut()?;
                while let Some(raw) = open.items.get_mut(open.next) {
                    let Raw::Below(key, below) = raw else {
                        open.next += 1;
                        continue;
                    };
                    let key = *key;
                    match nodes.get(&(key, through_contributors)) {
                        Some(Some(_)) => open.next += 1,
                        Some(None) => return Self::fail(&mut nodes, &stack, through_contributors),
                        None => {
                            // A query that is read again by what it reads has no reads that end.
                            if active.contains(&key) {
                                return Self::fail(&mut nodes, &stack, through_contributors);
                            }
                            descend = Some((key, std::mem::take(below)));
                            break;
                        }
                    }
                }
            }
            if let Some((key, below)) = descend {
                let Some(items) = Self::scan(
                    &nodes,
                    zalsa,
                    db,
                    zalsa_local.reborrow(),
                    pass,
                    through_contributors,
                    below,
                ) else {
                    nodes.insert((key, through_contributors), None);
                    return Self::fail(&mut nodes, &stack, through_contributors);
                };
                active.insert(key);
                stack.push(Open {
                    key: Some(key),
                    items,
                    next: 0,
                });
                continue;
            }
            let done = stack.pop()?;
            if let Some(key) = done.key {
                active.remove(&key);
            }
            let mut items = Vec::with_capacity(done.items.len());
            for raw in done.items {
                items.push(match raw {
                    Raw::Item(item) => item,
                    Raw::Below(key, _) => {
                        let Some(Some(node)) = nodes.get(&(key, through_contributors)) else {
                            return Self::fail(&mut nodes, &stack, through_contributors);
                        };
                        ReadItem::Below(key, Arc::clone(node))
                    }
                });
            }
            let Some(key) = done.key else {
                return Some(items);
            };
            self.built
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            nodes.insert(
                (key, through_contributors),
                Some(Arc::new(ReadNode::new(items))),
            );
        }
    }

    /// Records that every query waiting on what failed cannot be kept.
    fn fail(
        nodes: &mut Nodes,
        stack: &[Open],
        through_contributors: bool,
    ) -> Option<Vec<ReadItem>> {
        for open in stack {
            if let Some(key) = open.key {
                nodes.insert((key, through_contributors), None);
            }
        }
        None
    }

    /// Says how each edge was read, in the order they are read: a restored set is the edges it holds, queries before fields as the
    /// verification of a restored set does.
    fn scan<Db: Database>(
        nodes: &Nodes,
        zalsa: &Zalsa<Db>,
        db: &Db,
        mut zalsa_local: crate::zalsa_local::Survey<'_, '_, Db>,
        pass: &KeepPass<Db>,
        through_contributors: bool,
        edges: Vec<QueryEdge>,
    ) -> Option<Vec<Raw>> {
        let mut pending = edges;
        pending.reverse();
        let mut sets = FxHashSet::default();
        let mut items = Vec::new();
        while let Some(edge) = pending.pop() {
            let edge = match edge.dependency() {
                crate::flatten::Dependency::Watermark => return None,
                crate::flatten::Dependency::Set(set) => {
                    if sets.insert(set.number()) {
                        let set = zalsa.restored_set(set)?;
                        let is_query = |edge: &QueryEdge| {
                            matches!(edge.dependency(), crate::flatten::Dependency::Read(edge)
                                if zalsa.class_of(edge.key().ingredient_index()) == crate::leaf::Class::Query)
                        };
                        pending.extend(set.edges().rev().filter(|edge| !is_query(edge)));
                        pending.extend(set.edges().rev().filter(is_query));
                    }
                    continue;
                }
                crate::flatten::Dependency::Read(edge) => edge,
            };
            let key = edge.key();
            let ingredient = zalsa.ingredient_at(key.ingredient_index());
            if edge.kind() == QueryEdgeKind::Input
                && ingredient.answers_without_a_revision()
                && !ingredient.is_persistable()
            {
                // Interned fields cannot change without a new generation.
                // Keep the native identity guard instead of requiring a
                // codec for an immutable argument's value.
                let there = zalsa
                    .ingredient_at(key.ingredient_index())
                    .key_is_there(key.key_index());
                items.push(Raw::Item(ReadItem::Native(key, there)));
            } else if let Some(Some(node)) = nodes.get(&(key, through_contributors)) {
                items.push(Raw::Item(ReadItem::Below(key, Arc::clone(node))));
            } else if let Some(below) = ingredient.unsaved_reads(key.key_index()) {
                // Captured graphs retain native output owners. Their
                // outputs are refreshed through that producer, rather
                // than compared or republished as the caller's reads.
                let below = below
                    .into_iter()
                    .filter(|edge| {
                        !through_contributors
                            || edge.is_summary()
                            || edge.kind() == QueryEdgeKind::Input
                    })
                    .collect();
                items.push(Raw::Below(key, below));
            } else {
                items.push(Raw::Item(ReadItem::Leaf(
                    key,
                    pass.fingerprint(db, zalsa_local.reborrow(), key),
                )));
            }
        }
        Some(items)
    }
}
