//! Tests for optimization passes.

use std::f64::consts::PI;

use arvak_ir::Circuit;
use arvak_ir::qubit::QubitId;

use crate::pass::Pass;
use crate::property::PropertySet;

use super::{CancelCX, CommutativeCancellation, Optimize1qGates};

#[test]
fn test_optimize_1q_hh_cancels() {
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.h(QubitId(0)).unwrap();
    circuit.h(QubitId(0)).unwrap(); // H·H = I
    let mut dag = circuit.into_dag();

    let mut props = PropertySet::new();
    Optimize1qGates::new().run(&mut dag, &mut props).unwrap();

    // H·H should cancel to identity (0 gates or very small rotation)
    // Due to numerical precision, we might get 0 gates
    assert!(
        dag.num_ops() <= 1,
        "Expected 0 or 1 ops, got {}",
        dag.num_ops()
    );
}

#[test]
fn test_optimize_1q_reduces_count() {
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.h(QubitId(0)).unwrap();
    circuit.t(QubitId(0)).unwrap();
    circuit.t(QubitId(0)).unwrap();
    circuit.h(QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    let initial_ops = dag.num_ops();
    assert_eq!(initial_ops, 4);

    let mut props = PropertySet::new();
    Optimize1qGates::new().run(&mut dag, &mut props).unwrap();

    // Should reduce 4 gates to at most 3 (RZ, RY, RZ)
    assert!(
        dag.num_ops() <= 3,
        "Expected at most 3 ops, got {}",
        dag.num_ops()
    );
}

#[test]
fn test_cancel_cx_adjacent() {
    let mut circuit = Circuit::with_size("test", 2, 0);
    circuit.cx(QubitId(0), QubitId(1)).unwrap();
    circuit.cx(QubitId(0), QubitId(1)).unwrap(); // CX·CX = I
    let mut dag = circuit.into_dag();

    assert_eq!(dag.num_ops(), 2);

    let mut props = PropertySet::new();
    CancelCX::new().run(&mut dag, &mut props).unwrap();

    // Should cancel both CX gates
    assert_eq!(dag.num_ops(), 0);
}

#[test]
fn test_cancel_cx_not_adjacent() {
    let mut circuit = Circuit::with_size("test", 2, 0);
    circuit.cx(QubitId(0), QubitId(1)).unwrap();
    circuit.h(QubitId(0)).unwrap(); // Intervening gate
    circuit.cx(QubitId(0), QubitId(1)).unwrap();
    let mut dag = circuit.into_dag();

    assert_eq!(dag.num_ops(), 3);

    let mut props = PropertySet::new();
    CancelCX::new().run(&mut dag, &mut props).unwrap();

    // Should NOT cancel (H gate between them)
    assert_eq!(dag.num_ops(), 3);
}

#[test]
fn test_commutative_rz_merge() {
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.rz(PI / 4.0, QubitId(0)).unwrap();
    circuit.rz(PI / 4.0, QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    assert_eq!(dag.num_ops(), 2);

    let mut props = PropertySet::new();
    CommutativeCancellation::new()
        .run(&mut dag, &mut props)
        .unwrap();

    // Should merge to single RZ(π/2)
    assert_eq!(dag.num_ops(), 1);
}

#[test]
fn test_commutative_rz_cancellation() {
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.rz(PI, QubitId(0)).unwrap();
    circuit.rz(-PI, QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    assert_eq!(dag.num_ops(), 2);

    let mut props = PropertySet::new();
    CommutativeCancellation::new()
        .run(&mut dag, &mut props)
        .unwrap();

    // Should merge and normalize to near-zero, which might remove the gate
    assert!(dag.num_ops() <= 1);
}

#[test]
fn test_resource_noise_blocks_optimization() {
    use arvak_ir::noise::NoiseModel;

    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.h(QubitId(0)).unwrap();
    circuit
        .channel_resource(NoiseModel::Depolarizing { p: 0.03 }, QubitId(0))
        .unwrap();
    circuit.h(QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    let initial_ops = dag.num_ops();
    assert_eq!(initial_ops, 3);

    let mut props = PropertySet::new();
    Optimize1qGates::new().run(&mut dag, &mut props).unwrap();

    // H·H would normally cancel, but Resource noise channel prevents it
    assert!(
        dag.num_ops() >= 2,
        "Resource noise should block H·H cancellation"
    );
}

// ========================================================================
// MQT-inspired: inverse pair cancellation (S·S†, T·T†)
// (MQT test_single_qubit_gate_fusion: eliminateInverseInCompoundOperation)
// ========================================================================

#[test]
fn test_optimize_1q_s_sdag_cancels() {
    // S · S† = I: the 1q optimizer should reduce this to identity.
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.s(QubitId(0)).unwrap();
    circuit.sdg(QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    let mut props = PropertySet::new();
    Optimize1qGates::new().run(&mut dag, &mut props).unwrap();

    assert!(
        dag.num_ops() <= 1,
        "S·S† should cancel to identity, got {} ops",
        dag.num_ops()
    );
}

#[test]
fn test_optimize_1q_t_tdag_cancels() {
    // T · T† = I: the 1q optimizer should reduce this to identity.
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.t(QubitId(0)).unwrap();
    circuit.tdg(QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    let mut props = PropertySet::new();
    Optimize1qGates::new().run(&mut dag, &mut props).unwrap();

    assert!(
        dag.num_ops() <= 1,
        "T·T† should cancel to identity, got {} ops",
        dag.num_ops()
    );
}

// ========================================================================
// MQT-inspired: cascading cancellation
// (MQT test_single_qubit_gate_fusion: repeatedCancellationInSingleQubitGateFusion)
// ========================================================================

#[test]
fn test_optimize_1q_cascading_xhhx() {
    // X·H·H·X → H·H cancels to I, then X·X cancels to I.
    // The 1q optimizer should reduce to ≤1 gate.
    let mut circuit = Circuit::with_size("test", 1, 0);
    circuit.x(QubitId(0)).unwrap();
    circuit.h(QubitId(0)).unwrap();
    circuit.h(QubitId(0)).unwrap();
    circuit.x(QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    let mut props = PropertySet::new();
    Optimize1qGates::new().run(&mut dag, &mut props).unwrap();

    assert!(
        dag.num_ops() <= 1,
        "X·H·H·X should cancel to identity, got {} ops",
        dag.num_ops()
    );
}

// ========================================================================
// MQT-inspired: CX on different qubits NOT cancelled
// (MQT test_cancel_cnots: reversed control/target)
// ========================================================================

#[test]
fn test_cancel_cx_reversed_not_cancelled() {
    // CX(0,1) · CX(1,0): different control/target → NOT cancelled.
    // MQT tests SWAP interactions here; we test that reversed pairs stay.
    let mut circuit = Circuit::with_size("test", 2, 0);
    circuit.cx(QubitId(0), QubitId(1)).unwrap();
    circuit.cx(QubitId(1), QubitId(0)).unwrap();
    let mut dag = circuit.into_dag();

    let mut props = PropertySet::new();
    CancelCX::new().run(&mut dag, &mut props).unwrap();

    // CX with reversed control/target should NOT be cancelled.
    assert_eq!(
        dag.num_ops(),
        2,
        "CX(0,1)·CX(1,0) should NOT cancel (different control/target)"
    );
}

// ========================================================================
// MQT-inspired: long rotation chain
// (MQT uses parametrized qubit ranges; we test longer gate sequences)
// ========================================================================

#[test]
fn test_commutative_rz_chain_merges() {
    // Rz(π/8) × 8 = Rz(π) — the commutative pass should merge them all.
    let mut circuit = Circuit::with_size("test", 1, 0);
    for _ in 0..8 {
        circuit.rz(PI / 8.0, QubitId(0)).unwrap();
    }
    let mut dag = circuit.into_dag();

    assert_eq!(dag.num_ops(), 8);

    let mut props = PropertySet::new();
    CommutativeCancellation::new()
        .run(&mut dag, &mut props)
        .unwrap();

    assert!(
        dag.num_ops() <= 1,
        "8× Rz(π/8) should merge to single Rz(π), got {} ops",
        dag.num_ops()
    );
}

#[test]
fn test_zyz_decomposition_roundtrip() {
    use crate::unitary::Unitary2x2;

    let h = Unitary2x2::h();
    let (alpha, beta, gamma, phase) = h.zyz_decomposition();

    // Reconstruct
    let reconstructed = Unitary2x2::rz(alpha) * Unitary2x2::ry(beta) * Unitary2x2::rz(gamma);
    let global = num_complex::Complex64::from_polar(1.0, phase);

    for i in 0..4 {
        let expected = h.data[i];
        let got = reconstructed.data[i] * global;
        assert!(
            (expected - got).norm() < 1e-6,
            "Mismatch: expected {expected:?}, got {got:?}"
        );
    }
}

/// Regression: `acos(|a|)` in the ZYZ extraction turned the one-ulp
/// rounding error of H·H into a residual `ry(4.2e-8)` (arvak-lite report,
/// 2026-12-21). Identity products must now vanish exactly, in every basis.
#[test]
fn test_optimize_1q_identity_products_vanish_in_every_basis() {
    use super::OneQubitBasis;

    type Build = fn(&mut Circuit);
    let cases: [(&str, Build); 7] = [
        ("h h", |c| {
            c.h(QubitId(0)).unwrap();
            c.h(QubitId(0)).unwrap();
        }),
        ("x x", |c| {
            c.x(QubitId(0)).unwrap();
            c.x(QubitId(0)).unwrap();
        }),
        ("y y", |c| {
            c.y(QubitId(0)).unwrap();
            c.y(QubitId(0)).unwrap();
        }),
        ("s sdg", |c| {
            c.s(QubitId(0)).unwrap();
            c.sdg(QubitId(0)).unwrap();
        }),
        ("sx^4", |c| {
            for _ in 0..4 {
                c.sx(QubitId(0)).unwrap();
            }
        }),
        ("h s s h h sdg sdg h", |c| {
            c.h(QubitId(0)).unwrap();
            c.s(QubitId(0)).unwrap();
            c.s(QubitId(0)).unwrap();
            c.h(QubitId(0)).unwrap();
            c.h(QubitId(0)).unwrap();
            c.sdg(QubitId(0)).unwrap();
            c.sdg(QubitId(0)).unwrap();
            c.h(QubitId(0)).unwrap();
        }),
        ("rx ry -ry -rx", |c| {
            c.rx(0.731, QubitId(0)).unwrap();
            c.ry(-2.17, QubitId(0)).unwrap();
            c.ry(2.17, QubitId(0)).unwrap();
            c.rx(-0.731, QubitId(0)).unwrap();
        }),
    ];
    for basis in [OneQubitBasis::ZYZ, OneQubitBasis::U3, OneQubitBasis::ZSX] {
        for (label, build) in cases {
            let mut circuit = Circuit::with_size("id", 1, 0);
            build(&mut circuit);
            let mut dag = circuit.into_dag();
            Optimize1qGates::with_basis(basis)
                .run(&mut dag, &mut PropertySet::new())
                .unwrap();
            let left: Vec<String> = dag
                .topological_ops()
                .map(|(_, i)| format!("{:?}", i.kind))
                .collect();
            assert!(
                left.is_empty(),
                "{label} ({basis:?}): identity left residual ops {left:?}"
            );
        }
    }
}
