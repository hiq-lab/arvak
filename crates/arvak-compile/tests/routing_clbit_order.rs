//! Regression tests: SABRE must respect clbit wires and every non-routed
//! op that precedes a 2q gate, not just barriers.
//!
//! Found by the correctness harness (2026-12-21):
//! 1. Two measurements on different qubits writing the same clbit were
//!    reordered (SABRE's ready check only looked at qubit overlap), so the
//!    wrong value won the clbit.
//! 2. A 2q gate could overtake a measurement on one of its qubits once
//!    that measurement was held back by a clbit dependency (the fence only
//!    covered barriers), so the gate ran before the qubit was measured.
//!    (Surfaced by the harness while fixing 1.)

mod common;

use arvak_compile::passes::{BasicRouting, DenseLayout, SabreRouting, TrivialLayout};
use arvak_compile::property::{BasisGates, CouplingMap};
use arvak_compile::{Pass, PropertySet};
use arvak_ir::{Circuit, ClbitId, QubitId};
use common::{assert_outcome_semantics, compile};

fn route(
    c: &Circuit,
    cmap: &CouplingMap,
    dense: bool,
    sabre: bool,
) -> (arvak_ir::CircuitDag, PropertySet) {
    let mut props = PropertySet::new();
    props.coupling_map = Some(cmap.clone());
    let mut dag = c.dag().clone();
    if dense {
        DenseLayout.run(&mut dag, &mut props).unwrap();
    } else {
        TrivialLayout.run(&mut dag, &mut props).unwrap();
    }
    if sabre {
        SabreRouting::new().run(&mut dag, &mut props).unwrap();
    } else {
        BasicRouting.run(&mut dag, &mut props).unwrap();
    }
    (dag, props)
}

/// Last write to `c[0]` comes from q0 (always 0); q3 (always 1) writes
/// first. The q0 measurement has no qubit predecessors, so a qubit-only
/// ready check emits it immediately — ahead of the q3 measurement, which
/// waits behind CX gates that need SWAPs on a line.
fn waw_circuit() -> Circuit {
    let mut c = Circuit::with_size("waw", 4, 1);
    c.x(QubitId(3)).unwrap();
    c.cx(QubitId(1), QubitId(3)).unwrap(); // non-adjacent on linear(4): SWAP
    c.cx(QubitId(1), QubitId(3)).unwrap();
    c.measure(QubitId(3), ClbitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c
}

#[test]
fn same_clbit_writes_keep_program_order() {
    let c = waw_circuit();
    for dense in [false, true] {
        for sabre in [false, true] {
            let (dag, props) = route(&c, &CouplingMap::linear(4), dense, sabre);
            assert_outcome_semantics(
                c.dag(),
                &dag,
                &props,
                8,
                &format!("dense={dense} sabre={sabre}"),
            );
        }
    }
}

/// Minimized from the harness (linear8/sabre/dense/seed351): `cy q2, q0`
/// must not run before `c[2] = measure q0`, which itself waits for
/// `c[2] = measure q1` behind the `cry` on q1.
#[test]
fn two_qubit_gate_waits_for_measurement_blocked_on_clbit() {
    let mut c = Circuit::with_size("fence", 4, 4);
    c.ecr(QubitId(2), QubitId(3)).unwrap();
    c.cry(3.487_094_238_569_327, QubitId(1), QubitId(3))
        .unwrap();
    c.measure(QubitId(1), ClbitId(2)).unwrap();
    c.measure(QubitId(0), ClbitId(2)).unwrap();
    c.cy(QubitId(2), QubitId(0)).unwrap();
    for dense in [false, true] {
        for sabre in [false, true] {
            let (dag, props) = route(&c, &CouplingMap::linear(8), dense, sabre);
            assert_outcome_semantics(
                c.dag(),
                &dag,
                &props,
                8,
                &format!("dense={dense} sabre={sabre}"),
            );
        }
    }
}

#[test]
fn clbit_order_survives_full_pipeline_every_level() {
    let c = waw_circuit();
    for level in 0..=3u8 {
        for basis in [BasisGates::ibm(), BasisGates::iqm()] {
            let (dag, props) = compile(&c, &CouplingMap::linear(4), Some(basis), level).unwrap();
            assert_outcome_semantics(c.dag(), &dag, &props, 8, &format!("o{level}"));
        }
    }
}
