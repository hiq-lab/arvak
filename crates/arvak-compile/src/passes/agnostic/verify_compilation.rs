//! Compilation verification pass using sampling-based falsification.
//!
//! Verifies that a compilation pass did not change circuit semantics by
//! comparing output probability distributions on random input states.
//!
//! # Algorithm
//!
//! For each of `num_trials` seeded pseudo-random *superposition* input
//! states (dense, complex amplitudes):
//! 1. Compute the output statevector of the "before" circuit.
//! 2. Compute the output statevector of the "after" circuit (embedded via
//!    the initial layout, read back via the final layout; ancillas must
//!    return to |0⟩).
//! 3. Compare them up to ONE global phase.
//!
//! Superposition inputs matter: with computational-basis inputs each trial
//! has its own free phase, so any diagonal error (a dropped CZ, an Rz with
//! the wrong sign) is invisible.
//!
//! If any trial finds a mismatch, the circuits are not equivalent.
//! This is a falsification approach: it can prove non-equivalence but
//! not prove equivalence. However, with enough trials on random inputs,
//! the probability of missing a bug is exponentially small.
//!
//! # Qubit Limit
//!
//! Statevector simulation is exponential in qubit count. This pass only
//! runs on circuits with ≤ `max_qubits` (default 20). Larger circuits
//! are skipped with a warning.

use num_complex::Complex64;
use tracing::warn;

use arvak_ir::{CircuitDag, InstructionKind, QubitId, StandardGate};

use crate::error::{CompileError, CompileResult};
use crate::pass::{Pass, PassKind};
use crate::property::{Layout, PropertySet};

/// Maximum qubits for verification (statevector simulation is 2^n).
const DEFAULT_MAX_QUBITS: usize = 20;

/// Number of random input states to test.
const DEFAULT_NUM_TRIALS: usize = 8;

/// Tolerance for statevector comparison.
///
/// Euler-angle extraction in `Optimize1qGates` uses acos/atan2, whose
/// precision near branch points is O(sqrt(f64::EPSILON)) ~ 1.5e-8 per
/// resynthesized run; several runs accumulate. 1e-6 keeps ~100x headroom
/// for that legitimate numerical noise while staying four-plus orders of
/// magnitude below any real compiler bug (which manifests at O(1)).
const TOLERANCE: f64 = 1e-6;

/// Compilation verification pass.
///
/// Stores a snapshot of the circuit DAG before compilation and compares
/// it against the post-compilation DAG using statevector simulation.
///
/// # Usage
///
/// ```ignore
/// // Take a snapshot before compilation.
/// let snapshot = VerifyCompilation::snapshot(&dag);
///
/// // Run compilation passes...
/// routing_pass.run(&mut dag, &mut props)?;
///
/// // Verify equivalence.
/// snapshot.run(&mut dag, &mut props)?;
/// ```
pub struct VerifyCompilation {
    /// The pre-compilation DAG to compare against.
    before: CircuitDag,
    /// Maximum number of qubits to verify (skip larger circuits).
    max_qubits: usize,
    /// Number of random input states to test.
    num_trials: usize,
}

impl VerifyCompilation {
    /// Create a verification pass with a snapshot of the current DAG.
    pub fn snapshot(dag: &CircuitDag) -> Self {
        Self {
            before: dag.clone(),
            max_qubits: DEFAULT_MAX_QUBITS,
            num_trials: DEFAULT_NUM_TRIALS,
        }
    }

    /// Set the maximum number of qubits for verification.
    #[must_use]
    pub fn with_max_qubits(mut self, max_qubits: usize) -> Self {
        self.max_qubits = max_qubits;
        self
    }

    /// Set the number of random trials.
    #[must_use]
    pub fn with_num_trials(mut self, num_trials: usize) -> Self {
        self.num_trials = num_trials;
        self
    }
}

impl Pass for VerifyCompilation {
    fn name(&self) -> &'static str {
        "VerifyCompilation"
    }

    fn kind(&self) -> PassKind {
        PassKind::Analysis
    }

    fn run(&self, dag: &mut CircuitDag, properties: &mut PropertySet) -> CompileResult<()> {
        // Without control flow there is exactly one "branch".
        if !self.before.has_control_flow() && !dag.has_control_flow() {
            return self.verify_pair(&self.before, dag, properties);
        }

        // Branch-projection verification: compilation preserves the block
        // structure one to one, so for every assignment of branches the
        // projected circuits (each block replaced by its selected body)
        // must be equivalent under the same layouts.
        let conds_before = block_conditions(&self.before);
        let conds_after = block_conditions(dag);
        if conds_before != conds_after {
            return Err(CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: format!(
                    "compilation changed the if/else structure: {} block(s) before, {} after, \
                     or their conditions differ",
                    conds_before.len(),
                    conds_after.len()
                ),
            });
        }
        for assignment in branch_assignments(conds_before.len()) {
            let before = project(&self.before, &assignment)?;
            let after = project(dag, &assignment)?;
            self.verify_pair(&before, &after, properties)
                .map_err(|e| match e {
                    CompileError::PassFailed { name, reason } => CompileError::PassFailed {
                        name,
                        reason: format!("{reason} (branch assignment {assignment:?})"),
                    },
                    other => other,
                })?;
        }
        Ok(())
    }

    fn should_run(&self, _dag: &CircuitDag, _properties: &PropertySet) -> bool {
        true
    }
}

impl VerifyCompilation {
    /// Compare one (projected) before/after pair on random input states.
    fn verify_pair(
        &self,
        before: &CircuitDag,
        dag: &CircuitDag,
        properties: &PropertySet,
    ) -> CompileResult<()> {
        let num_virtual = before.num_qubits();

        // After routing, the DAG uses physical qubit IDs which may span a
        // larger qubit space than the virtual circuit. Use the coupling map
        // size when available, otherwise fall back to the DAG qubit count.
        let num_physical = if let Some(ref cm) = properties.coupling_map {
            cm.num_qubits() as usize
        } else {
            dag.num_qubits()
        };

        let check_qubits = num_virtual.max(num_physical);
        if check_qubits > self.max_qubits {
            warn!(
                num_qubits = check_qubits,
                max_qubits = self.max_qubits,
                "VerifyCompilation: circuit too large, skipping verification"
            );
            return Ok(());
        }

        // If initial_layout exists, routing has remapped the DAG to physical
        // qubit IDs. We must permute the input/output accordingly.
        let has_layout = properties.initial_layout.is_some();

        for trial in 0..self.num_trials {
            let psi = trial_state(trial, num_virtual);

            // Simulate the "before" circuit on virtual qubits.
            let sv_before = simulate_dag(before, num_virtual, psi.clone())?;

            let sv_after_virtual = if has_layout {
                let init_layout = properties.initial_layout.as_ref().unwrap();
                let final_layout =
                    properties
                        .layout
                        .as_ref()
                        .ok_or_else(|| CompileError::PassFailed {
                            name: "VerifyCompilation".into(),
                            reason: "initial_layout is set but layout is None".into(),
                        })?;

                // Embed the virtual input via the initial layout.
                let mut physical_input = vec![Complex64::new(0.0, 0.0); 1 << num_physical];
                for (v_idx, amp) in psi.iter().enumerate() {
                    physical_input[permute_virtual_to_physical(v_idx, init_layout, num_virtual)] =
                        *amp;
                }

                // Simulate the "after" circuit on physical qubits.
                let sv_after = simulate_dag(dag, num_physical, physical_input)?;

                // Map physical output back to virtual qubit ordering.
                let back = permute_physical_to_virtual(&sv_after, final_layout, num_virtual);
                let kept: f64 = back.iter().map(Complex64::norm_sqr).sum();
                if (kept - 1.0).abs() > TOLERANCE {
                    return Err(CompileError::PassFailed {
                        name: "VerifyCompilation".into(),
                        reason: format!(
                            "compilation changed circuit semantics: {:.3e} of the state \
                             ends outside the final layout (ancilla not returned to |0⟩ \
                             or wrong layout) on trial {trial}",
                            1.0 - kept
                        ),
                    });
                }
                back
            } else {
                // No layout: both circuits use the same virtual qubits.
                simulate_dag(dag, num_virtual, psi)?
            };

            if !statevectors_equivalent(&sv_before, &sv_after_virtual) {
                return Err(CompileError::PassFailed {
                    name: "VerifyCompilation".into(),
                    reason: format!(
                        "compilation changed circuit semantics: mismatch on \
                         random input state (trial {trial})"
                    ),
                });
            }
        }

        Ok(())
    }
}

/// Conditions of every block in pre-order (a block, then the blocks in its
/// true body, then those in its false body).
fn block_conditions(dag: &CircuitDag) -> Vec<arvak_ir::Condition> {
    fn walk(ops: &[arvak_ir::Instruction], out: &mut Vec<arvak_ir::Condition>) {
        for inst in ops {
            if let Some(b) = inst.as_if_else() {
                out.push(b.condition.clone());
                walk(&b.true_body, out);
                walk(&b.false_body, out);
            }
        }
    }
    let ops: Vec<_> = dag.topological_ops().map(|(_, i)| i.clone()).collect();
    let mut out = Vec::new();
    walk(&ops, &mut out);
    out
}

fn count_blocks(ops: &[arvak_ir::Instruction]) -> usize {
    ops.iter()
        .filter_map(arvak_ir::Instruction::as_if_else)
        .map(|b| 1 + count_blocks(&b.true_body) + count_blocks(&b.false_body))
        .sum()
}

/// Branch assignments to check: all `2^k` for `k ≤ 4`, otherwise all-true,
/// all-false and 14 seeded random ones.
fn branch_assignments(k: usize) -> Vec<Vec<bool>> {
    if k <= 4 {
        return (0..1usize << k)
            .map(|m| (0..k).map(|i| m >> i & 1 == 1).collect())
            .collect();
    }
    let mut out = vec![vec![true; k], vec![false; k]];
    let mut x = 0xB10C_u64;
    for _ in 0..14 {
        out.push(
            (0..k)
                .map(|_| {
                    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
                    let mut z = x;
                    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
                    (z ^ (z >> 31)) & 1 == 1
                })
                .collect(),
        );
    }
    out
}

/// `dag` with every block replaced by the body selected by `assignment`
/// (indexed in the pre-order of [`block_conditions`]).
fn project(dag: &CircuitDag, assignment: &[bool]) -> CompileResult<CircuitDag> {
    fn walk(
        ops: &[arvak_ir::Instruction],
        assignment: &[bool],
        next: &mut usize,
        out: &mut Vec<arvak_ir::Instruction>,
    ) {
        for inst in ops {
            if let Some(b) = inst.as_if_else() {
                let take_true = assignment[*next];
                *next += 1;
                if take_true {
                    walk(&b.true_body, assignment, next, out);
                    *next += count_blocks(&b.false_body);
                } else {
                    *next += count_blocks(&b.true_body);
                    walk(&b.false_body, assignment, next, out);
                }
            } else {
                out.push(inst.clone());
            }
        }
    }
    let ops: Vec<_> = dag.topological_ops().map(|(_, i)| i.clone()).collect();
    let mut flat = Vec::new();
    walk(&ops, assignment, &mut 0, &mut flat);
    let mut projected = crate::control_flow::empty_like(dag);
    for inst in flat {
        projected.apply(inst)?;
    }
    Ok(projected)
}

/// Map a virtual-qubit basis state index to physical-qubit space.
///
/// For each virtual qubit `v`, if bit `v` is set in `virtual_state`,
/// set bit `p` in the physical state where `p = layout[v]`.
fn permute_virtual_to_physical(virtual_state: usize, layout: &Layout, num_virtual: usize) -> usize {
    let mut physical_state = 0;
    for v in 0..num_virtual {
        if virtual_state & (1 << v) != 0 {
            let p = layout
                .get_physical(QubitId(u32::try_from(v).expect("qubit index overflow")))
                .unwrap_or(u32::try_from(v).expect("qubit index overflow"));
            physical_state |= 1 << (p as usize);
        }
    }
    physical_state
}

/// Permute a statevector from physical-qubit ordering to virtual-qubit ordering.
///
/// For each virtual basis state index, look up the corresponding physical index
/// using the final layout and copy the amplitude. Non-mapped physical qubits
/// (ancillas) are assumed to be in |0⟩ and projected out.
fn permute_physical_to_virtual(
    sv_physical: &[Complex64],
    final_layout: &Layout,
    num_virtual: usize,
) -> Vec<Complex64> {
    let virtual_dim = 1 << num_virtual;
    let mut result = vec![Complex64::new(0.0, 0.0); virtual_dim];

    for (virtual_idx, slot) in result.iter_mut().enumerate() {
        let mut physical_idx = 0;
        for v in 0..num_virtual {
            if virtual_idx & (1 << v) != 0 {
                let p = final_layout
                    .get_physical(QubitId(u32::try_from(v).expect("qubit index overflow")))
                    .unwrap_or(u32::try_from(v).expect("qubit index overflow"));
                physical_idx |= 1 << (p as usize);
            }
        }
        *slot = sv_physical[physical_idx];
    }

    result
}

/// Compare two statevectors for equivalence up to global phase.
///
/// Two statevectors |ψ⟩ and |φ⟩ are equivalent if |ψ⟩ = e^{iθ} |φ⟩
/// for some global phase θ. The phase is taken from the overlap ⟨ψ|φ⟩
/// (robust for dense states with small amplitudes) and every component
/// must agree after aligning it.
fn statevectors_equivalent(a: &[Complex64], b: &[Complex64]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let overlap: Complex64 = a.iter().zip(b).map(|(x, y)| x.conj() * y).sum();
    if overlap.norm() < TOLERANCE {
        // Orthogonal (or both zero): equivalent only if both vanish.
        return a.iter().chain(b).all(|x| x.norm() < TOLERANCE);
    }
    let phase = overlap / overlap.norm();
    a.iter()
        .zip(b)
        .all(|(x, y)| (x * phase - y).norm() < TOLERANCE * 10.0)
}

/// Seeded pseudo-random dense input state for `trial` (SplitMix64), so
/// verification is deterministic but covers relative phases.
fn trial_state(trial: usize, num_qubits: usize) -> Vec<Complex64> {
    let mut x = 0x5EED_u64 ^ (trial as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut next = || {
        x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = x;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        #[allow(clippy::cast_precision_loss)]
        let unit = (z >> 11) as f64 / (1u64 << 53) as f64;
        unit - 0.5
    };
    let mut psi: Vec<Complex64> = (0..1usize << num_qubits)
        .map(|_| Complex64::new(next(), next()))
        .collect();
    let norm = psi.iter().map(Complex64::norm_sqr).sum::<f64>().sqrt();
    for a in &mut psi {
        *a /= norm;
    }
    psi
}

/// Simulate a DAG on the given input statevector (length `2^num_qubits`).
///
/// Returns the output statevector as a `Vec<Complex64>`.
fn simulate_dag(
    dag: &CircuitDag,
    num_qubits: usize,
    input: Vec<Complex64>,
) -> CompileResult<Vec<Complex64>> {
    debug_assert_eq!(input.len(), 1 << num_qubits);
    let mut sv = input;

    for (_, inst) in dag.topological_ops() {
        match &inst.kind {
            InstructionKind::Gate(gate) => match &gate.kind {
                arvak_ir::GateKind::Standard(std_gate) => {
                    apply_standard_gate(&mut sv, num_qubits, std_gate, &inst.qubits)?;
                }
                arvak_ir::GateKind::Custom(custom) => {
                    if let Some(ref matrix) = custom.matrix {
                        apply_custom_unitary(&mut sv, num_qubits, matrix, &inst.qubits)?;
                    } else {
                        return Err(CompileError::PassFailed {
                            name: "VerifyCompilation".into(),
                            reason: format!(
                                "custom gate '{}' has no unitary matrix for verification",
                                custom.name
                            ),
                        });
                    }
                }
            },
            InstructionKind::Barrier | InstructionKind::Delay { .. } => {
                // No-ops for simulation.
            }
            InstructionKind::Measure | InstructionKind::Reset => {
                // Skip measurement/reset — we compare unitary behaviour only.
            }
            InstructionKind::Shuttle { .. } => {
                // Shuttle is a physical operation, no unitary effect.
            }
            InstructionKind::NoiseChannel { .. } => {
                // Skip noise channels for equivalence checking.
            }
            InstructionKind::IfElse(_) => {
                // Blocks are resolved by branch projection before simulation.
                return Err(CompileError::PassFailed {
                    name: "VerifyCompilation".into(),
                    reason: "internal: unprojected if/else block".into(),
                });
            }
        }
    }

    Ok(sv)
}

/// Apply a standard gate to the statevector.
#[allow(clippy::too_many_lines)]
fn apply_standard_gate(
    sv: &mut [Complex64],
    num_qubits: usize,
    gate: &StandardGate,
    qubits: &[QubitId],
) -> CompileResult<()> {
    match gate {
        // Single-qubit gates.
        StandardGate::I => {}
        StandardGate::X => apply_1q(sv, num_qubits, qubits[0].0, &PAULI_X),
        StandardGate::Y => apply_1q(sv, num_qubits, qubits[0].0, &PAULI_Y),
        StandardGate::Z => apply_1q(sv, num_qubits, qubits[0].0, &PAULI_Z),
        StandardGate::H => apply_1q(sv, num_qubits, qubits[0].0, &HADAMARD),
        StandardGate::S => {
            let m = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 1.0),
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::Sdg => {
            let m = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, -1.0),
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::T => {
            let phase = Complex64::from_polar(1.0, std::f64::consts::FRAC_PI_4);
            let m = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                phase,
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::Tdg => {
            let phase = Complex64::from_polar(1.0, -std::f64::consts::FRAC_PI_4);
            let m = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                phase,
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::SX => {
            let half = Complex64::new(0.5, 0.0);
            let half_i = Complex64::new(0.0, 0.5);
            let m = [half + half_i, half - half_i, half - half_i, half + half_i];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::SXdg => {
            let half = Complex64::new(0.5, 0.0);
            let half_i = Complex64::new(0.0, 0.5);
            let m = [half - half_i, half + half_i, half + half_i, half - half_i];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::Rx(theta) => {
            let t = theta.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in Rx, cannot verify".into(),
            })?;
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = Complex64::new(0.0, -(t / 2.0).sin());
            let m = [c, s, s, c];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::Ry(theta) => {
            let t = theta.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in Ry, cannot verify".into(),
            })?;
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = Complex64::new((t / 2.0).sin(), 0.0);
            let m = [c, -s, s, c];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::Rz(theta) => {
            let t = theta.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in Rz, cannot verify".into(),
            })?;
            let m = [
                Complex64::from_polar(1.0, -t / 2.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::from_polar(1.0, t / 2.0),
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::P(lambda) => {
            let l = lambda.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in P, cannot verify".into(),
            })?;
            let m = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::from_polar(1.0, l),
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::U(theta, phi, lambda) => {
            let t = theta.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in U, cannot verify".into(),
            })?;
            let p = phi.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in U, cannot verify".into(),
            })?;
            let l = lambda.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in U, cannot verify".into(),
            })?;
            let c = (t / 2.0).cos();
            let s = (t / 2.0).sin();
            let m = [
                Complex64::new(c, 0.0),
                -Complex64::from_polar(s, l),
                Complex64::from_polar(s, p),
                Complex64::from_polar(c, p + l),
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }
        StandardGate::PRX(theta, phi) => {
            let t = theta.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in PRX, cannot verify".into(),
            })?;
            let p = phi.as_f64().ok_or_else(|| CompileError::PassFailed {
                name: "VerifyCompilation".into(),
                reason: "symbolic parameter in PRX, cannot verify".into(),
            })?;
            // PRX(θ, φ) = Rz(φ) · Rx(θ) · Rz(-φ)
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = (t / 2.0).sin();
            let m = [
                c,
                Complex64::new(0.0, -s) * Complex64::from_polar(1.0, -p),
                Complex64::new(0.0, -s) * Complex64::from_polar(1.0, p),
                c,
            ];
            apply_1q(sv, num_qubits, qubits[0].0, &m);
        }

        // Two-qubit gates.
        StandardGate::CX => apply_cx(sv, num_qubits, qubits[0].0, qubits[1].0),
        StandardGate::CY => {
            // CY = |0⟩⟨0| ⊗ I + |1⟩⟨1| ⊗ Y
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &PAULI_Y);
        }
        StandardGate::CZ => {
            // CZ = |0⟩⟨0| ⊗ I + |1⟩⟨1| ⊗ Z
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &PAULI_Z);
        }
        StandardGate::CH => {
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &HADAMARD);
        }
        StandardGate::Swap => apply_swap(sv, num_qubits, qubits[0].0, qubits[1].0),
        StandardGate::ECR => {
            // ECR in |q0,q1⟩ basis (q0=MSB), matching gate.rs definition:
            // ECR = (1/√2) [[0, 0, 1, i], [0, 0, i, 1], [1, -i, 0, 0], [-i, 1, 0, 0]]
            let s = 1.0 / 2.0_f64.sqrt();
            let ecr = [
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(s, 0.0),
                Complex64::new(0.0, s),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, s),
                Complex64::new(s, 0.0),
                Complex64::new(s, 0.0),
                Complex64::new(0.0, -s),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, -s),
                Complex64::new(s, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
            ];
            apply_2q_unitary(sv, num_qubits, qubits[0].0, qubits[1].0, &ecr);
        }
        StandardGate::ISwap => {
            // |01⟩ → i|10⟩, |10⟩ → i|01⟩ (symmetric in qubit order).
            let z = Complex64::new(0.0, 0.0);
            let o = Complex64::new(1.0, 0.0);
            let i = Complex64::new(0.0, 1.0);
            let m = [o, z, z, z, z, z, i, z, z, i, z, z, z, z, z, o];
            apply_2q_unitary(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        }
        StandardGate::CRx(theta) => {
            let t = param_f64(theta, "CRx")?;
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = Complex64::new(0.0, -(t / 2.0).sin());
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &[c, s, s, c]);
        }
        StandardGate::CRy(theta) => {
            let t = param_f64(theta, "CRy")?;
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = Complex64::new((t / 2.0).sin(), 0.0);
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &[c, -s, s, c]);
        }
        StandardGate::CRz(theta) => {
            let t = param_f64(theta, "CRz")?;
            let m = [
                Complex64::from_polar(1.0, -t / 2.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::from_polar(1.0, t / 2.0),
            ];
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        }
        StandardGate::CP(lambda) => {
            let l = param_f64(lambda, "CP")?;
            let m = [
                Complex64::new(1.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::new(0.0, 0.0),
                Complex64::from_polar(1.0, l),
            ];
            apply_controlled_1q(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        }
        StandardGate::RXX(theta) => {
            let t = param_f64(theta, "RXX")?;
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = Complex64::new(0.0, -(t / 2.0).sin());
            let z = Complex64::new(0.0, 0.0);
            // exp(-i θ/2 X⊗X), symmetric in qubit order.
            let m = [c, z, z, s, z, c, s, z, z, s, c, z, s, z, z, c];
            apply_2q_unitary(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        }
        StandardGate::RYY(theta) => {
            let t = param_f64(theta, "RYY")?;
            let c = Complex64::new((t / 2.0).cos(), 0.0);
            let s = Complex64::new(0.0, (t / 2.0).sin());
            let ns = -s;
            let z = Complex64::new(0.0, 0.0);
            // exp(-i θ/2 Y⊗Y): the |00⟩↔|11⟩ block gets +i sin, |01⟩↔|10⟩ gets −i sin.
            let m = [c, z, z, s, z, c, ns, z, z, ns, c, z, s, z, z, c];
            apply_2q_unitary(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        }
        StandardGate::RZZ(theta) => {
            let t = param_f64(theta, "RZZ")?;
            let e_neg = Complex64::from_polar(1.0, -t / 2.0);
            let e_pos = Complex64::from_polar(1.0, t / 2.0);
            let z = Complex64::new(0.0, 0.0);
            // exp(-i θ/2 Z⊗Z) = diag(e^{-iθ/2}, e^{iθ/2}, e^{iθ/2}, e^{-iθ/2}).
            let m = [
                e_neg, z, z, z, z, e_pos, z, z, z, z, e_pos, z, z, z, z, e_neg,
            ];
            apply_2q_unitary(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        }

        // Three-qubit gates.
        StandardGate::CCX => {
            let c1 = 1usize << qubits[0].0;
            let c2 = 1usize << qubits[1].0;
            let tgt = 1usize << qubits[2].0;
            let dim = 1usize << num_qubits;
            for i in 0..dim {
                if i & c1 != 0 && i & c2 != 0 && i & tgt == 0 {
                    sv.swap(i, i | tgt);
                }
            }
        }
        StandardGate::CSwap => {
            let ctrl = 1usize << qubits[0].0;
            let m1 = 1usize << qubits[1].0;
            let m2 = 1usize << qubits[2].0;
            let dim = 1usize << num_qubits;
            for i in 0..dim {
                if i & ctrl != 0 && i & m1 != 0 && i & m2 == 0 {
                    sv.swap(i, (i & !m1) | m2);
                }
            }
        }
    }

    Ok(())
}

/// Extract a concrete f64 from a gate parameter, or fail verification.
fn param_f64(p: &arvak_ir::ParameterExpression, gate_name: &str) -> CompileResult<f64> {
    p.as_f64().ok_or_else(|| CompileError::PassFailed {
        name: "VerifyCompilation".into(),
        reason: format!("symbolic parameter in {gate_name}, cannot verify"),
    })
}

/// Apply a custom unitary matrix to the statevector.
fn apply_custom_unitary(
    sv: &mut [Complex64],
    num_qubits: usize,
    matrix: &[Complex64],
    qubits: &[QubitId],
) -> CompileResult<()> {
    if qubits.len() == 1 {
        let m: [Complex64; 4] = matrix.try_into().map_err(|_| CompileError::PassFailed {
            name: "VerifyCompilation".into(),
            reason: "custom 1-qubit gate matrix must have 4 elements".into(),
        })?;
        apply_1q(sv, num_qubits, qubits[0].0, &m);
        Ok(())
    } else if qubits.len() == 2 {
        let m: [Complex64; 16] = matrix.try_into().map_err(|_| CompileError::PassFailed {
            name: "VerifyCompilation".into(),
            reason: "custom 2-qubit gate matrix must have 16 elements".into(),
        })?;
        apply_2q_unitary(sv, num_qubits, qubits[0].0, qubits[1].0, &m);
        Ok(())
    } else {
        Err(CompileError::PassFailed {
            name: "VerifyCompilation".into(),
            reason: format!(
                "custom gate on {} qubits not supported for verification",
                qubits.len()
            ),
        })
    }
}

// ---- Statevector primitives ----

const PAULI_X: [Complex64; 4] = [
    Complex64::new(0.0, 0.0),
    Complex64::new(1.0, 0.0),
    Complex64::new(1.0, 0.0),
    Complex64::new(0.0, 0.0),
];

const PAULI_Y: [Complex64; 4] = [
    Complex64::new(0.0, 0.0),
    Complex64::new(0.0, -1.0),
    Complex64::new(0.0, 1.0),
    Complex64::new(0.0, 0.0),
];

const PAULI_Z: [Complex64; 4] = [
    Complex64::new(1.0, 0.0),
    Complex64::new(0.0, 0.0),
    Complex64::new(0.0, 0.0),
    Complex64::new(-1.0, 0.0),
];

const HADAMARD: [Complex64; 4] = [
    Complex64::new(std::f64::consts::FRAC_1_SQRT_2, 0.0),
    Complex64::new(std::f64::consts::FRAC_1_SQRT_2, 0.0),
    Complex64::new(std::f64::consts::FRAC_1_SQRT_2, 0.0),
    Complex64::new(-std::f64::consts::FRAC_1_SQRT_2, 0.0),
];

/// Apply a 2x2 unitary to qubit `q` in the statevector.
fn apply_1q(sv: &mut [Complex64], num_qubits: usize, q: u32, matrix: &[Complex64; 4]) {
    let q = q as usize;
    let dim = 1 << num_qubits;
    let step = 1 << q;

    for i in 0..dim {
        if i & step != 0 {
            continue;
        }
        let j = i | step;
        let a = sv[i];
        let b = sv[j];
        sv[i] = matrix[0] * a + matrix[1] * b;
        sv[j] = matrix[2] * a + matrix[3] * b;
    }
}

/// Apply a CNOT gate (control, target).
fn apply_cx(sv: &mut [Complex64], num_qubits: usize, control: u32, target: u32) {
    let ctrl = control as usize;
    let tgt = target as usize;
    let dim = 1 << num_qubits;
    let ctrl_mask = 1 << ctrl;
    let tgt_mask = 1 << tgt;

    for i in 0..dim {
        if i & ctrl_mask != 0 && i & tgt_mask == 0 {
            let j = i | tgt_mask;
            sv.swap(i, j);
        }
    }
}

/// Apply a controlled single-qubit gate.
fn apply_controlled_1q(
    sv: &mut [Complex64],
    num_qubits: usize,
    control: u32,
    target: u32,
    matrix: &[Complex64; 4],
) {
    let ctrl = control as usize;
    let tgt = target as usize;
    let dim = 1 << num_qubits;
    let ctrl_mask = 1 << ctrl;
    let tgt_mask = 1 << tgt;

    for i in 0..dim {
        // Only act when control is |1⟩ and target is |0⟩.
        if i & ctrl_mask != 0 && i & tgt_mask == 0 {
            let j = i | tgt_mask;
            let a = sv[i];
            let b = sv[j];
            sv[i] = matrix[0] * a + matrix[1] * b;
            sv[j] = matrix[2] * a + matrix[3] * b;
        }
    }
}

/// Apply a SWAP gate.
fn apply_swap(sv: &mut [Complex64], num_qubits: usize, q1: u32, q2: u32) {
    let q1 = q1 as usize;
    let q2 = q2 as usize;
    let dim = 1 << num_qubits;
    let mask1 = 1 << q1;
    let mask2 = 1 << q2;

    for i in 0..dim {
        // Swap |...0...1...⟩ with |...1...0...⟩ where the bits differ at q1 and q2.
        if i & mask1 != 0 && i & mask2 == 0 {
            let j = (i & !mask1) | mask2;
            sv.swap(i, j);
        }
    }
}

/// Apply a 4x4 unitary to a two-qubit gate (q1, q2) in the statevector.
/// Matrix is in row-major order in the computational basis of (q1, q2):
/// |00⟩, |01⟩, |10⟩, |11⟩.
fn apply_2q_unitary(
    sv: &mut [Complex64],
    num_qubits: usize,
    q1: u32,
    q2: u32,
    matrix: &[Complex64; 16],
) {
    let q1 = q1 as usize;
    let q2 = q2 as usize;
    let dim = 1 << num_qubits;
    let mask1 = 1 << q1;
    let mask2 = 1 << q2;

    for i in 0..dim {
        // Only process when both q1 and q2 bits are 0 to avoid double-counting.
        if i & mask1 != 0 || i & mask2 != 0 {
            continue;
        }

        let i00 = i;
        let i01 = i | mask2;
        let i10 = i | mask1;
        let i11 = i | mask1 | mask2;

        let a = sv[i00];
        let b = sv[i01];
        let c = sv[i10];
        let d = sv[i11];

        sv[i00] = matrix[0] * a + matrix[1] * b + matrix[2] * c + matrix[3] * d;
        sv[i01] = matrix[4] * a + matrix[5] * b + matrix[6] * c + matrix[7] * d;
        sv[i10] = matrix[8] * a + matrix[9] * b + matrix[10] * c + matrix[11] * d;
        sv[i11] = matrix[12] * a + matrix[13] * b + matrix[14] * c + matrix[15] * d;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arvak_ir::{Circuit, QubitId};

    #[test]
    fn test_identity_circuits_equivalent() {
        // Two identical circuits should verify as equivalent.
        let mut circuit = Circuit::with_size("test", 2, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(1)).unwrap();
        let dag = circuit.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag);
        let mut dag_copy = dag;
        let mut props = PropertySet::new();
        verifier.run(&mut dag_copy, &mut props).unwrap();
    }

    #[test]
    fn test_different_circuits_detected() {
        // Original: H(0), CX(0,1) — creates Bell state
        // Modified: X(0), CX(0,1) — creates |11⟩
        // These are not equivalent.
        let mut original = Circuit::with_size("test", 2, 0);
        original.h(QubitId(0)).unwrap();
        original.cx(QubitId(0), QubitId(1)).unwrap();
        let dag_original = original.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag_original);

        let mut modified = Circuit::with_size("test", 2, 0);
        modified.x(QubitId(0)).unwrap();
        modified.cx(QubitId(0), QubitId(1)).unwrap();
        let mut dag_modified = modified.into_dag();

        let mut props = PropertySet::new();
        let result = verifier.run(&mut dag_modified, &mut props);
        assert!(result.is_err(), "should detect non-equivalent circuits");
    }

    /// Regression: with computational-basis inputs every trial had its own
    /// free phase, so purely diagonal errors verified as "equivalent".
    #[test]
    fn test_diagonal_errors_detected() {
        // A dropped CZ.
        let mut original = Circuit::with_size("cz", 2, 0);
        original.cz(QubitId(0), QubitId(1)).unwrap();
        original.h(QubitId(0)).unwrap();
        let verifier = VerifyCompilation::snapshot(original.dag());
        let mut dropped = Circuit::with_size("cz", 2, 0);
        dropped.h(QubitId(0)).unwrap();
        let mut dag = dropped.into_dag();
        assert!(
            verifier.run(&mut dag, &mut PropertySet::new()).is_err(),
            "dropped CZ must be detected"
        );

        // An Rz with the wrong sign.
        let mut original = Circuit::with_size("rz", 1, 0);
        original.rz(0.3, QubitId(0)).unwrap();
        let verifier = VerifyCompilation::snapshot(original.dag());
        let mut flipped = Circuit::with_size("rz", 1, 0);
        flipped.rz(-0.3, QubitId(0)).unwrap();
        let mut dag = flipped.into_dag();
        assert!(
            verifier.run(&mut dag, &mut PropertySet::new()).is_err(),
            "Rz sign flip must be detected"
        );
    }

    /// An ancilla left excited after routing must be reported.
    #[test]
    fn test_dirty_ancilla_detected() {
        use crate::property::{CouplingMap, Layout};
        let original = Circuit::with_size("a", 1, 0);
        let verifier = VerifyCompilation::snapshot(original.dag());
        let mut compiled = Circuit::with_size("a", 2, 0);
        compiled.x(QubitId(1)).unwrap(); // flips the ancilla on physical 1
        let mut dag = compiled.into_dag();
        let mut props = PropertySet::new().with_layout(Layout::trivial(1));
        props.initial_layout = Some(Layout::trivial(1));
        props.coupling_map = Some(CouplingMap::linear(2));
        assert!(verifier.run(&mut dag, &mut props).is_err());
    }

    #[test]
    fn test_global_phase_ignored() {
        // Two circuits that differ only by global phase should be equivalent.
        // Ry(π/2)·Rz(π) = -i·H (equals H up to global phase -i).
        let mut c1 = Circuit::with_size("test", 1, 0);
        c1.h(QubitId(0)).unwrap();
        let dag1 = c1.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag1);

        // Circuit applies Rz first, then Ry. Unitary = Ry(π/2) · Rz(π) = -i·H.
        let mut c2 = Circuit::with_size("test", 1, 0);
        c2.rz(std::f64::consts::PI, QubitId(0)).unwrap();
        c2.ry(std::f64::consts::FRAC_PI_2, QubitId(0)).unwrap();
        let mut dag2 = c2.into_dag();

        let mut props = PropertySet::new();
        verifier.run(&mut dag2, &mut props).unwrap();
    }

    #[test]
    fn test_bell_state_compilation_preserves_semantics() {
        // Full pipeline test: compile a Bell circuit for IQM and verify.
        use crate::passes::{BasicRouting, BasisTranslation, TrivialLayout};
        use crate::property::{BasisGates, CouplingMap};

        let mut circuit = Circuit::with_size("bell", 2, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(1)).unwrap();
        let mut dag = circuit.into_dag();

        // Snapshot before compilation.
        let verifier = VerifyCompilation::snapshot(&dag);

        // Compile.
        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        BasicRouting.run(&mut dag, &mut props).unwrap();
        BasisTranslation.run(&mut dag, &mut props).unwrap();

        // Verify: the compiled circuit should be equivalent to the original.
        verifier.run(&mut dag, &mut props).unwrap();
    }

    #[test]
    fn test_ghz_compilation_preserves_semantics() {
        // GHZ(3) compiled for IBM basis (RZ + SX + X + CX).
        // Note: Eagle basis (ECR) has a known qubit-ordering issue in the
        // CX→ECR decomposition (DEBT-03). Using IBM basis which is verified.
        use crate::passes::{BasicRouting, BasisTranslation, TrivialLayout};
        use crate::property::{BasisGates, CouplingMap};

        let circuit = Circuit::ghz(3).unwrap();
        let mut dag = circuit.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag);

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::ibm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        BasicRouting.run(&mut dag, &mut props).unwrap();
        BasisTranslation.run(&mut dag, &mut props).unwrap();

        verifier.run(&mut dag, &mut props).unwrap();
    }

    #[test]
    fn test_eagle_cx_decomposition_verified() {
        // DEBT-03 resolved: the CX→ECR decomposition is now
        // CX = (X·S ⊗ SX†) · ECR and must verify as unitary-equivalent.
        // (This test previously asserted the *failure* of the old, broken
        // decomposition.)
        use crate::passes::BasisTranslation;
        use crate::property::{BasisGates, CouplingMap};

        let mut circuit = Circuit::with_size("test", 2, 0);
        circuit.cx(QubitId(0), QubitId(1)).unwrap();
        let mut dag = circuit.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag);

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::eagle());
        BasisTranslation.run(&mut dag, &mut props).unwrap();

        let mut verify_props = PropertySet::new();
        verifier
            .run(&mut dag, &mut verify_props)
            .expect("Eagle CX→ECR decomposition must be unitary-equivalent to CX");
    }

    #[test]
    fn test_sabre_routing_preserves_semantics() {
        // Verify SABRE routing doesn't break semantics.
        use crate::passes::{SabreRouting, TrivialLayout};
        use crate::property::{BasisGates, CouplingMap};

        let mut circuit = Circuit::with_size("test", 4, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(3)).unwrap();
        circuit.cx(QubitId(1), QubitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag);

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        TrivialLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        verifier.run(&mut dag, &mut props).unwrap();
    }

    #[test]
    fn test_dense_layout_preserves_semantics() {
        // Verify DenseLayout + SabreRouting doesn't break semantics.
        use crate::passes::{DenseLayout, SabreRouting};
        use crate::property::{BasisGates, CouplingMap};

        let mut circuit = Circuit::with_size("test", 3, 0);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(2)).unwrap();
        let mut dag = circuit.into_dag();

        let verifier = VerifyCompilation::snapshot(&dag);

        let mut props = PropertySet::new().with_target(CouplingMap::linear(5), BasisGates::iqm());
        DenseLayout.run(&mut dag, &mut props).unwrap();
        SabreRouting::new().run(&mut dag, &mut props).unwrap();

        verifier.run(&mut dag, &mut props).unwrap();
    }

    #[test]
    fn test_statevectors_equivalent_same() {
        let a = vec![Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let b = vec![Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        assert!(statevectors_equivalent(&a, &b));
    }

    #[test]
    fn test_statevectors_equivalent_global_phase() {
        let phase = Complex64::from_polar(1.0, 0.7);
        let a = vec![Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let b = vec![phase, Complex64::new(0.0, 0.0)];
        assert!(statevectors_equivalent(&a, &b));
    }

    #[test]
    fn test_statevectors_not_equivalent() {
        let a = vec![Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0)];
        let b = vec![Complex64::new(0.0, 0.0), Complex64::new(1.0, 0.0)];
        assert!(!statevectors_equivalent(&a, &b));
    }
}
