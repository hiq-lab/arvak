//! Flattened views of a circuit's operations.
//!
//! An `if`/`else` block is a single DAG node whose gates, measurements and
//! barriers live in its bodies. Static metrics must see those operations too,
//! so every analysis in this crate iterates [`leaf_ops`] instead of the
//! top-level DAG.

use arvak_ir::{CircuitDag, Instruction};

/// Every non-block operation in `dag`, in topological order, with the bodies
/// of `if`/`else` blocks expanded in place (true body, then false body,
/// recursively).
///
/// Both branches are included: the result is a static view of everything the
/// circuit may execute, not of one run.
pub(crate) fn leaf_ops(dag: &CircuitDag) -> Vec<&Instruction> {
    let mut out = Vec::new();
    for (_idx, inst) in dag.topological_ops() {
        push_leaves(inst, &mut out);
    }
    out
}

fn push_leaves<'a>(inst: &'a Instruction, out: &mut Vec<&'a Instruction>) {
    match inst.as_if_else() {
        Some(block) => {
            for body_inst in block.true_body.iter().chain(&block.false_body) {
                push_leaves(body_inst, out);
            }
        }
        None => out.push(inst),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arvak_ir::InstructionKind;

    #[test]
    fn leaf_ops_expands_nested_blocks() {
        let qasm = r"
OPENQASM 3.0;
qubit[2] q;
bit[2] c;
h q[0];
measure q[0] -> c[0];
if (c[0]) {
    x q[1];
    if (c[0]) { cx q[0], q[1]; } else { z q[1]; measure q[1] -> c[1]; }
} else {
    barrier q[0], q[1];
}
";
        let circuit = arvak_qasm3::parse(qasm).unwrap();
        let ops = leaf_ops(circuit.dag());
        let names: Vec<String> = ops
            .iter()
            .map(|i| match &i.kind {
                InstructionKind::Gate(g) => g.name().to_string(),
                InstructionKind::Measure => "measure".into(),
                InstructionKind::Barrier => "barrier".into(),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            names,
            ["h", "measure", "x", "cx", "z", "measure", "barrier"]
        );
        assert!(ops.iter().all(|i| !i.is_if_else()));
    }
}
