//! Independent reference simulator for correctness tests.
//!
//! Deliberately shares NO code with the compiler (`VerifyCompilation`,
//! `unitary.rs`) or the simulator backend: every gate matrix is written
//! out here from its textbook / Qiskit definition, so a wrong matrix in the
//! compiler cannot hide behind the same wrong matrix in the oracle.
//!
//! Conventions
//! - Little-endian state indices: qubit `k` is bit `k` of the index
//!   (Qiskit convention).
//! - Gate matrices are written with the FIRST operand as the most
//!   significant local bit (textbook convention, `CX(control, target)`).
//! - Measured circuits are simulated by exact branching on every
//!   measurement / reset, yielding the exact classical-outcome distribution.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::f64::consts::{FRAC_1_SQRT_2, PI};

use arvak_ir::{CircuitDag, GateKind, InstructionKind, StandardGate};
use num_complex::Complex64 as C;

pub const ZERO: C = C { re: 0.0, im: 0.0 };
pub const ONE: C = C { re: 1.0, im: 0.0 };
pub const I: C = C { re: 0.0, im: 1.0 };

fn c(re: f64, im: f64) -> C {
    C::new(re, im)
}

fn expi(phi: f64) -> C {
    C::from_polar(1.0, phi)
}

/// Embed a 1-qubit matrix `u` as the controlled-`u` (control = operand 0).
fn controlled(u: [C; 4]) -> Vec<C> {
    let mut m = vec![ZERO; 16];
    m[0] = ONE;
    m[5] = ONE;
    m[2 * 4 + 2] = u[0];
    m[2 * 4 + 3] = u[1];
    m[3 * 4 + 2] = u[2];
    m[3 * 4 + 3] = u[3];
    m
}

fn rx_m(t: f64) -> [C; 4] {
    let (co, si) = ((t / 2.0).cos(), (t / 2.0).sin());
    [c(co, 0.0), c(0.0, -si), c(0.0, -si), c(co, 0.0)]
}

fn ry_m(t: f64) -> [C; 4] {
    let (co, si) = ((t / 2.0).cos(), (t / 2.0).sin());
    [c(co, 0.0), c(-si, 0.0), c(si, 0.0), c(co, 0.0)]
}

fn rz_m(t: f64) -> [C; 4] {
    [expi(-t / 2.0), ZERO, ZERO, expi(t / 2.0)]
}

/// exp(-i t/2 P⊗P) for a Pauli P given as a 2x2 matrix.
fn pauli_pair_rotation(p: [C; 4], t: f64) -> Vec<C> {
    // P⊗P (first operand high)
    let mut pp = vec![ZERO; 16];
    for a in 0..2 {
        for b in 0..2 {
            for cc in 0..2 {
                for d in 0..2 {
                    pp[(a * 2 + cc) * 4 + (b * 2 + d)] = p[a * 2 + b] * p[cc * 2 + d];
                }
            }
        }
    }
    let (co, si) = ((t / 2.0).cos(), (t / 2.0).sin());
    (0..16)
        .map(|k| {
            let id = if k % 5 == 0 { ONE } else { ZERO };
            id * co + pp[k] * c(0.0, -si)
        })
        .collect()
}

fn f(p: &arvak_ir::ParameterExpression) -> f64 {
    p.as_f64()
        .expect("reference simulator needs bound parameters")
}

/// Matrix (row-major, first operand most significant) of a standard gate.
#[allow(clippy::too_many_lines)]
pub fn standard_matrix(g: &StandardGate) -> Vec<C> {
    let s = FRAC_1_SQRT_2;
    match g {
        StandardGate::I => vec![ONE, ZERO, ZERO, ONE],
        StandardGate::X => vec![ZERO, ONE, ONE, ZERO],
        StandardGate::Y => vec![ZERO, -I, I, ZERO],
        StandardGate::Z => vec![ONE, ZERO, ZERO, -ONE],
        StandardGate::H => vec![c(s, 0.0), c(s, 0.0), c(s, 0.0), c(-s, 0.0)],
        StandardGate::S => vec![ONE, ZERO, ZERO, I],
        StandardGate::Sdg => vec![ONE, ZERO, ZERO, -I],
        StandardGate::T => vec![ONE, ZERO, ZERO, expi(PI / 4.0)],
        StandardGate::Tdg => vec![ONE, ZERO, ZERO, expi(-PI / 4.0)],
        StandardGate::SX => vec![c(0.5, 0.5), c(0.5, -0.5), c(0.5, -0.5), c(0.5, 0.5)],
        StandardGate::SXdg => vec![c(0.5, -0.5), c(0.5, 0.5), c(0.5, 0.5), c(0.5, -0.5)],
        StandardGate::Rx(t) => rx_m(f(t)).to_vec(),
        StandardGate::Ry(t) => ry_m(f(t)).to_vec(),
        StandardGate::Rz(t) => rz_m(f(t)).to_vec(),
        StandardGate::P(t) => vec![ONE, ZERO, ZERO, expi(f(t))],
        StandardGate::U(t, p, l) => {
            let (t, p, l) = (f(t), f(p), f(l));
            let (co, si) = ((t / 2.0).cos(), (t / 2.0).sin());
            vec![c(co, 0.0), -expi(l) * si, expi(p) * si, expi(p + l) * co]
        }
        StandardGate::PRX(t, p) => {
            // PRX(θ, φ) = RZ(φ) · RX(θ) · RZ(-φ)
            let (t, p) = (f(t), f(p));
            let (co, si) = ((t / 2.0).cos(), (t / 2.0).sin());
            vec![
                c(co, 0.0),
                c(0.0, -si) * expi(-p),
                c(0.0, -si) * expi(p),
                c(co, 0.0),
            ]
        }
        StandardGate::CX => controlled([ZERO, ONE, ONE, ZERO]),
        StandardGate::CY => controlled([ZERO, -I, I, ZERO]),
        StandardGate::CZ => controlled([ONE, ZERO, ZERO, -ONE]),
        StandardGate::CH => controlled([c(s, 0.0), c(s, 0.0), c(s, 0.0), c(-s, 0.0)]),
        StandardGate::CRx(t) => controlled(rx_m(f(t))),
        StandardGate::CRy(t) => controlled(ry_m(f(t))),
        StandardGate::CRz(t) => controlled(rz_m(f(t))),
        StandardGate::CP(t) => controlled([ONE, ZERO, ZERO, expi(f(t))]),
        StandardGate::Swap => {
            let mut m = vec![ZERO; 16];
            m[0] = ONE;
            m[4 + 2] = ONE;
            m[2 * 4 + 1] = ONE;
            m[15] = ONE;
            m
        }
        StandardGate::ISwap => {
            let mut m = vec![ZERO; 16];
            m[0] = ONE;
            m[4 + 2] = I;
            m[2 * 4 + 1] = I;
            m[15] = ONE;
            m
        }
        StandardGate::RXX(t) => pauli_pair_rotation([ZERO, ONE, ONE, ZERO], f(t)),
        StandardGate::RYY(t) => pauli_pair_rotation([ZERO, -I, I, ZERO], f(t)),
        StandardGate::RZZ(t) => pauli_pair_rotation([ONE, ZERO, ZERO, -ONE], f(t)),
        StandardGate::ECR => {
            // Qiskit ECR, rewritten with operand 0 as the high bit.
            let r = c(s, 0.0);
            let ri = c(0.0, s);
            vec![
                ZERO, ZERO, r, ri, //
                ZERO, ZERO, ri, r, //
                r, -ri, ZERO, ZERO, //
                -ri, r, ZERO, ZERO,
            ]
        }
        StandardGate::CCX => {
            let mut m = vec![ZERO; 64];
            for k in 0..8 {
                let j = match k {
                    6 => 7,
                    7 => 6,
                    k => k,
                };
                m[k * 8 + j] = ONE;
            }
            m
        }
        StandardGate::CSwap => {
            let mut m = vec![ZERO; 64];
            for k in 0..8 {
                let j = match k {
                    5 => 6,
                    6 => 5,
                    k => k,
                };
                m[k * 8 + j] = ONE;
            }
            m
        }
    }
}

/// Apply a k-qubit matrix to `sv` on (compact) qubit positions `qs`
/// (`qs[0]` is the most significant local bit).
pub fn apply_matrix(sv: &mut [C], m: &[C], qs: &[usize]) {
    let k = qs.len();
    let dim = 1usize << k;
    assert_eq!(m.len(), dim * dim, "matrix size mismatch");
    let mask: usize = qs.iter().map(|q| 1usize << q).sum();
    let offsets: Vec<usize> = (0..dim)
        .map(|local| {
            let mut off = 0;
            for (pos, q) in qs.iter().enumerate() {
                if local & (1 << (k - 1 - pos)) != 0 {
                    off |= 1 << q;
                }
            }
            off
        })
        .collect();
    let mut tmp = vec![ZERO; dim];
    for base in 0..sv.len() {
        if base & mask != 0 {
            continue;
        }
        for (local, slot) in tmp.iter_mut().enumerate() {
            *slot = sv[base | offsets[local]];
        }
        for row in 0..dim {
            let mut acc = ZERO;
            for col in 0..dim {
                acc += m[row * dim + col] * tmp[col];
            }
            sv[base | offsets[row]] = acc;
        }
    }
}

/// Resolves a condition register name to its value given the clbit word.
pub type CondResolver = dyn Fn(&str, u64) -> u64;

/// Qubit-id → compact simulation index.
pub type QubitMap = BTreeMap<u32, usize>;

/// Identity map for qubits `0..n`.
pub fn identity_map(n: usize) -> QubitMap {
    (0..n).map(|q| (q as u32, q)).collect()
}

/// Map the qubit ids touched by a DAG's non-barrier operations (plus any
/// extra ids) onto `0..k` in sorted order. Idle wires are left out: they
/// stay in |0⟩ and only cost memory.
pub fn compact_map(dag: &CircuitDag, extra: impl IntoIterator<Item = u32>) -> QubitMap {
    let mut ids: Vec<u32> = Vec::new();
    for (_, inst) in dag.topological_ops() {
        if !matches!(inst.kind, InstructionKind::Barrier) {
            ids.extend(inst.qubits.iter().map(|q| q.0));
        }
    }
    ids.extend(extra);
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter().enumerate().map(|(i, q)| (q, i)).collect()
}

fn gate_matrix(g: &GateKind) -> Vec<C> {
    match g {
        GateKind::Standard(s) => standard_matrix(s),
        GateKind::Custom(cg) => cg
            .matrix
            .clone()
            .unwrap_or_else(|| panic!("custom gate '{}' without matrix", cg.name)),
    }
}

/// Apply all unitary operations of `dag` to `sv`. Panics on measure/reset
/// (use [`outcome_distribution`] for those). Barriers/delays are no-ops.
/// Includes the DAG's global phase when `with_phase` is set.
pub fn apply_dag(sv: &mut [C], dag: &CircuitDag, map: &QubitMap, with_phase: bool) {
    for (_, inst) in dag.topological_ops() {
        match &inst.kind {
            InstructionKind::Gate(g) => {
                assert!(
                    g.condition.is_none(),
                    "apply_dag: conditioned gate needs outcome_distribution"
                );
                let qs: Vec<usize> = inst.qubits.iter().map(|q| map[&q.0]).collect();
                apply_matrix(sv, &gate_matrix(&g.kind), &qs);
            }
            InstructionKind::Barrier | InstructionKind::Delay { .. } => {}
            other => panic!("apply_dag: non-unitary instruction {other:?}"),
        }
    }
    if with_phase {
        let ph = expi(dag.global_phase());
        for a in sv.iter_mut() {
            *a *= ph;
        }
    }
}

/// Full unitary of a measurement-free DAG on `n` compact qubits, as a list
/// of columns.
pub fn unitary(dag: &CircuitDag, map: &QubitMap, n: usize, with_phase: bool) -> Vec<Vec<C>> {
    (0..1usize << n)
        .map(|col| {
            let mut sv = vec![ZERO; 1 << n];
            sv[col] = ONE;
            apply_dag(&mut sv, dag, map, with_phase);
            sv
        })
        .collect()
}

/// `|<a|b>|`-based check that `a == e^{iφ} b`. Returns the max deviation
/// after removing the best global phase.
pub fn phase_distance(a: &[C], b: &[C]) -> f64 {
    assert_eq!(a.len(), b.len());
    let inner: C = a.iter().zip(b).map(|(x, y)| x.conj() * y).sum();
    let phase = if inner.norm() < 1e-12 {
        ONE
    } else {
        inner / inner.norm()
    };
    a.iter()
        .zip(b)
        .map(|(x, y)| (x * phase - y).norm())
        .fold(0.0, f64::max)
}

/// Unitaries equal up to ONE global phase shared by all columns.
pub fn unitary_distance(a: &[Vec<C>], b: &[Vec<C>]) -> f64 {
    let fa: Vec<C> = a.iter().flatten().copied().collect();
    let fb: Vec<C> = b.iter().flatten().copied().collect();
    phase_distance(&fa, &fb)
}

/// Max elementwise distance without any phase freedom.
pub fn exact_distance(a: &[C], b: &[C]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).norm())
        .fold(0.0, f64::max)
}

/// Exact classical-outcome distribution of a circuit with measurements,
/// resets and (optionally) classically-conditioned gates, starting from
/// `|0…0⟩`. Keys are clbit values with clbit `k` at bit `k`.
///
/// `cond_value(register, clbits)` resolves a `ClassicalCondition`'s
/// register to the integer currently held in it; pass `None` if the circuit
/// has no conditioned gates.
pub fn outcome_distribution(
    dag: &CircuitDag,
    map: &QubitMap,
    n: usize,
    cond_value: Option<&CondResolver>,
) -> BTreeMap<u64, f64> {
    let ops: Vec<arvak_ir::Instruction> = dag.topological_ops().map(|(_, i)| i.clone()).collect();
    let mut sv = vec![ZERO; 1 << n];
    sv[0] = ONE;
    let mut out = BTreeMap::new();
    branch(&ops, 0, sv, 0, 1.0, map, cond_value, &mut out);
    out
}

#[allow(clippy::too_many_arguments)]
fn branch(
    ops: &[arvak_ir::Instruction],
    start: usize,
    mut sv: Vec<C>,
    clbits: u64,
    prob: f64,
    map: &QubitMap,
    cond_value: Option<&CondResolver>,
    out: &mut BTreeMap<u64, f64>,
) {
    if prob < 1e-12 {
        return;
    }
    for idx in start..ops.len() {
        let inst = &ops[idx];
        match &inst.kind {
            InstructionKind::Gate(g) => {
                if let Some(cond) = &g.condition {
                    let resolve = cond_value.expect("conditioned gate without resolver");
                    if resolve(&cond.register, clbits) != cond.value {
                        continue;
                    }
                }
                let qs: Vec<usize> = inst.qubits.iter().map(|q| map[&q.0]).collect();
                apply_matrix(&mut sv, &gate_matrix(&g.kind), &qs);
            }
            InstructionKind::Measure | InstructionKind::Reset => {
                let is_measure = matches!(inst.kind, InstructionKind::Measure);
                // Broadcast measure: handle the first qubit here, recurse for
                // the rest by splitting into single-qubit steps.
                assert_eq!(inst.qubits.len(), 1, "refsim: only 1-qubit measure/reset");
                let q = map[&inst.qubits[0].0];
                let bit = 1usize << q;
                let p1: f64 = sv
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| i & bit != 0)
                    .map(|(_, a)| a.norm_sqr())
                    .sum();
                for outcome in [0usize, 1] {
                    let p = if outcome == 1 { p1 } else { 1.0 - p1 };
                    if p < 1e-12 {
                        continue;
                    }
                    let norm = p.sqrt();
                    let mut next = vec![ZERO; sv.len()];
                    for (i, a) in sv.iter().enumerate() {
                        if ((i & bit != 0) as usize) == outcome {
                            // Reset flips |1> back to |0>.
                            let j = if !is_measure && outcome == 1 {
                                i ^ bit
                            } else {
                                i
                            };
                            next[j] = a / norm;
                        }
                    }
                    let mut cb = clbits;
                    if is_measure {
                        let k = inst.clbits[0].0;
                        cb = (cb & !(1u64 << k)) | ((outcome as u64) << k);
                    }
                    branch(ops, idx + 1, next, cb, prob * p, map, cond_value, out);
                }
                return;
            }
            InstructionKind::Barrier | InstructionKind::Delay { .. } => {}
            other => panic!("refsim: unsupported instruction {other:?}"),
        }
    }
    *out.entry(clbits).or_insert(0.0) += prob;
}

/// Total variation distance between two outcome distributions.
pub fn tvd(a: &BTreeMap<u64, f64>, b: &BTreeMap<u64, f64>) -> f64 {
    let mut keys: Vec<u64> = a.keys().chain(b.keys()).copied().collect();
    keys.sort_unstable();
    keys.dedup();
    keys.iter()
        .map(|k| (a.get(k).unwrap_or(&0.0) - b.get(k).unwrap_or(&0.0)).abs())
        .sum::<f64>()
        / 2.0
}

/// Deterministic SplitMix64 for seeded loops (no `rand` dependency).
#[derive(Clone)]
pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn angle(&mut self) -> f64 {
        (self.unit() * 2.0 - 1.0) * 2.0 * PI
    }
    /// Random normalized state on `n` qubits.
    pub fn state(&mut self, n: usize) -> Vec<C> {
        let mut v: Vec<C> = (0..1usize << n)
            .map(|_| c(self.unit() - 0.5, self.unit() - 0.5))
            .collect();
        let norm = v.iter().map(C::norm_sqr).sum::<f64>().sqrt();
        for a in &mut v {
            *a /= norm;
        }
        v
    }
}
