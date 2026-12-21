//! Correctness harness for layout + routing + translation + optimization.
//!
//! Oracle: the independent reference simulator in `common/refsim.rs` (its
//! gate matrices are written out from the textbook definitions and are
//! cross-checked against Qiskit by `crates/arvak-python/tests/
//! test_core_differential.py`). Unlike `VerifyCompilation`, which compares
//! basis-state inputs one at a time (so a per-input phase — i.e. any
//! diagonal error — is invisible), these checks use random superposition
//! inputs with ONE global phase, verify that ancillas stay in |0⟩, and
//! compare exact outcome distributions for measured circuits.
//!
//! All loops are seeded; a failure message names the seed/case so it can
//! be replayed.

mod common;

use arvak_compile::passes::{
    BasicRouting, BasisTranslation, DenseLayout, OneQubitBasis, Optimize1qGates, SabreRouting,
    TrivialLayout, Unroll3q,
};
use arvak_compile::property::{BasisGates, CouplingMap};
use arvak_compile::{Pass, PropertySet};
use arvak_ir::{Circuit, ClbitId, Instruction, InstructionKind, QubitId, StandardGate};
use common::refsim::{self, Rng};
use common::{
    BASES, GenOpts, assert_basis, assert_coupling, assert_outcome_semantics,
    assert_unitary_semantics, compile, count_name, op_multiset, random_circuit, topologies,
};

const MAX_COMPACT: usize = 14;

// ---------------------------------------------------------------------------
// Oracle self-checks (identities that must hold if refsim is right)
// ---------------------------------------------------------------------------

fn unitary_of(c: &Circuit) -> Vec<Vec<num_complex::Complex64>> {
    let n = c.num_qubits();
    refsim::unitary(c.dag(), &refsim::identity_map(n), n, true)
}

fn assert_same_up_to_phase(a: &Circuit, b: &Circuit, label: &str) {
    let d = refsim::unitary_distance(&unitary_of(a), &unitary_of(b));
    assert!(d < 1e-9, "{label}: dist {d:.3e}");
}

#[test]
fn refsim_matches_textbook_identities() {
    let q0 = QubitId(0);
    let q1 = QubitId(1);
    let t = 0.8123;
    let p = -1.37;
    let l = 2.21;

    // H Z H = X
    let mut a = Circuit::with_size("a", 1, 0);
    a.h(q0).unwrap().z(q0).unwrap().h(q0).unwrap();
    let mut b = Circuit::with_size("b", 1, 0);
    b.x(q0).unwrap();
    assert_same_up_to_phase(&a, &b, "HZH=X");

    // U(θ,φ,λ) = Rz(φ) Ry(θ) Rz(λ) (application order: rz(λ), ry(θ), rz(φ))
    let mut a = Circuit::with_size("a", 1, 0);
    a.u(t, p, l, q0).unwrap();
    let mut b = Circuit::with_size("b", 1, 0);
    b.rz(l, q0).unwrap().ry(t, q0).unwrap().rz(p, q0).unwrap();
    assert_same_up_to_phase(&a, &b, "U=RzRyRz");

    // PRX(θ, φ) = Rz(φ) Rx(θ) Rz(-φ)
    let mut a = Circuit::with_size("a", 1, 0);
    a.prx(t, p, q0).unwrap();
    let mut b = Circuit::with_size("b", 1, 0);
    b.rz(-p, q0).unwrap().rx(t, q0).unwrap().rz(p, q0).unwrap();
    assert_same_up_to_phase(&a, &b, "PRX");

    // SX^2 = X, SX·SXdg = I, S^2 = Z, T^2 = S
    let mut a = Circuit::with_size("a", 1, 0);
    a.sx(q0).unwrap().sx(q0).unwrap();
    let mut b = Circuit::with_size("b", 1, 0);
    b.x(q0).unwrap();
    assert_same_up_to_phase(&a, &b, "SX^2");
    let mut a = Circuit::with_size("a", 1, 0);
    a.t(q0).unwrap().t(q0).unwrap();
    let mut b = Circuit::with_size("b", 1, 0);
    b.s(q0).unwrap();
    assert_same_up_to_phase(&a, &b, "T^2=S");

    // CX(0,1) = (I⊗H) CZ (I⊗H) with H on the target
    let mut a = Circuit::with_size("a", 2, 0);
    a.cx(q0, q1).unwrap();
    let mut b = Circuit::with_size("b", 2, 0);
    b.h(q1).unwrap().cz(q0, q1).unwrap().h(q1).unwrap();
    assert_same_up_to_phase(&a, &b, "CX=HCZH");

    // The control is operand 0: CX(0,1) on |q0=1,q1=0> (index 1) -> index 3.
    let u = unitary_of(&a);
    assert!((u[1][3].re - 1.0).abs() < 1e-12, "CX control must be q0");

    // RZZ = CX · Rz(target) · CX
    let mut a = Circuit::with_size("a", 2, 0);
    a.rzz(t, q0, q1).unwrap();
    let mut b = Circuit::with_size("b", 2, 0);
    b.cx(q0, q1).unwrap().rz(t, q1).unwrap().cx(q0, q1).unwrap();
    assert_same_up_to_phase(&a, &b, "RZZ");

    // RXX = H⊗H RZZ H⊗H
    let mut a = Circuit::with_size("a", 2, 0);
    a.rxx(t, q0, q1).unwrap();
    let mut b = Circuit::with_size("b", 2, 0);
    b.h(q0).unwrap().h(q1).unwrap().rzz(t, q0, q1).unwrap();
    b.h(q0).unwrap().h(q1).unwrap();
    assert_same_up_to_phase(&a, &b, "RXX");

    // ECR = RZX(π/4) · (X⊗I) · RZX(-π/4)   (Qiskit definition, X on q0)
    let rzx = |c: &mut Circuit, th: f64| {
        c.h(q1).unwrap().cx(q0, q1).unwrap().rz(th, q1).unwrap();
        c.cx(q0, q1).unwrap().h(q1).unwrap();
    };
    let mut a = Circuit::with_size("a", 2, 0);
    a.ecr(q0, q1).unwrap();
    let mut b = Circuit::with_size("b", 2, 0);
    rzx(&mut b, std::f64::consts::FRAC_PI_4);
    b.x(q0).unwrap();
    rzx(&mut b, -std::f64::consts::FRAC_PI_4);
    assert_same_up_to_phase(&a, &b, "ECR");

    // iSWAP = (S⊗S)(H⊗I) CX(0,1) CX(1,0) (I⊗H)
    let mut a = Circuit::with_size("a", 2, 0);
    a.iswap(q0, q1).unwrap();
    let mut b = Circuit::with_size("b", 2, 0);
    b.s(q0).unwrap().s(q1).unwrap().h(q0).unwrap();
    b.cx(q0, q1).unwrap().cx(q1, q0).unwrap().h(q1).unwrap();
    assert_same_up_to_phase(&a, &b, "iSWAP");

    // Global phase is applied when requested.
    let mut a = Circuit::with_size("a", 1, 0);
    a.dag_mut().set_global_phase(0.5);
    let u = unitary_of(&a);
    assert!((u[0][0] - num_complex::Complex64::from_polar(1.0, 0.5)).norm() < 1e-12);
}

#[test]
fn refsim_outcome_distribution_handles_measure_and_reset() {
    let mut c = Circuit::with_size("m", 2, 2);
    c.h(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c.reset(QubitId(0)).unwrap();
    c.x(QubitId(1)).unwrap();
    c.measure(QubitId(0), ClbitId(1)).unwrap();
    let d = refsim::outcome_distribution(c.dag(), &refsim::identity_map(2), 2, None);
    assert_eq!(d.len(), 2);
    assert!((d[&0b00] - 0.5).abs() < 1e-12);
    assert!((d[&0b01] - 0.5).abs() < 1e-12);
}

// ---------------------------------------------------------------------------
// Routing in isolation: op multiset, coupling, semantics
// ---------------------------------------------------------------------------

fn route_only(
    circuit: &Circuit,
    cmap: &CouplingMap,
    dense: bool,
    sabre: bool,
) -> (arvak_ir::CircuitDag, PropertySet, arvak_ir::CircuitDag) {
    let mut props = PropertySet::new();
    props.coupling_map = Some(cmap.clone());
    let mut dag = circuit.dag().clone();
    Unroll3q.run(&mut dag, &mut props).unwrap();
    let unrolled = dag.clone();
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
    (dag, props, unrolled)
}

#[test]
fn routing_preserves_ops_coupling_and_semantics_on_all_topologies() {
    let mut cases = 0usize;
    for (tname, cmap) in topologies() {
        for (rname, sabre) in [("basic", false), ("sabre", true)] {
            for (lname, dense) in [("trivial", false), ("dense", true)] {
                for seed in 0..12 * common::scale() {
                    let mut rng = Rng(seed * 7919 + tname.len() as u64);
                    let n = 2 + rng.below(5);
                    let measured = seed % 3 == 0;
                    let opts = GenOpts {
                        n,
                        num_clbits: if measured { n } else { 0 },
                        ops: 30,
                        barrier_pct: 8,
                        measure_pct: if measured { 8 } else { 0 },
                        reset_pct: if measured { 4 } else { 0 },
                        max_nonunitary: 6,
                    };
                    let circuit = random_circuit(&mut rng, opts);
                    let label = format!("{tname}/{rname}/{lname}/seed{seed}/n{n}");
                    let (dag, props, unrolled) = route_only(&circuit, &cmap, dense, sabre);

                    assert_eq!(
                        op_multiset(&unrolled),
                        op_multiset(&dag),
                        "{label}: routing changed the non-SWAP op multiset"
                    );
                    assert!(
                        count_name(&dag, "swap") >= count_name(&unrolled, "swap"),
                        "{label}: routing removed SWAPs"
                    );
                    assert_coupling(&dag, &cmap, &label);
                    let checked = if measured {
                        assert_outcome_semantics(circuit.dag(), &dag, &props, MAX_COMPACT, &label)
                    } else {
                        assert_unitary_semantics(
                            circuit.dag(),
                            &dag,
                            &props,
                            &mut rng,
                            3,
                            MAX_COMPACT,
                            &label,
                        )
                    };
                    cases += usize::from(checked);
                }
            }
        }
    }
    // Most cases must be semantically checked, not just skipped as too wide.
    assert!(
        cases >= 150,
        "only {cases} routing cases were semantically checked"
    );
}

// ---------------------------------------------------------------------------
// Full pipeline: every topology x optimization level x basis preset
// ---------------------------------------------------------------------------

#[test]
fn pipeline_all_topologies_levels_and_bases_preserve_semantics() {
    let mut checked = 0usize;
    for (tname, cmap) in topologies() {
        for level in 0..=3u8 {
            for (bname, basis) in BASES {
                for seed in 0..3 * common::scale() {
                    let mut rng = Rng(seed + 1000 * u64::from(level) + 17 * bname.len() as u64);
                    let n = 2 + rng.below(4);
                    let circuit = random_circuit(&mut rng, GenOpts::unitary(n, 24));
                    let label = format!("{tname}/o{level}/{bname}/seed{seed}/n{n}");
                    let (dag, props) = compile(&circuit, &cmap, Some(basis()), level)
                        .unwrap_or_else(|e| panic!("{label}: compile failed: {e}"));
                    assert_coupling(&dag, &cmap, &label);
                    assert_basis(&dag, &basis(), &label);
                    if assert_unitary_semantics(
                        circuit.dag(),
                        &dag,
                        &props,
                        &mut rng,
                        3,
                        MAX_COMPACT,
                        &label,
                    ) {
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(
        checked >= 300,
        "only {checked} pipeline cases semantically checked"
    );
}

#[test]
fn pipeline_measured_circuits_preserve_outcome_distribution() {
    let mut checked = 0usize;
    for (tname, cmap) in topologies() {
        for level in 0..=3u8 {
            for (bname, basis) in [BASES[0], BASES[3], BASES[5]] {
                for seed in 0..3 * common::scale() {
                    let mut rng = Rng(seed * 31 + u64::from(level) * 7 + tname.len() as u64);
                    let n = 2 + rng.below(3);
                    let opts = GenOpts {
                        n,
                        num_clbits: n + 1,
                        ops: 24,
                        barrier_pct: 6,
                        measure_pct: 10,
                        reset_pct: 5,
                        max_nonunitary: 7,
                    };
                    let mut circuit = random_circuit(&mut rng, opts);
                    // Final readout on every qubit.
                    for q in 0..n {
                        circuit
                            .measure(QubitId(q as u32), ClbitId(q as u32))
                            .unwrap();
                    }
                    let label = format!("{tname}/o{level}/{bname}/seed{seed}/n{n}");
                    let (dag, props) = compile(&circuit, &cmap, Some(basis()), level)
                        .unwrap_or_else(|e| panic!("{label}: compile failed: {e}"));
                    assert_coupling(&dag, &cmap, &label);
                    assert_basis(&dag, &basis(), &label);
                    assert_eq!(
                        count_name(&dag, "measure"),
                        count_name(circuit.dag(), "measure"),
                        "{label}: measurement count changed"
                    );
                    assert_eq!(
                        count_name(&dag, "reset"),
                        count_name(circuit.dag(), "reset"),
                        "{label}: reset count changed"
                    );
                    if assert_outcome_semantics(circuit.dag(), &dag, &props, MAX_COMPACT, &label) {
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(checked >= 150, "only {checked} measured cases checked");
}

// ---------------------------------------------------------------------------
// Barriers
// ---------------------------------------------------------------------------

/// Regression target for issue #59: a barrier on >= 3 qubits followed by
/// 1-qubit ops must survive routing with the ops behind it.
#[test]
fn wide_barriers_and_ops_behind_them_survive_every_level() {
    for (tname, cmap) in topologies() {
        for level in 0..=3u8 {
            let mut c = Circuit::with_size("b", 4, 4);
            c.h(QubitId(0)).unwrap();
            c.cx(QubitId(0), QubitId(3)).unwrap();
            c.barrier((0..4).map(QubitId)).unwrap();
            c.x(QubitId(1)).unwrap();
            c.ry(0.4, QubitId(2)).unwrap();
            c.barrier([QubitId(1), QubitId(2), QubitId(3)]).unwrap();
            c.cx(QubitId(2), QubitId(0)).unwrap();
            for q in 0..4 {
                c.measure(QubitId(q), ClbitId(q)).unwrap();
            }
            let label = format!("{tname}/o{level}");
            let (dag, props) = compile(&c, &cmap, Some(BasisGates::ibm()), level).unwrap();
            assert_eq!(count_name(&dag, "barrier"), 2, "{label}: barrier dropped");
            assert_outcome_semantics(c.dag(), &dag, &props, MAX_COMPACT, &label);
        }
    }
}

/// Optimizers must not merge or cancel gates across a barrier.
#[test]
fn optimizers_do_not_cancel_across_barriers() {
    let cmap = CouplingMap::linear(3);
    for level in 1..=3u8 {
        let mut c = Circuit::with_size("b", 2, 0);
        c.h(QubitId(0)).unwrap();
        c.barrier([QubitId(0)]).unwrap();
        c.h(QubitId(0)).unwrap();
        c.cx(QubitId(0), QubitId(1)).unwrap();
        c.barrier([QubitId(0), QubitId(1)]).unwrap();
        c.cx(QubitId(0), QubitId(1)).unwrap();
        let (dag, _) = compile(&c, &cmap, Some(BasisGates::universal()), level).unwrap();
        let ops: Vec<String> = dag
            .topological_ops()
            .map(|(_, i)| i.name().to_string())
            .collect();
        let first_barrier = ops.iter().position(|n| n == "barrier").unwrap();
        assert!(
            ops[..first_barrier].iter().any(|n| n != "barrier"),
            "o{level}: gate before the barrier was merged away: {ops:?}"
        );
        assert_eq!(count_name(&dag, "barrier"), 2, "o{level}: {ops:?}");
        assert_eq!(
            count_name(&dag, "cx"),
            2,
            "o{level}: CX pair cancelled across barrier"
        );
    }
}

// ---------------------------------------------------------------------------
// Edge-case shapes
// ---------------------------------------------------------------------------

#[test]
fn zero_and_one_qubit_and_empty_circuits_compile() {
    for (tname, cmap) in topologies() {
        for level in 0..=3u8 {
            for (bname, basis) in BASES {
                let label = format!("{tname}/o{level}/{bname}");
                // Zero qubits, zero ops.
                let c = Circuit::with_size("empty", 0, 0);
                let (dag, _) = compile(&c, &cmap, Some(basis()), level)
                    .unwrap_or_else(|e| panic!("{label}: empty circuit failed: {e}"));
                assert_eq!(dag.num_ops(), 0, "{label}");

                // Qubits but no ops.
                let c = Circuit::with_size("idle", 3, 2);
                let (dag, _) = compile(&c, &cmap, Some(basis()), level)
                    .unwrap_or_else(|e| panic!("{label}: idle circuit failed: {e}"));
                assert_eq!(dag.num_ops(), 0, "{label}");
                assert_eq!(dag.num_clbits(), 2, "{label}: clbits lost");

                // One qubit, random 1q gates.
                let mut rng = Rng(u64::from(level) * 13 + bname.len() as u64);
                let mut c = Circuit::with_size("one", 1, 0);
                for _ in 0..12 {
                    let g = loop {
                        let g = common::std_gate(rng.below(17), &mut rng);
                        if g.num_qubits() == 1 {
                            break g;
                        }
                    };
                    c.dag_mut()
                        .apply(Instruction::gate(g, [QubitId(0)]))
                        .unwrap();
                }
                let (dag, props) = compile(&c, &cmap, Some(basis()), level).unwrap();
                assert_basis(&dag, &basis(), &label);
                assert_unitary_semantics(c.dag(), &dag, &props, &mut rng, 3, MAX_COMPACT, &label);
            }
        }
    }
}

/// A circuit wider than the device must be rejected, not truncated.
#[test]
fn circuit_wider_than_device_is_rejected() {
    let mut c = Circuit::with_size("wide", 9, 0);
    c.h(QubitId(8)).unwrap();
    for level in 0..=3u8 {
        assert!(
            compile(&c, &CouplingMap::linear(8), Some(BasisGates::ibm()), level).is_err(),
            "o{level}: 9-qubit circuit on 8-qubit device must fail"
        );
    }
}

/// Device-wide circuits: classical reversible circuits (X/CX/CCX/SWAP)
/// on every qubit of the device. Routing-only, checked exactly by tracking
/// one basis state through the physical circuit.
#[test]
fn wide_reversible_circuits_route_correctly() {
    for (tname, cmap) in topologies() {
        let n = cmap.num_qubits() as usize;
        for (rname, sabre) in [("basic", false), ("sabre", true)] {
            for (lname, dense) in [("trivial", false), ("dense", true)] {
                for seed in 0..3 * common::scale() {
                    let mut rng = Rng(seed ^ 0xABCD ^ n as u64);
                    let mut c = Circuit::with_size("wide", n as u32, 0);
                    for _ in 0..(3 * n) {
                        // No CCX: Unroll3q would expand it into a non-classical
                        // Clifford+T network before routing.
                        let k = rng.below(3);
                        let qs = common::distinct(&mut rng, n, [1, 2, 2][k]);
                        let g = [StandardGate::X, StandardGate::CX, StandardGate::Swap][k].clone();
                        c.dag_mut().apply(Instruction::gate(g, qs)).unwrap();
                    }
                    let label = format!("{tname}/{rname}/{lname}/seed{seed}");
                    let (dag, props, _) = route_only(&c, &cmap, dense, sabre);
                    assert_coupling(&dag, &cmap, &label);
                    let init = props.initial_layout.as_ref().unwrap();
                    let fin = props.layout.as_ref().unwrap();
                    for _ in 0..4 {
                        let input: u64 = rng.next_u64() & ((1u64 << n) - 1);
                        let want = run_classical(c.dag(), input);
                        let mut phys_in = 0u64;
                        for v in 0..n {
                            if input >> v & 1 == 1 {
                                phys_in |= 1 << init.get_physical(QubitId(v as u32)).unwrap();
                            }
                        }
                        let phys_out = run_classical(&dag, phys_in);
                        let mut got = 0u64;
                        for v in 0..n {
                            let p = fin.get_physical(QubitId(v as u32)).unwrap();
                            got |= (phys_out >> p & 1) << v;
                        }
                        assert_eq!(got, want, "{label}: wrong output for input {input:#x}");
                    }
                }
            }
        }
    }
}

/// Track a basis state through a circuit of X/CX/CCX/SWAP.
fn run_classical(dag: &arvak_ir::CircuitDag, mut s: u64) -> u64 {
    let bit = |s: u64, q: &QubitId| s >> q.0 & 1;
    for (_, inst) in dag.topological_ops() {
        let q = &inst.qubits;
        match inst.name() {
            "x" => s ^= 1 << q[0].0,
            "cx" => {
                if bit(s, &q[0]) == 1 {
                    s ^= 1 << q[1].0;
                }
            }
            "ccx" => {
                if bit(s, &q[0]) == 1 && bit(s, &q[1]) == 1 {
                    s ^= 1 << q[2].0;
                }
            }
            "swap" => {
                let (a, b) = (bit(s, &q[0]), bit(s, &q[1]));
                if a != b {
                    s ^= (1 << q[0].0) | (1 << q[1].0);
                }
            }
            "barrier" => {}
            other => panic!("run_classical: unexpected op {other}"),
        }
    }
    s
}

/// Device-wide circuits through the full pipeline at every level:
/// structural checks (semantics checked when small enough).
#[test]
fn wide_circuits_full_pipeline_structure() {
    for (tname, cmap) in topologies() {
        let n = cmap.num_qubits() as usize;
        for level in 0..=3u8 {
            for (bname, basis) in [BASES[0], BASES[3]] {
                let mut c = Circuit::with_size("ghz", n as u32, n as u32);
                c.h(QubitId(0)).unwrap();
                for q in 1..n {
                    c.cx(QubitId(q as u32 - 1), QubitId(q as u32)).unwrap();
                }
                for q in 0..n {
                    c.measure(QubitId(q as u32), ClbitId(q as u32)).unwrap();
                }
                let label = format!("{tname}/o{level}/{bname}");
                let (dag, _) = compile(&c, &cmap, Some(basis()), level)
                    .unwrap_or_else(|e| panic!("{label}: {e}"));
                assert_coupling(&dag, &cmap, &label);
                assert_basis(&dag, &basis(), &label);
                assert_eq!(
                    count_name(&dag, "measure"),
                    count_name(c.dag(), "measure"),
                    "{label}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Basis translation: every standard gate x every preset, full unitary
// ---------------------------------------------------------------------------

#[test]
fn basis_translation_every_gate_every_preset_full_unitary() {
    for (bname, basis) in BASES {
        for k in 0..common::NUM_STD_GATES {
            for seed in 0..6 * common::scale() {
                let mut rng = Rng(seed * 104_729 + k as u64);
                let g = common::std_gate(k, &mut rng);
                let n = g.num_qubits() as usize;
                let label = format!("{bname}/{}/seed{seed}", g.name());
                let mut c = Circuit::with_size("g", n as u32, 0);
                c.dag_mut()
                    .apply(Instruction::gate(g, (0..n as u32).map(QubitId)))
                    .unwrap();

                for with_opt in [false, true] {
                    let mut dag = c.dag().clone();
                    let mut props =
                        PropertySet::new().with_target(CouplingMap::full(n as u32), basis());
                    BasisTranslation
                        .run(&mut dag, &mut props)
                        .unwrap_or_else(|e| panic!("{label}: {e}"));
                    if with_opt {
                        let opt = if basis().contains("sx") && basis().contains("rz") {
                            Optimize1qGates::with_basis(OneQubitBasis::ZSX)
                        } else {
                            Optimize1qGates::new()
                        };
                        opt.run(&mut dag, &mut props).unwrap();
                        BasisTranslation.run(&mut dag, &mut props).unwrap();
                    }
                    assert_basis(&dag, &basis(), &label);
                    let map = refsim::identity_map(n);
                    let want = refsim::unitary(c.dag(), &map, n, false);
                    let got = refsim::unitary(&dag, &map, n, false);
                    let d = refsim::unitary_distance(&want, &got);
                    assert!(
                        d < 1e-7,
                        "{label} (opt={with_opt}): unitary differs by {d:.3e}"
                    );
                }
            }
        }
    }
}

/// Special angles (0, ±π/2, ±π, 2π, tiny, huge) through translation and
/// 1q optimization: branch points of the Euler-angle extraction.
#[test]
fn special_angles_survive_translation_and_optimization() {
    use std::f64::consts::PI;
    let angles = [
        0.0,
        1e-12,
        -1e-12,
        PI / 2.0,
        -PI / 2.0,
        PI,
        -PI,
        PI - 1e-9,
        2.0 * PI,
        3.0 * PI,
        -7.0 * PI / 3.0,
        1e3,
    ];
    for (bname, basis) in BASES {
        for &a in &angles {
            for &b in &[0.0, PI / 2.0, PI, -0.3] {
                let mut c = Circuit::with_size("s", 2, 0);
                c.u(a, b, -a, QubitId(0)).unwrap();
                c.rx(a, QubitId(1)).unwrap();
                c.prx(a, b, QubitId(0)).unwrap();
                c.cp(a, QubitId(0), QubitId(1)).unwrap();
                c.rzz(a, QubitId(1), QubitId(0)).unwrap();
                c.ry(b, QubitId(1)).unwrap();
                c.crx(a, QubitId(1), QubitId(0)).unwrap();
                for level in 0..=3u8 {
                    let label = format!("{bname}/o{level}/a={a}/b={b}");
                    let (dag, props) = compile(&c, &CouplingMap::linear(2), Some(basis()), level)
                        .unwrap_or_else(|e| panic!("{label}: {e}"));
                    assert_basis(&dag, &basis(), &label);
                    let mut rng = Rng(7);
                    assert_unitary_semantics(c.dag(), &dag, &props, &mut rng, 3, 4, &label);
                }
            }
        }
    }
}

/// `measure` and `reset` are not in every basis-gate list; they must pass
/// through translation untouched anyway.
#[test]
fn non_gate_instructions_pass_through_translation() {
    for (bname, basis) in BASES {
        let mut c = Circuit::with_size("m", 2, 2);
        c.h(QubitId(0)).unwrap();
        c.reset(QubitId(1)).unwrap();
        c.delay(QubitId(1), 40).unwrap();
        c.cx(QubitId(0), QubitId(1)).unwrap();
        c.measure(QubitId(0), ClbitId(1)).unwrap();
        c.measure(QubitId(1), ClbitId(0)).unwrap();
        let mut dag = c.dag().clone();
        let mut props = PropertySet::new().with_target(CouplingMap::linear(2), basis());
        BasisTranslation
            .run(&mut dag, &mut props)
            .unwrap_or_else(|e| panic!("{bname}: {e}"));
        let kinds: Vec<&InstructionKind> = dag.topological_ops().map(|(_, i)| &i.kind).collect();
        assert!(
            kinds.iter().any(|k| matches!(k, InstructionKind::Reset)),
            "{bname}"
        );
        assert!(
            kinds
                .iter()
                .any(|k| matches!(k, InstructionKind::Delay { duration: 40 })),
            "{bname}"
        );
        assert_eq!(count_name(&dag, "measure"), 2, "{bname}");
        assert_outcome_semantics(c.dag(), &dag, &props, 4, bname);
    }
}

// ---------------------------------------------------------------------------
// Proptest entry point (failures persisted under proptest-regressions/)
// ---------------------------------------------------------------------------

mod prop {
    use super::*;
    use proptest::prelude::*;

    fn case_count() -> u32 {
        std::env::var("PROPTEST_CASES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(48)
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: case_count(),
            max_shrink_iters: 100,
            .. ProptestConfig::default()
        })]

        /// Random circuit (full gate set, barriers, mid-circuit measure /
        /// reset) x random topology x level x basis: coupling, basis and
        /// exact-distribution / state equivalence must all hold.
        #[test]
        fn prop_pipeline_correct(
            seed in any::<u64>(),
            topo in 0usize..5,
            level in 0u8..=3,
            basis_idx in 0usize..BASES.len(),
            measured in any::<bool>(),
        ) {
            let (tname, cmap) = topologies().swap_remove(topo);
            let (bname, basis) = BASES[basis_idx];
            let mut rng = Rng(seed);
            let n = 2 + rng.below(4);
            let opts = if measured {
                GenOpts { n, num_clbits: n, ops: 24, barrier_pct: 6, measure_pct: 10, reset_pct: 5, max_nonunitary: 6 }
            } else {
                GenOpts::unitary(n, 24)
            };
            let circuit = random_circuit(&mut rng, opts);
            let label = format!("{tname}/o{level}/{bname}/seed{seed:#x}/measured={measured}");
            let (dag, props) = compile(&circuit, &cmap, Some(basis()), level)
                .unwrap_or_else(|e| panic!("{label}: compile failed: {e}"));
            assert_coupling(&dag, &cmap, &label);
            assert_basis(&dag, &basis(), &label);
            if measured {
                assert_outcome_semantics(circuit.dag(), &dag, &props, MAX_COMPACT, &label);
            } else {
                assert_unitary_semantics(circuit.dag(), &dag, &props, &mut rng, 3, MAX_COMPACT, &label);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Symbolic parameters: compile first, bind afterwards
// ---------------------------------------------------------------------------

fn bind_gate(g: &StandardGate, vals: &[(&str, f64)]) -> StandardGate {
    use arvak_ir::ParameterExpression as P;
    let b = |p: &P| {
        let mut p = p.clone();
        for (name, v) in vals {
            p = p.bind(name, *v);
        }
        P::constant(p.as_f64().expect("all symbols bound"))
    };
    match g {
        StandardGate::Rx(p) => StandardGate::Rx(b(p)),
        StandardGate::Ry(p) => StandardGate::Ry(b(p)),
        StandardGate::Rz(p) => StandardGate::Rz(b(p)),
        StandardGate::P(p) => StandardGate::P(b(p)),
        StandardGate::CRx(p) => StandardGate::CRx(b(p)),
        StandardGate::CRy(p) => StandardGate::CRy(b(p)),
        StandardGate::CRz(p) => StandardGate::CRz(b(p)),
        StandardGate::CP(p) => StandardGate::CP(b(p)),
        StandardGate::RXX(p) => StandardGate::RXX(b(p)),
        StandardGate::RYY(p) => StandardGate::RYY(b(p)),
        StandardGate::RZZ(p) => StandardGate::RZZ(b(p)),
        StandardGate::U(a, p, l) => StandardGate::U(b(a), b(p), b(l)),
        StandardGate::PRX(a, p) => StandardGate::PRX(b(a), b(p)),
        other => other.clone(),
    }
}

fn bind_dag(dag: &arvak_ir::CircuitDag, vals: &[(&str, f64)]) -> arvak_ir::CircuitDag {
    let mut out = arvak_ir::CircuitDag::new();
    let mut qs: Vec<QubitId> = dag.qubits().collect();
    qs.sort_by_key(|q| q.0);
    for q in qs {
        out.add_qubit(q);
    }
    for c in dag.clbits() {
        out.add_clbit(c);
    }
    for (_, inst) in dag.topological_ops() {
        let mut inst = inst.clone();
        if let InstructionKind::Gate(g) = &mut inst.kind {
            if let arvak_ir::GateKind::Standard(s) = &g.kind {
                g.kind = arvak_ir::GateKind::Standard(bind_gate(s, vals));
            }
        }
        out.apply(inst).unwrap();
    }
    out
}

#[test]
fn symbolic_parameters_compile_then_bind() {
    use arvak_ir::ParameterExpression as P;
    let syms = ["a", "b", "c"];
    for (tname, cmap) in topologies().into_iter().take(3) {
        for level in 0..=3u8 {
            for (bname, basis) in BASES {
                for seed in 0..2 * common::scale() {
                    let mut rng = Rng(seed * 977 + u64::from(level) + bname.len() as u64);
                    let n = 2 + rng.below(3);
                    let mut c = Circuit::with_size("sym", n as u32, 0);
                    for _ in 0..16 {
                        let sym = |rng: &mut Rng| {
                            let base = P::symbol(syms[rng.below(3)]);
                            if rng.below(2) == 0 {
                                P::Mul(Box::new(P::constant(rng.angle())), Box::new(base))
                            } else {
                                base
                            }
                        };
                        let qs = common::distinct(&mut rng, n, 2);
                        let g = match rng.below(9) {
                            0 => StandardGate::Rx(sym(&mut rng)),
                            1 => StandardGate::Ry(sym(&mut rng)),
                            2 => StandardGate::Rz(sym(&mut rng)),
                            3 => StandardGate::P(sym(&mut rng)),
                            4 => StandardGate::U(sym(&mut rng), sym(&mut rng), sym(&mut rng)),
                            5 => StandardGate::CRz(sym(&mut rng)),
                            6 => StandardGate::RZZ(sym(&mut rng)),
                            7 => StandardGate::H,
                            _ => StandardGate::CX,
                        };
                        let k = g.num_qubits() as usize;
                        c.dag_mut()
                            .apply(Instruction::gate(g, qs[..k].to_vec()))
                            .unwrap();
                    }
                    let label = format!("{tname}/o{level}/{bname}/seed{seed}");
                    let (dag, props) = compile(&c, &cmap, Some(basis()), level)
                        .unwrap_or_else(|e| panic!("{label}: symbolic compile failed: {e}"));
                    assert_basis(&dag, &basis(), &label);
                    for _ in 0..2 {
                        let vals = [("a", rng.angle()), ("b", rng.angle()), ("c", rng.angle())];
                        let want = bind_dag(c.dag(), &vals);
                        let got = bind_dag(&dag, &vals);
                        assert_unitary_semantics(
                            &want,
                            &got,
                            &props,
                            &mut rng,
                            2,
                            MAX_COMPACT,
                            &label,
                        );
                    }
                }
            }
        }
    }
}
