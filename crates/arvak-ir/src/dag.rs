//! DAG-based circuit representation.

use petgraph::Direction;
use petgraph::graph::{DiGraph, NodeIndex as PetNodeIndex};
use petgraph::visit::EdgeRef;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::error::{IrError, IrResult};
use crate::instruction::{Instruction, InstructionKind};
use crate::qubit::{ClbitId, QubitId};

/// Node index type for the circuit DAG.
pub type NodeIndex = PetNodeIndex<u32>;

/// A node in the circuit DAG.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DagNode {
    /// Input node for a wire.
    In(WireId),
    /// Output node for a wire.
    Out(WireId),
    /// Operation node containing an instruction.
    Op(Instruction),
}

impl DagNode {
    /// Check if this is an input node.
    #[inline]
    pub fn is_input(&self) -> bool {
        matches!(self, DagNode::In(_))
    }

    /// Check if this is an output node.
    #[inline]
    pub fn is_output(&self) -> bool {
        matches!(self, DagNode::Out(_))
    }

    /// Check if this is an operation node.
    #[inline]
    pub fn is_op(&self) -> bool {
        matches!(self, DagNode::Op(_))
    }

    /// Get the instruction if this is an operation node.
    #[inline]
    pub fn instruction(&self) -> Option<&Instruction> {
        match self {
            DagNode::Op(inst) => Some(inst),
            _ => None,
        }
    }

    /// Get mutable reference to the instruction.
    #[inline]
    pub fn instruction_mut(&mut self) -> Option<&mut Instruction> {
        match self {
            DagNode::Op(inst) => Some(inst),
            _ => None,
        }
    }
}

/// Identifier for a wire in the DAG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WireId {
    /// A quantum wire.
    Qubit(QubitId),
    /// A classical wire.
    Clbit(ClbitId),
}

impl From<QubitId> for WireId {
    fn from(q: QubitId) -> Self {
        WireId::Qubit(q)
    }
}

impl From<ClbitId> for WireId {
    fn from(c: ClbitId) -> Self {
        WireId::Clbit(c)
    }
}

/// An edge in the circuit DAG representing a wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DagEdge {
    /// The wire this edge represents.
    pub wire: WireId,
}

/// The abstraction level of a circuit in the compilation pipeline.
///
/// Circuits start at the `Logical` level (abstract qubits) and are
/// lowered to the `Physical` level by layout and routing passes
/// (qubits mapped to physical device positions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CircuitLevel {
    /// Logical level: qubits are abstract, no physical mapping applied.
    #[default]
    Logical,
    /// Physical level: qubits are mapped to physical device positions.
    Physical,
}

/// DAG-based circuit representation.
///
/// The circuit is represented as a directed acyclic graph where:
/// - Nodes are either input nodes, output nodes, or operation nodes
/// - Edges represent wires (quantum or classical)
/// - Each wire has exactly one input and one output node
/// - Operations are connected to wires in topological order
///
/// ## Performance
///
/// The DAG maintains a `wire_front` index that maps each wire to the
/// last node before the output node. This enables O(1) predecessor
/// lookups in `apply()` instead of scanning all incoming edges of the
/// output node (which was O(degree) per qubit).
#[derive(Debug)]
pub struct CircuitDag {
    /// The underlying graph.
    graph: DiGraph<DagNode, DagEdge, u32>,
    /// Map from qubit to its input node.
    qubit_inputs: FxHashMap<QubitId, NodeIndex>,
    /// Map from qubit to its current output node.
    qubit_outputs: FxHashMap<QubitId, NodeIndex>,
    /// Map from classical bit to its input node.
    clbit_inputs: FxHashMap<ClbitId, NodeIndex>,
    /// Map from classical bit to its current output node.
    clbit_outputs: FxHashMap<ClbitId, NodeIndex>,
    /// Wire front: maps each wire to the node just before the output node.
    /// Updated on every `apply()` and `remove_op()` to enable O(1)
    /// predecessor lookups instead of edge scanning.
    wire_front: FxHashMap<WireId, NodeIndex>,
    /// Global phase of the circuit.
    global_phase: f64,
    /// Abstraction level of the circuit.
    level: CircuitLevel,
}

impl CircuitDag {
    /// Create a new empty circuit DAG.
    pub fn new() -> Self {
        Self {
            graph: DiGraph::default(),
            qubit_inputs: FxHashMap::default(),
            qubit_outputs: FxHashMap::default(),
            clbit_inputs: FxHashMap::default(),
            clbit_outputs: FxHashMap::default(),
            wire_front: FxHashMap::default(),
            global_phase: 0.0,
            level: CircuitLevel::Logical,
        }
    }

    /// Add a qubit to the circuit.
    pub fn add_qubit(&mut self, qubit: QubitId) {
        if self.qubit_inputs.contains_key(&qubit) {
            return;
        }
        let wire = WireId::Qubit(qubit);
        let in_node = self.graph.add_node(DagNode::In(wire));
        let out_node = self.graph.add_node(DagNode::Out(wire));
        self.graph.add_edge(in_node, out_node, DagEdge { wire });
        self.qubit_inputs.insert(qubit, in_node);
        self.qubit_outputs.insert(qubit, out_node);
        // Wire front: initially the input node is the predecessor of the output.
        self.wire_front.insert(wire, in_node);
    }

    /// Add a classical bit to the circuit.
    pub fn add_clbit(&mut self, clbit: ClbitId) {
        if self.clbit_inputs.contains_key(&clbit) {
            return;
        }
        let wire = WireId::Clbit(clbit);
        let in_node = self.graph.add_node(DagNode::In(wire));
        let out_node = self.graph.add_node(DagNode::Out(wire));
        self.graph.add_edge(in_node, out_node, DagEdge { wire });
        self.clbit_inputs.insert(clbit, in_node);
        self.clbit_outputs.insert(clbit, out_node);
        self.wire_front.insert(wire, in_node);
    }

    /// Check an instruction against the DAG's wires and gate arity.
    #[allow(clippy::cast_possible_truncation)]
    fn validate_instruction(&self, instruction: &Instruction) -> IrResult<()> {
        // Get gate name for error context
        let gate_name = match &instruction.kind {
            InstructionKind::Gate(gate) => Some(gate.name().to_string()),
            _ => None,
        };

        // `if`/`else` blocks: closure invariant, condition, body
        // instructions (recursively), nesting depth.
        crate::control_flow::validate_structure(instruction, 0)?;

        // Validate gate arity matches qubit count
        if let InstructionKind::Gate(gate) = &instruction.kind {
            let expected = gate.num_qubits() as usize;
            let got = instruction.qubits.len();
            if expected != got {
                return Err(IrError::QubitCountMismatch {
                    gate_name: gate.name().to_string(),
                    expected: expected as u32,
                    got: got as u32,
                });
            }
        }

        // Validate qubits exist
        for &qubit in &instruction.qubits {
            if !self.qubit_inputs.contains_key(&qubit) {
                return Err(IrError::QubitNotFound {
                    qubit,
                    gate_name: gate_name.clone(),
                });
            }
        }

        // Validate classical bits exist
        for &clbit in &instruction.clbits {
            if !self.clbit_inputs.contains_key(&clbit) {
                return Err(IrError::ClbitNotFound {
                    clbit,
                    gate_name: gate_name.clone(),
                });
            }
        }

        // Check for duplicate qubits in the instruction
        let mut seen = rustc_hash::FxHashSet::default();
        for &qubit in &instruction.qubits {
            if !seen.insert(qubit) {
                return Err(IrError::DuplicateQubit {
                    qubit,
                    gate_name: gate_name.clone(),
                });
            }
        }

        Ok(())
    }

    /// Apply an instruction to the circuit.
    #[allow(clippy::needless_pass_by_value)]
    pub fn apply(&mut self, instruction: Instruction) -> IrResult<NodeIndex> {
        self.validate_instruction(&instruction)?;

        // Add the operation node
        let op_node = self.graph.add_node(DagNode::Op(instruction.clone()));

        // Connect quantum wires — O(1) per qubit via wire_front index.
        for &qubit in &instruction.qubits {
            let out_node = self.qubit_outputs[&qubit];
            let wire = WireId::Qubit(qubit);

            // Look up the current front node (predecessor of output) in O(1).
            let prev_node = self.wire_front[&wire];

            // Find and remove the edge from prev to output on this wire.
            let edge_id = self
                .graph
                .edges_directed(prev_node, Direction::Outgoing)
                .find(|e| e.weight().wire == wire && e.target() == out_node)
                .map(|e| e.id());

            let eid = edge_id.ok_or_else(|| {
                IrError::InvalidDag(format!(
                    "Missing edge from predecessor to output for qubit wire {qubit:?}"
                ))
            })?;
            self.graph.remove_edge(eid);
            self.graph.add_edge(prev_node, op_node, DagEdge { wire });
            self.graph.add_edge(op_node, out_node, DagEdge { wire });
            // Update wire front: this op is now the predecessor of the output.
            self.wire_front.insert(wire, op_node);
        }

        // Connect classical wires — same O(1) approach.
        for &clbit in &instruction.clbits {
            let out_node = self.clbit_outputs[&clbit];
            let wire = WireId::Clbit(clbit);

            let prev_node = self.wire_front[&wire];

            let edge_id = self
                .graph
                .edges_directed(prev_node, Direction::Outgoing)
                .find(|e| e.weight().wire == wire && e.target() == out_node)
                .map(|e| e.id());

            let eid = edge_id.ok_or_else(|| {
                IrError::InvalidDag(format!(
                    "Missing edge from predecessor to output for classical wire {clbit:?}"
                ))
            })?;
            self.graph.remove_edge(eid);
            self.graph.add_edge(prev_node, op_node, DagEdge { wire });
            self.graph.add_edge(op_node, out_node, DagEdge { wire });
            self.wire_front.insert(wire, op_node);
        }

        Ok(op_node)
    }

    /// Iterate over operations in topological order.
    ///
    /// # Panics
    ///
    /// Panics if the DAG contains a cycle. This indicates a bug in DAG construction
    /// (e.g., `apply()` or `substitute_node()`) since a well-formed circuit DAG is
    /// always acyclic. Use `verify_integrity()` to detect cycles before calling this.
    pub fn topological_ops(&self) -> impl Iterator<Item = (NodeIndex, &Instruction)> {
        // Kahn's algorithm, always taking the ready node with the smallest
        // index. For a DAG built by `apply` (indices in program order) this
        // reproduces program order exactly, so the order is deterministic
        // and stable under emit -> parse round trips; petgraph's DFS-based
        // `toposort` is valid but shuffles independent operations.
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        let n = self.graph.node_count();
        let mut indegree: Vec<usize> = vec![0; n];
        for e in self.graph.edge_references() {
            indegree[e.target().index()] += 1;
        }
        let mut ready: BinaryHeap<Reverse<usize>> = indegree
            .iter()
            .enumerate()
            .filter(|(_, d)| **d == 0)
            .map(|(i, _)| Reverse(i))
            .collect();
        let mut sorted = Vec::with_capacity(n);
        while let Some(Reverse(i)) = ready.pop() {
            let idx = NodeIndex::new(i);
            if let DagNode::Op(inst) = &self.graph[idx] {
                sorted.push((idx, inst));
            }
            for succ in self.graph.neighbors_directed(idx, Direction::Outgoing) {
                let d = &mut indegree[succ.index()];
                // Parallel edges (one per shared wire) each count once.
                *d -= 1;
                if *d == 0 {
                    ready.push(Reverse(succ.index()));
                }
            }
        }
        assert!(
            sorted.len() <= n && indegree.iter().all(|&d| d == 0),
            "DAG contains a cycle — this is a bug in DAG construction; call verify_integrity() to diagnose"
        );
        sorted.into_iter()
    }

    /// Get an instruction by node index.
    #[inline]
    pub fn get_instruction(&self, node: NodeIndex) -> Option<&Instruction> {
        self.graph.node_weight(node).and_then(|n| n.instruction())
    }

    /// Get a mutable instruction by node index.
    #[inline]
    pub fn get_instruction_mut(&mut self, node: NodeIndex) -> Option<&mut Instruction> {
        self.graph
            .node_weight_mut(node)
            .and_then(|n| n.instruction_mut())
    }

    /// Remove an operation node from the DAG.
    pub fn remove_op(&mut self, node: NodeIndex) -> IrResult<Instruction> {
        let dag_node = self
            .graph
            .node_weight(node)
            .ok_or(IrError::InvalidNode)?
            .clone();

        let DagNode::Op(instruction) = dag_node else {
            return Err(IrError::InvalidDag(
                "Cannot remove non-operation node".into(),
            ));
        };

        // For each wire through this node, reconnect predecessors to successors
        let incoming: Vec<_> = self
            .graph
            .edges_directed(node, Direction::Incoming)
            .map(|e| (e.source(), e.weight().wire))
            .collect();

        let outgoing: Vec<_> = self
            .graph
            .edges_directed(node, Direction::Outgoing)
            .map(|e| (e.target(), e.weight().wire))
            .collect();

        // Record the last node index before removal. petgraph's `remove_node`
        // swaps the removed node with the last node, so the last node's index
        // changes to `node` after removal. We must update our index maps.
        //
        // WARNING: petgraph's `remove_node` swaps the removed node with the last
        // node in the graph, invalidating the last node's `NodeIndex`. Callers must
        // not hold stale `NodeIndex` references after calling `remove_op`. If you
        // are removing multiple nodes, iterate in reverse topological order or
        // re-fetch indices after each removal.
        let last_idx = NodeIndex::new(self.graph.node_count() - 1);

        // Before removal: update wire_front for wires that pass through the node
        // being removed. Point them at the predecessor on that wire instead.
        for (pred, wire) in &incoming {
            if self.wire_front.get(wire) == Some(&node) {
                self.wire_front.insert(*wire, *pred);
            }
        }

        self.graph.remove_node(node);

        // Helper to remap indices after petgraph's swap-remove.
        let fix = |idx: NodeIndex| -> NodeIndex {
            if last_idx != node && idx == last_idx {
                node
            } else {
                idx
            }
        };

        // If the removed node was not the last node, petgraph swapped the last
        // node into the removed node's slot. Update all maps referencing the old
        // last index to point to `node` (its new index after the swap).
        if last_idx != node {
            for v in self.qubit_inputs.values_mut() {
                if *v == last_idx {
                    *v = node;
                }
            }
            for v in self.qubit_outputs.values_mut() {
                if *v == last_idx {
                    *v = node;
                }
            }
            for v in self.clbit_inputs.values_mut() {
                if *v == last_idx {
                    *v = node;
                }
            }
            for v in self.clbit_outputs.values_mut() {
                if *v == last_idx {
                    *v = node;
                }
            }
            for v in self.wire_front.values_mut() {
                if *v == last_idx {
                    *v = node;
                }
            }
        }

        // Reconnect wires: add edges from predecessor to successor for each wire.
        // Predecessor/successor indices collected before removal may reference the
        // last node, which has been swapped — apply the fix.
        for (pred, wire) in &incoming {
            let pred = fix(*pred);
            for (succ, succ_wire) in &outgoing {
                let succ = fix(*succ);
                if wire == succ_wire {
                    self.graph.add_edge(pred, succ, DagEdge { wire: *wire });
                }
            }
        }

        Ok(instruction)
    }

    /// Substitute a node with a sequence of instructions, in place.
    ///
    /// The replacement instructions are spliced into the position of
    /// `node`: on every wire they are ordered after the node's
    /// predecessors and before its successors. Each replacement may only
    /// use wires (qubits / clbits) of the node being replaced.
    ///
    /// Returns the node indices of the inserted instructions. As with
    /// [`remove_op`](Self::remove_op), other previously obtained indices may
    /// be invalidated.
    pub fn substitute_node(
        &mut self,
        node: NodeIndex,
        replacement: impl IntoIterator<Item = Instruction>,
    ) -> IrResult<Vec<NodeIndex>> {
        let old = self
            .graph
            .node_weight(node)
            .and_then(DagNode::instruction)
            .ok_or(IrError::InvalidNode)?
            .clone();
        let old_wires: Vec<WireId> = old
            .qubits
            .iter()
            .map(|&q| WireId::Qubit(q))
            .chain(old.clbits.iter().map(|&c| WireId::Clbit(c)))
            .collect();

        let replacement: Vec<Instruction> = replacement.into_iter().collect();
        // A block may only be replaced by (or replace) instructions covering
        // the same wires; otherwise ordering against the block's closure is
        // lost.
        let touches_block = old.is_if_else() || replacement.iter().any(Instruction::is_if_else);
        if touches_block {
            let mut q: Vec<QubitId> = replacement.iter().flat_map(|i| i.qubits.clone()).collect();
            let mut c: Vec<ClbitId> = replacement.iter().flat_map(|i| i.clbits.clone()).collect();
            q.sort_unstable();
            q.dedup();
            c.sort_unstable();
            c.dedup();
            let mut oq = old.qubits.clone();
            let mut oc = old.clbits.clone();
            oq.sort_unstable();
            oc.sort_unstable();
            if q != oq || c != oc {
                return Err(IrError::InvalidControlFlow(
                    "substitute_node: an if_else block can only be exchanged for \
                     instructions covering exactly the same qubits and clbits"
                        .into(),
                ));
            }
        }
        for inst in &replacement {
            self.validate_instruction(inst)?;
            let foreign = inst
                .qubits
                .iter()
                .map(|&q| WireId::Qubit(q))
                .chain(inst.clbits.iter().map(|&c| WireId::Clbit(c)))
                .find(|w| !old_wires.contains(w));
            if let Some(w) = foreign {
                return Err(IrError::InvalidDag(format!(
                    "substitute_node: replacement '{}' uses wire {w:?} that the \
                     replaced node does not touch",
                    inst.name()
                )));
            }
        }

        // Current predecessor of `node` on each of its wires.
        let mut front: FxHashMap<WireId, NodeIndex> = self
            .graph
            .edges_directed(node, Direction::Incoming)
            .map(|e| (e.weight().wire, e.source()))
            .collect();

        // Chain the replacements between the predecessors and `node`.
        let mut new_nodes = Vec::with_capacity(replacement.len());
        for inst in replacement {
            let wires: Vec<WireId> = inst
                .qubits
                .iter()
                .map(|&q| WireId::Qubit(q))
                .chain(inst.clbits.iter().map(|&c| WireId::Clbit(c)))
                .collect();
            let new_node = self.graph.add_node(DagNode::Op(inst));
            for wire in wires {
                let prev = front[&wire];
                if let Some(eid) = self
                    .graph
                    .edges_directed(prev, Direction::Outgoing)
                    .find(|e| e.weight().wire == wire && e.target() == node)
                    .map(|e| e.id())
                {
                    self.graph.remove_edge(eid);
                }
                self.graph.add_edge(prev, new_node, DagEdge { wire });
                self.graph.add_edge(new_node, node, DagEdge { wire });
                front.insert(wire, new_node);
            }
            new_nodes.push(new_node);
        }

        // Drop the original node; `remove_op` reconnects the (new)
        // predecessors to the successors and maintains the wire fronts.
        let last_idx = NodeIndex::new(self.graph.node_count() - 1);
        self.remove_op(node)?;
        // `remove_op` swap-removes: the last node now lives at `node`.
        for idx in &mut new_nodes {
            if *idx == last_idx && last_idx != node {
                *idx = node;
            }
        }
        Ok(new_nodes)
    }

    /// Whether any operation is an `if`/`else` block.
    pub fn has_control_flow(&self) -> bool {
        self.graph
            .node_weights()
            .any(|n| matches!(n, DagNode::Op(i) if i.is_if_else()))
    }

    /// Maximum `if`/`else` nesting depth (0 without blocks).
    pub fn max_block_depth(&self) -> usize {
        self.graph
            .node_weights()
            .filter_map(|n| n.instruction().and_then(Instruction::as_if_else))
            .map(crate::control_flow::IfElse::depth)
            .max()
            .unwrap_or(0)
    }

    /// Get the number of qubits.
    #[inline]
    pub fn num_qubits(&self) -> usize {
        self.qubit_inputs.len()
    }

    /// Get the number of classical bits.
    #[inline]
    pub fn num_clbits(&self) -> usize {
        self.clbit_inputs.len()
    }

    /// Get the number of operations.
    ///
    /// Computed as total nodes minus input and output nodes (2 per qubit + 2 per clbit).
    #[inline]
    pub fn num_ops(&self) -> usize {
        let io_nodes = 2 * (self.qubit_inputs.len() + self.clbit_inputs.len());
        self.graph.node_count().saturating_sub(io_nodes)
    }

    /// Calculate the circuit depth.
    ///
    /// # Panics
    ///
    /// Panics if the DAG contains a cycle. See [`topological_ops`](Self::topological_ops)
    /// for details.
    pub fn depth(&self) -> usize {
        let node_count = self.graph.node_count();
        // Pre-allocate with expected capacity
        let mut depths: FxHashMap<NodeIndex, usize> =
            FxHashMap::with_capacity_and_hasher(node_count, rustc_hash::FxBuildHasher);

        let mut max_depth = 0usize;

        for node in petgraph::algo::toposort(&self.graph, None)
            .expect("DAG contains a cycle — this is a bug in DAG construction; call verify_integrity() to diagnose")
        {
            let max_pred_depth = self
                .graph
                .edges_directed(node, Direction::Incoming)
                .map(|e| depths.get(&e.source()).copied().unwrap_or(0))
                .max()
                .unwrap_or(0);

            let node_depth = if matches!(self.graph[node], DagNode::Op(_)) {
                max_pred_depth + 1
            } else {
                max_pred_depth
            };

            if node_depth > max_depth {
                max_depth = node_depth;
            }
            depths.insert(node, node_depth);
        }

        max_depth
    }

    /// Iterate over qubits.
    pub fn qubits(&self) -> impl Iterator<Item = QubitId> + '_ {
        self.qubit_inputs.keys().copied()
    }

    /// Get the input node for a qubit (O(1) lookup).
    #[inline]
    pub fn qubit_input_node(&self, qubit: QubitId) -> Option<NodeIndex> {
        self.qubit_inputs.get(&qubit).copied()
    }

    /// Iterate over classical bits.
    pub fn clbits(&self) -> impl Iterator<Item = ClbitId> + '_ {
        self.clbit_inputs.keys().copied()
    }

    /// Get the global phase.
    pub fn global_phase(&self) -> f64 {
        self.global_phase
    }

    /// Set the global phase.
    pub fn set_global_phase(&mut self, phase: f64) {
        self.global_phase = phase;
    }

    /// Get the abstraction level of this circuit.
    pub fn level(&self) -> CircuitLevel {
        self.level
    }

    /// Set the abstraction level of this circuit.
    pub fn set_level(&mut self, level: CircuitLevel) {
        self.level = level;
    }

    /// Get a reference to the underlying graph.
    pub fn graph(&self) -> &DiGraph<DagNode, DagEdge, u32> {
        &self.graph
    }

    /// Verify the structural integrity of the DAG.
    ///
    /// Checks that:
    /// - Every qubit has exactly one In node and one Out node
    /// - Every classical bit has exactly one In node and one Out node
    /// - The graph is acyclic
    /// - All operation nodes are reachable from some In node
    /// - Wire edges form valid paths from In to Out for each wire
    #[allow(clippy::too_many_lines)]
    pub fn verify_integrity(&self) -> IrResult<()> {
        // 1. Check that the graph is acyclic
        if petgraph::algo::is_cyclic_directed(&self.graph) {
            return Err(IrError::InvalidDag("Graph contains a cycle".into()));
        }

        // 2. Check that every qubit has In and Out nodes
        for &qubit in self.qubit_inputs.keys() {
            if !self.qubit_outputs.contains_key(&qubit) {
                return Err(IrError::InvalidDag(format!(
                    "Qubit {qubit:?} has an In node but no Out node"
                )));
            }
        }
        for &qubit in self.qubit_outputs.keys() {
            if !self.qubit_inputs.contains_key(&qubit) {
                return Err(IrError::InvalidDag(format!(
                    "Qubit {qubit:?} has an Out node but no In node"
                )));
            }
        }

        // 3. Check that every clbit has In and Out nodes
        for &clbit in self.clbit_inputs.keys() {
            if !self.clbit_outputs.contains_key(&clbit) {
                return Err(IrError::InvalidDag(format!(
                    "Clbit {clbit:?} has an In node but no Out node"
                )));
            }
        }
        for &clbit in self.clbit_outputs.keys() {
            if !self.clbit_inputs.contains_key(&clbit) {
                return Err(IrError::InvalidDag(format!(
                    "Clbit {clbit:?} has an Out node but no In node"
                )));
            }
        }

        // 4. Verify wire continuity for each qubit: walk from In to Out
        for (&qubit, &in_node) in &self.qubit_inputs {
            let out_node = self.qubit_outputs[&qubit];
            let wire = WireId::Qubit(qubit);

            let mut current = in_node;
            let mut steps = 0;
            let max_steps = self.graph.node_count();

            loop {
                if current == out_node {
                    break;
                }

                // Find the outgoing edge for this wire
                let next = self
                    .graph
                    .edges_directed(current, Direction::Outgoing)
                    .find(|e| e.weight().wire == wire)
                    .map(|e| e.target());

                match next {
                    Some(n) => current = n,
                    None => {
                        return Err(IrError::InvalidDag(format!(
                            "Wire for qubit {qubit:?} is broken: no outgoing edge from node {current:?}"
                        )));
                    }
                }

                steps += 1;
                if steps > max_steps {
                    return Err(IrError::InvalidDag(format!(
                        "Wire for qubit {qubit:?} has too many steps (possible infinite loop)"
                    )));
                }
            }
        }

        // 5. Verify wire continuity for each clbit
        for (&clbit, &in_node) in &self.clbit_inputs {
            let out_node = self.clbit_outputs[&clbit];
            let wire = WireId::Clbit(clbit);

            let mut current = in_node;
            let mut steps = 0;
            let max_steps = self.graph.node_count();

            loop {
                if current == out_node {
                    break;
                }

                let next = self
                    .graph
                    .edges_directed(current, Direction::Outgoing)
                    .find(|e| e.weight().wire == wire)
                    .map(|e| e.target());

                match next {
                    Some(n) => current = n,
                    None => {
                        return Err(IrError::InvalidDag(format!(
                            "Wire for clbit {clbit:?} is broken: no outgoing edge from node {current:?}"
                        )));
                    }
                }

                steps += 1;
                if steps > max_steps {
                    return Err(IrError::InvalidDag(format!(
                        "Wire for clbit {clbit:?} has too many steps (possible infinite loop)"
                    )));
                }
            }
        }

        // 6. Every block's stored operands match its bodies.
        for node in self.graph.node_weights() {
            if let DagNode::Op(inst) = node {
                if inst.is_if_else() {
                    crate::control_flow::validate_structure(inst, 0)?;
                }
            }
        }

        // 7. Check all operation nodes are reachable from some In node.
        // A successful toposort already visits all nodes in the graph, so
        // if it succeeds (which it does since we checked acyclicity above),
        // all nodes are reachable. We only need to verify the sorted set
        // covers every op node.
        let topo_nodes = petgraph::algo::toposort(&self.graph, None).unwrap_or_default();
        let node_count = self.graph.node_count();
        if topo_nodes.len() != node_count {
            return Err(IrError::InvalidDag(
                "Unreachable operation node found in DAG".into(),
            ));
        }

        Ok(())
    }
}

impl Default for CircuitDag {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for CircuitDag {
    fn clone(&self) -> Self {
        Self {
            graph: self.graph.clone(),
            qubit_inputs: self.qubit_inputs.clone(),
            qubit_outputs: self.qubit_outputs.clone(),
            clbit_inputs: self.clbit_inputs.clone(),
            clbit_outputs: self.clbit_outputs.clone(),
            wire_front: self.wire_front.clone(),
            global_phase: self.global_phase,
            level: self.level,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::StandardGate;

    #[test]
    fn test_empty_dag() {
        let dag = CircuitDag::new();
        assert_eq!(dag.num_qubits(), 0);
        assert_eq!(dag.num_clbits(), 0);
        assert_eq!(dag.num_ops(), 0);
        assert_eq!(dag.depth(), 0);
    }

    #[test]
    fn test_add_qubits() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));
        assert_eq!(dag.num_qubits(), 2);
    }

    #[test]
    fn test_apply_gate() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));

        let inst = Instruction::single_qubit_gate(StandardGate::H, QubitId(0));
        dag.apply(inst).unwrap();

        assert_eq!(dag.num_ops(), 1);
        assert_eq!(dag.depth(), 1);
    }

    #[test]
    fn test_bell_state_depth() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));

        dag.apply(Instruction::single_qubit_gate(StandardGate::H, QubitId(0)))
            .unwrap();
        dag.apply(Instruction::two_qubit_gate(
            StandardGate::CX,
            QubitId(0),
            QubitId(1),
        ))
        .unwrap();

        assert_eq!(dag.num_ops(), 2);
        assert_eq!(dag.depth(), 2);
    }

    #[test]
    fn test_parallel_gates_depth() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));

        // Two parallel H gates
        dag.apply(Instruction::single_qubit_gate(StandardGate::H, QubitId(0)))
            .unwrap();
        dag.apply(Instruction::single_qubit_gate(StandardGate::H, QubitId(1)))
            .unwrap();

        assert_eq!(dag.num_ops(), 2);
        // Parallel gates have depth 1
        assert_eq!(dag.depth(), 1);
    }

    #[test]
    fn test_gate_arity_mismatch() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));

        // Try to apply a 2-qubit gate with only 1 qubit
        let inst = Instruction::gate(StandardGate::CX, [QubitId(0)]);
        let result = dag.apply(inst);

        assert!(result.is_err());
        match result {
            Err(IrError::QubitCountMismatch {
                gate_name,
                expected,
                got,
            }) => {
                assert_eq!(gate_name, "cx");
                assert_eq!(expected, 2);
                assert_eq!(got, 1);
            }
            _ => panic!("Expected QubitCountMismatch error"),
        }
    }

    #[test]
    fn test_qubit_not_found_with_context() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));

        // Try to apply a gate with a non-existent qubit
        let inst = Instruction::two_qubit_gate(StandardGate::CX, QubitId(0), QubitId(99));
        let result = dag.apply(inst);

        assert!(result.is_err());
        match result {
            Err(IrError::QubitNotFound { qubit, gate_name }) => {
                assert_eq!(qubit, QubitId(99));
                assert_eq!(gate_name, Some("cx".to_string()));
            }
            _ => panic!("Expected QubitNotFound error"),
        }
    }

    #[test]
    fn test_verify_integrity_empty() {
        let dag = CircuitDag::new();
        dag.verify_integrity().unwrap();
    }

    #[test]
    fn test_verify_integrity_simple_circuit() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));
        dag.apply(Instruction::single_qubit_gate(StandardGate::H, QubitId(0)))
            .unwrap();
        dag.apply(Instruction::two_qubit_gate(
            StandardGate::CX,
            QubitId(0),
            QubitId(1),
        ))
        .unwrap();

        dag.verify_integrity().unwrap();
    }

    #[test]
    fn test_verify_integrity_with_measurement() {
        use crate::qubit::ClbitId;

        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_clbit(ClbitId(0));
        dag.apply(Instruction::single_qubit_gate(StandardGate::H, QubitId(0)))
            .unwrap();
        dag.apply(Instruction::measure(QubitId(0), ClbitId(0)))
            .unwrap();

        dag.verify_integrity().unwrap();
    }

    #[test]
    fn test_verify_integrity_multi_qubit_circuit() {
        use crate::qubit::ClbitId;

        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));
        dag.add_qubit(QubitId(2));
        dag.add_clbit(ClbitId(0));
        dag.add_clbit(ClbitId(1));
        dag.add_clbit(ClbitId(2));

        // Build a GHZ-like circuit
        dag.apply(Instruction::single_qubit_gate(StandardGate::H, QubitId(0)))
            .unwrap();
        dag.apply(Instruction::two_qubit_gate(
            StandardGate::CX,
            QubitId(0),
            QubitId(1),
        ))
        .unwrap();
        dag.apply(Instruction::two_qubit_gate(
            StandardGate::CX,
            QubitId(1),
            QubitId(2),
        ))
        .unwrap();
        dag.apply(Instruction::measure(QubitId(0), ClbitId(0)))
            .unwrap();
        dag.apply(Instruction::measure(QubitId(1), ClbitId(1)))
            .unwrap();
        dag.apply(Instruction::measure(QubitId(2), ClbitId(2)))
            .unwrap();

        dag.verify_integrity().unwrap();
    }

    fn names(dag: &CircuitDag) -> Vec<String> {
        dag.topological_ops()
            .map(|(_, i)| {
                format!(
                    "{}{:?}",
                    i.name(),
                    i.qubits.iter().map(|q| q.0).collect::<Vec<_>>()
                )
            })
            .collect()
    }

    /// Regression: `substitute_node` used to remove the node and `apply` the
    /// replacement, which appended it at the END of the circuit instead of
    /// splicing it into the node's position.
    #[test]
    fn test_substitute_node_is_in_place() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));
        dag.apply(Instruction::single_qubit_gate(StandardGate::X, QubitId(0)))
            .unwrap();
        let mid = dag
            .apply(Instruction::two_qubit_gate(
                StandardGate::CZ,
                QubitId(0),
                QubitId(1),
            ))
            .unwrap();
        dag.apply(Instruction::single_qubit_gate(StandardGate::Y, QubitId(0)))
            .unwrap();
        dag.apply(Instruction::single_qubit_gate(StandardGate::Z, QubitId(1)))
            .unwrap();

        let new = dag
            .substitute_node(
                mid,
                [
                    Instruction::single_qubit_gate(StandardGate::H, QubitId(1)),
                    Instruction::two_qubit_gate(StandardGate::CX, QubitId(0), QubitId(1)),
                    Instruction::single_qubit_gate(StandardGate::H, QubitId(1)),
                ],
            )
            .unwrap();
        assert_eq!(new.len(), 3);
        dag.verify_integrity().unwrap();
        assert_eq!(dag.num_ops(), 6);

        let order = names(&dag);
        let pos = |n: &str| order.iter().position(|x| x == n).unwrap();
        assert!(pos("x[0]") < pos("cx[0, 1]"), "{order:?}");
        assert!(pos("cx[0, 1]") < pos("y[0]"), "{order:?}");
        assert!(pos("cx[0, 1]") < pos("z[1]"), "{order:?}");
        let h_positions: Vec<usize> = order
            .iter()
            .enumerate()
            .filter(|(_, n)| *n == "h[1]")
            .map(|(i, _)| i)
            .collect();
        assert!(h_positions[0] < pos("cx[0, 1]") && pos("cx[0, 1]") < h_positions[1]);
        assert!(h_positions[1] < pos("z[1]"), "{order:?}");
        for idx in new {
            assert!(dag.get_instruction(idx).is_some(), "stale index returned");
        }

        // Appending after a substitution still lands at the end.
        dag.apply(Instruction::single_qubit_gate(StandardGate::S, QubitId(1)))
            .unwrap();
        assert_eq!(names(&dag).last().unwrap(), "s[1]");
        dag.verify_integrity().unwrap();
    }

    #[test]
    fn test_substitute_node_rejects_foreign_wires() {
        let mut dag = CircuitDag::new();
        dag.add_qubit(QubitId(0));
        dag.add_qubit(QubitId(1));
        let n = dag
            .apply(Instruction::single_qubit_gate(StandardGate::X, QubitId(0)))
            .unwrap();
        let err = dag.substitute_node(
            n,
            [Instruction::single_qubit_gate(StandardGate::X, QubitId(1))],
        );
        assert!(err.is_err());
        assert_eq!(dag.num_ops(), 1, "failed substitution must not mutate");
    }

    fn block_dag() -> CircuitDag {
        let mut dag = CircuitDag::new();
        for q in 0..3 {
            dag.add_qubit(QubitId(q));
        }
        for c in 0..2 {
            dag.add_clbit(ClbitId(c));
        }
        dag
    }

    fn if_x(cond_clbit: u32, q: u32) -> Instruction {
        Instruction::if_else(
            crate::control_flow::Condition::bit(ClbitId(cond_clbit), true),
            vec![Instruction::single_qubit_gate(StandardGate::X, QubitId(q))],
            vec![],
        )
        .unwrap()
    }

    /// A block conditioned on c0 is ordered after the measurement that
    /// writes c0 and before a later measurement into c0, even though it
    /// acts on a different qubit.
    #[test]
    fn test_block_orders_against_its_condition_clbit() {
        let mut dag = block_dag();
        dag.apply(Instruction::measure(QubitId(0), ClbitId(0)))
            .unwrap();
        // Independent op on another wire, applied after the block in program
        // order but free to commute.
        let blk = dag.apply(if_x(0, 2)).unwrap();
        dag.apply(Instruction::measure(QubitId(1), ClbitId(0)))
            .unwrap();
        dag.verify_integrity().unwrap();
        let order = names(&dag);
        assert_eq!(order, vec!["measure[0]", "if_else[2]", "measure[1]"]);
        // The block node has a clbit edge in from the first measure and out
        // to the second.
        let preds: Vec<_> = dag
            .graph()
            .edges_directed(blk, Direction::Incoming)
            .map(|e| e.weight().wire)
            .collect();
        assert!(preds.contains(&WireId::Clbit(ClbitId(0))));
        assert!(dag.has_control_flow());
        assert_eq!(dag.max_block_depth(), 1);
        assert_eq!(dag.num_ops(), 3);
        assert_eq!(dag.depth(), 3);
    }

    #[test]
    fn test_two_blocks_on_same_clbit_stay_ordered() {
        let mut dag = block_dag();
        dag.apply(if_x(1, 0)).unwrap();
        dag.apply(if_x(1, 2)).unwrap();
        let order: Vec<_> = dag
            .topological_ops()
            .map(|(_, i)| i.qubits.clone())
            .collect();
        assert_eq!(order, vec![vec![QubitId(0)], vec![QubitId(2)]]);
        // They share the clbit wire, so they are not parallel.
        assert_eq!(dag.depth(), 2);
    }

    #[test]
    fn test_hand_built_block_with_wrong_operands_is_rejected() {
        let mut dag = block_dag();
        let mut inst = if_x(0, 2);
        inst.qubits = vec![QubitId(1)];
        let err = dag.apply(inst).unwrap_err();
        assert!(matches!(err, IrError::InvalidControlFlow(_)), "{err}");
        let mut inst = if_x(0, 2);
        inst.clbits = vec![];
        assert!(dag.apply(inst).is_err());
        assert_eq!(dag.num_ops(), 0);
    }

    #[test]
    fn test_block_with_unknown_clbit_is_rejected() {
        let mut dag = block_dag();
        let err = dag.apply(if_x(9, 0)).unwrap_err();
        assert!(matches!(err, IrError::ClbitNotFound { .. }), "{err}");
    }

    #[test]
    fn test_block_serde_roundtrip() {
        let inner = if_x(1, 0);
        let outer = Instruction::if_else(
            crate::control_flow::Condition::register([ClbitId(0), ClbitId(1)], 2).unwrap(),
            vec![inner, Instruction::measure(QubitId(1), ClbitId(1))],
            vec![Instruction::reset(QubitId(2))],
        )
        .unwrap();
        let json = serde_json::to_string(&outer).unwrap();
        let back: Instruction = serde_json::from_str(&json).unwrap();
        assert_eq!(back, outer);
        let mut dag = block_dag();
        dag.apply(back).unwrap();
        dag.verify_integrity().unwrap();
        assert_eq!(dag.max_block_depth(), 2);
    }

    #[test]
    fn test_substitute_block_requires_same_closure() {
        let mut dag = block_dag();
        let n = dag.apply(if_x(0, 2)).unwrap();
        let err = dag.substitute_node(
            n,
            [Instruction::single_qubit_gate(StandardGate::X, QubitId(2))],
        );
        assert!(err.is_err());
        assert_eq!(dag.num_ops(), 1);
    }
}
