mod common;

use common::LogDatabase;
use expect_test::expect;
use salsa::Setter;

trait Needs:
    salsa::Database
    + salsa::Identity<Is = EventLoggerDatabase>
    + salsa::Has<Node<'static>>
    + salsa::Has<GraphInput>
    + salsa::Has<IterationNode<'static>>
    + salsa::Has<NameWithOffset<'static>>
    + salsa::Has<create_graph>
    + salsa::Has<cost_to_start>
    + salsa::Has<create_tracked_in_cycle>
{
}

common::event_logger_database!(
    jars(
        Node<'static>,
        GraphInput,
        IterationNode<'static>,
        NameWithOffset<'static>,
        create_graph,
        cost_to_start,
        create_tracked_in_cycle,
    )
);

impl Needs for EventLoggerDatabase {}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct Graph {
    nodes: Vec<salsa::Detached<Node<'static>, EventLoggerDatabase>>,
}

impl Graph {
    fn find_node<'s, 'b>(
        &self,
        session: &mut salsa::Session<'s, 'b, '_, EventLoggerDatabase, salsa::Outer>,
        name: &str,
    ) -> Option<salsa::Detached<Node<'static>, EventLoggerDatabase>> {
        self.nodes
            .iter()
            .find(|node| {
                let node = session.slotted(session.attach::<Node<'static>>(**node).unwrap());
                Node::name_in(node, session) == name
            })
            .copied()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct Edge {
    // Index into `graph.nodes`
    to: usize,
    cost: usize,
}

#[salsa::tracked(debug)]
struct Node<'db> {
    #[returns(ref)]
    name: String,

    #[returns(deref)]
    #[tracked]
    edges: Vec<Edge>,

    #[returns(copy)]
    graph: salsa::Detached<GraphInput, EventLoggerDatabase>,
}

#[salsa::input(debug)]
struct GraphInput {
    #[returns(copy)]
    simple: bool,
    #[returns(copy)]
    fixpoint_variant: usize,
}

#[salsa::tracked(returns(ref))]
fn create_graph<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs>,
    input: salsa::Branded<'db, 'b, GraphInput>,
) -> Result<Graph, salsa::Stopped> {
    let simple = GraphInput::simple_in(query.slotted(input), query);
    let input = query.detach(input);
    Ok(if simple {
        let a = Node::new_in(query, "a".to_string(), vec![], input);
        let b = Node::new_in(
            query,
            "b".to_string(),
            vec![Edge { to: 0, cost: 20 }],
            input,
        );
        let c = Node::new_in(query, "c".to_string(), vec![Edge { to: 1, cost: 2 }], input);

        keep(query, [a, b, c])
    } else {
        // ```
        // flowchart TD
        //
        // A("a")
        // B("b")
        // C("c")
        // D{"d"}
        //
        // B -- 20 --> D
        // C -- 4 --> D
        // D -- 4 --> A
        // D -- 4 --> B
        // ```
        let a = Node::new_in(query, "a".to_string(), vec![], input);
        let b = Node::new_in(
            query,
            "b".to_string(),
            vec![Edge { to: 3, cost: 20 }],
            input,
        );
        let c = Node::new_in(query, "c".to_string(), vec![Edge { to: 3, cost: 4 }], input);
        let d = Node::new_in(
            query,
            "d".to_string(),
            vec![Edge { to: 0, cost: 4 }, Edge { to: 1, cost: 4 }],
            input,
        );

        keep(query, [a, b, c, d])
    })
}

fn keep<'db, 'b, const N: usize>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
    nodes: [salsa::Made<'db, 'b, Node<'db>>; N],
) -> Graph {
    Graph {
        nodes: nodes
            .into_iter()
            .map(|node| query.detach(node.slotted().key()))
            .collect(),
    }
}

/// Computes the minimum cost from the node with offset `0` to the given node.
#[salsa::tracked(returns(copy), cycle_initial=max_initial)]
fn cost_to_start<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    node: salsa::Branded<'db, 'b, Node<'db>>,
) -> Result<usize, salsa::Stopped> {
    let node = query.slotted(node);
    let mut min_cost = usize::MAX;
    let graph_input = Node::graph_in(node, query);
    let graph = {
        let arg = query.attach(graph_input).unwrap();
        create_graph::in_query(query, arg)
    }?;

    for edge in Node::edges_in(node, query) {
        if edge.to == 0 {
            min_cost = min_cost.min(edge.cost);
        }

        let next = query.attach::<Node<'static>>(graph.nodes[edge.to]).unwrap();
        let edge_cost_to_start = *cost_to_start::in_query(query, next)?;

        // We hit a cycle, never take this edge because it will always be more expensive than
        // any other edge
        if edge_cost_to_start == usize::MAX {
            continue;
        }

        min_cost = min_cost.min(edge.cost + edge_cost_to_start);
    }

    Ok(min_cost)
}

fn max_initial(
    _query: &mut salsa::Query<'_, '_, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, usize>>,
    _node: Node,
) -> usize {
    usize::MAX
}

/// Tests for cycles where the cycle head is stored on a tracked struct
/// and that tracked struct is freed in a later revision.
#[test]
fn main() {
    let (mut db, mut outside) = EventLoggerDatabase::open();

    let input = outside
        .session(&db, |session| {
            let made = GraphInput::new_in(session, false, 0).key();
            session.detach(made)
        })
        .unwrap();

    // The graph, and the cost from `c` to the start, as of the revision that is current.
    let cost_of_c = |outside: &mut salsa::Outside<EventLoggerDatabase>,
                     db: &EventLoggerDatabase| {
        outside
            .session(db, |session| {
                let graph = {
                    let arg = session.attach(input).unwrap();
                    create_graph::in_session(session, arg)
                }
                .unwrap();
                let c = graph.find_node(session, "c").unwrap();
                {
                    let arg = session.attach::<Node<'static>>(c).unwrap();
                    cost_to_start::in_session(session, arg)
                }
                .unwrap()
            })
            .unwrap()
    };

    // Query the cost from `c` to `a`.
    // There's a cycle between `b` and `d`, where `d` becomes the cycle head and `b` is a provisional, non finalized result.
    assert_eq!(cost_of_c(&mut outside, &db), 8);

    // Change the graph, this will remove `d`, leaving `b` pointing to a cycle head that's now collected.
    // Querying the cost from `c` to `a` should try to verify the result of `b` and it is important
    // that `b` doesn't try to dereference the cycle head (because its memo is now stored on a tracked
    // struct that has been freed).
    GraphInput::set_simple(&mut outside, input, &mut db)
        .unwrap()
        .to(true);
    assert_eq!(cost_of_c(&mut outside, &db), 22);

    db.assert_logs(expect![[r#"
        [
            "WillCheckCancellation",
            "WillExecute { database_key: create_graph(Id(0)) }",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(82)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(83)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(80)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(81)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: cost_to_start(Id(83)), iteration: 1 }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(81)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "DidFinalizeCycle { database_key: cost_to_start(Id(83)), iteration: 1 }",
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: create_graph(Id(0)) }",
            "WillDiscardStaleOutput { execute_key: create_graph(Id(0)), output_key: Node(Id(83)) }",
            "DidDiscard { key: Node(Id(83)) }",
            "DidDiscard { key: cost_to_start(Id(83)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(82)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(81)) }",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillCheckCancellation",
            "WillExecute { database_key: cost_to_start(Id(80)) }",
            "WillCheckCancellation",
        ]"#]]);
}

#[salsa::tracked]
struct IterationNode<'db> {
    #[returns(ref)]
    name: String,
    #[returns(copy)]
    iteration: usize,
}

/// A node, made by the running query.
fn make_node<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, impl salsa::Running>,
    name: String,
    iteration: usize,
) -> salsa::Detached<IterationNode<'static>, EventLoggerDatabase> {
    {
        let made = IterationNode::new_in(query, name, iteration).key();
        query.detach(made)
    }
}

/// A cyclic query that creates more tracked structs in later fixpoint iterations.
///
/// The output depends on the input's fixpoint_variant:
/// - variant=0: Returns `[base]` (1 struct, no cycle)
/// - variant=1: Through fixpoint iteration, returns `[iter_0, iter_1, iter_2]` (3 structs)
/// - variant=2: Through fixpoint iteration, returns `[iter_0, iter_1]` (2 structs)
/// - variant>2: Through fixpoint iteration, returns `[iter_0, iter_1]` (2 structs, same as variant=2)
///
/// When variant > 0, the query creates a cycle by calling itself. The fixpoint iteration
/// proceeds as follows:
/// 1. Initial: returns empty vector
/// 2. First iteration: returns `[iter_0]`
/// 3. Second iteration: returns `[iter_0, iter_1]`
/// 4. Third iteration (only for variant=1): returns `[iter_0, iter_1, iter_2]`
/// 5. Further iterations: no change, fixpoint reached
#[salsa::tracked(returns(clone), cycle_initial=initial_with_structs)]
fn create_tracked_in_cycle<'db, 'b>(
    query: &mut salsa::Query<'db, 'b, '_, impl Needs, salsa::Anyone, salsa::Owns>,
    input: salsa::Branded<'db, 'b, GraphInput>,
) -> Result<Vec<salsa::Detached<IterationNode<'static>, EventLoggerDatabase>>, salsa::Stopped> {
    // Check if we should create more nodes based on the input.
    let variant = GraphInput::fixpoint_variant_in(query.slotted(input), query);

    Ok(if variant == 0 {
        // Base case - no cycle, just return a single node.
        vec![make_node(query, "base".to_string(), 0)]
    } else {
        // Create a cycle by calling ourselves.
        let previous = (*create_tracked_in_cycle::in_query(query, input)?).clone();

        // In later iterations, create additional tracked structs.
        if previous.is_empty() {
            // First iteration - initial returns empty.
            vec![make_node(query, "iter_0".to_string(), 0)]
        } else {
            // Limit based on variant: variant=1 allows 3 nodes, variant=2 allows 2 nodes.
            let limit = if variant == 1 { 3 } else { 2 };
            if previous.len() < limit {
                // Subsequent iterations - add more nodes.
                let mut nodes = previous;
                let (name, iteration) = (format!("iter_{}", nodes.len()), nodes.len());
                nodes.push(make_node(query, name, iteration));
                nodes
            } else {
                // Reached the limit.
                previous
            }
        }
    })
}

type Nodes<D> = Vec<salsa::Detached<IterationNode<'static>, <D as salsa::Identity>::Is>>;

fn initial_with_structs<D: Needs>(
    _query: &mut salsa::Query<'_, '_, '_, D, salsa::Anyone, salsa::Owns>,
    _id: salsa::Id,
    _last_provisional_value: Option<salsa::Provisional<'_, Nodes<D>>>,
    _input: GraphInput,
) -> Nodes<D> {
    vec![]
}

#[test_log::test]
fn test_cycle_with_fixpoint_structs() {
    let (mut db, mut outside) = EventLoggerDatabase::open();

    // Create an input that will trigger the cyclic behavior.
    let input = outside
        .session(&db, |session| {
            let made = GraphInput::new_in(session, false, 1).key();
            session.detach(made)
        })
        .unwrap();

    // The names of the nodes that the query makes.
    let names = |outside: &mut salsa::Outside<EventLoggerDatabase>, db: &EventLoggerDatabase| {
        outside
            .session(db, |session| {
                {
                    let arg = session.attach(input).unwrap();
                    create_tracked_in_cycle::in_session(session, arg)
                }
                .unwrap()
                .into_iter()
                .map(|node| {
                    let node =
                        session.slotted(session.attach::<IterationNode<'static>>(node).unwrap());
                    IterationNode::name_in(node, session).clone()
                })
                .collect::<Vec<_>>()
            })
            .unwrap()
    };

    // Initial query - this will create structs across multiple iterations.
    // First iteration: previous is empty [], so we get [iter_0]
    // Second iteration: previous is [iter_0], so we get [iter_0, iter_1]
    // Third iteration: previous is [iter_0, iter_1], so we get [iter_0, iter_1, iter_2]
    assert_eq!(names(&mut outside, &db), ["iter_0", "iter_1", "iter_2"]);

    // Clear logs to focus on the change.
    db.clear_logs();

    // Change the input to force re-execution with a different variant.
    // This will create 2 tracked structs instead of 3 (one fewer than before).
    GraphInput::set_fixpoint_variant(&mut outside, input, &mut db)
        .unwrap()
        .to(2);

    // Re-query - this should handle the tracked struct changes properly.
    assert_eq!(names(&mut outside, &db), ["iter_0", "iter_1"]);

    // Check the logs to ensure proper execution and struct management.
    // We should see the third struct (iter_2) being discarded.
    db.assert_logs(expect![[r#"
        [
            "DidSetCancellationFlag",
            "WillCheckCancellation",
            "WillExecute { database_key: create_tracked_in_cycle(Id(0)) }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: create_tracked_in_cycle(Id(0)), iteration: 1 }",
            "WillCheckCancellation",
            "WillIterateCycle { database_key: create_tracked_in_cycle(Id(0)), iteration: 2 }",
            "WillCheckCancellation",
            "DidFinalizeCycle { database_key: create_tracked_in_cycle(Id(0)), iteration: 2 }",
            "WillDiscardStaleOutput { execute_key: create_tracked_in_cycle(Id(0)), output_key: IterationNode(Id(82)) }",
            "DidDiscard { key: IterationNode(Id(82)) }",
        ]"#]]);
}

#[salsa::tracked(debug)]
struct NameWithOffset<'db> {
    name: String,

    #[tracked]
    #[returns(copy)]
    offset: u32,
}

#[test]
fn cycle_tracked_struct_with_tracked_field() {
    trait LocalNeeds:
        salsa::Database
        + salsa::Has<NameWithOffset<'static>>
        + salsa::Has<query_a>
        + salsa::Has<query_b>
    {
    }

    common::logger_database!(jars(NameWithOffset<'static>, query_a, query_b));
    impl LocalNeeds for LoggerDatabase {}

    #[salsa::tracked(returns(copy), cycle_initial=|_, _, _| 0)]
    fn query_a<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds, salsa::Anyone, salsa::Owns>,
    ) -> Result<u32, salsa::Stopped> {
        let offset = *query_b::in_query(query)?;
        let tracked = NameWithOffset::new_in(query, "test".to_string(), offset);
        Ok(NameWithOffset::offset_in(tracked.slotted(), query))
    }

    #[salsa::tracked(returns(copy))]
    fn query_b<'db, 'b>(
        query: &mut salsa::Query<'db, 'b, '_, impl LocalNeeds>,
    ) -> Result<u32, salsa::Stopped> {
        let base_offset = *query_a::in_query(query)?;
        Ok((base_offset + 1).min(5))
    }

    let (db, mut outside) = LoggerDatabase::open();
    let result = outside
        .session(&db, |session| query_a::in_session(session).unwrap())
        .unwrap();
    assert_eq!(result, 5);
}
