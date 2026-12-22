//! OpenQASM 3 `if`/`else` feed-forward: parser forms, lowering, emitter
//! golden output and error cases.

use arvak_ir::{Circuit, ClbitId, Condition, IfElse, Instruction, InstructionKind, QubitId};
use arvak_qasm3::{ParseError, emit, emit_qasm2, parse};

const HEAD: &str = "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[3] q;\nbit[4] c;\n";

fn blocks(c: &Circuit) -> Vec<IfElse> {
    c.dag()
        .topological_ops()
        .filter_map(|(_, i)| i.as_if_else().cloned())
        .collect()
}

fn one_block(src: &str) -> IfElse {
    let c = parse(&format!("{HEAD}{src}")).unwrap_or_else(|e| panic!("{src}: {e}"));
    let b = blocks(&c);
    assert_eq!(b.len(), 1, "{src}");
    b.into_iter().next().unwrap()
}

fn x(q: u32) -> Instruction {
    Instruction::single_qubit_gate(arvak_ir::StandardGate::X, QubitId(q))
}

fn z(q: u32) -> Instruction {
    Instruction::single_qubit_gate(arvak_ir::StandardGate::Z, QubitId(q))
}

fn bit(c: u32, v: bool) -> Condition {
    Condition::bit(ClbitId(c), v)
}

fn reg(bits: &[u32], v: u64) -> Condition {
    Condition::register(bits.iter().map(|&b| ClbitId(b)), v).unwrap()
}

#[test]
fn bit_condition_forms() {
    let cases: &[(&str, Condition)] = &[
        ("if (c[1]) x q[0];", bit(1, true)),
        ("if (!c[1]) x q[0];", bit(1, false)),
        ("if (c[1] == true) x q[0];", bit(1, true)),
        ("if (c[1] == false) x q[0];", bit(1, false)),
        ("if (c[1] == 1) x q[0];", bit(1, true)),
        ("if (c[1] == 0) x q[0];", bit(1, false)),
        ("if (c[1] != 1) x q[0];", bit(1, false)),
        ("if (c[1] != false) x q[0];", bit(1, true)),
        ("if (1 == c[1]) x q[0];", bit(1, true)),
        ("if ((c[1])) x q[0];", bit(1, true)),
        ("if (!(c[1] == 1)) x q[0];", bit(1, false)),
        ("if (c[2:2] == 1) x q[0];", bit(2, true)),
    ];
    for (src, want) in cases {
        let b = one_block(src);
        assert_eq!(&b.condition, want, "{src}");
        assert_eq!(b.true_body, vec![x(0)], "{src}");
        assert!(b.false_body.is_empty(), "{src}");
    }
}

#[test]
fn register_condition_forms() {
    let cases: &[(&str, Condition)] = &[
        ("if (c == 5) x q[0];", reg(&[0, 1, 2, 3], 5)),
        ("if (5 == c) x q[0];", reg(&[0, 1, 2, 3], 5)),
        // Slices include their end (OpenQASM 3).
        ("if (c[1:2] == 2) x q[0];", reg(&[1, 2], 2)),
        ("if (c[{3, 0}] == 1) x q[0];", reg(&[3, 0], 1)),
        ("let d = c[1:3];\nif (d == 6) x q[0];", reg(&[1, 2, 3], 6)),
        ("let d = c[{2, 0}];\nif (d == 2) x q[0];", reg(&[2, 0], 2)),
        ("let d = c[1:3];\nif (d[1:2] == 3) x q[0];", reg(&[2, 3], 3)),
        ("let d = c[1:3];\nif (d[0]) x q[0];", bit(1, true)),
    ];
    for (src, want) in cases {
        let b = one_block(src);
        assert_eq!(&b.condition, want, "{src}");
        assert_eq!(b.true_body, vec![x(0)], "{src}");
    }
}

#[test]
fn not_equal_swaps_bodies() {
    let b = one_block("if (c != 3) { x q[0]; } else { z q[1]; }");
    assert_eq!(b.condition, reg(&[0, 1, 2, 3], 3));
    assert_eq!(b.true_body, vec![z(1)]);
    assert_eq!(b.false_body, vec![x(0)]);
    // One-armed `!=` on a register becomes an else-only block.
    let b = one_block("if (c[0:1] != 2) x q[0];");
    assert_eq!(b.condition, reg(&[0, 1], 2));
    assert!(b.true_body.is_empty());
    assert_eq!(b.false_body, vec![x(0)]);
}

#[test]
fn else_nesting_and_bodies() {
    let src = "c[0] = measure q[0];\n\
               if (c[0]) {\n  x q[1];\n  c[1] = measure q[1];\n  if (c[1]) { reset q[2]; } else { z q[2]; }\n} \
               else if (c[2]) { h q[1]; } else { barrier q[0], q[1]; delay[10dt] q[2]; }\n";
    let c = parse(&format!("{HEAD}{src}")).unwrap();
    let b = blocks(&c);
    assert_eq!(b.len(), 1);
    let outer = &b[0];
    assert_eq!(outer.condition, bit(0, true));
    assert_eq!(outer.true_body.len(), 3);
    assert!(matches!(outer.true_body[1].kind, InstructionKind::Measure));
    let inner = outer.true_body[2].as_if_else().unwrap();
    assert_eq!(inner.condition, bit(1, true));
    assert!(matches!(inner.true_body[0].kind, InstructionKind::Reset));
    // `else if` nests a block in the false body.
    let elif = outer.false_body[0].as_if_else().unwrap();
    assert_eq!(elif.condition, bit(2, true));
    assert_eq!(elif.false_body.len(), 2);
    // Outer operands: the closure of both bodies.
    let outer_inst = c
        .dag()
        .topological_ops()
        .find(|(_, i)| i.is_if_else())
        .unwrap()
        .1
        .clone();
    assert_eq!(outer_inst.qubits, vec![QubitId(0), QubitId(1), QubitId(2)]);
    assert_eq!(outer_inst.clbits, vec![ClbitId(0), ClbitId(1), ClbitId(2)]);
}

#[test]
fn gate_definitions_are_inlined_inside_bodies() {
    let src = "OPENQASM 3.0;\ninclude \"stdgates.inc\";\ngate flip a, b { x a; cx a, b; }\n\
               qubit[2] q;\nbit[1] c;\nif (c[0]) { flip q[0], q[1]; cs q[0], q[1]; }\n";
    let c = parse(src).unwrap();
    let b = &blocks(&c)[0];
    assert_eq!(b.true_body[0], x(0));
    assert_eq!(b.true_body[1].name(), "cx");
    // `cs` comes from the prelude and expands to 5 gates.
    assert_eq!(b.true_body.len(), 7);
}

#[test]
fn qasm2_style_if_parses() {
    let src = "OPENQASM 2.0;\ninclude \"qelib1.inc\";\nqreg q[2];\ncreg c[2];\n\
               measure q[0] -> c[0];\nif(c==1) x q[1];\n";
    let c = parse(src).unwrap();
    assert_eq!(blocks(&c)[0].condition, reg(&[0, 1], 1));
}

fn err(src: &str) -> ParseError {
    match parse(&format!("{HEAD}{src}")) {
        Ok(_) => panic!("{src}: must be rejected"),
        Err(e) => e,
    }
}

#[test]
fn unsupported_constructs_are_rejected_with_named_errors() {
    for src in [
        "if (c[0] && c[1]) x q[0];",
        "if (c[0] || c[1]) x q[0];",
        "if (c < 2) x q[0];",
        "if (c) x q[0];",
        "if (c[0] ^ c[1]) x q[0];",
        "while (c[0]) { x q[0]; }",
        "for int i in [0:1] { x q[i]; }",
        "switch (c) { case 0 { x q[0]; } }",
        "c[0] = 1;",
        "c = c ^ 1;",
        "if (~c[0]) x q[0];",
        "if (q[0]) x q[0];",
        "let d = q[0:1];",
    ] {
        let e = err(src);
        let msg = e.to_string();
        assert!(
            matches!(e, ParseError::Unsupported(_)) || msg.contains("nsupported"),
            "{src}: {msg}"
        );
    }
}

#[test]
fn malformed_conditions_are_rejected() {
    // Value does not fit the width.
    assert!(err("if (c[0:1] == 4) x q[0];").to_string().contains("fit"));
    assert!(err("if (c[0] == 2) x q[0];").to_string().contains("bit"));
    // Out-of-range bit and descending slice.
    assert!(matches!(
        err("if (c[7]) x q[0];"),
        ParseError::IndexOutOfBounds { .. }
    ));
    assert!(
        err("if (c[2:1] == 1) x q[0];")
            .to_string()
            .contains("descending")
    );
    assert!(matches!(
        err("if (zz[0]) x q[0];"),
        ParseError::Unsupported(_)
    ));
}

#[test]
fn if_inside_gate_definition_is_rejected() {
    let src = "OPENQASM 3.0;\ngate g a { if (c[0]) x a; }\nqubit[1] q;\nbit[1] c;\ng q[0];\n";
    assert!(parse(src).is_err());
}

#[test]
fn logical_not_is_not_arithmetic_negation() {
    // Breaking change (3.0): `!` used to parse as `-`.
    let src = "OPENQASM 3.0;\nqubit[1] q;\nrz(!0.5) q[0];\n";
    assert!(parse(src).is_err());
}

#[test]
fn absurd_nesting_is_rejected_not_overflowed() {
    let depth = 10_000;
    let src = format!(
        "{HEAD}{}x q[0];{}",
        "if (c[0]) { ".repeat(depth),
        " }".repeat(depth)
    );
    assert!(parse(&src).is_err());
    // 64 levels is the supported maximum.
    let src = format!(
        "{HEAD}{}x q[0];{}",
        "if (c[0]) { ".repeat(64),
        " }".repeat(64)
    );
    let c = parse(&src).unwrap();
    assert_eq!(c.dag().max_block_depth(), 64);
}

fn golden(circuit: &Circuit) -> String {
    let text = emit(circuit).unwrap();
    // Every golden output must also re-parse to the same text.
    assert_eq!(emit(&parse(&text).unwrap()).unwrap(), text);
    text
}

#[test]
fn emitter_golden_condition_forms() {
    let mut c = Circuit::with_size("g", 2, 4);
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c.if_then(bit(0, true), |b| {
        b.x(QubitId(1))?;
        Ok(())
    })
    .unwrap();
    c.if_else(
        bit(1, false),
        |b| {
            b.z(QubitId(0))?;
            Ok(())
        },
        |b| {
            b.h(QubitId(0))?.measure(QubitId(0), ClbitId(2))?;
            Ok(())
        },
    )
    .unwrap();
    c.if_then(reg(&[0, 1, 2, 3], 9), |b| {
        b.x(QubitId(0))?;
        Ok(())
    })
    .unwrap();
    c.if_then(reg(&[1, 2], 3), |b| {
        b.x(QubitId(0))?;
        Ok(())
    })
    .unwrap();
    c.if_then(reg(&[3, 0], 2), |b| {
        b.if_then(bit(2, true), |bb| {
            bb.y(QubitId(1))?;
            Ok(())
        })?;
        Ok(())
    })
    .unwrap();
    let text = golden(&c);
    let want = "OPENQASM 3.0;
include \"stdgates.inc\";

qubit[2] q;
bit[4] c;
let _cond0 = c[{3, 0}];

c[0] = measure q[0];
if (c[0]) {
    x q[1];
}
if (!c[1]) {
    z q[0];
} else {
    h q[0];
    c[2] = measure q[0];
}
if (c == 9) {
    x q[0];
}
if (c[1:2] == 3) {
    x q[0];
}
if (_cond0 == 2) {
    if (c[2]) {
        y q[1];
    }
}
";
    assert_eq!(text, want);
}

#[test]
fn emitter_writes_nonstandard_gate_defs_used_only_in_bodies() {
    let mut c = Circuit::with_size("g", 2, 1);
    c.if_then(bit(0, true), |b| {
        b.iswap(QubitId(0), QubitId(1))?;
        Ok(())
    })
    .unwrap();
    let text = golden(&c);
    assert!(text.contains("gate iswap"), "{text}");
}

#[test]
fn emit_qasm2_matrix() {
    // Whole-register, gate-only, no else: accepted.
    let mut ok = Circuit::with_size("q2", 2, 2);
    ok.if_then(reg(&[0, 1], 2), |b| {
        b.x(QubitId(0))?.cx(QubitId(0), QubitId(1))?;
        Ok(())
    })
    .unwrap();
    let text = emit_qasm2(&ok).unwrap();
    assert!(text.contains("if(c==2) x q[0];"), "{text}");
    assert!(text.contains("if(c==2) cx q[0], q[1];"), "{text}");
    // A 1-bit circuit's bit condition is the whole register.
    let mut one = Circuit::with_size("q2", 1, 1);
    one.if_then(bit(0, false), |b| {
        b.x(QubitId(0))?;
        Ok(())
    })
    .unwrap();
    assert!(emit_qasm2(&one).unwrap().contains("if(c==0) x q[0];"));

    let rejected: Vec<Circuit> = vec![
        {
            let mut c = Circuit::with_size("q2", 2, 2);
            c.if_then(bit(0, true), |b| {
                b.x(QubitId(0))?;
                Ok(())
            })
            .unwrap();
            c
        },
        {
            let mut c = Circuit::with_size("q2", 2, 2);
            c.if_else(
                reg(&[0, 1], 1),
                |b| {
                    b.x(QubitId(0))?;
                    Ok(())
                },
                |b| {
                    b.z(QubitId(0))?;
                    Ok(())
                },
            )
            .unwrap();
            c
        },
        {
            let mut c = Circuit::with_size("q2", 2, 2);
            c.if_then(reg(&[0, 1], 1), |b| {
                b.measure(QubitId(0), ClbitId(0))?;
                Ok(())
            })
            .unwrap();
            c
        },
        {
            let mut c = Circuit::with_size("q2", 2, 2);
            c.if_then(reg(&[1, 0], 1), |b| {
                b.x(QubitId(0))?;
                Ok(())
            })
            .unwrap();
            c
        },
    ];
    for (i, c) in rejected.iter().enumerate() {
        let e = emit_qasm2(c).unwrap_err();
        assert!(matches!(e, ParseError::Unsupported(_)), "case {i}: {e}");
    }
}
