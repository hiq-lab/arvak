//! Regression tests for barriers in routing (hiq-lab/arvak#59).
//!
//! `SabreRouting` never scheduled barriers spanning 3+ qubits and then
//! dropped every single-qubit op (reset, measure, h) behind them on the same
//! qubits. Both routers also treated 2-qubit barriers as routable gates and
//! inserted SWAPs for them.
//!
//! The core check replays the routed circuit through its SWAPs and compares,
//! per logical qubit, the sequence of operations with the input. Any dropped,
//! duplicated or reordered op (including a barrier) shows up as a mismatch.

use arvak_compile::passes::{BasicRouting, SabreRouting, TrivialLayout};
use arvak_compile::property::{BasisGates, CouplingMap, PropertySet};
use arvak_compile::{Pass, PassManagerBuilder};
use arvak_ir::{Circuit, CircuitDag, Instruction, InstructionKind, QubitId};

#[derive(Clone, Copy, Debug)]
enum Router {
    Basic,
    Sabre,
}

const ROUTERS: [Router; 2] = [Router::Basic, Router::Sabre];

fn route(circuit: &Circuit, router: Router, cmap: &CouplingMap) -> CircuitDag {
    let mut dag = circuit.clone().into_dag();
    let mut props = PropertySet::new().with_target(cmap.clone(), BasisGates::ibm());
    TrivialLayout.run(&mut dag, &mut props).unwrap();
    match router {
        Router::Basic => BasicRouting.run(&mut dag, &mut props),
        Router::Sabre => SabreRouting::new().run(&mut dag, &mut props),
    }
    .unwrap_or_else(|e| panic!("{router:?}: routing failed: {e}"));
    dag
}

fn is_swap(inst: &Instruction) -> bool {
    matches!(&inst.kind, InstructionKind::Gate(g) if g.name() == "swap")
}

/// One entry per op touching a qubit: the op's name and its logical operands.
type Trace = Vec<Vec<(String, Vec<u32>)>>;

fn push_op(trace: &mut Trace, inst: &Instruction, logical: &[u32]) {
    for &q in logical {
        trace[q as usize].push((inst.name().to_string(), logical.to_vec()));
    }
}

fn input_trace(circuit: &Circuit) -> Trace {
    let mut trace = vec![Vec::new(); circuit.num_qubits()];
    for (_, inst) in circuit.clone().into_dag().topological_ops() {
        let logical: Vec<u32> = inst.qubits.iter().map(|q| q.0).collect();
        push_op(&mut trace, inst, &logical);
    }
    trace
}

/// Replay the routed circuit, undoing SWAPs, starting from the trivial layout.
fn routed_trace(dag: &CircuitDag, num_logical: usize, num_physical: u32) -> Trace {
    let mut phys_to_logical: Vec<u32> = (0..num_physical).collect();
    let mut trace = vec![Vec::new(); num_logical];
    for (_, inst) in dag.topological_ops() {
        if is_swap(inst) {
            phys_to_logical.swap(inst.qubits[0].0 as usize, inst.qubits[1].0 as usize);
            continue;
        }
        let logical: Vec<u32> = inst
            .qubits
            .iter()
            .map(|q| phys_to_logical[q.0 as usize])
            .collect();
        push_op(&mut trace, inst, &logical);
    }
    trace
}

fn count_swaps(dag: &CircuitDag) -> usize {
    dag.topological_ops()
        .filter(|(_, inst)| is_swap(inst))
        .count()
}

fn assert_ops_preserved(circuit: &Circuit, cmap: &CouplingMap) {
    let expected = input_trace(circuit);
    for router in ROUTERS {
        let dag = route(circuit, router, cmap);
        let got = routed_trace(&dag, circuit.num_qubits(), cmap.num_qubits());
        assert_eq!(got, expected, "{router:?}: per-qubit op sequence changed");
    }
}

/// The reproduction from the issue: reset/measure/h after a 3-qubit barrier.
fn issue_circuit() -> Circuit {
    let mut c = Circuit::with_size("issue59", 3, 2);
    c.reset(QubitId(2)).unwrap();
    c.cx(QubitId(0), QubitId(2)).unwrap();
    c.measure(QubitId(2), arvak_ir::ClbitId(0)).unwrap();
    c.barrier([QubitId(0), QubitId(1), QubitId(2)]).unwrap();
    c.reset(QubitId(2)).unwrap();
    c.h(QubitId(2)).unwrap();
    c.cx(QubitId(2), QubitId(1)).unwrap();
    c.h(QubitId(2)).unwrap();
    c.measure(QubitId(2), arvak_ir::ClbitId(1)).unwrap();
    c
}

#[test]
fn test_wide_barrier_keeps_ops_behind_it() {
    assert_ops_preserved(&issue_circuit(), &CouplingMap::linear(3));
}

#[test]
fn test_barrier_at_circuit_start() {
    // A barrier that is ready before any 2q gate has executed must not block
    // the 2q gates behind it forever.
    let mut c = Circuit::with_size("start", 3, 0);
    c.barrier_all().unwrap();
    c.cx(QubitId(0), QubitId(2)).unwrap();
    c.h(QubitId(1)).unwrap();
    assert_ops_preserved(&c, &CouplingMap::linear(3));
}

#[test]
fn test_barrier_fences_two_qubit_gates() {
    // cx(1,2) after the barrier is independent of cx(0,3) but must still be
    // emitted after the barrier.
    let mut c = Circuit::with_size("fence", 4, 0);
    c.cx(QubitId(0), QubitId(3)).unwrap();
    c.barrier_all().unwrap();
    c.cx(QubitId(1), QubitId(2)).unwrap();
    c.cx(QubitId(0), QubitId(3)).unwrap();
    assert_ops_preserved(&c, &CouplingMap::linear(4));
}

#[test]
fn test_repeated_syndrome_rounds() {
    // Two rounds of a repetition-code syndrome extraction with mid-circuit
    // reset/measure and barriers between rounds, on a ring of 5.
    let mut c = Circuit::with_size("syndrome", 5, 4);
    let mut clbit = 0;
    for _ in 0..2 {
        for (anc, (d0, d1)) in [(3, (0, 1)), (4, (1, 2))] {
            c.reset(QubitId(anc)).unwrap();
            c.h(QubitId(anc)).unwrap();
            c.cx(QubitId(anc), QubitId(d0)).unwrap();
            c.cx(QubitId(anc), QubitId(d1)).unwrap();
            c.h(QubitId(anc)).unwrap();
            c.measure(QubitId(anc), arvak_ir::ClbitId(clbit)).unwrap();
            clbit += 1;
        }
        c.barrier_all().unwrap();
    }
    assert_ops_preserved(&c, &CouplingMap::linear(5));
}

#[test]
fn test_two_qubit_barrier_inserts_no_swaps() {
    // Example from the issue: the barrier's qubits are not adjacent, but a
    // barrier is not a gate and must not trigger routing.
    let mut c = Circuit::with_size("barrier2", 3, 1);
    c.h(QubitId(0)).unwrap();
    c.barrier([QubitId(0), QubitId(2)]).unwrap();
    c.h(QubitId(2)).unwrap();
    c.measure(QubitId(2), arvak_ir::ClbitId(0)).unwrap();
    let cmap = CouplingMap::linear(3);
    for router in ROUTERS {
        assert_eq!(count_swaps(&route(&c, router, &cmap)), 0, "{router:?}");
    }
    assert_ops_preserved(&c, &cmap);
}

#[test]
fn test_default_pipeline_keeps_measure_reset_barrier() {
    // End-to-end through the default level (1), as in the issue.
    for level in [0, 1] {
        let mut dag = issue_circuit().into_dag();
        let (pm, mut props) = PassManagerBuilder::new()
            .with_optimization_level(level)
            .with_target(CouplingMap::linear(3), BasisGates::ibm())
            .build();
        pm.run(&mut dag, &mut props).unwrap();
        let count = |name: &str| {
            dag.topological_ops()
                .filter(|(_, inst)| inst.name() == name)
                .count()
        };
        assert_eq!(count("barrier"), 1, "o{level}: barrier");
        assert_eq!(count("reset"), 2, "o{level}: reset");
        assert_eq!(count("measure"), 2, "o{level}: measure");
    }
}
