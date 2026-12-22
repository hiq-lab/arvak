//! Gate definitions, the stdgates/qelib1 prelude, operand broadcasting and
//! constant math functions in the QASM3 importer.
//!
//! Before 3.0 the importer parsed `gate` definitions but threw the bodies
//! away (every call failed with "Unknown gate"), lacked `cu`/`cu3`/`cs`/
//! `csx`/`ccz`/`rzx`/`dcx`, rejected `cx a, b;` on registers and could not
//! evaluate `sin(0.3)`. Reported by the Qiskit, PennyLane, Cirq, QECX and
//! arvak-lite hardening suites (2026-12-21).
//!
//! Semantics are checked with the independent reference simulator against
//! matrices written out here, INCLUDING global phase.

#[path = "../../arvak-compile/tests/common/refsim.rs"]
mod refsim;

use arvak_ir::{Circuit, InstructionKind};
use arvak_qasm3::parse;
use num_complex::Complex64 as C;
use refsim::Rng;

const HDR: &str = "OPENQASM 3.0;\ninclude \"stdgates.inc\";\n";

fn expi(x: f64) -> C {
    C::from_polar(1.0, x)
}

/// Full unitary (columns) of a parsed, measurement-free circuit.
fn unitary_of(c: &Circuit) -> Vec<Vec<C>> {
    let n = c.num_qubits();
    refsim::unitary(c.dag(), &refsim::identity_map(n), n, true)
}

/// Unitary of a single k-qubit matrix acting on qubits `0..k`, with qubit 0
/// as the most significant (first) operand.
fn unitary_of_matrix(m: &[C], k: usize) -> Vec<Vec<C>> {
    let qs: Vec<usize> = (0..k).collect();
    (0..1usize << k)
        .map(|col| {
            let mut sv = vec![refsim::ZERO; 1 << k];
            sv[col] = refsim::ONE;
            refsim::apply_matrix(&mut sv, m, &qs);
            sv
        })
        .collect()
}

fn assert_exact(a: &[Vec<C>], b: &[Vec<C>], label: &str) {
    let fa: Vec<C> = a.iter().flatten().copied().collect();
    let fb: Vec<C> = b.iter().flatten().copied().collect();
    let d = refsim::exact_distance(&fa, &fb);
    assert!(
        d < 1e-10,
        "{label}: unitary differs by {d:.3e} (global phase included)"
    );
}

fn u3(theta: f64, phi: f64, lam: f64) -> [C; 4] {
    let (s, c) = (theta / 2.0).sin_cos();
    [
        C::new(c, 0.0),
        -expi(lam) * s,
        expi(phi) * s,
        expi(phi + lam) * c,
    ]
}

/// Controlled 1q matrix, control = first operand.
fn controlled(u: [C; 4]) -> Vec<C> {
    let z = refsim::ZERO;
    let o = refsim::ONE;
    vec![
        o, z, z, z, //
        z, o, z, z, //
        z, z, u[0], u[1], //
        z, z, u[2], u[3],
    ]
}

fn diag(values: &[C]) -> Vec<C> {
    let n = values.len();
    let mut m = vec![refsim::ZERO; n * n];
    for (i, v) in values.iter().enumerate() {
        m[i * n + i] = *v;
    }
    m
}

#[test]
fn prelude_gates_match_their_matrices_exactly() {
    let mut rng = Rng(0x5eed_3000);
    let o = refsim::ONE;
    let i = refsim::I;
    for trial in 0..25 {
        let (t, p, l, g) = (rng.angle(), rng.angle(), rng.angle(), rng.angle());
        let sx = {
            let a = C::new(0.5, 0.5);
            let b = C::new(0.5, -0.5);
            [a, b, b, a]
        };
        let (s, c) = (t / 2.0).sin_cos();
        let rzx = {
            let z = refsim::ZERO;
            let mi = C::new(0.0, -s);
            let pi = C::new(0.0, s);
            let cc = C::new(c, 0.0);
            vec![
                cc, mi, z, z, //
                mi, cc, z, z, //
                z, z, cc, pi, //
                z, z, pi, cc,
            ]
        };
        let dcx = {
            // |a b> -> |b, a xor b>, index = 2a + b.
            let mut m = vec![refsim::ZERO; 16];
            for a in 0..2usize {
                for b in 0..2usize {
                    let col = 2 * a + b;
                    let row = 2 * b + (a ^ b);
                    m[row * 4 + col] = o;
                }
            }
            m
        };
        let cu = {
            let base = u3(t, p, l);
            let ph = expi(g);
            controlled([base[0] * ph, base[1] * ph, base[2] * ph, base[3] * ph])
        };
        let cases: Vec<(String, Vec<C>, usize)> = vec![
            (
                format!("cu3({t}, {p}, {l}) q[0], q[1];"),
                controlled(u3(t, p, l)),
                2,
            ),
            (format!("cu({t}, {p}, {l}, {g}) q[0], q[1];"), cu, 2),
            ("cs q[0], q[1];".into(), diag(&[o, o, o, i]), 2),
            ("csdg q[0], q[1];".into(), diag(&[o, o, o, -i]), 2),
            ("csx q[0], q[1];".into(), controlled(sx), 2),
            (
                "ccz q[0], q[1], q[2];".into(),
                diag(&[o, o, o, o, o, o, o, -o]),
                3,
            ),
            (format!("rzx({t}) q[0], q[1];"), rzx, 2),
            ("dcx q[0], q[1];".into(), dcx, 2),
        ];
        for (stmt, matrix, k) in cases {
            let src = format!("{HDR}qubit[{k}] q;\n{stmt}\n");
            let c = parse(&src).unwrap_or_else(|e| panic!("{stmt}: {e}"));
            assert_exact(
                &unitary_of(&c),
                &unitary_of_matrix(&matrix, k),
                &format!("trial {trial}: {stmt}"),
            );
        }
    }
}

#[test]
fn user_gate_definitions_are_inlined_with_parameters() {
    let defined = parse(&format!(
        "{HDR}gate foo(t) a, b {{ rx(t) a; cx a, b; }}\n\
         gate bar(x, y) a, b {{ foo(2 * x + y) b, a; rz(-y / 2) a; barrier a, b; }}\n\
         qubit[3] q;\nbar(0.3, -1.1) q[2], q[0];\nfoo(0.7) q[0], q[1];\n"
    ))
    .unwrap();
    let explicit = parse(&format!(
        "{HDR}qubit[3] q;\nrx(2 * 0.3 + -1.1) q[0];\ncx q[0], q[2];\nrz(1.1 / 2) q[2];\n\
         rx(0.7) q[0];\ncx q[0], q[1];\n"
    ))
    .unwrap();
    assert_exact(&unitary_of(&defined), &unitary_of(&explicit), "foo/bar");
    let barriers = defined
        .dag()
        .topological_ops()
        .filter(|(_, i)| matches!(i.kind, InstructionKind::Barrier))
        .count();
    assert_eq!(barriers, 1, "barrier inside a gate body is kept");
}

#[test]
fn one_qubit_user_gate_broadcasts_over_a_register() {
    let c = parse(&format!(
        "{HDR}gate hz a {{ h a; z a; }}\nqubit[3] q;\nhz q;\n"
    ))
    .unwrap();
    assert_eq!(c.dag().num_ops(), 6);
}

#[test]
fn builtin_names_win_over_emitted_definitions() {
    // Arvak's emitter writes `gate prx(...)` bodies that are only correct up
    // to global phase; the call must still map to the native PRX.
    let c = parse(&format!(
        "{HDR}gate prx(_gate_p_0, _gate_p_1) _gate_q_0 {{ rz(-_gate_p_1) _gate_q_0; \
         rx(_gate_p_0) _gate_q_0; rz(_gate_p_1) _gate_q_0; }}\nqubit[1] q;\nprx(0.4, 0.2) q[0];\n"
    ))
    .unwrap();
    let names: Vec<String> = c
        .dag()
        .topological_ops()
        .map(|(_, i)| i.name().to_string())
        .collect();
    assert_eq!(names, vec!["prx"]);
}

#[test]
fn multi_qubit_gates_broadcast_over_registers() {
    let broadcast = parse(&format!(
        "{HDR}qubit[2] a;\nqubit[2] b;\nh a;\ncx a, b;\ncz a, b[0];\n"
    ))
    .unwrap();
    let explicit = parse(&format!(
        "{HDR}qubit[2] a;\nqubit[2] b;\nh a[0];\nh a[1];\ncx a[0], b[0];\ncx a[1], b[1];\n\
         cz a[0], b[0];\ncz a[1], b[0];\n"
    ))
    .unwrap();
    assert_eq!(broadcast.dag().num_ops(), explicit.dag().num_ops());
    assert_exact(&unitary_of(&broadcast), &unitary_of(&explicit), "broadcast");
}

#[test]
fn constant_math_functions_are_evaluated() {
    let c = parse(&format!(
        "{HDR}qubit[1] q;\nry(sin(0.3)) q[0];\nrz(sqrt(2.0) * cos(pi / 3)) q[0];\nrx(2 ** 3) q[0];\n"
    ))
    .unwrap();
    let explicit = parse(&format!(
        "{HDR}qubit[1] q;\nry({}) q[0];\nrz({}) q[0];\nrx(8.0) q[0];\n",
        0.3_f64.sin(),
        2.0_f64.sqrt() * (std::f64::consts::PI / 3.0).cos()
    ))
    .unwrap();
    assert_exact(&unitary_of(&c), &unitary_of(&explicit), "math functions");
}

#[test]
fn invalid_definitions_and_broadcasts_are_rejected() {
    let bad: &[(&str, String)] = &[
        (
            "recursive definition",
            format!("{HDR}gate loop a {{ loop a; }}\nqubit[1] q;\nloop q[0];\n"),
        ),
        (
            "mutual recursion",
            format!("{HDR}gate f a {{ g a; }}\ngate g a {{ f a; }}\nqubit[1] q;\nf q[0];\n"),
        ),
        (
            "wrong parameter count",
            format!("{HDR}gate foo(t) a {{ rx(t) a; }}\nqubit[1] q;\nfoo q[0];\n"),
        ),
        (
            "wrong qubit count",
            format!("{HDR}gate foo a, b {{ cx a, b; }}\nqubit[3] q;\nfoo q[0], q[1], q[2];\n"),
        ),
        (
            "duplicate definition",
            format!("{HDR}gate foo a {{ x a; }}\ngate foo a {{ y a; }}\nqubit[1] q;\nfoo q[0];\n"),
        ),
        (
            "undefined qubit in body",
            format!("{HDR}gate foo a {{ x b; }}\nqubit[1] q;\nfoo q[0];\n"),
        ),
        (
            "broadcast size mismatch",
            format!("{HDR}qubit[2] a;\nqubit[3] b;\ncx a, b;\n"),
        ),
        (
            "symbolic math function",
            format!("{HDR}input float t;\nqubit[1] q;\nry(sin(t)) q[0];\n"),
        ),
        (
            "non-finite math function",
            format!("{HDR}qubit[1] q;\nry(ln(0)) q[0];\n"),
        ),
    ];
    for (label, src) in bad {
        assert!(parse(src).is_err(), "{label}: must be rejected");
    }
}
