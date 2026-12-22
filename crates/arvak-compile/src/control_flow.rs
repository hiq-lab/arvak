//! Shared control-flow machinery for compiler passes.
//!
//! Every pass treats an `if`/`else` block as an opaque barrier at the outer
//! level (it is a single DAG node wired onto every qubit and clbit it reads
//! or writes) and transforms the bodies by recursion through this module,
//! so there is exactly one recursion implementation:
//!
//! - [`map_blocks`] rebuilds a DAG, replacing each direct child block by one
//!   whose bodies were transformed by a closure;
//! - [`run_on_blocks`] runs a pass on every body (the pass itself recurses
//!   further when it calls `run_on_blocks` again);
//! - [`for_each_body`] visits every body DAG (read-only, all depths);
//! - [`route_block`] routes a block's bodies from the entry layout and
//!   closes each body with a SWAP network restoring that layout.
//!
//! A global phase produced inside a body is dropped: the branch is selected
//! by a classical value, so a phase on one branch is unobservable, and it
//! must never be folded into the outer circuit's phase (which would apply
//! to both branches).

use arvak_ir::{Branch, CircuitDag, IfElse, Instruction, InstructionKind, QubitId, StandardGate};

use crate::error::{CompileError, CompileResult};
use crate::pass::Pass;
use crate::property::{CouplingMap, Layout, PropertySet};

/// An empty DAG with the same wires, global phase and level as `dag`.
pub(crate) fn empty_like(dag: &CircuitDag) -> CircuitDag {
    let mut new_dag = CircuitDag::new();
    let mut qubits: Vec<_> = dag.qubits().collect();
    qubits.sort_unstable();
    for q in qubits {
        new_dag.add_qubit(q);
    }
    let mut clbits: Vec<_> = dag.clbits().collect();
    clbits.sort_unstable();
    for c in clbits {
        new_dag.add_clbit(c);
    }
    new_dag.set_global_phase(dag.global_phase());
    new_dag.set_level(dag.level());
    new_dag
}

/// Instructions of a DAG in program order.
pub(crate) fn ops_of(dag: &CircuitDag) -> Vec<Instruction> {
    dag.topological_ops().map(|(_, i)| i.clone()).collect()
}

/// Transform both bodies of one block with `f`.
///
/// Each body becomes a DAG whose wires are the block's operands; `f` runs on
/// it; the result is read back in program order with its global phase
/// dropped. The block itself is always kept, even if its bodies become
/// empty: passes never create, delete, merge or reorder blocks, which is
/// what lets `VerifyCompilation` compare branch projections one to one.
pub(crate) fn map_block(
    inst: &Instruction,
    f: &mut dyn FnMut(&mut CircuitDag) -> CompileResult<()>,
) -> CompileResult<Instruction> {
    let InstructionKind::IfElse(block) = &inst.kind else {
        return Ok(inst.clone());
    };
    let mut new_block = IfElse::new(block.condition.clone(), vec![], vec![]);
    for branch in [Branch::True, Branch::False] {
        if block.body(branch).is_empty() {
            continue;
        }
        let mut body = block.body_dag(branch, &inst.qubits, &inst.clbits)?;
        f(&mut body)?;
        *new_block.body_mut(branch) = ops_of(&body);
    }
    Ok(Instruction::from_if_else(new_block)?)
}

/// Rebuild `dag`, replacing every direct child block by one whose bodies
/// were transformed by `f` (see [`map_block`]). A no-op for DAGs without
/// control flow.
pub(crate) fn map_blocks(
    dag: &mut CircuitDag,
    f: &mut dyn FnMut(&mut CircuitDag) -> CompileResult<()>,
) -> CompileResult<()> {
    if !dag.has_control_flow() {
        return Ok(());
    }
    let mut new_dag = empty_like(dag);
    for (_, inst) in dag.topological_ops() {
        if inst.is_if_else() {
            new_dag.apply(map_block(inst, f)?)?;
        } else {
            new_dag.apply(inst.clone())?;
        }
    }
    *dag = new_dag;
    Ok(())
}

/// Properties visible inside a body: the target (coupling map, basis), but
/// no layout (bodies are routed by the routing passes themselves).
pub(crate) fn body_properties(props: &PropertySet) -> PropertySet {
    let mut body = PropertySet::new();
    body.coupling_map.clone_from(&props.coupling_map);
    body.basis_gates.clone_from(&props.basis_gates);
    body
}

/// Run `pass` on every body of every direct child block of `dag`. The pass
/// recurses into nested blocks by calling this again from its own `run`.
pub(crate) fn run_on_blocks(
    pass: &dyn Pass,
    dag: &mut CircuitDag,
    props: &PropertySet,
) -> CompileResult<()> {
    if !dag.has_control_flow() {
        return Ok(());
    }
    map_blocks(dag, &mut |body| {
        let mut body_props = body_properties(props);
        pass.run(body, &mut body_props)
    })
}

/// Visit every body DAG of every block in `dag`, at all nesting depths
/// (outer bodies before the bodies nested in them).
pub(crate) fn for_each_body(
    dag: &CircuitDag,
    f: &mut dyn FnMut(&CircuitDag) -> CompileResult<()>,
) -> CompileResult<()> {
    for (_, inst) in dag.topological_ops() {
        if let InstructionKind::IfElse(block) = &inst.kind {
            for branch in [Branch::True, Branch::False] {
                if block.body(branch).is_empty() {
                    continue;
                }
                let body = block.body_dag(branch, &inst.qubits, &inst.clbits)?;
                f(&body)?;
                for_each_body(&body, f)?;
            }
        }
    }
    Ok(())
}

/// Fail with `PassFailed` if `dag` contains control flow (for passes that
/// do not support it).
pub(crate) fn reject_control_flow(dag: &CircuitDag, pass: &str) -> CompileResult<()> {
    if dag.has_control_flow() {
        return Err(CompileError::PassFailed {
            name: pass.into(),
            reason: format!("classical control flow (if/else) is not supported by {pass}"),
        });
    }
    Ok(())
}

/// Result of routing one straight-line sequence: the physical instructions
/// and the routing SWAPs inserted at this level (not inside nested blocks),
/// in order.
pub(crate) type RoutedSeq = (Vec<Instruction>, Vec<(u32, u32)>);

/// Route a block whose operands are still logical.
///
/// Each body is routed by `route_body` starting from a clone of `layout`
/// (the layout at block entry) and then closed by a SWAP network on
/// coupling-map edges that restores `layout`, so both branches exit with
/// the layout they entered with and everything after the block is
/// independent of the branch taken. The restore network is the shorter of
/// the reversed routing SWAPs of the body and the token-swapping network
/// [`CouplingMap::permutation_swaps`]; both are exact.
///
/// The block is kept even if both bodies are empty (see [`map_block`]).
pub(crate) fn route_block(
    inst: &Instruction,
    layout: &Layout,
    coupling_map: &CouplingMap,
    route_body: &mut dyn FnMut(&[Instruction], &mut Layout) -> CompileResult<RoutedSeq>,
) -> CompileResult<Instruction> {
    let InstructionKind::IfElse(block) = &inst.kind else {
        return Err(CompileError::PassFailed {
            name: "routing".into(),
            reason: "route_block called on a non-block instruction".into(),
        });
    };
    let mut routed = IfElse::new(block.condition.clone(), vec![], vec![]);
    for branch in [Branch::True, Branch::False] {
        let body = block.body(branch);
        if body.is_empty() {
            continue;
        }
        let mut body_layout = layout.clone();
        let (mut ops, swaps) = route_body(body, &mut body_layout)?;
        let restore = restore_network(coupling_map, &body_layout, layout, &swaps)?;
        for (a, b) in restore {
            ops.push(Instruction::two_qubit_gate(
                StandardGate::Swap,
                QubitId(a),
                QubitId(b),
            ));
        }
        *routed.body_mut(branch) = ops;
    }
    Ok(Instruction::from_if_else(routed)?)
}

/// SWAPs (on coupling edges) that move every logical qubit from its
/// position in `from` to its position in `to`.
fn restore_network(
    coupling_map: &CouplingMap,
    from: &Layout,
    to: &Layout,
    body_swaps: &[(u32, u32)],
) -> CompileResult<Vec<(u32, u32)>> {
    if layouts_equal(from, to) {
        return Ok(vec![]);
    }
    let reversed: Vec<(u32, u32)> = body_swaps.iter().rev().copied().collect();
    let token = coupling_map.permutation_swaps(from, to)?;
    let best = if token.len() < reversed.len() || !reproduces(from, to, &reversed) {
        token
    } else {
        reversed
    };
    if !reproduces(from, to, &best) {
        return Err(CompileError::PassFailed {
            name: "routing".into(),
            reason: "internal: restore network does not reproduce the entry layout".into(),
        });
    }
    Ok(best)
}

fn layouts_equal(a: &Layout, b: &Layout) -> bool {
    a.len() == b.len() && a.iter().all(|(l, p)| b.get_physical(l) == Some(p))
}

fn reproduces(from: &Layout, to: &Layout, swaps: &[(u32, u32)]) -> bool {
    let mut l = from.clone();
    for &(a, b) in swaps {
        l.swap(a, b);
    }
    layouts_equal(&l, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arvak_ir::{Circuit, ClbitId, Condition};

    #[test]
    fn map_blocks_drops_body_phase_and_keeps_emptied_blocks() {
        let mut c = Circuit::with_size("c", 2, 1);
        c.if_then(Condition::bit(ClbitId(0), true), |b| {
            b.x(QubitId(0))?;
            Ok(())
        })
        .unwrap();
        c.h(QubitId(1)).unwrap();
        let mut dag = c.into_dag();
        dag.set_global_phase(0.25);
        // Replace each body's content by nothing but a phase change.
        map_blocks(&mut dag, &mut |body| {
            *body = empty_like(body);
            body.set_global_phase(1.0);
            Ok(())
        })
        .unwrap();
        // The block stays (passes never delete blocks), now without qubits.
        assert!(dag.has_control_flow());
        assert_eq!(dag.num_ops(), 2);
        let blk = dag
            .topological_ops()
            .find(|(_, i)| i.is_if_else())
            .unwrap()
            .1
            .clone();
        assert!(blk.qubits.is_empty());
        assert_eq!(blk.clbits, vec![ClbitId(0)]);
        assert!(
            (dag.global_phase() - 0.25).abs() < 1e-15,
            "body phase dropped"
        );
    }

    #[test]
    fn route_block_restores_entry_layout() {
        let cmap = CouplingMap::linear(5);
        let layout = Layout::trivial(5);
        let inst = Instruction::if_else(
            Condition::bit(ClbitId(0), true),
            vec![Instruction::two_qubit_gate(
                StandardGate::CX,
                QubitId(0),
                QubitId(3),
            )],
            vec![],
        )
        .unwrap();
        let routed = route_block(&inst, &layout, &cmap, &mut |body, l| {
            // Minimal router: bubble q0 next to its partner.
            let mut out = vec![];
            let mut swaps = vec![];
            for op in body {
                let p0 = l.get_physical(op.qubits[0]).unwrap();
                let p1 = l.get_physical(op.qubits[1]).unwrap();
                let path = cmap.shortest_path(p0, p1).unwrap();
                for w in path.windows(2).take(path.len() - 2) {
                    out.push(Instruction::two_qubit_gate(
                        StandardGate::Swap,
                        QubitId(w[0]),
                        QubitId(w[1]),
                    ));
                    swaps.push((w[0], w[1]));
                    l.swap(w[0], w[1]);
                }
                let mut r = op.clone();
                r.qubits = vec![
                    QubitId(l.get_physical(op.qubits[0]).unwrap()),
                    QubitId(l.get_physical(op.qubits[1]).unwrap()),
                ];
                out.push(r);
            }
            Ok((out, swaps))
        })
        .unwrap();
        let body = &routed.as_if_else().unwrap().true_body;
        // 2 routing swaps + cx + 2 restore swaps.
        assert_eq!(body.len(), 5);
        let mut l = layout.clone();
        for op in body {
            assert!(cmap.is_connected(op.qubits[0].0, op.qubits[1].0));
            if op.name() == "swap" {
                l.swap(op.qubits[0].0, op.qubits[1].0);
            }
        }
        assert!(layouts_equal(&l, &layout));
    }
}
