//! SABRE routing pass for inserting SWAP gates.
//!
//! Implements the SABRE algorithm (SWAP-based Bidirectional heuristic search)
//! from Li et al., "Tackling the Qubit Mapping Problem for NISQ-Era Quantum
//! Devices" (ASPLOS 2019).
//!
//! Key ideas:
//! - Maintain a "front layer" of executable gates (all dependencies satisfied)
//! - Score candidate SWAPs by how much they reduce the total distance of
//!   front-layer gates, with a lookahead into upcoming gates
//! - Run the algorithm in both forward and reverse direction, keep the
//!   result with fewer SWAPs

use rustc_hash::{FxHashMap, FxHashSet};

use arvak_ir::{CircuitDag, Instruction, QubitId, StandardGate};

use crate::error::{CompileError, CompileResult};
use crate::pass::{Pass, PassKind};
use crate::property::{CouplingMap, Layout, PropertySet};

/// SABRE routing pass.
///
/// Uses the SABRE heuristic to insert fewer SWAP gates than [`BasicRouting`].
/// The algorithm considers a "front layer" of ready gates and a lookahead
/// "extended set" when choosing which SWAP to insert. It runs bidirectionally
/// and keeps the better result.
///
/// [`BasicRouting`]: super::BasicRouting
pub struct SabreRouting {
    /// Weight for the extended set in the cost function (0.0–1.0).
    /// Higher values give more weight to lookahead.
    extended_set_weight: f64,
    /// Maximum size of the extended set (number of gates to look ahead).
    extended_set_size: usize,
}

impl SabreRouting {
    /// Create a new SABRE routing pass with default parameters.
    pub fn new() -> Self {
        Self {
            extended_set_weight: 0.5,
            extended_set_size: 20,
        }
    }

    /// Create a SABRE routing pass with custom parameters.
    pub fn with_params(extended_set_weight: f64, extended_set_size: usize) -> Self {
        Self {
            extended_set_weight,
            extended_set_size,
        }
    }
}

impl Default for SabreRouting {
    fn default() -> Self {
        Self::new()
    }
}

/// A two-qubit gate with its logical qubits and original instruction.
#[derive(Clone)]
struct TwoQubitGate {
    /// Logical qubit operands (control, target).
    q0: QubitId,
    q1: QubitId,
    /// Index in the gate list.
    index: usize,
    /// For each operand, the nearest earlier non-routed op (1q gate,
    /// measure, reset, barrier, ...) on that qubit. The gate may only run
    /// once these are emitted; since an op is emitted only after every
    /// earlier op on its wires, that covers the whole wire history.
    fences: [Option<usize>; 2],
}

/// Emitted physical instructions, final layout and routing SWAPs.
type SabreOutput = (Vec<Instruction>, Layout, Vec<(u32, u32)>);

/// Run one direction of the SABRE algorithm.
///
/// Returns the sequence of emitted instructions (with physical qubit labels)
/// and the number of inserted SWAPs.
#[allow(clippy::too_many_lines)]
fn sabre_pass(
    ops: &[Instruction],
    initial_layout: &Layout,
    coupling_map: &CouplingMap,
    extended_set_weight: f64,
    extended_set_size: usize,
) -> CompileResult<SabreOutput> {
    let mut layout = initial_layout.clone();
    let mut emitted: Vec<Instruction> = Vec::new();
    let mut routing_swaps: Vec<(u32, u32)> = Vec::new();

    // SABRE routes 2q operations and schedules 1q operations and barriers
    // around them; anything else wider would be silently dropped from the
    // output. Fail loudly instead — the default pipeline runs Unroll3q
    // before routing.
    if let Some(wide) = ops
        .iter()
        .find(|inst| inst.is_gate() && inst.qubits.len() >= 3 || inst.is_if_else())
    {
        return Err(CompileError::PassFailed {
            name: "SabreRouting".into(),
            reason: if wide.is_if_else() {
                "internal: if/else block inside a SABRE segment".into()
            } else {
                format!(
                    "cannot route {}-qubit {}; run Unroll3q before routing",
                    wide.qubits.len(),
                    wide.name()
                )
            },
        });
    }

    // Build dependency graph: for each two-qubit gate, track which gates
    // must execute before it (on the same qubit).
    let num_ops = ops.len();

    // For each qubit, track which two-qubit gate indices touch it, in order.
    let mut qubit_gate_list: FxHashMap<QubitId, Vec<usize>> = FxHashMap::default();
    let mut two_qubit_gates: Vec<TwoQubitGate> = Vec::new();
    let mut gate_index_map: Vec<Option<usize>> = vec![None; num_ops];

    // Non-routed ops (1q gates, measure/reset, barriers) are scheduled
    // around the routed gates; track the latest one per qubit so each 2q
    // gate knows which of them must be emitted first.
    let mut last_unrouted: FxHashMap<QubitId, usize> = FxHashMap::default();

    for (i, inst) in ops.iter().enumerate() {
        // Only two-qubit gates are routed; barriers and multi-qubit
        // measurements are scheduled like 1q ops.
        if inst.is_gate() && inst.qubits.len() == 2 {
            let tq_idx = two_qubit_gates.len();
            two_qubit_gates.push(TwoQubitGate {
                q0: inst.qubits[0],
                q1: inst.qubits[1],
                index: i,
                fences: [
                    last_unrouted.get(&inst.qubits[0]).copied(),
                    last_unrouted.get(&inst.qubits[1]).copied(),
                ],
            });
            gate_index_map[i] = Some(tq_idx);
            qubit_gate_list
                .entry(inst.qubits[0])
                .or_default()
                .push(tq_idx);
            qubit_gate_list
                .entry(inst.qubits[1])
                .or_default()
                .push(tq_idx);
        } else {
            for &q in &inst.qubits {
                last_unrouted.insert(q, i);
            }
        }
    }

    if two_qubit_gates.is_empty() {
        // No two-qubit gates — just remap and emit everything.
        for inst in ops {
            let mut remapped = inst.clone();
            remapped.qubits = remapped
                .qubits
                .iter()
                .map(|&q| {
                    let p = layout.get_physical(q).ok_or(CompileError::MissingLayout)?;
                    Ok(QubitId(p))
                })
                .collect::<CompileResult<Vec<_>>>()?;
            emitted.push(remapped);
        }
        return Ok((emitted, layout, routing_swaps));
    }

    // Track which two-qubit gate is "next" on each qubit.
    let mut qubit_gate_cursor: FxHashMap<QubitId, usize> = FxHashMap::default();
    for &q in qubit_gate_list.keys() {
        qubit_gate_cursor.insert(q, 0);
    }

    // Dependencies: a two-qubit gate is "ready" when it is the next gate
    // on both of its qubits.
    let mut resolved = vec![false; two_qubit_gates.len()];

    // Track which original ops have been emitted.
    let mut emitted_ops = vec![false; num_ops];

    // A gate is ready when it is next on both of its qubits and every
    // earlier non-routed op on those qubits (1q gate, barrier, measure —
    // which may itself wait on a clbit dependency) has been emitted.
    let is_gate_ready = |tq_idx: usize,
                         qubit_gate_cursor: &FxHashMap<QubitId, usize>,
                         resolved: &[bool],
                         emitted_ops: &[bool]|
     -> bool {
        if resolved[tq_idx] {
            return false;
        }
        let gate = &two_qubit_gates[tq_idx];
        let cursor_q0 = qubit_gate_cursor.get(&gate.q0).copied().unwrap_or(0);
        let cursor_q1 = qubit_gate_cursor.get(&gate.q1).copied().unwrap_or(0);
        let list_q0 = &qubit_gate_list[&gate.q0];
        let list_q1 = &qubit_gate_list[&gate.q1];
        let fenced = gate.fences.iter().flatten().any(|&j| !emitted_ops[j]);
        !fenced
            && cursor_q0 < list_q0.len()
            && list_q0[cursor_q0] == tq_idx
            && cursor_q1 < list_q1.len()
            && list_q1[cursor_q1] == tq_idx
    };

    // Helper: emit all single-qubit ops, barriers and other non-routed ops
    // that are "ready".
    //
    // An op at position `i` is ready when no unemitted op on any of its
    // qubits appears earlier in the ops list. This avoids the cursor-based
    // approach which can miss 1q gates that appear after a 2q gate on an
    // *independent* qubit in topological order.
    let emit_ready_1q_ops = |emitted: &mut Vec<Instruction>,
                             emitted_ops: &mut [bool],
                             layout: &Layout|
     -> CompileResult<()> {
        for i in 0..num_ops {
            if emitted_ops[i] || gate_index_map[i].is_some() {
                continue;
            }
            let inst = &ops[i];
            // Dependencies run along qubit AND clbit wires: two
            // measurements on different qubits that write the same clbit
            // must keep their order (the last write wins).
            let blocked = (0..i).any(|j| {
                !emitted_ops[j]
                    && (inst.qubits.iter().any(|q| ops[j].qubits.contains(q))
                        || inst.clbits.iter().any(|c| ops[j].clbits.contains(c)))
            });
            if blocked {
                continue;
            }
            let mut remapped = inst.clone();
            remapped.qubits = remapped
                .qubits
                .iter()
                .map(|&q| {
                    let p = layout.get_physical(q).ok_or(CompileError::MissingLayout)?;
                    Ok(QubitId(p))
                })
                .collect::<CompileResult<Vec<_>>>()?;
            emitted.push(remapped);
            emitted_ops[i] = true;
        }
        Ok(())
    };

    // Emit leading 1q ops and barriers first, so that a barrier at the
    // start of the circuit does not keep the gates behind it out of the
    // initial front layer.
    emit_ready_1q_ops(&mut emitted, &mut emitted_ops, &layout)?;

    // Build initial front layer.
    let mut front_layer: Vec<usize> = Vec::new();
    for tq_idx in 0..two_qubit_gates.len() {
        if is_gate_ready(tq_idx, &qubit_gate_cursor, &resolved, &emitted_ops) {
            front_layer.push(tq_idx);
        }
    }

    // Oscillation / termination protection.
    //
    // Plain min-score SWAP selection can cycle: the best SWAP of one
    // iteration is undone by the best SWAP of the next, forever (observed
    // on Qrisp ripple-carry adders, see tests/sabre_termination.rs).
    // Two counter-measures, following the SABRE literature:
    //  * a decay penalty on recently swapped qubits breaks score ties and
    //    discourages immediate undo;
    //  * a stagnation escape guarantees progress: after too many SWAPs
    //    without executing a single gate, the first front-layer gate is
    //    routed greedily along the shortest path.
    const DECAY_STEP: f64 = 0.01;
    let mut decay: Vec<f64> = vec![1.0; coupling_map.num_qubits() as usize];
    let mut swaps_since_progress: usize = 0;
    let escape_threshold = (coupling_map.num_qubits() as usize).max(8) * 2;

    // Main loop.
    while !front_layer.is_empty() {
        // Emit any ready single-qubit ops.
        emit_ready_1q_ops(&mut emitted, &mut emitted_ops, &layout)?;

        let mut progressed = false;

        // Try to execute gates in the front layer that are already adjacent.
        let mut executed_any = true;
        while executed_any {
            executed_any = false;
            let mut remaining_front: Vec<usize> = Vec::new();
            for &tq_idx in &front_layer {
                let gate = &two_qubit_gates[tq_idx];
                let p0 = layout
                    .get_physical(gate.q0)
                    .ok_or(CompileError::MissingLayout)?;
                let p1 = layout
                    .get_physical(gate.q1)
                    .ok_or(CompileError::MissingLayout)?;

                if coupling_map.is_connected(p0, p1) {
                    // Execute this gate.
                    let mut remapped = ops[gate.index].clone();
                    remapped.qubits = vec![QubitId(p0), QubitId(p1)];
                    emitted.push(remapped);
                    emitted_ops[gate.index] = true;

                    // Mark resolved and advance cursors.
                    resolved[tq_idx] = true;
                    if let Some(c) = qubit_gate_cursor.get_mut(&gate.q0) {
                        *c += 1;
                    }
                    if let Some(c) = qubit_gate_cursor.get_mut(&gate.q1) {
                        *c += 1;
                    }
                    executed_any = true;
                    progressed = true;
                } else {
                    remaining_front.push(tq_idx);
                }
            }
            front_layer = remaining_front;

            // After resolving some gates, emit any 1q ops that are now
            // unblocked. This is critical: without this, 1q gates that
            // become ready between successive 2q executions (e.g., H(q1)
            // freed by CX(q0,q1)) would be deferred past the next 2q gate
            // (e.g., CX(q1,q2)), violating the original dependency order.
            if executed_any {
                emit_ready_1q_ops(&mut emitted, &mut emitted_ops, &layout)?;
            }

            // After resolving some gates, new gates may become ready.
            if executed_any {
                for tq_idx in 0..two_qubit_gates.len() {
                    if !resolved[tq_idx]
                        && !front_layer.contains(&tq_idx)
                        && is_gate_ready(tq_idx, &qubit_gate_cursor, &resolved, &emitted_ops)
                    {
                        front_layer.push(tq_idx);
                    }
                }
            }
        }

        // If the front layer is empty, we're done — unless emitting
        // non-routed ops just released fenced gates.
        if front_layer.is_empty() {
            emit_ready_1q_ops(&mut emitted, &mut emitted_ops, &layout)?;
            front_layer = (0..two_qubit_gates.len())
                .filter(|&t| is_gate_ready(t, &qubit_gate_cursor, &resolved, &emitted_ops))
                .collect();
            if front_layer.is_empty() {
                break;
            }
            continue;
        }

        if progressed {
            decay.fill(1.0);
            swaps_since_progress = 0;
        }

        // Stagnation escape: too many SWAPs without executing any gate
        // means the heuristic is oscillating. Route the first front-layer
        // gate greedily along the shortest path — that guarantees it
        // executes on the next iteration, so the loop always terminates.
        if swaps_since_progress >= escape_threshold {
            let gate = &two_qubit_gates[front_layer[0]];
            let p0 = layout
                .get_physical(gate.q0)
                .ok_or(CompileError::MissingLayout)?;
            let p1 = layout
                .get_physical(gate.q1)
                .ok_or(CompileError::MissingLayout)?;
            let path = coupling_map
                .shortest_path(p0, p1)
                .ok_or(CompileError::RoutingFailed {
                    qubit1: p0,
                    qubit2: p1,
                })?;
            for w in path.windows(2).take(path.len().saturating_sub(2)) {
                emitted.push(Instruction::two_qubit_gate(
                    StandardGate::Swap,
                    QubitId(w[0]),
                    QubitId(w[1]),
                ));
                layout.swap(w[0], w[1]);
                routing_swaps.push((w[0], w[1]));
            }
            decay.fill(1.0);
            swaps_since_progress = 0;
            continue;
        }

        // Build the extended set: next gates after the front layer.
        let mut extended_set: Vec<usize> = Vec::new();
        {
            let front_set: FxHashSet<usize> = front_layer.iter().copied().collect();
            for tq_idx in 0..two_qubit_gates.len() {
                if !resolved[tq_idx]
                    && !front_set.contains(&tq_idx)
                    && extended_set.len() < extended_set_size
                {
                    // Check if this gate depends only on front-layer or resolved gates.
                    let gate = &two_qubit_gates[tq_idx];
                    let q0_next = qubit_gate_cursor.get(&gate.q0).copied().unwrap_or(0);
                    let q1_next = qubit_gate_cursor.get(&gate.q1).copied().unwrap_or(0);
                    let q0_list = qubit_gate_list.get(&gate.q0);
                    let q1_list = qubit_gate_list.get(&gate.q1);

                    let q0_close = q0_list.is_none_or(|list| {
                        q0_next < list.len() && {
                            let blocking = list[q0_next];
                            front_set.contains(&blocking) || blocking == tq_idx
                        }
                    });
                    let q1_close = q1_list.is_none_or(|list| {
                        q1_next < list.len() && {
                            let blocking = list[q1_next];
                            front_set.contains(&blocking) || blocking == tq_idx
                        }
                    });

                    if q0_close || q1_close {
                        extended_set.push(tq_idx);
                    }
                }
            }
        }

        // Score each candidate SWAP and pick the best.
        // Candidates: any SWAP on an edge where at least one endpoint
        // has a mapped qubit involved in a front-layer gate.
        let mut best_swap: Option<(u32, u32)> = None;
        let mut best_score = f64::MAX;

        // Collect physical qubits involved in front-layer gates.
        let mut front_physical: FxHashSet<u32> = FxHashSet::default();
        for &tq_idx in &front_layer {
            let gate = &two_qubit_gates[tq_idx];
            if let Some(p) = layout.get_physical(gate.q0) {
                front_physical.insert(p);
            }
            if let Some(p) = layout.get_physical(gate.q1) {
                front_physical.insert(p);
            }
        }

        // Evaluate candidate SWAPs.
        for &phys in &front_physical {
            for neighbor in coupling_map.neighbors(phys) {
                // Score = front_layer_cost + weight * extended_set_cost
                // after applying this candidate SWAP.

                // Tentatively swap in layout.
                let mut trial_layout = layout.clone();
                trial_layout.swap(phys, neighbor);

                let front_cost: f64 = front_layer
                    .iter()
                    .map(|&tq_idx| {
                        let gate = &two_qubit_gates[tq_idx];
                        let p0 = trial_layout.get_physical(gate.q0).unwrap_or(0);
                        let p1 = trial_layout.get_physical(gate.q1).unwrap_or(0);
                        f64::from(coupling_map.distance(p0, p1).unwrap_or(u32::MAX))
                    })
                    .sum();

                let extended_cost: f64 = extended_set
                    .iter()
                    .map(|&tq_idx| {
                        let gate = &two_qubit_gates[tq_idx];
                        let p0 = trial_layout.get_physical(gate.q0).unwrap_or(0);
                        let p1 = trial_layout.get_physical(gate.q1).unwrap_or(0);
                        f64::from(coupling_map.distance(p0, p1).unwrap_or(u32::MAX))
                    })
                    .sum();

                // The decay penalty on recently swapped qubits breaks the
                // exact score ties that cause SWAP/un-SWAP oscillation.
                let score = (front_cost + extended_set_weight * extended_cost)
                    * decay[phys as usize]
                    * decay[neighbor as usize];

                if score < best_score {
                    best_score = score;
                    best_swap = Some((phys, neighbor));
                }
            }
        }

        // Apply the best SWAP.
        let (sp1, sp2) = best_swap.ok_or(CompileError::PassFailed {
            name: "SabreRouting".into(),
            reason: "no valid SWAP candidate found".into(),
        })?;

        emitted.push(Instruction::two_qubit_gate(
            StandardGate::Swap,
            QubitId(sp1),
            QubitId(sp2),
        ));
        layout.swap(sp1, sp2);
        routing_swaps.push((sp1, sp2));
        decay[sp1 as usize] += DECAY_STEP;
        decay[sp2 as usize] += DECAY_STEP;
        swaps_since_progress += 1;
    }

    // Emit any remaining ops (1q gates after the last 2q gate on their qubit).
    emit_ready_1q_ops(&mut emitted, &mut emitted_ops, &layout)?;

    // Never return a circuit with ops silently missing.
    let unscheduled = emitted_ops.iter().filter(|&&done| !done).count();
    if unscheduled > 0 {
        return Err(CompileError::PassFailed {
            name: "SabreRouting".into(),
            reason: format!("{unscheduled} operation(s) could not be scheduled"),
        });
    }

    Ok((emitted, layout, routing_swaps))
}

/// Route a sequence that may contain `if`/`else` blocks.
///
/// Blocks are routing fences: the straight-line segments between them are
/// routed with [`sabre_pass`] (which may reorder independent ops within a
/// segment), and each block is emitted strictly between the segment before
/// and the segment after, so a block can never be reordered against the
/// measurement that feeds it. Bodies are routed recursively from the layout
/// at block entry and closed by a SWAP network restoring it.
fn sabre_route_seq(
    ops: &[Instruction],
    layout: &mut Layout,
    coupling_map: &CouplingMap,
    extended_set_weight: f64,
    extended_set_size: usize,
) -> CompileResult<crate::control_flow::RoutedSeq> {
    let mut out = Vec::with_capacity(ops.len());
    let mut swaps = Vec::new();
    let mut segment: Vec<Instruction> = Vec::new();
    let flush = |segment: &mut Vec<Instruction>,
                 layout: &mut Layout,
                 out: &mut Vec<Instruction>,
                 swaps: &mut Vec<(u32, u32)>|
     -> CompileResult<()> {
        if segment.is_empty() {
            return Ok(());
        }
        let (emitted, new_layout, seg_swaps) = sabre_pass(
            segment,
            layout,
            coupling_map,
            extended_set_weight,
            extended_set_size,
        )?;
        *layout = new_layout;
        out.extend(emitted);
        swaps.extend(seg_swaps);
        segment.clear();
        Ok(())
    };
    for inst in ops {
        if inst.is_if_else() {
            flush(&mut segment, layout, &mut out, &mut swaps)?;
            let routed =
                crate::control_flow::route_block(inst, layout, coupling_map, &mut |body, l| {
                    sabre_route_seq(
                        body,
                        l,
                        coupling_map,
                        extended_set_weight,
                        extended_set_size,
                    )
                })?;
            out.push(routed);
        } else {
            segment.push(inst.clone());
        }
    }
    flush(&mut segment, layout, &mut out, &mut swaps)?;
    Ok((out, swaps))
}

impl Pass for SabreRouting {
    fn name(&self) -> &'static str {
        "SabreRouting"
    }

    fn kind(&self) -> PassKind {
        PassKind::Transformation
    }

    #[allow(clippy::similar_names)]
    fn run(&self, dag: &mut CircuitDag, properties: &mut PropertySet) -> CompileResult<()> {
        let coupling_map = properties
            .coupling_map
            .as_ref()
            .ok_or(CompileError::MissingCouplingMap)?;

        let layout = properties
            .layout
            .as_ref()
            .ok_or(CompileError::MissingLayout)?;

        // Clone the initial layout (L0) before borrowing expires.
        // Needed for correct layout tracking when reverse direction wins.
        let layout_l0 = layout.clone();

        // Collect all instructions in topological order.
        let ops: Vec<Instruction> = dag
            .topological_ops()
            .map(|(_, inst)| inst.clone())
            .collect();

        // Run the forward pass only.
        //
        // Note: the original SABRE paper describes a bidirectional approach
        // (forward + reverse, pick best), but the reverse direction requires
        // careful layout tracking (the reversed circuit's initial_layout and
        // final layout are different from the forward pass). For correctness,
        // we use only the forward pass. The forward heuristic with lookahead
        // already produces good results.
        let mut fwd_layout = layout_l0.clone();
        let (chosen_ops, _fwd_swaps) = sabre_route_seq(
            &ops,
            &mut fwd_layout,
            coupling_map,
            self.extended_set_weight,
            self.extended_set_size,
        )?;

        let new_initial = layout_l0.clone();
        let new_final = fwd_layout;

        // Build the new DAG with physical qubit wires spanning the whole
        // device, so the circuit's qubit count stays consistent with the
        // highest referenced physical index (emitters declare `qubit[n]`).
        let mut new_dag = CircuitDag::new();
        for p in 0..coupling_map.num_qubits() {
            new_dag.add_qubit(QubitId(p));
        }
        let mut clbits: Vec<_> = dag.clbits().collect();
        clbits.sort_unstable();
        for clbit in clbits {
            new_dag.add_clbit(clbit);
        }

        for inst in chosen_ops {
            new_dag.apply(inst).map_err(CompileError::Ir)?;
        }

        new_dag.set_global_phase(dag.global_phase());
        new_dag.set_level(dag.level());
        *dag = new_dag;

        // Update layouts.
        properties.initial_layout = Some(new_initial);
        properties.layout = Some(new_final);

        Ok(())
    }

    fn should_run(&self, _dag: &CircuitDag, properties: &PropertySet) -> bool {
        properties.coupling_map.is_some() && properties.layout.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::passes::TrivialLayout;
    use crate::property::{BasisGates, CouplingMap};
    use arvak_ir::{Circuit, InstructionKind, QubitId};

    /// Helper: count SWAP gates in a DAG.
    fn count_swaps(dag: &CircuitDag) -> usize {
        dag.topological_ops()
            .filter(
                |(_, inst)| matches!(&inst.kind, InstructionKind::Gate(g) if g.name() == "swap"),
            )
            .count()
    }

    /// Helper: verify all two-qubit gates act on adjacent physical qubits.
    fn assert_all_adjacent(dag: &CircuitDag, coupling_map: &CouplingMap) {
        for (_, inst) in dag.topological_ops() {
            if inst.qubits.len() == 2 {
                assert!(
                    coupling_map.is_connected(inst.qubits[0].0, inst.qubits[1].0),
                    "two-qubit gate {} on non-adjacent physical qubits ({}, {})",
                    match &inst.kind {
                        InstructionKind::Gate(g) => g.name().to_string(),
                        _ => "unknown".into(),
                    },
                    inst.qubits[0].0,
                    inst.qubits[1].0,
                );
            }
        }
    }

    /// Helper: count gates of a given name.
    fn count_gates(dag: &CircuitDag, name: &str) -> usize {
        dag.topological_ops()
            .filter(|(_, inst)| matches!(&inst.kind, InstructionKind::Gate(g) if g.name() == name))
            .count()
    }

    #[test]
    fn test_sabre_adjacent_no_swap() {
        // CX on adjacent qubits (q0, q1) on linear(5) — no SWAP needed.
        let mut circuit = Circuit::with_size("test", 2, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(1)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(count_swaps(&dag), 0, "no SWAPs needed for adjacent qubits");
        assert_eq!(count_gates(&dag, "h"), 1, "H gate preserved");
        assert_eq!(count_gates(&dag, "cx"), 1, "CX gate preserved");
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_distance_2() {
        // CX on q0, q2 on linear(5) — distance 2, needs exactly 1 SWAP.
        let mut circuit = Circuit::with_size("test", 3, 0);
        circuit.cx(QubitId(0), QubitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        // Must have exactly 1 SWAP to bring them adjacent.
        assert_eq!(
            count_swaps(&dag),
            1,
            "expected 1 SWAP for distance-2 qubits"
        );
        assert_eq!(count_gates(&dag, "cx"), 1, "CX gate preserved");
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_distance_3() {
        // CX on q0, q3 on linear(5) — distance 3, needs 2 SWAPs.
        let mut circuit = Circuit::with_size("test", 4, 0);
        circuit.cx(QubitId(0), QubitId(3)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(
            count_swaps(&dag),
            2,
            "expected 2 SWAPs for distance-3 qubits"
        );
        assert_eq!(count_gates(&dag, "cx"), 1, "CX gate preserved");
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_fewer_swaps_than_basic() {
        // Circuit with multiple CX gates — SABRE should use the same or
        // fewer SWAPs than BasicRouting because the lookahead prevents
        // greedy local decisions that cause downstream problems.
        //
        // On linear(5): CX(0,4), CX(1,3), CX(0,2)
        // BasicRouting processes greedily: 3+1+? SWAPs
        // SABRE can reuse layout changes from earlier SWAPs.
        let mut circuit = Circuit::with_size("test", 5, 0);
        circuit.cx(QubitId(0), QubitId(4)).unwrap();
        circuit.cx(QubitId(1), QubitId(3)).unwrap();
        circuit.cx(QubitId(0), QubitId(2)).unwrap();
        let mut dag_sabre = circuit.dag().clone();
        let mut dag_basic = circuit.into_dag();

        // Run BasicRouting.
        let mut props_basic =
            PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag_basic, &mut props_basic).unwrap();
        crate::passes::BasicRouting
            .run(&mut dag_basic, &mut props_basic)
            .unwrap();
        let basic_swaps = count_swaps(&dag_basic);

        // Run SabreRouting.
        let mut props_sabre =
            PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag_sabre, &mut props_sabre).unwrap();
        SabreRouting::new()
            .run(&mut dag_sabre, &mut props_sabre)
            .unwrap();
        let sabre_swaps = count_swaps(&dag_sabre);

        // SABRE should use at most as many SWAPs as BasicRouting.
        assert!(
            sabre_swaps <= basic_swaps,
            "SABRE ({sabre_swaps} SWAPs) should be <= BasicRouting ({basic_swaps} SWAPs)"
        );

        // Both must produce correct (adjacent) output.
        assert_all_adjacent(&dag_basic, props_basic.coupling_map.as_ref().unwrap());
        assert_all_adjacent(&dag_sabre, props_sabre.coupling_map.as_ref().unwrap());

        // Both must preserve all 3 CX gates.
        assert_eq!(count_gates(&dag_basic, "cx"), 3);
        assert_eq!(count_gates(&dag_sabre, "cx"), 3);
    }

    #[test]
    fn test_sabre_preserves_single_qubit_gates() {
        // Circuit with H + CX(non-adjacent) + Z — all gates must be preserved.
        let mut circuit = Circuit::with_size("test", 3, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(2)).unwrap();
        circuit.z(QubitId(1)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(count_gates(&dag, "h"), 1, "H gate preserved");
        assert_eq!(count_gates(&dag, "cx"), 1, "CX gate preserved");
        assert_eq!(count_gates(&dag, "z"), 1, "Z gate preserved");
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_no_two_qubit_gates() {
        // Circuit with only single-qubit gates — no SWAPs needed.
        let mut circuit = Circuit::with_size("test", 3, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.x(QubitId(1)).unwrap();
        circuit.z(QubitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(count_swaps(&dag), 0);
        assert_eq!(dag.num_ops(), 3);
    }

    #[test]
    fn test_sabre_star_topology() {
        // Star topology: center q0 connected to all others.
        // CX(1,2) requires routing through center.
        let mut circuit = Circuit::with_size("test", 3, 0);
        circuit.cx(QubitId(1), QubitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::star(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        // Star: 1-0, 2-0 => distance(1,2)=2, need 1 SWAP.
        assert_eq!(count_swaps(&dag), 1);
        assert_eq!(count_gates(&dag, "cx"), 1);
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_full_connectivity_no_swaps() {
        // Full connectivity — no SWAPs ever needed.
        let mut circuit = Circuit::with_size("test", 4, 0);
        circuit.cx(QubitId(0), QubitId(3)).unwrap();
        circuit.cx(QubitId(1), QubitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::full(4), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(count_swaps(&dag), 0);
        assert_eq!(count_gates(&dag, "cx"), 2);
    }

    #[test]
    fn test_sabre_with_measurements() {
        // Circuit with measurements — must be preserved through routing.
        let mut circuit = Circuit::with_size("test", 3, 3);
        circuit.cx(QubitId(0), QubitId(2)).unwrap();
        circuit.measure(QubitId(0), arvak_ir::ClbitId(0)).unwrap();
        circuit.measure(QubitId(2), arvak_ir::ClbitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        let measure_count = dag
            .topological_ops()
            .filter(|(_, inst)| inst.is_measure())
            .count();
        assert_eq!(measure_count, 2, "measurements preserved");
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_ghz_circuit() {
        // GHZ(5) on linear(5): H(0), CX(0,1), CX(1,2), CX(2,3), CX(3,4)
        // All CX pairs are adjacent on linear topology — no SWAPs needed.
        let circuit = Circuit::ghz(5).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(
            count_swaps(&dag),
            0,
            "GHZ on matching topology needs 0 SWAPs"
        );
        assert_eq!(count_gates(&dag, "h"), 1);
        assert_eq!(count_gates(&dag, "cx"), 4);
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    #[test]
    fn test_sabre_ghz_on_star_needs_swaps() {
        // GHZ(4) on star(5): H(0), CX(0,1), CX(1,2), CX(2,3)
        // Star: 0 is center. CX(1,2) and CX(2,3) are not adjacent — need SWAPs.
        let circuit = Circuit::ghz(4).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(CouplingMap::star(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert!(count_swaps(&dag) > 0, "GHZ on star topology needs SWAPs");
        assert_eq!(count_gates(&dag, "cx"), 3, "all CX gates preserved");
        assert_all_adjacent(&dag, props.coupling_map.as_ref().unwrap());
    }

    // ====================================================================
    // MQT-inspired: grid topology routing
    // (MQT test_heuristic: tests on real IBM topologies with grid structure)
    // ====================================================================

    #[test]
    fn test_sabre_grid_2x3() {
        // 2×3 grid (6 qubits):
        //  0 - 1 - 2
        //  |   |   |
        //  3 - 4 - 5
        let grid = CouplingMap::from_edge_list(
            6,
            &[(0, 1), (1, 2), (3, 4), (4, 5), (0, 3), (1, 4), (2, 5)],
        );

        // CX(0,5): diagonal, distance 2 on grid.
        let mut circuit = Circuit::with_size("test", 6, 0);
        circuit.cx(QubitId(0), QubitId(5)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(grid.clone(), BasisGates::ibm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert!(
            count_swaps(&dag) >= 1,
            "Grid routing needs SWAPs for diagonal qubits"
        );
        assert_eq!(count_gates(&dag, "cx"), 1, "CX gate preserved");
        assert_all_adjacent(&dag, &grid);
    }

    #[test]
    fn test_sabre_grid_adjacent_no_swap() {
        // Adjacent qubits on grid need no SWAPs.
        let grid = CouplingMap::from_edge_list(
            6,
            &[(0, 1), (1, 2), (3, 4), (4, 5), (0, 3), (1, 4), (2, 5)],
        );

        // CX(0,3) and CX(1,4): both adjacent on grid, no SWAPs.
        let mut circuit = Circuit::with_size("test", 6, 0);
        circuit.cx(QubitId(0), QubitId(3)).unwrap();
        circuit.cx(QubitId(1), QubitId(4)).unwrap();
        let mut dag = circuit.into_dag();

        let mut props = PropertySet::new().with_target(grid.clone(), BasisGates::ibm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        assert_eq!(count_swaps(&dag), 0, "Adjacent grid qubits need no SWAPs");
        assert_all_adjacent(&dag, &grid);
    }

    // ====================================================================
    // MQT-inspired: all 2q gates adjacent after routing (architecture constraint)
    // (MQT test_heuristic: layout validity verification)
    // ====================================================================

    #[test]
    fn test_sabre_multi_cx_all_adjacent() {
        // Complex circuit with many distant CX gates.
        // After routing, every 2q gate must be on adjacent physical qubits.
        let mut circuit = Circuit::with_size("test", 5, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(4)).unwrap();
        circuit.cx(QubitId(1), QubitId(3)).unwrap();
        circuit.cx(QubitId(2), QubitId(4)).unwrap();
        circuit.cx(QubitId(0), QubitId(3)).unwrap();
        let mut dag = circuit.into_dag();

        let coupling = CouplingMap::linear(5);
        let mut props = PropertySet::new().with_target(coupling.clone(), BasisGates::ibm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        // The core invariant: every 2q gate acts on adjacent physical qubits.
        assert_all_adjacent(&dag, &coupling);
        assert_eq!(count_gates(&dag, "cx"), 4, "all CX gates preserved");
    }
}
