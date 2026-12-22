//! QASM3 emitter for serializing circuits.

use arvak_ir::{
    Circuit, ClbitId, Condition, Gate, GateKind, IfElse, Instruction, InstructionKind,
    ParameterExpression, StandardGate,
};

use crate::error::{ParseError, ParseResult};

/// Emit a circuit as QASM3 source code.
pub fn emit(circuit: &Circuit) -> ParseResult<String> {
    let mut emitter = Emitter::new();
    emitter.emit_circuit(circuit)
}

/// Emit a circuit as QASM 2.0 source code.
///
/// Produces output compatible with the Quantinuum REST API and other tools
/// that accept `OPENQASM 2.0`.  Register declarations use the QASM2 style
/// (`qreg q[n];` / `creg c[n];`) and measurements use `measure q[i] -> c[i];`.
///
/// Non-standard gates (`prx`, `ecr`, `iswap`) are given inline `gate`
/// definitions so the output is self-contained.
pub fn emit_qasm2(circuit: &Circuit) -> ParseResult<String> {
    let mut emitter = Qasm2Emitter::new();
    emitter.emit_circuit(circuit)
}

/// Visit every gate of `ops`, including gates inside `if`/`else` bodies.
fn for_each_gate<'a>(ops: impl IntoIterator<Item = &'a Instruction>, f: &mut dyn FnMut(&'a Gate)) {
    for inst in ops {
        match &inst.kind {
            InstructionKind::Gate(g) => f(g),
            InstructionKind::IfElse(b) => for_each_gate(b.true_body.iter().chain(&b.false_body), f),
            _ => {}
        }
    }
}

/// Visit every block condition in program order (outer before inner).
fn for_each_condition<'a>(
    ops: impl IntoIterator<Item = &'a Instruction>,
    f: &mut dyn FnMut(&'a Condition),
) {
    for inst in ops {
        if let InstructionKind::IfElse(b) = &inst.kind {
            f(&b.condition);
            for_each_condition(b.true_body.iter().chain(&b.false_body), f);
        }
    }
}

/// How a register condition's bits are spelled in QASM3.
fn register_operand(clbits: &[ClbitId], num_clbits: usize) -> Option<String> {
    let first = clbits.first()?.0;
    let contiguous = clbits
        .iter()
        .enumerate()
        .all(|(i, c)| u32::try_from(i).is_ok_and(|i| c.0 == first + i));
    if !contiguous {
        return None;
    }
    if first == 0 && clbits.len() == num_clbits {
        Some("c".into())
    } else {
        Some(format!("c[{}:{}]", first, clbits[clbits.len() - 1].0))
    }
}

/// QASM3 emitter.
struct Emitter {
    output: String,
    /// Current block nesting (indentation level).
    indent: usize,
    /// Hoisted `let` aliases for non-contiguous register conditions.
    aliases: Vec<(Vec<ClbitId>, String)>,
    /// Number of classical bits in the circuit.
    num_clbits: usize,
}

#[allow(clippy::unused_self, clippy::unnecessary_wraps)]
impl Emitter {
    fn new() -> Self {
        Self {
            output: String::new(),
            indent: 0,
            aliases: Vec::new(),
            num_clbits: 0,
        }
    }

    fn emit_circuit(&mut self, circuit: &Circuit) -> ParseResult<String> {
        self.num_clbits = circuit.num_clbits();
        // Version and standard gate library
        self.writeln("OPENQASM 3.0;");
        self.writeln("include \"stdgates.inc\";");
        self.writeln("");

        self.emit_nonstandard_gate_defs(circuit);

        // Qubit declarations
        let num_qubits = circuit.num_qubits();
        if num_qubits > 0 {
            self.writeln(&format!("qubit[{num_qubits}] q;"));
        }

        // Classical bit declarations
        let num_clbits = circuit.num_clbits();
        if num_clbits > 0 {
            self.writeln(&format!("bit[{num_clbits}] c;"));
        }

        // Register conditions over non-contiguous bits read an alias.
        let ops: Vec<&Instruction> = circuit.dag().topological_ops().map(|(_, i)| i).collect();
        let mut aliases: Vec<(Vec<ClbitId>, String)> = Vec::new();
        for_each_condition(ops.iter().copied(), &mut |cond| {
            if let Condition::Register { clbits, .. } = cond {
                if register_operand(clbits, num_clbits).is_none()
                    && !aliases.iter().any(|(bits, _)| bits == clbits)
                {
                    let name = format!("_cond{}", aliases.len());
                    aliases.push((clbits.clone(), name));
                }
            }
        });
        for (bits, name) in &aliases {
            let set = bits
                .iter()
                .map(|c| c.0.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            self.writeln(&format!("let {name} = c[{{{set}}}];"));
        }
        self.aliases = aliases;

        if num_qubits > 0 || num_clbits > 0 {
            self.writeln("");
        }

        // Global phase (OpenQASM 3 builtin). QASM 2 has no equivalent; the
        // phase is unobservable for uncontrolled execution.
        let phase = circuit.dag().global_phase();
        if phase != 0.0 {
            self.writeln(&format!("gphase({});", emit_constant(phase)?));
        }

        // Instructions
        for (_, instruction) in circuit.dag().topological_ops() {
            self.emit_instruction(instruction)?;
        }

        Ok(self.output.clone())
    }

    /// Emit inline `gate` definitions for gates that are not part of
    /// `stdgates.inc`, so the output is self-contained valid QASM3.
    ///
    /// The definitions are exact up to global phase, which is unobservable
    /// for uncontrolled use (all Arvak circuits emit these gates uncontrolled).
    fn emit_nonstandard_gate_defs(&mut self, circuit: &Circuit) {
        let mut needs_sxdg = false;
        let mut needs_iswap = false;
        let mut needs_rxx = false;
        let mut needs_ryy = false;
        let mut needs_rzz = false;
        let mut needs_prx = false;
        let mut needs_ecr = false;

        for_each_gate(
            circuit.dag().topological_ops().map(|(_, i)| i),
            &mut |gate| match &gate.kind {
                GateKind::Standard(StandardGate::SXdg) => needs_sxdg = true,
                GateKind::Standard(StandardGate::ISwap) => needs_iswap = true,
                GateKind::Standard(StandardGate::RXX(_)) => needs_rxx = true,
                GateKind::Standard(StandardGate::RYY(_)) => needs_ryy = true,
                GateKind::Standard(StandardGate::RZZ(_)) => needs_rzz = true,
                GateKind::Standard(StandardGate::PRX(_, _)) => needs_prx = true,
                GateKind::Standard(StandardGate::ECR) => needs_ecr = true,
                _ => {}
            },
        );

        let any = needs_sxdg
            || needs_iswap
            || needs_rxx
            || needs_ryy
            || needs_rzz
            || needs_prx
            || needs_ecr;

        if needs_sxdg {
            // SXdg = S · H · S up to global phase e^{-i pi/4}
            self.writeln("gate sxdg a { s a; h a; s a; }");
        }
        if needs_iswap {
            self.writeln("gate iswap a, b { s a; s b; h a; cx a, b; cx b, a; h b; }");
        }
        if needs_rxx {
            self.writeln(
                "gate rxx(theta) a, b { h a; h b; cx a, b; rz(theta) b; cx a, b; h a; h b; }",
            );
        }
        if needs_ryy {
            self.writeln(
                "gate ryy(theta) a, b { rx(pi/2) a; rx(pi/2) b; cx a, b; rz(theta) b; \
                 cx a, b; rx(-pi/2) a; rx(-pi/2) b; }",
            );
        }
        if needs_rzz {
            self.writeln("gate rzz(theta) a, b { cx a, b; rz(theta) b; cx a, b; }");
        }
        if needs_prx {
            // PRX(theta, phi) = Rz(phi) · Rx(theta) · Rz(-phi)  (IQM native).
            // Parameters are named p0/p1 (not theta/phi) because Qiskit's
            // QASM3 importer (<= 2.4) binds definition parameters in
            // alphabetical rather than positional order.
            self.writeln("gate prx(p0, p1) a { rz(-p1) a; rx(p0) a; rz(p1) a; }");
        }
        if needs_ecr {
            // ECR = RZX(pi/4) · (X ⊗ I) · RZX(-pi/4)
            // RZX(t) a, b = H b; CX a, b; Rz(t) b; CX a, b; H b
            self.writeln(
                "gate ecr a, b { \
                 h b; cx a, b; rz(pi/4) b; cx a, b; h b; \
                 x a; \
                 h b; cx a, b; rz(-pi/4) b; cx a, b; h b; }",
            );
        }

        if any {
            self.writeln("");
        }
    }

    fn emit_instruction(&mut self, instruction: &Instruction) -> ParseResult<()> {
        match &instruction.kind {
            InstructionKind::Gate(gate) => {
                let name = self.emit_gate_name(&gate.kind);
                let params = emit_gate_params(&gate.kind)?;
                let qubits = self.emit_qubits(&instruction.qubits);

                if params.is_empty() {
                    self.writeln(&format!("{name} {qubits};"));
                } else {
                    self.writeln(&format!("{name}({params}) {qubits};"));
                }
            }

            InstructionKind::IfElse(block) => self.emit_if_else(block)?,

            InstructionKind::Measure => {
                let qubits = self.emit_qubits(&instruction.qubits);
                let clbits = self.emit_clbits(&instruction.clbits);

                if instruction.qubits.len() == 1 {
                    self.writeln(&format!("{clbits} = measure {qubits};"));
                } else {
                    // Broadcast measurement
                    for (q, c) in instruction.qubits.iter().zip(instruction.clbits.iter()) {
                        self.writeln(&format!("c[{}] = measure q[{}];", c.0, q.0));
                    }
                }
            }

            InstructionKind::Reset => {
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!("reset {qubits};"));
            }

            InstructionKind::Barrier => {
                let qubits = self.emit_qubits(&instruction.qubits);
                if qubits.is_empty() {
                    self.writeln("barrier;");
                } else {
                    self.writeln(&format!("barrier {qubits};"));
                }
            }

            InstructionKind::Delay { duration } => {
                // IR durations are in device-specific units => QASM3 `dt`.
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!("delay[{duration}dt] {qubits};"));
            }

            InstructionKind::Shuttle { from_zone, to_zone } => {
                // Shuttle is a neutral-atom specific instruction; emit as pragma
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!(
                    "// @pragma shuttle({from_zone}, {to_zone}) {qubits};"
                ));
            }

            InstructionKind::NoiseChannel { model, role } => {
                // Noise channels have no QASM3 equivalent; emit as pragma comment
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!("// @pragma noise_{role}({model}) {qubits};"));
            }
        }

        Ok(())
    }

    fn emit_if_else(&mut self, block: &IfElse) -> ParseResult<()> {
        let cond = self.emit_condition(&block.condition)?;
        self.writeln(&format!("if ({cond}) {{"));
        self.indent += 1;
        for inst in &block.true_body {
            self.emit_instruction(inst)?;
        }
        self.indent -= 1;
        if block.false_body.is_empty() {
            self.writeln("}");
        } else {
            self.writeln("} else {");
            self.indent += 1;
            for inst in &block.false_body {
                self.emit_instruction(inst)?;
            }
            self.indent -= 1;
            self.writeln("}");
        }
        Ok(())
    }

    /// Spell a condition: `c[i]`, `!c[i]`, `c == v`, `c[a:b] == v`, or
    /// `_condk == v` for a hoisted alias. `&&` is never written (Qiskit's
    /// importer rejects it).
    fn emit_condition(&self, cond: &Condition) -> ParseResult<String> {
        Ok(match cond {
            Condition::Bit { clbit, value: true } => format!("c[{}]", clbit.0),
            Condition::Bit {
                clbit,
                value: false,
            } => format!("!c[{}]", clbit.0),
            Condition::Register { clbits, value } => {
                let operand = match register_operand(clbits, self.num_clbits) {
                    Some(op) => op,
                    None => self
                        .aliases
                        .iter()
                        .find(|(bits, _)| bits == clbits)
                        .map(|(_, name)| name.clone())
                        .ok_or_else(|| {
                            ParseError::Generic("internal: missing condition alias".into())
                        })?,
                };
                format!("{operand} == {value}")
            }
        })
    }

    fn emit_gate_name(&self, kind: &GateKind) -> String {
        match kind {
            GateKind::Standard(std) => match std {
                StandardGate::I => "id".into(),
                StandardGate::X => "x".into(),
                StandardGate::Y => "y".into(),
                StandardGate::Z => "z".into(),
                StandardGate::H => "h".into(),
                StandardGate::S => "s".into(),
                StandardGate::Sdg => "sdg".into(),
                StandardGate::T => "t".into(),
                StandardGate::Tdg => "tdg".into(),
                StandardGate::SX => "sx".into(),
                StandardGate::SXdg => "sxdg".into(),
                StandardGate::Rx(_) => "rx".into(),
                StandardGate::Ry(_) => "ry".into(),
                StandardGate::Rz(_) => "rz".into(),
                StandardGate::P(_) => "p".into(),
                // Lowercase `u` is not in stdgates.inc; `U` is the spec builtin.
                StandardGate::U(_, _, _) => "U".into(),
                StandardGate::CX => "cx".into(),
                StandardGate::CY => "cy".into(),
                StandardGate::CZ => "cz".into(),
                StandardGate::CH => "ch".into(),
                StandardGate::Swap => "swap".into(),
                StandardGate::ISwap => "iswap".into(),
                StandardGate::CRx(_) => "crx".into(),
                StandardGate::CRy(_) => "cry".into(),
                StandardGate::CRz(_) => "crz".into(),
                StandardGate::CP(_) => "cp".into(),
                StandardGate::RXX(_) => "rxx".into(),
                StandardGate::RYY(_) => "ryy".into(),
                StandardGate::RZZ(_) => "rzz".into(),
                StandardGate::CCX => "ccx".into(),
                StandardGate::CSwap => "cswap".into(),
                StandardGate::PRX(_, _) => "prx".into(),
                StandardGate::ECR => "ecr".into(),
            },
            GateKind::Custom(custom) => custom.name.clone(),
        }
    }

    fn emit_qubits(&self, qubits: &[arvak_ir::QubitId]) -> String {
        qubits
            .iter()
            .map(|q| format!("q[{}]", q.0))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn emit_clbits(&self, clbits: &[arvak_ir::ClbitId]) -> String {
        if clbits.len() == 1 {
            format!("c[{}]", clbits[0].0)
        } else {
            clbits
                .iter()
                .map(|c| format!("c[{}]", c.0))
                .collect::<Vec<_>>()
                .join(", ")
        }
    }

    fn writeln(&mut self, line: &str) {
        let indent = "    ".repeat(self.indent);
        self.output.push_str(&indent);
        self.output.push_str(line);
        self.output.push('\n');
    }
}

/// QASM 2.0 emitter.
struct Qasm2Emitter {
    output: String,
    num_clbits: usize,
}

#[allow(clippy::unused_self, clippy::unnecessary_wraps)]
impl Qasm2Emitter {
    fn new() -> Self {
        Self {
            output: String::new(),
            num_clbits: 0,
        }
    }

    /// OpenQASM 2 can only express `if(creg==int) <op>;`: a condition on
    /// the whole classical register, no `else`, one gate per line. A body
    /// that measures would change the register between lines, so only gates
    /// are accepted.
    fn emit_if_else(&mut self, block: &IfElse) -> ParseResult<()> {
        let unsupported = |why: &str| {
            ParseError::Unsupported(format!("feed-forward not expressible in OpenQASM 2: {why}"))
        };
        if !block.false_body.is_empty() {
            return Err(unsupported("if/else with an else branch"));
        }
        let value = match &block.condition {
            Condition::Register { clbits, value }
                if clbits.len() == self.num_clbits
                    && clbits
                        .iter()
                        .enumerate()
                        .all(|(i, c)| u32::try_from(i).is_ok_and(|i| c.0 == i)) =>
            {
                *value
            }
            Condition::Bit { clbit, value } if self.num_clbits == 1 && clbit.0 == 0 => {
                u64::from(*value)
            }
            _ => {
                return Err(unsupported(
                    "the condition does not compare the whole classical register",
                ));
            }
        };
        for inst in &block.true_body {
            let InstructionKind::Gate(gate) = &inst.kind else {
                return Err(unsupported(&format!("'{}' inside the body", inst.name())));
            };
            let name = self.emit_gate_name(&gate.kind);
            let params = emit_gate_params(&gate.kind)?;
            let qubits = self.emit_qubits(&inst.qubits);
            if params.is_empty() {
                self.writeln(&format!("if(c=={value}) {name} {qubits};"));
            } else {
                self.writeln(&format!("if(c=={value}) {name}({params}) {qubits};"));
            }
        }
        Ok(())
    }

    fn emit_circuit(&mut self, circuit: &Circuit) -> ParseResult<String> {
        // First pass: detect non-standard gates that need gate definitions.
        let mut needs_prx = false;
        let mut needs_ecr = false;
        let mut needs_iswap = false;

        for_each_gate(
            circuit.dag().topological_ops().map(|(_, i)| i),
            &mut |gate| match &gate.kind {
                GateKind::Standard(StandardGate::PRX(_, _)) => needs_prx = true,
                GateKind::Standard(StandardGate::ECR) => needs_ecr = true,
                GateKind::Standard(StandardGate::ISwap) => needs_iswap = true,
                _ => {}
            },
        );
        self.num_clbits = circuit.num_clbits();

        // Header
        self.writeln("OPENQASM 2.0;");
        self.writeln("include \"qelib1.inc\";");
        self.writeln("");

        // Gate definitions for non-standard gates.
        if needs_prx {
            // PRX(theta, phi) = Rz(-phi) Rx(theta) Rz(phi)
            self.writeln("gate prx(theta,phi) q { rz(-phi) q; rx(theta) q; rz(phi) q; }");
        }
        if needs_ecr {
            // ECR = RZX(pi/4) · (X⊗I) · RZX(-pi/4)
            // RZX(t) a,b = H b; CX a,b; Rz(t) b; CX a,b; H b
            self.writeln(
                "gate ecr a, b { \
                 h b; cx a,b; rz(pi/4) b; cx a,b; h b; \
                 x a; \
                 h b; cx a,b; rz(-pi/4) b; cx a,b; h b; }",
            );
        }
        if needs_iswap {
            // ISWAP = S⊗S · H⊗I · CX(0→1) · CX(1→0) · I⊗H
            self.writeln("gate iswap a, b { s a; s b; h a; cx a,b; cx b,a; h b; }");
        }

        if needs_prx || needs_ecr || needs_iswap {
            self.writeln("");
        }

        // Register declarations
        let num_qubits = circuit.num_qubits();
        if num_qubits > 0 {
            self.writeln(&format!("qreg q[{num_qubits}];"));
        }

        let num_clbits = circuit.num_clbits();
        if num_clbits > 0 {
            self.writeln(&format!("creg c[{num_clbits}];"));
        }

        if num_qubits > 0 || num_clbits > 0 {
            self.writeln("");
        }

        // Instructions
        for (_, instruction) in circuit.dag().topological_ops() {
            self.emit_instruction(instruction)?;
        }

        Ok(self.output.clone())
    }

    fn emit_instruction(&mut self, instruction: &Instruction) -> ParseResult<()> {
        match &instruction.kind {
            InstructionKind::Gate(gate) => {
                let name = self.emit_gate_name(&gate.kind);
                let params = emit_gate_params(&gate.kind)?;
                let qubits = self.emit_qubits(&instruction.qubits);

                if params.is_empty() {
                    self.writeln(&format!("{name} {qubits};"));
                } else {
                    self.writeln(&format!("{name}({params}) {qubits};"));
                }
            }

            InstructionKind::IfElse(block) => self.emit_if_else(block)?,

            InstructionKind::Measure => {
                if instruction.qubits.len() == 1 {
                    let q = instruction.qubits[0].0;
                    let c = instruction.clbits.first().map_or(q, |b| b.0);
                    self.writeln(&format!("measure q[{q}] -> c[{c}];"));
                } else {
                    for (q, c) in instruction.qubits.iter().zip(instruction.clbits.iter()) {
                        self.writeln(&format!("measure q[{}] -> c[{}];", q.0, c.0));
                    }
                }
            }

            InstructionKind::Reset => {
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!("reset {qubits};"));
            }

            InstructionKind::Barrier => {
                let qubits = self.emit_qubits(&instruction.qubits);
                if qubits.is_empty() {
                    self.writeln("barrier;");
                } else {
                    self.writeln(&format!("barrier {qubits};"));
                }
            }

            // QASM2 has no delay, shuttle, or noise-channel instructions;
            // emit as comments so the output remains parseable.
            InstructionKind::Delay { duration } => {
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!("// delay[{duration}] {qubits};"));
            }

            InstructionKind::Shuttle { from_zone, to_zone } => {
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!(
                    "// @pragma shuttle({from_zone}, {to_zone}) {qubits};"
                ));
            }

            InstructionKind::NoiseChannel { model, role } => {
                let qubits = self.emit_qubits(&instruction.qubits);
                self.writeln(&format!("// @pragma noise_{role}({model}) {qubits};"));
            }
        }

        Ok(())
    }

    fn emit_gate_name(&self, kind: &GateKind) -> String {
        // Gate names are the same as QASM3.
        match kind {
            GateKind::Standard(std) => match std {
                StandardGate::I => "id".into(),
                StandardGate::X => "x".into(),
                StandardGate::Y => "y".into(),
                StandardGate::Z => "z".into(),
                StandardGate::H => "h".into(),
                StandardGate::S => "s".into(),
                StandardGate::Sdg => "sdg".into(),
                StandardGate::T => "t".into(),
                StandardGate::Tdg => "tdg".into(),
                StandardGate::SX => "sx".into(),
                StandardGate::SXdg => "sxdg".into(),
                StandardGate::Rx(_) => "rx".into(),
                StandardGate::Ry(_) => "ry".into(),
                StandardGate::Rz(_) => "rz".into(),
                StandardGate::P(_) => "p".into(),
                StandardGate::U(_, _, _) => "u3".into(),
                StandardGate::CX => "cx".into(),
                StandardGate::CY => "cy".into(),
                StandardGate::CZ => "cz".into(),
                StandardGate::CH => "ch".into(),
                StandardGate::Swap => "swap".into(),
                StandardGate::ISwap => "iswap".into(),
                StandardGate::CRx(_) => "crx".into(),
                StandardGate::CRy(_) => "cry".into(),
                StandardGate::CRz(_) => "crz".into(),
                StandardGate::CP(_) => "cp".into(),
                StandardGate::RXX(_) => "rxx".into(),
                StandardGate::RYY(_) => "ryy".into(),
                StandardGate::RZZ(_) => "rzz".into(),
                StandardGate::CCX => "ccx".into(),
                StandardGate::CSwap => "cswap".into(),
                StandardGate::PRX(_, _) => "prx".into(),
                StandardGate::ECR => "ecr".into(),
            },
            GateKind::Custom(custom) => custom.name.clone(),
        }
    }

    fn emit_qubits(&self, qubits: &[arvak_ir::QubitId]) -> String {
        qubits
            .iter()
            .map(|q| format!("q[{}]", q.0))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn writeln(&mut self, line: &str) {
        self.output.push_str(line);
        self.output.push('\n');
    }
}

fn emit_gate_params(kind: &GateKind) -> ParseResult<String> {
    let params: Vec<&ParameterExpression> = match kind {
        GateKind::Standard(std) => std.parameters(),
        GateKind::Custom(custom) => custom.params.iter().collect(),
    };
    Ok(params
        .into_iter()
        .map(emit_param)
        .collect::<ParseResult<Vec<_>>>()?
        .join(", "))
}

/// Emit a parameter expression.
///
/// Expressions without symbols are folded to a single literal, so that
/// emit → parse → emit is a fixed point (the parser stores `-0.5` as
/// `Neg(0.5)`, and compiler passes build `θ / 2` trees) and the value is
/// written exactly once. Values within 1e-10 of ±π, ±π/2, ±π/4 are written
/// symbolically. Non-finite values have no QASM spelling and are rejected.
fn emit_param(param: &ParameterExpression) -> ParseResult<String> {
    if let Some(v) = param.as_f64() {
        return emit_constant(v);
    }
    Ok(match param {
        ParameterExpression::Symbol(name) => name.clone(),
        ParameterExpression::Neg(e) => format!("-({})", emit_param(e)?),
        ParameterExpression::Add(a, b) => format!("({} + {})", emit_param(a)?, emit_param(b)?),
        ParameterExpression::Sub(a, b) => format!("({} - {})", emit_param(a)?, emit_param(b)?),
        ParameterExpression::Mul(a, b) => format!("({} * {})", emit_param(a)?, emit_param(b)?),
        ParameterExpression::Div(a, b) => format!("({} / {})", emit_param(a)?, emit_param(b)?),
        // Constant/Pi always evaluate; a division by zero lands here.
        ParameterExpression::Constant(_) | ParameterExpression::Pi => {
            return Err(ParseError::Generic(format!(
                "parameter expression {param:?} has no finite value"
            )));
        }
    })
}

fn emit_constant(v: f64) -> ParseResult<String> {
    if !v.is_finite() {
        return Err(ParseError::Generic(format!(
            "non-finite gate parameter {v} cannot be written as OpenQASM"
        )));
    }
    let pi = std::f64::consts::PI;
    let snapped = [
        (pi, "pi"),
        (pi / 2.0, "pi/2"),
        (pi / 4.0, "pi/4"),
        (-pi, "-pi"),
        (-pi / 2.0, "-pi/2"),
        (-pi / 4.0, "-pi/4"),
    ]
    .iter()
    .find(|(target, _)| (v - target).abs() < 1e-10)
    .map(|(_, text)| (*text).to_string());
    Ok(snapped.unwrap_or_else(|| format_angle(v)))
}

/// Format an angle so that parsing it back yields the identical `f64`.
///
/// Rust's `Display` for `f64` prints the shortest decimal that round-trips
/// exactly and never uses exponent notation, so the literal is valid in both
/// OpenQASM 2 and 3. A decimal point is kept so integral angles stay float
/// literals (`2.0`, not `2`).
fn format_angle(v: f64) -> String {
    let s = format!("{v}");
    if s.contains('.') || !v.is_finite() {
        s
    } else {
        format!("{s}.0")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arvak_ir::QubitId;

    #[test]
    fn test_emit_bell_state() {
        let circuit = Circuit::bell().unwrap();
        let qasm = emit(&circuit).unwrap();

        assert!(qasm.contains("OPENQASM 3.0;"));
        assert!(qasm.contains("include \"stdgates.inc\";"));
        assert!(qasm.contains("qubit[2] q;"));
        assert!(qasm.contains("bit[2] c;"));
        assert!(qasm.contains("h q[0];"));
        assert!(qasm.contains("cx q[0], q[1];"));
    }

    #[test]
    fn test_emit_u_as_builtin() {
        // `u` is not defined in stdgates.inc; the spec builtin is uppercase `U`.
        let mut circuit = Circuit::with_size("test", 1, 0);
        circuit.u(0.1, 0.2, 0.3, QubitId(0)).unwrap();

        let qasm = emit(&circuit).unwrap();
        assert!(qasm.contains("U(0.1, 0.2, 0.3) q[0];"));
    }

    /// Angles must survive emit → parse bit-for-bit. A fixed 6-decimal format
    /// rounded every angle by up to 5e-7 on each QASM round trip (e.g. through
    /// the Qiskit plugin), which shows up in exact expectation values.
    #[test]
    fn test_emitted_angles_round_trip_exactly() {
        let angles = [
            0.123_456_789_012_345,
            -2.718_281_828_459_1,
            1e-9,
            2.0,
            7.25e-5,
            std::f64::consts::PI / 3.0,
            -123.456_789,
        ];
        let mut circuit = Circuit::with_size("t", 1, 0);
        for &a in &angles {
            circuit.rx(a, QubitId(0)).unwrap();
        }

        let qasm = emit(&circuit).unwrap();
        let parsed = crate::parse(&qasm).unwrap();
        let got: Vec<f64> = parsed
            .dag()
            .topological_ops()
            .filter_map(|(_, i)| match i.as_gate().map(|g| &g.kind) {
                Some(arvak_ir::GateKind::Standard(s)) => s.parameters()[0].as_f64(),
                _ => None,
            })
            .collect();

        assert_eq!(got.len(), angles.len(), "{qasm}");
        for (g, a) in got.iter().zip(angles) {
            assert!(
                g.to_bits() == a.to_bits(),
                "rx({a}) came back as {g}\n{qasm}"
            );
        }
        assert!(qasm.contains("rx(2.0) q[0];"), "{qasm}");
    }

    #[test]
    fn test_qasm2_angles_full_precision() {
        let mut circuit = Circuit::with_size("t", 1, 0);
        circuit.rx(0.123_456_789_012_345, QubitId(0)).unwrap();
        let qasm = emit_qasm2(&circuit).unwrap();
        assert!(qasm.contains("rx(0.123456789012345) q[0];"), "{qasm}");
    }

    #[test]
    fn test_emit_nonstandard_gate_defs() {
        // Gates outside stdgates.inc must carry an inline definition so the
        // output is self-contained valid QASM3.
        let mut circuit = Circuit::with_size("test", 2, 0);
        circuit.prx(0.5, 0.25, QubitId(0)).unwrap();
        circuit.iswap(QubitId(0), QubitId(1)).unwrap();
        circuit.sxdg(QubitId(0)).unwrap();
        circuit.rxx(0.1, QubitId(0), QubitId(1)).unwrap();
        circuit.ryy(0.2, QubitId(0), QubitId(1)).unwrap();
        circuit.rzz(0.3, QubitId(0), QubitId(1)).unwrap();

        let qasm = emit(&circuit).unwrap();
        for def in [
            "gate prx(",
            "gate iswap ",
            "gate sxdg ",
            "gate rxx(",
            "gate ryy(",
            "gate rzz(",
        ] {
            assert!(qasm.contains(def), "missing definition {def} in:\n{qasm}");
            assert_eq!(
                qasm.matches(def).count(),
                1,
                "definition {def} emitted more than once"
            );
        }
        // Definitions must precede declarations.
        assert!(qasm.find("gate prx(").unwrap() < qasm.find("qubit[2]").unwrap());
    }

    #[test]
    fn test_emit_no_defs_for_stdgates_only() {
        let circuit = Circuit::bell().unwrap();
        let qasm = emit(&circuit).unwrap();
        assert!(!qasm.contains("\ngate "));
    }

    #[test]
    fn test_emit_delay_with_dt_unit() {
        // A bare integer duration is not valid QASM3; durations need a unit.
        // IR durations are in device-specific units, which QASM3 spells `dt`.
        let mut circuit = Circuit::with_size("test", 1, 0);
        circuit.delay(QubitId(0), 160).unwrap();

        let qasm = emit(&circuit).unwrap();
        assert!(qasm.contains("delay[160dt] q[0];"), "got:\n{qasm}");
    }

    #[test]
    fn test_roundtrip_nonstandard_gates() {
        // Arvak must be able to re-parse its own emitted output, including
        // the inline gate definitions.
        let mut circuit = Circuit::with_size("test", 2, 0);
        circuit.prx(0.5, 0.25, QubitId(0)).unwrap();
        circuit.iswap(QubitId(0), QubitId(1)).unwrap();
        circuit.sxdg(QubitId(1)).unwrap();
        circuit.rzz(0.3, QubitId(0), QubitId(1)).unwrap();

        let qasm = emit(&circuit).unwrap();
        let reparsed = crate::parse(&qasm).unwrap();
        assert_eq!(reparsed.num_qubits(), 2);
        assert_eq!(reparsed.dag().num_ops(), circuit.dag().num_ops());
    }

    #[test]
    fn test_roundtrip_u_builtin() {
        let mut circuit = Circuit::with_size("test", 1, 0);
        circuit.u(0.1, 0.2, 0.3, QubitId(0)).unwrap();

        let qasm = emit(&circuit).unwrap();
        let reparsed = crate::parse(&qasm).unwrap();
        assert_eq!(reparsed.dag().num_ops(), 1);
    }

    #[test]
    fn test_roundtrip_delay() {
        let mut circuit = Circuit::with_size("test", 1, 0);
        circuit.delay(QubitId(0), 160).unwrap();
        circuit.x(QubitId(0)).unwrap();

        let qasm = emit(&circuit).unwrap();
        let reparsed = crate::parse(&qasm).unwrap();
        assert_eq!(
            reparsed.dag().num_ops(),
            2,
            "delay must survive the roundtrip"
        );
    }

    #[test]
    fn test_emit_parameterized() {
        let mut circuit = Circuit::with_size("test", 1, 0);
        circuit.rx(std::f64::consts::PI / 2.0, QubitId(0)).unwrap();

        let qasm = emit(&circuit).unwrap();
        assert!(qasm.contains("rx(pi/2) q[0];"));
    }

    #[test]
    fn test_roundtrip() {
        let original = r"OPENQASM 3.0;
qubit[2] q;
bit[2] c;
h q[0];
cx q[0], q[1];
";

        let circuit = crate::parse(original).unwrap();
        let emitted = emit(&circuit).unwrap();

        // Parse again
        let circuit2 = crate::parse(&emitted).unwrap();
        assert_eq!(circuit.num_qubits(), circuit2.num_qubits());
        assert_eq!(circuit.depth(), circuit2.depth());
    }

    #[test]
    fn test_emit_qasm2_bell_state() {
        let circuit = Circuit::bell().unwrap();
        let qasm = emit_qasm2(&circuit).unwrap();

        assert!(qasm.contains("OPENQASM 2.0;"));
        assert!(qasm.contains("include \"qelib1.inc\";"));
        assert!(qasm.contains("qreg q[2];"));
        assert!(qasm.contains("creg c[2];"));
        assert!(qasm.contains("h q[0];"));
        assert!(qasm.contains("cx q[0], q[1];"));
        assert!(qasm.contains("measure q[0] -> c[0];"));
        assert!(qasm.contains("measure q[1] -> c[1];"));
        // No QASM3-specific syntax
        assert!(!qasm.contains("qubit["));
        assert!(!qasm.contains("bit["));
        assert!(!qasm.contains("= measure"));
    }

    #[test]
    fn test_emit_qasm2_parameterized() {
        let mut circuit = Circuit::with_size("test", 1, 0);
        circuit.rx(std::f64::consts::PI / 2.0, QubitId(0)).unwrap();

        let qasm = emit_qasm2(&circuit).unwrap();
        assert!(qasm.contains("rx(pi/2) q[0];"));
    }

    #[test]
    fn test_emit_qasm2_no_qasm3_header() {
        let circuit = Circuit::bell().unwrap();
        let qasm = emit_qasm2(&circuit).unwrap();
        assert!(!qasm.contains("OPENQASM 3.0;"));
    }

    #[test]
    fn test_roundtrip_missing_gates() {
        // Test all 7 gates that were previously missing from the parser
        let source = r"OPENQASM 3.0;
qubit[2] q;
sxdg q[0];
ch q[0], q[1];
crx(pi/4) q[0], q[1];
cry(pi/4) q[0], q[1];
rxx(pi/4) q[0], q[1];
ryy(pi/4) q[0], q[1];
rzz(pi/4) q[0], q[1];
";

        let circuit = crate::parse(source).unwrap();
        let emitted = emit(&circuit).unwrap();

        // Verify emitted output contains all gates
        assert!(emitted.contains("sxdg q[0];"));
        assert!(emitted.contains("ch q[0], q[1];"));
        assert!(emitted.contains("crx("));
        assert!(emitted.contains("cry("));
        assert!(emitted.contains("rxx("));
        assert!(emitted.contains("ryy("));
        assert!(emitted.contains("rzz("));

        // Parse again to verify full roundtrip
        let circuit2 = crate::parse(&emitted).unwrap();
        assert_eq!(circuit.num_qubits(), circuit2.num_qubits());
        assert_eq!(circuit.depth(), circuit2.depth());
    }
}
