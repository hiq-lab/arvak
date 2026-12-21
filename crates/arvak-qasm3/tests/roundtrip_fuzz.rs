//! Seeded round-trip fuzzing: Circuit -> QASM3 -> Circuit (and QASM2).
//!
//! Covers the full standard gate set with random and special angles,
//! barriers, mid-circuit measure/reset, delays, global phase and multiple
//! clbits. Each round trip must preserve
//! - qubit / clbit counts,
//! - the exact instruction sequence (angles bit-for-bit, except the
//!   emitter's documented snapping to ±π, ±π/2, ±π/4 within 1e-10),
//! - semantics, checked with the independent reference simulator
//!   (full unitary INCLUDING global phase for unitary circuits, exact
//!   outcome distributions for measured ones).
//!
//! `emit` must also be a fixed point: emit(parse(emit(c))) == emit(c).

#[path = "../../arvak-compile/tests/common/refsim.rs"]
mod refsim;

use std::f64::consts::PI;

use arvak_ir::{
    Circuit, ClbitId, GateKind, Instruction, InstructionKind, ParameterExpression, QubitId,
    StandardGate,
};
use arvak_qasm3::{emit, emit_qasm2, parse};
use refsim::Rng;

fn scale() -> u64 {
    std::env::var("ARVAK_HARNESS_SCALE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1)
        .max(1)
}

/// Angles that stress the formatter: special values, branch points,
/// tiny/huge magnitudes, subnormals, values just off a π-multiple.
fn special_angle(rng: &mut Rng) -> f64 {
    const S: [f64; 22] = [
        0.0,
        -0.0,
        PI,
        -PI,
        PI / 2.0,
        -PI / 2.0,
        PI / 4.0,
        -PI / 4.0,
        2.0 * PI,
        3.0 * PI / 4.0,
        PI + 1e-9,
        PI - 1e-11,
        1e-300,
        -5e-324,
        1e-17,
        123_456.789,
        -9.87e5,
        1.0 / 3.0,
        0.1,
        1e15,
        0.30000000000000004,
        2.0,
    ];
    S[rng.below(S.len())]
}

fn angle(rng: &mut Rng) -> f64 {
    if rng.below(4) == 0 {
        special_angle(rng)
    } else {
        rng.angle()
    }
}

fn gate(k: usize, rng: &mut Rng) -> StandardGate {
    let mut a = || ParameterExpression::constant(angle(rng));
    match k {
        0 => StandardGate::X,
        1 => StandardGate::Y,
        2 => StandardGate::Z,
        3 => StandardGate::H,
        4 => StandardGate::S,
        5 => StandardGate::Sdg,
        6 => StandardGate::T,
        7 => StandardGate::Tdg,
        8 => StandardGate::SX,
        9 => StandardGate::SXdg,
        10 => StandardGate::Rx(a()),
        11 => StandardGate::Ry(a()),
        12 => StandardGate::Rz(a()),
        13 => StandardGate::P(a()),
        14 => StandardGate::U(a(), a(), a()),
        15 => StandardGate::PRX(a(), a()),
        16 => StandardGate::CX,
        17 => StandardGate::CY,
        18 => StandardGate::CZ,
        19 => StandardGate::CH,
        20 => StandardGate::Swap,
        21 => StandardGate::ISwap,
        22 => StandardGate::CRx(a()),
        23 => StandardGate::CRy(a()),
        24 => StandardGate::CRz(a()),
        25 => StandardGate::CP(a()),
        26 => StandardGate::RXX(a()),
        27 => StandardGate::RYY(a()),
        28 => StandardGate::RZZ(a()),
        29 => StandardGate::ECR,
        30 => StandardGate::CCX,
        31 => StandardGate::CSwap,
        _ => unreachable!(),
    }
}
const NUM_GATES: usize = 32;

fn distinct(rng: &mut Rng, n: usize, k: usize) -> Vec<QubitId> {
    let mut pool: Vec<u32> = (0..n as u32).collect();
    (0..k)
        .map(|_| {
            let i = rng.below(pool.len());
            QubitId(pool.swap_remove(i))
        })
        .collect()
}

fn random_circuit(rng: &mut Rng, measured: bool) -> Circuit {
    let n = 1 + rng.below(5);
    let nc = if measured {
        1 + rng.below(4)
    } else {
        rng.below(3)
    };
    let mut c = Circuit::with_size("fuzz", n as u32, nc as u32);
    let mut nonunitary = 0;
    for _ in 0..rng.below(30) {
        let roll = rng.below(100);
        if roll < 6 {
            let k = 1 + rng.below(n);
            c.barrier(distinct(rng, n, k)).unwrap();
        } else if roll < 9 {
            let d = rng.below(1000) as u64;
            c.delay(QubitId(rng.below(n) as u32), d).unwrap();
        } else if measured && nonunitary < 6 && roll < 17 {
            let q = QubitId(rng.below(n) as u32);
            c.measure(q, ClbitId(rng.below(nc) as u32)).unwrap();
            nonunitary += 1;
        } else if measured && nonunitary < 6 && roll < 21 {
            c.reset(QubitId(rng.below(n) as u32)).unwrap();
            nonunitary += 1;
        } else {
            let g = loop {
                let g = gate(rng.below(NUM_GATES), rng);
                if g.num_qubits() as usize <= n {
                    break g;
                }
            };
            let qs = distinct(rng, n, g.num_qubits() as usize);
            c.dag_mut().apply(Instruction::gate(g, qs)).unwrap();
        }
    }
    if rng.below(2) == 0 {
        let ph = angle(rng);
        c.dag_mut().set_global_phase(ph);
    }
    c
}

/// Angle equality modulo the emitter's documented π-fraction snapping.
fn angles_match(a: f64, b: f64) -> bool {
    if a.to_bits() == b.to_bits() || a == b {
        return true;
    }
    let snaps = [PI, PI / 2.0, PI / 4.0, -PI, -PI / 2.0, -PI / 4.0];
    snaps.iter().any(|&s| (a - s).abs() < 1e-10 && b == s)
}

fn params(g: &GateKind) -> Vec<f64> {
    match g {
        GateKind::Standard(s) => s.parameters().iter().map(|p| p.as_f64().unwrap()).collect(),
        GateKind::Custom(c) => c.params.iter().map(|p| p.as_f64().unwrap()).collect(),
    }
}

fn assert_same_program(a: &Circuit, b: &Circuit, label: &str) {
    assert_eq!(a.num_qubits(), b.num_qubits(), "{label}: qubit count");
    assert_eq!(a.num_clbits(), b.num_clbits(), "{label}: clbit count");
    // Compare per-wire op sequences (topological order of independent
    // ops is not unique).
    for q in 0..a.num_qubits() as u32 {
        let seq = |c: &Circuit| -> Vec<Instruction> {
            c.dag()
                .topological_ops()
                .filter(|(_, i)| i.qubits.contains(&QubitId(q)))
                .map(|(_, i)| i.clone())
                .collect()
        };
        let (sa, sb) = (seq(a), seq(b));
        assert_eq!(sa.len(), sb.len(), "{label}: op count on q{q}");
        for (x, y) in sa.iter().zip(&sb) {
            assert_eq!(x.qubits, y.qubits, "{label}: operands on q{q}");
            assert_eq!(x.clbits, y.clbits, "{label}: clbits on q{q}");
            match (&x.kind, &y.kind) {
                (InstructionKind::Gate(gx), InstructionKind::Gate(gy)) => {
                    assert_eq!(gx.name(), gy.name(), "{label}: gate on q{q}");
                    let (px, py) = (params(&gx.kind), params(&gy.kind));
                    assert_eq!(px.len(), py.len(), "{label}");
                    for (u, v) in px.iter().zip(&py) {
                        assert!(
                            angles_match(*u, *v),
                            "{label}: {} angle {u:e} came back as {v:e}",
                            gx.name()
                        );
                    }
                }
                (kx, ky) => assert_eq!(kx, ky, "{label}: instruction on q{q}"),
            }
        }
    }
}

fn is_unitary(c: &Circuit) -> bool {
    c.dag()
        .topological_ops()
        .all(|(_, i)| !matches!(i.kind, InstructionKind::Measure | InstructionKind::Reset))
}

fn assert_same_semantics(a: &Circuit, b: &Circuit, exact_phase: bool, label: &str) {
    let n = a.num_qubits();
    let map = refsim::identity_map(n);
    if is_unitary(a) {
        let ua = refsim::unitary(a.dag(), &map, n, true);
        let ub = refsim::unitary(b.dag(), &map, n, true);
        let d = if exact_phase {
            let fa: Vec<_> = ua.iter().flatten().copied().collect();
            let fb: Vec<_> = ub.iter().flatten().copied().collect();
            refsim::exact_distance(&fa, &fb)
        } else {
            refsim::unitary_distance(&ua, &ub)
        };
        assert!(d < 1e-8, "{label}: unitary differs by {d:.3e}");
    } else {
        let da = refsim::outcome_distribution(a.dag(), &map, n, None);
        let db = refsim::outcome_distribution(b.dag(), &map, n, None);
        let d = refsim::tvd(&da, &db);
        assert!(d < 1e-9, "{label}: distribution differs (TVD {d:.3e})");
    }
}

#[test]
fn qasm3_roundtrip_fuzz() {
    for seed in 0..400 * scale() {
        let mut rng = Rng(seed);
        let c = random_circuit(&mut rng, seed % 2 == 0);
        let label = format!("seed{seed}");
        let text = emit(&c).unwrap_or_else(|e| panic!("{label}: emit failed: {e}"));
        let back = parse(&text).unwrap_or_else(|e| panic!("{label}: parse failed: {e}\n{text}"));
        assert_same_program(&c, &back, &label);
        // Global phase must survive (gphase), bit-exact up to π-snapping.
        assert!(
            angles_match(c.dag().global_phase(), back.dag().global_phase()),
            "{label}: global phase {} came back as {}\n{text}",
            c.dag().global_phase(),
            back.dag().global_phase()
        );
        assert_same_semantics(&c, &back, true, &label);
        let again = emit(&back).unwrap();
        assert_eq!(text, again, "{label}: emit is not a fixed point");
    }
}

#[test]
fn qasm2_roundtrip_fuzz() {
    for seed in 0..400 * scale() {
        let mut rng = Rng(seed ^ 0x5EED);
        let c = random_circuit(&mut rng, seed % 2 == 0);
        let label = format!("seed{seed}");
        let text = emit_qasm2(&c).unwrap_or_else(|e| panic!("{label}: emit failed: {e}"));
        let back = parse(&text).unwrap_or_else(|e| panic!("{label}: parse failed: {e}\n{text}"));
        // QASM2 has no delay: the emitter writes it as a comment.
        assert_eq!(c.num_qubits(), back.num_qubits(), "{label}");
        assert_eq!(c.num_clbits(), back.num_clbits(), "{label}");
        // QASM2 has no gphase either: compare up to global phase.
        assert_same_semantics(&c, &back, false, &label);
    }
}

/// Hand-written inputs: header variants, includes, gphase forms, angle
/// expressions and register broadcasting.
#[test]
fn qasm3_parse_corpus() {
    let cases: &[(&str, &str)] = &[
        (
            "no include, builtin U",
            "OPENQASM 3.0;\nqubit[1] q;\nU(pi/2, 0, pi) q[0];\n",
        ),
        (
            "version 3 without minor",
            "OPENQASM 3;\ninclude \"stdgates.inc\";\nqubit[2] q;\nh q[0];\ncx q[0], q[1];\n",
        ),
        (
            "angle expressions",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[1] q;\nrz(-pi/4 + 2*pi) q[0];\nrx(1.5e-3) q[0];\nry(-(pi)/3) q[0];\n",
        ),
        (
            "gphase forms",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[1] q;\ngphase(pi/8);\nx q[0];\ngphase(-0.25);\n",
        ),
        (
            "register broadcast",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[3] q;\nbit[3] c;\nh q;\nc = measure q;\n",
        ),
        (
            "two registers",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[2] a;\nqubit[1] b;\nbit[1] r;\ncx a[1], b[0];\nr[0] = measure b[0];\n",
        ),
        (
            "qasm2",
            "OPENQASM 2.0;\ninclude \"qelib1.inc\";\nqreg q[2];\ncreg c[2];\nu3(0.1,0.2,0.3) q[0];\ncx q[0],q[1];\nmeasure q -> c;\n",
        ),
    ];
    for (label, src) in cases {
        let c = parse(src).unwrap_or_else(|e| panic!("{label}: {e}"));
        let text = emit(&c).unwrap();
        let back = parse(&text).unwrap_or_else(|e| panic!("{label}: re-parse: {e}\n{text}"));
        assert_same_program(&c, &back, label);
        assert_same_semantics(&c, &back, true, label);
    }

    // Specific semantic expectations.
    let c = parse(cases[3].1).unwrap();
    assert!((c.dag().global_phase() - (PI / 8.0 - 0.25)).abs() < 1e-12);
    let c = parse(cases[2].1).unwrap();
    let ops: Vec<_> = c.dag().topological_ops().map(|(_, i)| i.clone()).collect();
    let p = |i: usize| match &ops[i].kind {
        InstructionKind::Gate(g) => params(&g.kind)[0],
        _ => unreachable!(),
    };
    assert!((p(0) - (-PI / 4.0 + 2.0 * PI)).abs() < 1e-15);
    assert!((p(1) - 1.5e-3).abs() < 1e-18);
    assert!((p(2) + PI / 3.0).abs() < 1e-15);
}

/// Inputs that must be rejected rather than silently mis-lowered.
#[test]
fn qasm3_rejects_unsupported_constructs() {
    let bad: &[(&str, &str)] = &[
        (
            "if statement",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[1] q;\nbit[1] c;\nc[0] = measure q[0];\nif (c[0]) x q[0];\n",
        ),
        (
            "for loop",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[2] q;\nfor int i in [0:1] { h q[i]; }\n",
        ),
        ("unknown gate", "OPENQASM 3.0;\nqubit[1] q;\nfoo q[0];\n"),
        (
            "out of range",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[2] q;\nh q[2];\n",
        ),
        (
            "measure size mismatch",
            "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[3] q;\nbit[2] c;\nc = measure q;\n",
        ),
        (
            "symbolic gphase",
            "OPENQASM 3.0;\ninput float theta;\nqubit[1] q;\ngphase(theta);\n",
        ),
        (
            "ctrl gphase",
            "OPENQASM 3.0;\nqubit[1] q;\nctrl @ gphase(0.5) q[0];\n",
        ),
    ];
    for (label, src) in bad {
        assert!(parse(src).is_err(), "{label}: must be rejected");
    }
}

/// A classically-conditioned gate cannot enter a circuit at all (the DAG
/// rejects it), so the emitter can never silently drop a condition.
#[test]
fn conditioned_gates_never_reach_the_emitter() {
    use arvak_ir::{ClassicalCondition, Gate};
    let mut c = Circuit::with_size("c", 1, 1);
    let g = Gate::standard(StandardGate::X).with_condition(ClassicalCondition::new("c", 1));
    assert!(
        c.dag_mut()
            .apply(Instruction::gate(g, [QubitId(0)]))
            .is_err()
    );
}

/// Huge/tiny/negative-zero angles survive bit-for-bit (except -0.0, which
/// is numerically equal).
#[test]
fn extreme_angles_roundtrip_exactly() {
    for &a in &[
        f64::MIN_POSITIVE,
        5e-324,
        1e-300,
        -1e-17,
        1e15,
        -1e300,
        f64::MAX,
        1.0 / 3.0,
        PI + 2e-10,
    ] {
        let mut c = Circuit::with_size("a", 1, 0);
        c.rz(a, QubitId(0)).unwrap();
        let text = emit(&c).unwrap();
        let back = parse(&text).unwrap_or_else(|e| panic!("{a:e}: {e}\n{text}"));
        let got = back
            .dag()
            .topological_ops()
            .find_map(|(_, i)| match &i.kind {
                InstructionKind::Gate(g) => Some(params(&g.kind)[0]),
                _ => None,
            })
            .unwrap();
        assert!(got == a, "{a:e} came back as {got:e}\n{text}");
    }
}

/// Non-finite angles cannot be represented in QASM: emitting must fail
/// instead of writing `NaN`/`inf` tokens no parser accepts.
#[test]
fn non_finite_angles_are_rejected_by_the_emitter() {
    for a in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut c = Circuit::with_size("a", 1, 0);
        c.rz(a, QubitId(0)).unwrap();
        assert!(emit(&c).is_err(), "{a}: emitted unparseable QASM3");
        assert!(emit_qasm2(&c).is_err(), "{a}: emitted unparseable QASM2");
    }
}
