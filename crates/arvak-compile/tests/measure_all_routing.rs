//! Regression tests: `Circuit::measure_all` emits one n-qubit `measure`
//! instruction. SABRE (optimization level >= 1) rejected it for n >= 3 with
//! "cannot route 3-qubit measure; run Unroll3q before routing", and Unroll3q
//! did not split it. Found by the Cirq and QDMI hardening suites
//! (2026-12-21). Unroll3q now splits multi-qubit measurements per qubit.

mod common;

use arvak_compile::property::{BasisGates, CouplingMap};
use arvak_ir::{Circuit, ClbitId, InstructionKind, QubitId};
use common::{assert_coupling, assert_outcome_semantics, compile, topologies};

/// Returns the `measure_all` circuit and the same circuit with explicit
/// per-qubit measurements (the oracle; the reference simulator only takes
/// single-qubit measurements).
fn measure_all_circuit(n: u32) -> (Circuit, Circuit) {
    let mut c = Circuit::with_size("measure_all", n, n);
    c.h(QubitId(0)).unwrap();
    for q in 1..n {
        // Long-range CX chain forces SWAPs on sparse topologies.
        c.cx(QubitId(0), QubitId(q)).unwrap();
    }
    c.x(QubitId(n - 1)).unwrap();
    let mut reference = c.clone();
    for q in 0..n {
        reference.measure(QubitId(q), ClbitId(q)).unwrap();
    }
    c.measure_all().unwrap();
    (c, reference)
}

#[test]
fn measure_all_compiles_at_every_level_and_topology() {
    for (name, cmap) in topologies() {
        for n in [2_u32, 3, 5] {
            if n > cmap.num_qubits() {
                continue;
            }
            let (c, reference) = measure_all_circuit(n);
            for level in 0..=3 {
                for basis in [None, Some(BasisGates::iqm()), Some(BasisGates::ibm())] {
                    let label = format!("{name} n={n} level={level} basis={basis:?}");
                    let (dag, props) = compile(&c, &cmap, basis, level)
                        .unwrap_or_else(|e| panic!("{label}: compile failed: {e}"));
                    assert_coupling(&dag, &cmap, &label);
                    let measures: Vec<_> = dag
                        .topological_ops()
                        .filter(|(_, i)| matches!(i.kind, InstructionKind::Measure))
                        .map(|(_, i)| (i.qubits.len(), i.clbits.len()))
                        .collect();
                    assert_eq!(measures.len(), n as usize, "{label}: one measure per qubit");
                    assert!(
                        measures.iter().all(|&(q, c)| q == 1 && c == 1),
                        "{label}: measures must be single-qubit after compile"
                    );
                    assert_outcome_semantics(reference.dag(), &dag, &props, 12, &label);
                }
            }
        }
    }
}

#[test]
fn linear3_measure_all_level1_reported_case() {
    // Exact repro from the report: x q0; measure_all on linear(3), ibm, O1.
    let mut c = Circuit::with_size("x", 3, 3);
    c.x(QubitId(0)).unwrap();
    let mut reference = c.clone();
    for q in 0..3 {
        reference.measure(QubitId(q), ClbitId(q)).unwrap();
    }
    c.measure_all().unwrap();
    for level in 1..=3 {
        let (dag, props) =
            compile(&c, &CouplingMap::linear(3), Some(BasisGates::ibm()), level).unwrap();
        assert_outcome_semantics(reference.dag(), &dag, &props, 8, &format!("level={level}"));
    }
}
