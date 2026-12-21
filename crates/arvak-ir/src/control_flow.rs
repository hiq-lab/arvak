//! Classical control flow: `if`/`else` feed-forward blocks.
//!
//! A block is a single [`Instruction`] of kind
//! [`InstructionKind::IfElse`](crate::InstructionKind::IfElse). It carries a
//! [`Condition`] on classical bits and two bodies (`true_body`,
//! `false_body`), each a list of instructions in program order. Bodies may
//! nest further blocks.
//!
//! # Closure invariant
//!
//! The outer instruction's `qubits` are the sorted union of every qubit used
//! in either body (recursively) and its `clbits` are the sorted union of the
//! condition bits and every classical bit used in either body (measurement
//! targets and the condition bits of nested blocks). The DAG wires the block
//! onto exactly these wires, which gives it the correct ordering against
//! everything it reads or writes. [`Instruction::if_else`] computes the
//! closure; [`CircuitDag::apply`](crate::CircuitDag::apply) rejects a block
//! whose stored closure disagrees with its bodies.
//!
//! # Semantics
//!
//! The condition is read once, when control reaches the block. Unmeasured
//! classical bits read 0. A global phase produced inside a body is not
//! observable (the branch is classically selected) and is discarded by the
//! compiler.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::dag::CircuitDag;
use crate::error::{IrError, IrResult};
use crate::instruction::{Instruction, InstructionKind};
use crate::qubit::{ClbitId, QubitId};

/// Maximum nesting depth of `if`/`else` blocks.
pub const MAX_BLOCK_DEPTH: usize = 64;

/// Maximum number of classical bits in a register condition.
pub const MAX_CONDITION_WIDTH: usize = 64;

/// A classical condition, evaluated once when control reaches the block.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Condition {
    /// `clbit == value`.
    Bit {
        /// The classical bit read.
        clbit: ClbitId,
        /// The value it is compared against.
        value: bool,
    },
    /// `(Σ_i clbits[i] · 2^i) == value`; `clbits[0]` is the least
    /// significant bit (OpenQASM 3 / Qiskit convention).
    Register {
        /// The bits forming the integer, least significant first.
        clbits: Vec<ClbitId>,
        /// The value it is compared against.
        value: u64,
    },
}

impl Condition {
    /// `clbit == value`.
    pub fn bit(clbit: ClbitId, value: bool) -> Self {
        Condition::Bit { clbit, value }
    }

    /// `int(clbits) == value` with `clbits[0]` the least significant bit.
    ///
    /// Fails if `clbits` is empty, has more than 64 entries, contains a
    /// duplicate, or `value` does not fit into `clbits.len()` bits.
    pub fn register(clbits: impl IntoIterator<Item = ClbitId>, value: u64) -> IrResult<Self> {
        let cond = Condition::Register {
            clbits: clbits.into_iter().collect(),
            value,
        };
        cond.validate()?;
        Ok(cond)
    }

    /// The classical bits this condition reads (LSB first for registers).
    pub fn clbits(&self) -> &[ClbitId] {
        match self {
            Condition::Bit { clbit, .. } => std::slice::from_ref(clbit),
            Condition::Register { clbits, .. } => clbits,
        }
    }

    /// Evaluate the condition given a reader for classical bit values.
    pub fn evaluate(&self, read: impl Fn(ClbitId) -> bool) -> bool {
        match self {
            Condition::Bit { clbit, value } => read(*clbit) == *value,
            Condition::Register { clbits, value } => {
                let v = clbits
                    .iter()
                    .enumerate()
                    .fold(0u64, |acc, (i, &c)| acc | (u64::from(read(c)) << i));
                v == *value
            }
        }
    }

    /// Canonical form: a one-bit register condition becomes a [`Condition::Bit`].
    #[must_use]
    pub fn normalized(self) -> Self {
        match self {
            Condition::Register { clbits, value } if clbits.len() == 1 => Condition::Bit {
                clbit: clbits[0],
                value: value == 1,
            },
            other => other,
        }
    }

    /// Check that the condition is well formed.
    pub fn validate(&self) -> IrResult<()> {
        if let Condition::Register { clbits, value } = self {
            if clbits.is_empty() {
                return Err(IrError::InvalidControlFlow(
                    "register condition has no classical bits".into(),
                ));
            }
            if clbits.len() > MAX_CONDITION_WIDTH {
                return Err(IrError::InvalidControlFlow(format!(
                    "register condition is {} bits wide; at most {MAX_CONDITION_WIDTH} are supported",
                    clbits.len()
                )));
            }
            let mut seen = BTreeSet::new();
            for c in clbits {
                if !seen.insert(*c) {
                    return Err(IrError::InvalidControlFlow(format!(
                        "register condition lists clbit {} twice",
                        c.0
                    )));
                }
            }
            if clbits.len() < 64 && *value >= (1u64 << clbits.len()) {
                return Err(IrError::InvalidControlFlow(format!(
                    "condition value {value} does not fit into {} bits",
                    clbits.len()
                )));
            }
        }
        Ok(())
    }
}

/// Which body of a block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Branch {
    /// The body run when the condition holds.
    True,
    /// The body run when it does not.
    False,
}

/// An `if (condition) { true_body } else { false_body }` block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IfElse {
    /// The condition, read once at block entry.
    pub condition: Condition,
    /// Instructions run when the condition holds, in program order.
    pub true_body: Vec<Instruction>,
    /// Instructions run otherwise, in program order (empty: no `else`).
    pub false_body: Vec<Instruction>,
}

impl IfElse {
    /// Create a block (no validation; see [`Instruction::if_else`]).
    pub fn new(
        condition: Condition,
        true_body: Vec<Instruction>,
        false_body: Vec<Instruction>,
    ) -> Self {
        Self {
            condition,
            true_body,
            false_body,
        }
    }

    /// The body for `branch`.
    pub fn body(&self, branch: Branch) -> &[Instruction] {
        match branch {
            Branch::True => &self.true_body,
            Branch::False => &self.false_body,
        }
    }

    /// Mutable access to the body for `branch`.
    pub fn body_mut(&mut self, branch: Branch) -> &mut Vec<Instruction> {
        match branch {
            Branch::True => &mut self.true_body,
            Branch::False => &mut self.false_body,
        }
    }

    /// Sorted, deduplicated qubits used in either body.
    pub fn qubit_closure(&self) -> Vec<QubitId> {
        let mut set = BTreeSet::new();
        for inst in self.true_body.iter().chain(&self.false_body) {
            collect_qubits(inst, &mut set);
        }
        set.into_iter().collect()
    }

    /// Sorted, deduplicated condition clbits plus every clbit used in either
    /// body (recursively).
    pub fn clbit_closure(&self) -> Vec<ClbitId> {
        let mut set: BTreeSet<ClbitId> = self.condition.clbits().iter().copied().collect();
        for inst in self.true_body.iter().chain(&self.false_body) {
            collect_clbits(inst, &mut set);
        }
        set.into_iter().collect()
    }

    /// Every clbit a measurement inside either body may write (recursively).
    pub fn written_clbits(&self) -> Vec<ClbitId> {
        let mut set = BTreeSet::new();
        for inst in self.true_body.iter().chain(&self.false_body) {
            collect_written(inst, &mut set);
        }
        set.into_iter().collect()
    }

    /// Maximum nesting depth of this block (1 for a block without nested
    /// blocks).
    pub fn depth(&self) -> usize {
        1 + self
            .true_body
            .iter()
            .chain(&self.false_body)
            .filter_map(Instruction::as_if_else)
            .map(IfElse::depth)
            .max()
            .unwrap_or(0)
    }

    /// Build a DAG for one body whose wires are `qubits` and `clbits`
    /// (normally the outer instruction's closure).
    pub fn body_dag(
        &self,
        branch: Branch,
        qubits: &[QubitId],
        clbits: &[ClbitId],
    ) -> IrResult<CircuitDag> {
        body_to_dag(self.body(branch), qubits, clbits)
    }
}

/// Build a DAG holding `body` on the given wires.
pub fn body_to_dag(
    body: &[Instruction],
    qubits: &[QubitId],
    clbits: &[ClbitId],
) -> IrResult<CircuitDag> {
    let mut dag = CircuitDag::new();
    for &q in qubits {
        dag.add_qubit(q);
    }
    for &c in clbits {
        dag.add_clbit(c);
    }
    for inst in body {
        dag.apply(inst.clone())?;
    }
    Ok(dag)
}

fn collect_qubits(inst: &Instruction, set: &mut BTreeSet<QubitId>) {
    match &inst.kind {
        InstructionKind::IfElse(b) => {
            for i in b.true_body.iter().chain(&b.false_body) {
                collect_qubits(i, set);
            }
        }
        _ => set.extend(inst.qubits.iter().copied()),
    }
}

fn collect_clbits(inst: &Instruction, set: &mut BTreeSet<ClbitId>) {
    match &inst.kind {
        InstructionKind::IfElse(b) => {
            set.extend(b.condition.clbits().iter().copied());
            for i in b.true_body.iter().chain(&b.false_body) {
                collect_clbits(i, set);
            }
        }
        _ => set.extend(inst.clbits.iter().copied()),
    }
}

fn collect_written(inst: &Instruction, set: &mut BTreeSet<ClbitId>) {
    match &inst.kind {
        InstructionKind::IfElse(b) => {
            for i in b.true_body.iter().chain(&b.false_body) {
                collect_written(i, set);
            }
        }
        InstructionKind::Measure => set.extend(inst.clbits.iter().copied()),
        _ => {}
    }
}

/// Validate one instruction structurally, without reference to a DAG:
/// gate arity, distinct qubits, measurement shape, and (for blocks) the
/// closure invariant, the condition, nesting depth and forbidden body ops.
///
/// `depth` is the number of enclosing blocks.
pub(crate) fn validate_structure(inst: &Instruction, depth: usize) -> IrResult<()> {
    let InstructionKind::IfElse(block) = &inst.kind else {
        return Ok(());
    };
    let depth = depth + 1;
    if depth > MAX_BLOCK_DEPTH {
        return Err(IrError::ControlFlowTooDeep {
            depth,
            max: MAX_BLOCK_DEPTH,
        });
    }
    block.condition.validate()?;
    for body_inst in block.true_body.iter().chain(&block.false_body) {
        validate_body_instruction(body_inst, depth)?;
    }
    let qubits = block.qubit_closure();
    let clbits = block.clbit_closure();
    if inst.qubits != qubits || inst.clbits != clbits {
        return Err(IrError::InvalidControlFlow(format!(
            "if_else operands are inconsistent with its bodies: stored qubits {:?} / clbits {:?}, \
             bodies use qubits {:?} / clbits {:?} (build blocks with Instruction::if_else)",
            ids_q(&inst.qubits),
            ids_c(&inst.clbits),
            ids_q(&qubits),
            ids_c(&clbits),
        )));
    }
    Ok(())
}

fn validate_body_instruction(inst: &Instruction, depth: usize) -> IrResult<()> {
    match &inst.kind {
        InstructionKind::Shuttle { .. } => {
            return Err(IrError::InvalidControlFlow(
                "shuttle is not allowed inside an if/else body".into(),
            ));
        }
        InstructionKind::Gate(gate) => {
            let expected = gate.num_qubits() as usize;
            if expected != inst.qubits.len() {
                return Err(IrError::QubitCountMismatch {
                    gate_name: gate.name().to_string(),
                    expected: gate.num_qubits(),
                    got: u32::try_from(inst.qubits.len()).unwrap_or(u32::MAX),
                });
            }
        }
        InstructionKind::Measure => {
            if inst.qubits.len() != inst.clbits.len() {
                return Err(IrError::InvalidControlFlow(format!(
                    "measure inside an if/else body has {} qubits but {} clbits",
                    inst.qubits.len(),
                    inst.clbits.len()
                )));
            }
        }
        _ => {}
    }
    let mut seen = BTreeSet::new();
    for &q in &inst.qubits {
        if !seen.insert(q) {
            return Err(IrError::DuplicateQubit {
                qubit: q,
                gate_name: Some(inst.name().to_string()),
            });
        }
    }
    validate_structure(inst, depth)
}

fn ids_q(v: &[QubitId]) -> Vec<u32> {
    v.iter().map(|q| q.0).collect()
}

fn ids_c(v: &[ClbitId]) -> Vec<u32> {
    v.iter().map(|c| c.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gate::StandardGate;

    fn x(q: u32) -> Instruction {
        Instruction::single_qubit_gate(StandardGate::X, QubitId(q))
    }

    #[test]
    fn register_condition_validation() {
        assert!(Condition::register([ClbitId(0), ClbitId(1)], 3).is_ok());
        assert!(Condition::register([ClbitId(0), ClbitId(1)], 4).is_err());
        assert!(Condition::register([], 0).is_err());
        assert!(Condition::register([ClbitId(0), ClbitId(0)], 0).is_err());
        let wide: Vec<_> = (0..64).map(ClbitId).collect();
        assert!(Condition::register(wide.clone(), u64::MAX).is_ok());
        let too_wide: Vec<_> = (0..65).map(ClbitId).collect();
        assert!(Condition::register(too_wide, 0).is_err());
    }

    #[test]
    fn evaluate_is_lsb_first() {
        // clbits[0] = c2 is the LSB.
        let cond = Condition::register([ClbitId(2), ClbitId(0)], 2).unwrap();
        let bits = [true, false, false]; // c0 = 1, c2 = 0 -> value 0b10 = 2
        assert!(cond.evaluate(|c| bits[c.0 as usize]));
        let bits = [false, false, true]; // value 1
        assert!(!cond.evaluate(|c| bits[c.0 as usize]));
        let b = Condition::bit(ClbitId(1), false);
        assert!(b.evaluate(|_| false));
        assert!(!b.evaluate(|_| true));
    }

    #[test]
    fn normalized_turns_one_bit_register_into_bit() {
        let c = Condition::register([ClbitId(3)], 1).unwrap().normalized();
        assert_eq!(c, Condition::bit(ClbitId(3), true));
        let c = Condition::register([ClbitId(3)], 0).unwrap().normalized();
        assert_eq!(c, Condition::bit(ClbitId(3), false));
        let wide = Condition::register([ClbitId(0), ClbitId(1)], 1).unwrap();
        assert_eq!(wide.clone().normalized(), wide);
    }

    #[test]
    fn closure_includes_nested_conditions_and_measures() {
        let inner = Instruction::if_else(
            Condition::bit(ClbitId(4), true),
            vec![x(5)],
            vec![Instruction::measure(QubitId(6), ClbitId(7))],
        )
        .unwrap();
        let outer = Instruction::if_else(
            Condition::bit(ClbitId(0), true),
            vec![x(2), inner],
            vec![Instruction::measure(QubitId(1), ClbitId(3))],
        )
        .unwrap();
        assert_eq!(
            outer.qubits,
            vec![QubitId(1), QubitId(2), QubitId(5), QubitId(6)]
        );
        assert_eq!(
            outer.clbits,
            vec![ClbitId(0), ClbitId(3), ClbitId(4), ClbitId(7)]
        );
        assert_eq!(outer.written_clbits(), vec![ClbitId(3), ClbitId(7)]);
        assert_eq!(outer.as_if_else().unwrap().depth(), 2);
    }

    #[test]
    fn shuttle_in_body_is_rejected() {
        let err = Instruction::if_else(
            Condition::bit(ClbitId(0), true),
            vec![Instruction::shuttle(QubitId(0), 0, 1)],
            vec![],
        )
        .unwrap_err();
        assert!(matches!(err, IrError::InvalidControlFlow(_)), "{err}");
    }

    #[test]
    fn too_deep_nesting_is_rejected() {
        let mut inst = x(0);
        let mut result = Ok(());
        for _ in 0..=MAX_BLOCK_DEPTH {
            match Instruction::if_else(Condition::bit(ClbitId(0), true), vec![inst], vec![]) {
                Ok(i) => inst = i,
                Err(e) => {
                    result = Err(e);
                    break;
                }
            }
        }
        let err = result.unwrap_err();
        assert!(matches!(err, IrError::ControlFlowTooDeep { .. }), "{err}");
    }

    #[test]
    fn bad_gate_arity_in_body_is_rejected() {
        let bad = Instruction::gate(StandardGate::CX, [QubitId(0)]);
        assert!(Instruction::if_else(Condition::bit(ClbitId(0), true), vec![bad], vec![]).is_err());
        let dup = Instruction::gate(StandardGate::CX, [QubitId(0), QubitId(0)]);
        assert!(Instruction::if_else(Condition::bit(ClbitId(0), true), vec![dup], vec![]).is_err());
    }
}
