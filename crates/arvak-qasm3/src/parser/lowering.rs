//! AST-to-Circuit lowering for QASM3.

use std::cell::RefCell;
use std::sync::OnceLock;

use arvak_ir::{Circuit, ClbitId, Condition, IfElse, ParameterExpression, QubitId};
use rustc_hash::FxHashMap;

use crate::ast::{BinOp, BitRef, Expression, GateCall, Program, QubitRef, Statement};
use crate::error::{ParseError, ParseResult};

/// Lower an AST Program to a Circuit.
pub(crate) fn lower_to_circuit(program: &Program) -> ParseResult<Circuit> {
    let mut lowerer = Lowerer::new();
    lowerer.lower(program)
}

/// A `gate name(params) qubits { body }` definition, inlined at call sites.
#[derive(Debug, Clone)]
struct GateDefinition {
    params: Vec<String>,
    qubits: Vec<String>,
    body: Vec<Statement>,
}

/// Maximum nesting depth when inlining gate definitions. Guards against
/// (directly or mutually) recursive definitions.
const MAX_GATE_INLINE_DEPTH: usize = 64;

/// Definitions for `stdgates.inc` / `qelib1.inc` gates that have no native
/// Arvak instruction. They are used only when neither a builtin nor a
/// user definition of the same name exists. Every body is exact (no
/// dropped global phase), so controlled or inverted uses stay correct.
const PRELUDE_QASM: &str = r"OPENQASM 3.0;
gate cu3(theta, phi, lambda) c, t {
  u1((lambda + phi) / 2) c;
  u1((lambda - phi) / 2) t;
  cx c, t;
  u3(-theta / 2, 0, -(phi + lambda) / 2) t;
  cx c, t;
  u3(theta / 2, phi, 0) t;
}
gate cu(theta, phi, lambda, gamma) c, t {
  p(gamma) c;
  cu3(theta, phi, lambda) c, t;
}
gate cs a, b { p(pi / 4) a; p(pi / 4) b; cx a, b; p(-pi / 4) b; cx a, b; }
gate csdg a, b { p(-pi / 4) a; p(-pi / 4) b; cx a, b; p(pi / 4) b; cx a, b; }
gate csx a, b { h b; cs a, b; h b; }
gate ccz a, b, c { h c; ccx a, b, c; h c; }
gate rzx(theta) a, b { h b; cx a, b; rz(theta) b; cx a, b; h b; }
gate dcx a, b { cx a, b; cx b, a; }
";

/// Parsed [`PRELUDE_QASM`], keyed by lower-case gate name.
fn prelude() -> &'static FxHashMap<String, GateDefinition> {
    static PRELUDE: OnceLock<FxHashMap<String, GateDefinition>> = OnceLock::new();
    PRELUDE.get_or_init(|| {
        let program = super::parse_ast(PRELUDE_QASM).expect("built-in gate prelude must parse");
        program
            .statements
            .into_iter()
            .filter_map(|stmt| match stmt {
                Statement::GateDef {
                    name,
                    params,
                    qubits,
                    body,
                } => Some((
                    name.to_lowercase(),
                    GateDefinition {
                        params,
                        qubits,
                        body,
                    },
                )),
                _ => None,
            })
            .collect()
    })
}

/// Lowers AST to Circuit.
struct Lowerer {
    /// Qubit registers: name -> (`start_id`, size).
    qregs: FxHashMap<String, (u32, u32)>,
    /// Classical bit registers: name -> (`start_id`, size).
    cregs: FxHashMap<String, (u32, u32)>,
    /// Next qubit ID.
    next_qubit: u32,
    /// Next clbit ID.
    next_clbit: u32,
    /// User gate definitions, by exact name.
    gate_defs: FxHashMap<String, GateDefinition>,
    /// `let` aliases of classical bits, by name.
    bit_aliases: RefCell<FxHashMap<String, Vec<ClbitId>>>,
}

#[allow(
    clippy::too_many_lines,
    clippy::match_same_arms,
    clippy::unused_self,
    clippy::unnecessary_wraps
)]
impl Lowerer {
    fn new() -> Self {
        Self {
            qregs: FxHashMap::default(),
            cregs: FxHashMap::default(),
            next_qubit: 0,
            next_clbit: 0,
            gate_defs: FxHashMap::default(),
            bit_aliases: RefCell::new(FxHashMap::default()),
        }
    }

    fn lower(&mut self, program: &Program) -> ParseResult<Circuit> {
        // First pass: collect declarations
        for stmt in &program.statements {
            match stmt {
                Statement::QubitDecl { name, size } => {
                    if self.qregs.contains_key(name) || self.cregs.contains_key(name) {
                        return Err(ParseError::DuplicateDeclaration(name.clone()));
                    }
                    let size = size.unwrap_or(1);
                    self.qregs.insert(name.clone(), (self.next_qubit, size));
                    self.next_qubit += size;
                }
                Statement::BitDecl { name, size } => {
                    if self.qregs.contains_key(name) || self.cregs.contains_key(name) {
                        return Err(ParseError::DuplicateDeclaration(name.clone()));
                    }
                    let size = size.unwrap_or(1);
                    self.cregs.insert(name.clone(), (self.next_clbit, size));
                    self.next_clbit += size;
                }
                Statement::GateDef {
                    name,
                    params,
                    qubits,
                    body,
                } => {
                    if self.gate_defs.contains_key(name) {
                        return Err(ParseError::DuplicateDeclaration(name.clone()));
                    }
                    self.gate_defs.insert(
                        name.clone(),
                        GateDefinition {
                            params: params.clone(),
                            qubits: qubits.clone(),
                            body: body.clone(),
                        },
                    );
                }
                _ => {}
            }
        }

        // Create circuit
        let mut circuit = Circuit::with_size("qasm_circuit", self.next_qubit, self.next_clbit);

        // Second pass: lower statements
        for stmt in &program.statements {
            self.lower_statement(&mut circuit, stmt)?;
        }

        Ok(circuit)
    }

    fn lower_statement(&self, circuit: &mut Circuit, stmt: &Statement) -> ParseResult<()> {
        match stmt {
            Statement::QubitDecl { .. } | Statement::BitDecl { .. } | Statement::Include(_) => {
                // Already handled
                Ok(())
            }

            Statement::Gate(call) => self.lower_gate_call(circuit, call),

            Statement::Measure { qubits, bits } => {
                let q_ids = self.resolve_qubits(qubits)?;
                let c_ids = self.resolve_clbits(bits)?;

                // If bits is empty, create matching bits.
                // Assumption: qubit IDs map directly to classical bit IDs (i.e.,
                // qubit N is measured into clbit N). This only holds when qubit
                // and clbit registers are declared with matching sizes and order.
                let c_ids = if c_ids.is_empty() {
                    q_ids.iter().map(|q| ClbitId(q.0)).collect()
                } else {
                    c_ids
                };
                // `c = measure q;` with mismatched sizes used to measure only
                // the common prefix (zip truncation) without any error.
                if q_ids.len() != c_ids.len() {
                    return Err(ParseError::Generic(format!(
                        "measure: {} qubit(s) but {} target bit(s)",
                        q_ids.len(),
                        c_ids.len()
                    )));
                }

                for (q, c) in q_ids.iter().zip(c_ids.iter()) {
                    circuit.measure(*q, *c)?;
                }
                Ok(())
            }

            Statement::Reset { qubits } => {
                let q_ids = self.resolve_qubits(qubits)?;
                for q in q_ids {
                    circuit.reset(q)?;
                }
                Ok(())
            }

            Statement::Barrier { qubits } => {
                let q_ids = self.resolve_qubits(qubits)?;
                if q_ids.is_empty() {
                    circuit.barrier_all()?;
                } else {
                    circuit.barrier(q_ids)?;
                }
                Ok(())
            }

            Statement::If {
                condition,
                then_body,
                else_body,
            } => self.lower_if(circuit, condition, then_body, else_body.as_deref()),

            Statement::Alias { name, value } => {
                if self.qregs.contains_key(name)
                    || self.cregs.contains_key(name)
                    || self.bit_aliases.borrow().contains_key(name)
                {
                    return Err(ParseError::DuplicateDeclaration(name.clone()));
                }
                let bits = self.resolve_bit_expr(value)?.ok_or_else(|| {
                    ParseError::Unsupported(format!(
                        "let {name}: only aliases of classical bit registers are supported"
                    ))
                })?;
                self.bit_aliases.borrow_mut().insert(name.clone(), bits);
                Ok(())
            }

            Statement::For { .. } => Err(ParseError::Unsupported(format!(
                "for loops; {}",
                super::CONTROL_FLOW_SUBSET
            ))),

            Statement::GateDef { .. } => {
                // Collected in the first pass. Calls to builtin gates (prx,
                // ecr, iswap, ... as written by Arvak's own emitter) resolve
                // to the native instruction; any other call is inlined from
                // its definition in `apply_gate`.
                Ok(())
            }

            // Silently skipping an assignment would change the meaning of
            // a later `if` that reads the assigned bits.
            Statement::Assignment { target, .. } => Err(ParseError::Unsupported(format!(
                "classical assignment to '{target}'"
            ))),

            Statement::Delay { duration, qubits } => {
                let duration = const_u64(duration)?;
                for q in self.resolve_qubits(qubits)? {
                    circuit.delay(q, duration)?;
                }
                Ok(())
            }
        }
    }

    /// Lower `if (condition) { then } else { else }` into an `IfElse` block.
    fn lower_if(
        &self,
        circuit: &mut Circuit,
        condition: &Expression,
        then_body: &[Statement],
        else_body: Option<&[Statement]>,
    ) -> ParseResult<()> {
        let (condition, negated) = self.lower_condition(condition)?;
        let lower_body = |stmts: &[Statement]| -> ParseResult<Vec<arvak_ir::Instruction>> {
            let mut scratch = circuit.empty_like();
            for stmt in stmts {
                if let Statement::GateDef { name, .. } = stmt {
                    return Err(ParseError::Generic(format!(
                        "gate definition '{name}' inside an if body"
                    )));
                }
                if matches!(
                    stmt,
                    Statement::QubitDecl { .. } | Statement::BitDecl { .. }
                ) {
                    return Err(ParseError::Unsupported(
                        "declarations inside an if body".into(),
                    ));
                }
                self.lower_statement(&mut scratch, stmt)?;
            }
            // A global phase from `gphase` inside a body applies to one
            // classically selected branch only and is unobservable; it is
            // dropped with the scratch circuit.
            Ok(scratch.to_body())
        };
        let mut t = lower_body(then_body)?;
        let mut f = match else_body {
            Some(stmts) => lower_body(stmts)?,
            None => vec![],
        };
        if negated {
            std::mem::swap(&mut t, &mut f);
        }
        circuit.append_if_else(IfElse::new(condition, t, f))?;
        Ok(())
    }

    /// Lower a condition expression. Returns the condition and whether the
    /// bodies must be swapped (for `!=` / `!` on a register comparison).
    fn lower_condition(&self, expr: &Expression) -> ParseResult<(Condition, bool)> {
        let unsupported = || {
            ParseError::Unsupported(format!(
                "condition {}: {}",
                describe_expr(expr),
                super::CONTROL_FLOW_SUBSET
            ))
        };
        match expr {
            Expression::Paren(inner) => self.lower_condition(inner),
            Expression::Not(inner) => {
                let (cond, negated) = self.lower_condition(inner)?;
                Ok(match cond {
                    Condition::Bit { clbit, value } => (
                        Condition::Bit {
                            clbit,
                            value: !value,
                        },
                        negated,
                    ),
                    reg @ Condition::Register { .. } => (reg, !negated),
                })
            }
            Expression::BinOp { left, op, right } if matches!(op, BinOp::Eq | BinOp::NotEq) => {
                let (bits, constant) =
                    match (self.resolve_bit_expr(left)?, self.resolve_bit_expr(right)?) {
                        (Some(bits), None) => (bits, right.as_ref()),
                        (None, Some(bits)) => (bits, left.as_ref()),
                        _ => return Err(unsupported()),
                    };
                let value = condition_constant(constant).ok_or_else(unsupported)?;
                let neq = *op == BinOp::NotEq;
                if bits.len() == 1 {
                    if value > 1 {
                        return Err(ParseError::Generic(format!(
                            "condition {}: a single bit cannot equal {value}",
                            describe_expr(expr)
                        )));
                    }
                    let v = (value == 1) != neq;
                    return Ok((Condition::bit(bits[0], v), false));
                }
                let width = bits.len();
                let cond = Condition::register(bits, value).map_err(|e| {
                    ParseError::Generic(format!(
                        "condition {} ({width} bits): {e}",
                        describe_expr(expr)
                    ))
                })?;
                Ok((cond, neq))
            }
            other => match self.resolve_bit_expr(other)? {
                Some(bits) if bits.len() == 1 => Ok((Condition::bit(bits[0], true), false)),
                Some(_) => Err(ParseError::Unsupported(format!(
                    "condition {}: a multi-bit register must be compared with '==' or '!='",
                    describe_expr(expr)
                ))),
                None => Err(unsupported()),
            },
        }
    }

    /// Resolve an expression naming classical bits (register, alias, bit,
    /// slice, set index). Returns `None` if `expr` does not name bits.
    fn resolve_bit_expr(&self, expr: &Expression) -> ParseResult<Option<Vec<ClbitId>>> {
        let index_of = |e: &Expression, bits: &[ClbitId], name: &str| -> ParseResult<usize> {
            let Expression::Int(i) = e else {
                return Err(ParseError::Unsupported(format!(
                    "non-constant index {} into '{name}'",
                    describe_expr(e)
                )));
            };
            let i = usize::try_from(*i).map_err(|_| ParseError::IndexOutOfBounds {
                register: name.to_string(),
                index: 0,
                size: bits.len(),
            })?;
            if i >= bits.len() {
                return Err(ParseError::IndexOutOfBounds {
                    register: name.to_string(),
                    index: i,
                    size: bits.len(),
                });
            }
            Ok(i)
        };
        Ok(match expr {
            Expression::Paren(inner) => self.resolve_bit_expr(inner)?,
            Expression::Identifier(name) => {
                if let Some(bits) = self.bit_aliases.borrow().get(name) {
                    Some(bits.clone())
                } else if let Some(&(start, size)) = self.cregs.get(name) {
                    Some((start..start + size).map(ClbitId).collect())
                } else if self.qregs.contains_key(name) {
                    return Err(ParseError::Unsupported(format!(
                        "qubit register '{name}' used in a classical condition"
                    )));
                } else {
                    None
                }
            }
            Expression::Index { target, index } => {
                let Some(bits) = self.resolve_bit_expr(target)? else {
                    return Ok(None);
                };
                let name = describe_expr(target);
                Some(vec![bits[index_of(index, &bits, &name)?]])
            }
            Expression::Slice { target, start, end } => {
                let Some(bits) = self.resolve_bit_expr(target)? else {
                    return Ok(None);
                };
                let name = describe_expr(target);
                let a = index_of(start, &bits, &name)?;
                let b = index_of(end, &bits, &name)?;
                if b < a {
                    return Err(ParseError::Unsupported(format!(
                        "descending slice {name}[{a}:{b}]"
                    )));
                }
                // OpenQASM 3 slices include their end.
                Some(bits[a..=b].to_vec())
            }
            Expression::IndexSet { target, indices } => {
                let Some(bits) = self.resolve_bit_expr(target)? else {
                    return Ok(None);
                };
                let name = describe_expr(target);
                let picked = indices
                    .iter()
                    .map(|e| index_of(e, &bits, &name).map(|i| bits[i]))
                    .collect::<ParseResult<Vec<_>>>()?;
                Some(picked)
            }
            _ => None,
        })
    }

    fn lower_gate_call(&self, circuit: &mut Circuit, call: &GateCall) -> ParseResult<()> {
        let params: Vec<_> = call
            .params
            .iter()
            .map(expr_to_param)
            .collect::<ParseResult<_>>()?;
        let operands = call
            .qubits
            .iter()
            .map(|r| self.resolve_qubits(std::slice::from_ref(r)))
            .collect::<ParseResult<Vec<_>>>()?;
        self.apply_broadcast(circuit, &call.name, &params, &operands, 0)
    }

    /// Apply a gate call whose operands may be whole registers.
    ///
    /// A call with one operand passes all of its qubits to the gate (the
    /// single-qubit gates apply themselves to each one). With two or more
    /// operands, OpenQASM broadcasting applies: every register operand must
    /// have the same length `n`, single qubits are reused, and the gate is
    /// applied `n` times (`cx a, b;` = `cx a[i], b[i];` for each `i`).
    fn apply_broadcast(
        &self,
        circuit: &mut Circuit,
        name: &str,
        params: &[ParameterExpression],
        operands: &[Vec<QubitId>],
        depth: usize,
    ) -> ParseResult<()> {
        if operands.len() < 2 || operands.iter().all(|o| o.len() == 1) {
            return self.apply_gate(circuit, name, params, operands.concat(), depth);
        }
        let mut width = None;
        for operand in operands.iter().filter(|o| o.len() != 1) {
            match width {
                None => width = Some(operand.len()),
                Some(w) if w == operand.len() => {}
                Some(w) => {
                    return Err(ParseError::Generic(format!(
                        "gate '{name}': cannot broadcast registers of size {w} and {}",
                        operand.len()
                    )));
                }
            }
        }
        let width = width.unwrap_or(0);
        if width == 0 {
            return Err(ParseError::Generic(format!(
                "gate '{name}': empty register operand"
            )));
        }
        for i in 0..width {
            let qubits = operands
                .iter()
                .map(|o| if o.len() == 1 { o[0] } else { o[i] })
                .collect();
            self.apply_gate(circuit, name, params, qubits, depth)?;
        }
        Ok(())
    }

    /// Look up a non-builtin gate: user definitions first (exact name), then
    /// the `stdgates.inc` / `qelib1.inc` prelude.
    fn gate_definition<'a>(&'a self, name: &str) -> Option<&'a GateDefinition> {
        self.gate_defs
            .get(name)
            .or_else(|| prelude().get(&name.to_lowercase()))
    }

    /// Inline a gate definition at a call site.
    fn inline_gate(
        &self,
        circuit: &mut Circuit,
        name: &str,
        def: &GateDefinition,
        params: &[ParameterExpression],
        qubits: &[QubitId],
        depth: usize,
    ) -> ParseResult<()> {
        if depth >= MAX_GATE_INLINE_DEPTH {
            return Err(ParseError::Generic(format!(
                "gate '{name}': definitions nested deeper than {MAX_GATE_INLINE_DEPTH} \
                 levels (recursive gate definition?)"
            )));
        }
        check_param_count(name, params, def.params.len())?;
        // A one-qubit definition called on a register applies to each qubit.
        if def.qubits.len() == 1 && qubits.len() > 1 {
            for q in qubits {
                self.inline_gate(circuit, name, def, params, std::slice::from_ref(q), depth)?;
            }
            return Ok(());
        }
        check_qubit_count(name, qubits, def.qubits.len())?;

        let penv: FxHashMap<String, ParameterExpression> = def
            .params
            .iter()
            .cloned()
            .zip(params.iter().cloned())
            .collect();
        let qenv: FxHashMap<&str, QubitId> = def
            .qubits
            .iter()
            .map(String::as_str)
            .zip(qubits.iter().copied())
            .collect();
        let resolve = |r: &QubitRef| -> ParseResult<QubitId> {
            match r {
                QubitRef::Single {
                    register,
                    index: None,
                } => qenv
                    .get(register.as_str())
                    .copied()
                    .ok_or_else(|| ParseError::UndefinedIdentifier(register.clone())),
                _ => Err(ParseError::Generic(format!(
                    "gate '{name}': gate bodies may only use the gate's qubit arguments"
                ))),
            }
        };

        for stmt in &def.body {
            match stmt {
                Statement::Gate(inner) => {
                    let inner_params = inner
                        .params
                        .iter()
                        .map(|e| expr_to_param_in(e, &penv))
                        .collect::<ParseResult<Vec<_>>>()?;
                    let inner_qubits = inner
                        .qubits
                        .iter()
                        .map(&resolve)
                        .collect::<ParseResult<Vec<_>>>()?;
                    self.apply_gate(circuit, &inner.name, &inner_params, inner_qubits, depth + 1)?;
                }
                Statement::Barrier { qubits: refs } => {
                    let ids = refs.iter().map(&resolve).collect::<ParseResult<Vec<_>>>()?;
                    if ids.is_empty() {
                        circuit.barrier(qubits.to_vec())?;
                    } else {
                        circuit.barrier(ids)?;
                    }
                }
                other => {
                    return Err(ParseError::Generic(format!(
                        "gate '{name}': unsupported statement in gate body: {other:?}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// Apply one gate to concrete qubits: builtins first, then definitions.
    fn apply_gate(
        &self,
        circuit: &mut Circuit,
        name: &str,
        params: &[ParameterExpression],
        qubits: Vec<QubitId>,
        depth: usize,
    ) -> ParseResult<()> {
        match name.to_lowercase().as_str() {
            // Global phase: no instruction, only the circuit's global phase
            // changes. Qubit operands (as exported by Qrisp) do not change
            // that. A symbolic angle cannot be stored in the f64 phase and is
            // dropped; the global phase is unobservable either way.
            // `ctrl @ gphase` is a real phase gate, but modifiers are not
            // parsed, so it never reaches this point.
            "gphase" => {
                match params.first().map(ParameterExpression::as_f64) {
                    Some(Some(theta)) => {
                        let dag = circuit.dag_mut();
                        dag.set_global_phase(dag.global_phase() + theta);
                    }
                    // Qrisp's angle-less `gphase q[i];` form is a no-op.
                    None => {}
                    // A symbolic phase cannot be stored in the f64 global
                    // phase; refuse instead of silently dropping it.
                    Some(None) => {
                        return Err(ParseError::Generic(
                            "gphase with a symbolic angle is not supported".into(),
                        ));
                    }
                }
                Ok(())
            }

            // Single-qubit gates
            "id" | "i" => {
                // Identity gates are intentionally dropped during lowering
                // since they have no effect on circuit state.
                Ok(())
            }
            "x" => {
                for q in qubits {
                    circuit.x(q)?;
                }
                Ok(())
            }
            "y" => {
                for q in qubits {
                    circuit.y(q)?;
                }
                Ok(())
            }
            "z" => {
                for q in qubits {
                    circuit.z(q)?;
                }
                Ok(())
            }
            "h" => {
                for q in qubits {
                    circuit.h(q)?;
                }
                Ok(())
            }
            "s" => {
                for q in qubits {
                    circuit.s(q)?;
                }
                Ok(())
            }
            "sdg" => {
                for q in qubits {
                    circuit.sdg(q)?;
                }
                Ok(())
            }
            "t" => {
                for q in qubits {
                    circuit.t(q)?;
                }
                Ok(())
            }
            "tdg" => {
                for q in qubits {
                    circuit.tdg(q)?;
                }
                Ok(())
            }
            "sx" => {
                for q in qubits {
                    circuit.sx(q)?;
                }
                Ok(())
            }
            "sxdg" => {
                for q in qubits {
                    circuit.sxdg(q)?;
                }
                Ok(())
            }
            "rx" => {
                check_param_count("rx", params, 1)?;
                for q in qubits {
                    circuit.rx(params[0].clone(), q)?;
                }
                Ok(())
            }
            "ry" => {
                check_param_count("ry", params, 1)?;
                for q in qubits {
                    circuit.ry(params[0].clone(), q)?;
                }
                Ok(())
            }
            "rz" => {
                check_param_count("rz", params, 1)?;
                for q in qubits {
                    circuit.rz(params[0].clone(), q)?;
                }
                Ok(())
            }
            "p" | "phase" => {
                check_param_count("p", params, 1)?;
                for q in qubits {
                    circuit.p(params[0].clone(), q)?;
                }
                Ok(())
            }
            // OpenQASM 2 (qelib1.inc) aliases.
            "u1" => {
                check_param_count("u1", params, 1)?;
                for q in qubits {
                    circuit.p(params[0].clone(), q)?;
                }
                Ok(())
            }
            "u2" => {
                // u2(φ, λ) = U(π/2, φ, λ)
                check_param_count("u2", params, 2)?;
                for q in qubits {
                    circuit.u(
                        ParameterExpression::Div(
                            Box::new(ParameterExpression::Pi),
                            Box::new(ParameterExpression::Constant(2.0)),
                        ),
                        params[0].clone(),
                        params[1].clone(),
                        q,
                    )?;
                }
                Ok(())
            }
            "u" | "u3" => {
                check_param_count("u", params, 3)?;
                for q in qubits {
                    circuit.u(params[0].clone(), params[1].clone(), params[2].clone(), q)?;
                }
                Ok(())
            }
            // `r` is the Qiskit/IQM name for the phased-RX rotation:
            // R(theta, phi) = PRX(theta, phi).
            "prx" | "r" => {
                check_param_count("prx", params, 2)?;
                for q in qubits {
                    circuit.prx(params[0].clone(), params[1].clone(), q)?;
                }
                Ok(())
            }

            // Two-qubit gates
            "cx" | "cnot" => {
                check_qubit_count("cx", &qubits, 2)?;
                circuit.cx(qubits[0], qubits[1])?;
                Ok(())
            }
            "cy" => {
                check_qubit_count("cy", &qubits, 2)?;
                circuit.cy(qubits[0], qubits[1])?;
                Ok(())
            }
            "cz" => {
                check_qubit_count("cz", &qubits, 2)?;
                circuit.cz(qubits[0], qubits[1])?;
                Ok(())
            }
            "swap" => {
                check_qubit_count("swap", &qubits, 2)?;
                circuit.swap(qubits[0], qubits[1])?;
                Ok(())
            }
            "iswap" => {
                check_qubit_count("iswap", &qubits, 2)?;
                circuit.iswap(qubits[0], qubits[1])?;
                Ok(())
            }
            "ecr" => {
                check_qubit_count("ecr", &qubits, 2)?;
                circuit.ecr(qubits[0], qubits[1])?;
                Ok(())
            }
            "crz" => {
                check_param_count("crz", params, 1)?;
                check_qubit_count("crz", &qubits, 2)?;
                circuit.crz(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }
            "cp" | "cphase" | "cu1" => {
                check_param_count("cp", params, 1)?;
                check_qubit_count("cp", &qubits, 2)?;
                circuit.cp(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }
            "ch" => {
                check_qubit_count("ch", &qubits, 2)?;
                circuit.ch(qubits[0], qubits[1])?;
                Ok(())
            }
            "crx" => {
                check_param_count("crx", params, 1)?;
                check_qubit_count("crx", &qubits, 2)?;
                circuit.crx(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }
            "cry" => {
                check_param_count("cry", params, 1)?;
                check_qubit_count("cry", &qubits, 2)?;
                circuit.cry(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }
            "rxx" => {
                check_param_count("rxx", params, 1)?;
                check_qubit_count("rxx", &qubits, 2)?;
                circuit.rxx(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }
            "ryy" => {
                check_param_count("ryy", params, 1)?;
                check_qubit_count("ryy", &qubits, 2)?;
                circuit.ryy(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }
            "rzz" => {
                check_param_count("rzz", params, 1)?;
                check_qubit_count("rzz", &qubits, 2)?;
                circuit.rzz(params[0].clone(), qubits[0], qubits[1])?;
                Ok(())
            }

            // Three-qubit gates
            "ccx" | "toffoli" => {
                check_qubit_count("ccx", &qubits, 3)?;
                circuit.ccx(qubits[0], qubits[1], qubits[2])?;
                Ok(())
            }
            "cswap" | "fredkin" => {
                check_qubit_count("cswap", &qubits, 3)?;
                circuit.cswap(qubits[0], qubits[1], qubits[2])?;
                Ok(())
            }

            other => match self.gate_definition(name) {
                Some(def) => self.inline_gate(circuit, name, def, params, &qubits, depth),
                None => Err(ParseError::UnknownGate(other.to_string())),
            },
        }
    }

    fn resolve_qubits(&self, refs: &[QubitRef]) -> ParseResult<Vec<QubitId>> {
        let mut ids = Vec::new();
        for r in refs {
            match r {
                QubitRef::Single { register, index } => {
                    let (start, size) = self
                        .qregs
                        .get(register)
                        .ok_or_else(|| ParseError::UndefinedIdentifier(register.clone()))?;

                    if let Some(idx) = index {
                        if *idx >= *size {
                            return Err(ParseError::IndexOutOfBounds {
                                register: register.clone(),
                                index: *idx as usize,
                                size: *size as usize,
                            });
                        }
                        ids.push(QubitId(start + idx));
                    } else {
                        // Entire register
                        for i in 0..*size {
                            ids.push(QubitId(start + i));
                        }
                    }
                }
                QubitRef::Range {
                    register,
                    start: s,
                    end: e,
                } => {
                    let (base, size) = self
                        .qregs
                        .get(register)
                        .ok_or_else(|| ParseError::UndefinedIdentifier(register.clone()))?;

                    if *e > *size {
                        return Err(ParseError::IndexOutOfBounds {
                            register: register.clone(),
                            index: *e as usize,
                            size: *size as usize,
                        });
                    }

                    for i in *s..*e {
                        ids.push(QubitId(base + i));
                    }
                }
            }
        }
        Ok(ids)
    }

    fn resolve_clbits(&self, refs: &[BitRef]) -> ParseResult<Vec<ClbitId>> {
        let mut ids = Vec::new();
        for r in refs {
            match r {
                BitRef::Single { register, index } => {
                    let (start, size) = self
                        .cregs
                        .get(register)
                        .ok_or_else(|| ParseError::UndefinedIdentifier(register.clone()))?;

                    if let Some(idx) = index {
                        if *idx >= *size {
                            return Err(ParseError::IndexOutOfBounds {
                                register: register.clone(),
                                index: *idx as usize,
                                size: *size as usize,
                            });
                        }
                        ids.push(ClbitId(start + idx));
                    } else {
                        for i in 0..*size {
                            ids.push(ClbitId(start + i));
                        }
                    }
                }
                BitRef::Range {
                    register,
                    start: s,
                    end: e,
                } => {
                    let (base, size) = self
                        .cregs
                        .get(register)
                        .ok_or_else(|| ParseError::UndefinedIdentifier(register.clone()))?;

                    if *e > *size {
                        return Err(ParseError::IndexOutOfBounds {
                            register: register.clone(),
                            index: *e as usize,
                            size: *size as usize,
                        });
                    }

                    for i in *s..*e {
                        ids.push(ClbitId(base + i));
                    }
                }
            }
        }
        Ok(ids)
    }
}

/// A constant on the right-hand side of a condition comparison.
fn condition_constant(expr: &Expression) -> Option<u64> {
    match expr {
        Expression::Int(v) => u64::try_from(*v).ok(),
        Expression::Bool(b) => Some(u64::from(*b)),
        Expression::Paren(e) => condition_constant(e),
        _ => None,
    }
}

/// Short source-like rendering of an expression for error messages.
fn describe_expr(expr: &Expression) -> String {
    match expr {
        Expression::Int(v) => v.to_string(),
        Expression::Float(v) => v.to_string(),
        Expression::Bool(b) => b.to_string(),
        Expression::Identifier(n) => n.clone(),
        Expression::Pi => "pi".into(),
        Expression::Tau => "tau".into(),
        Expression::Euler => "euler".into(),
        Expression::Neg(e) => format!("-{}", describe_expr(e)),
        Expression::Not(e) => format!("!{}", describe_expr(e)),
        Expression::BinOp { left, op, right } => {
            let o = match op {
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "/",
                BinOp::Mod => "%",
                BinOp::Pow => "**",
                BinOp::Eq => "==",
                BinOp::NotEq => "!=",
                BinOp::Lt => "<",
                BinOp::LtEq => "<=",
                BinOp::Gt => ">",
                BinOp::GtEq => ">=",
                BinOp::And => "&&",
                BinOp::Or => "||",
                BinOp::BitAnd => "&",
                BinOp::BitOr => "|",
                BinOp::BitXor => "^",
                BinOp::LShift => "<<",
                BinOp::RShift => ">>",
            };
            format!("{} {o} {}", describe_expr(left), describe_expr(right))
        }
        Expression::FnCall { name, args } => format!(
            "{name}({})",
            args.iter()
                .map(describe_expr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Expression::Index { target, index } => {
            format!("{}[{}]", describe_expr(target), describe_expr(index))
        }
        Expression::Slice { target, start, end } => format!(
            "{}[{}:{}]",
            describe_expr(target),
            describe_expr(start),
            describe_expr(end)
        ),
        Expression::IndexSet { target, indices } => format!(
            "{}[{{{}}}]",
            describe_expr(target),
            indices
                .iter()
                .map(describe_expr)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Expression::Paren(e) => format!("({})", describe_expr(e)),
    }
}

/// Evaluate an expression to a constant non-negative integer (e.g. a delay
/// duration in device units).
fn const_u64(expr: &Expression) -> ParseResult<u64> {
    match expr {
        Expression::Int(v) if *v >= 0 => Ok(u64::try_from(*v).unwrap_or(0)),
        _ => Err(ParseError::Generic(format!(
            "expected a non-negative integer duration, found {expr:?}"
        ))),
    }
}

/// Convert AST expression to `ParameterExpression`.
fn expr_to_param(expr: &Expression) -> ParseResult<ParameterExpression> {
    expr_to_param_in(expr, &FxHashMap::default())
}

/// Convert an AST expression, substituting identifiers bound in `env`
/// (the parameters of the gate definition being inlined).
#[allow(clippy::cast_precision_loss)]
fn expr_to_param_in(
    expr: &Expression,
    env: &FxHashMap<String, ParameterExpression>,
) -> ParseResult<ParameterExpression> {
    Ok(match expr {
        Expression::Int(v) => ParameterExpression::Constant(*v as f64),
        Expression::Float(v) => ParameterExpression::Constant(*v),
        Expression::Pi => ParameterExpression::Pi,
        Expression::Tau => ParameterExpression::Constant(std::f64::consts::TAU),
        Expression::Euler => ParameterExpression::Constant(std::f64::consts::E),
        Expression::Identifier(name) => match env.get(name) {
            Some(value) => value.clone(),
            None => ParameterExpression::Symbol(name.clone()),
        },
        Expression::Neg(e) => ParameterExpression::Neg(Box::new(expr_to_param_in(e, env)?)),
        Expression::BinOp { left, op, right } => {
            let l = expr_to_param_in(left, env)?;
            let r = expr_to_param_in(right, env)?;
            match op {
                BinOp::Add => ParameterExpression::Add(Box::new(l), Box::new(r)),
                BinOp::Sub => ParameterExpression::Sub(Box::new(l), Box::new(r)),
                BinOp::Mul => ParameterExpression::Mul(Box::new(l), Box::new(r)),
                BinOp::Div => ParameterExpression::Div(Box::new(l), Box::new(r)),
                BinOp::Pow | BinOp::Mod => {
                    // No symbolic form exists; fold constant operands.
                    let (Some(a), Some(b)) = (l.as_f64(), r.as_f64()) else {
                        return Err(ParseError::Generic(format!(
                            "Operator {op:?} needs constant operands in a parameter"
                        )));
                    };
                    let v = if *op == BinOp::Pow { a.powf(b) } else { a % b };
                    finite_constant(v, &format!("{op:?}"))?
                }
                _ => {
                    return Err(ParseError::Generic(format!(
                        "Unsupported operator in parameter: {op:?}"
                    )));
                }
            }
        }
        Expression::Paren(e) => expr_to_param_in(e, env)?,
        Expression::FnCall { name, args } => {
            let func: fn(f64) -> f64 = match name.as_str() {
                "sin" => f64::sin,
                "cos" => f64::cos,
                "tan" => f64::tan,
                "arcsin" | "asin" => f64::asin,
                "arccos" | "acos" => f64::acos,
                "arctan" | "atan" => f64::atan,
                "exp" => f64::exp,
                "ln" | "log" => f64::ln,
                "sqrt" => f64::sqrt,
                _ => {
                    return Err(ParseError::Generic(format!("Unknown function: {name}")));
                }
            };
            let [arg] = args.as_slice() else {
                return Err(ParseError::Generic(format!(
                    "Function {name} expects 1 argument, got {}",
                    args.len()
                )));
            };
            let Some(x) = expr_to_param_in(arg, env)?.as_f64() else {
                return Err(ParseError::Generic(format!(
                    "Cannot evaluate function {name} with symbolic arguments"
                )));
            };
            finite_constant(func(x), name)?
        }
        _ => {
            return Err(ParseError::Generic(format!(
                "Cannot convert expression to parameter: {expr:?}"
            )));
        }
    })
}

fn finite_constant(value: f64, what: &str) -> ParseResult<ParameterExpression> {
    if value.is_finite() {
        Ok(ParameterExpression::Constant(value))
    } else {
        Err(ParseError::Generic(format!(
            "{what} evaluates to a non-finite value ({value})"
        )))
    }
}

fn check_param_count(
    gate: &str,
    params: &[ParameterExpression],
    expected: usize,
) -> ParseResult<()> {
    if params.len() == expected {
        Ok(())
    } else {
        Err(ParseError::WrongParameterCount {
            gate: gate.into(),
            expected,
            got: params.len(),
        })
    }
}

fn check_qubit_count(gate: &str, qubits: &[QubitId], expected: usize) -> ParseResult<()> {
    if qubits.len() == expected {
        Ok(())
    } else {
        Err(ParseError::WrongQubitCount {
            gate: gate.into(),
            expected,
            got: qubits.len(),
        })
    }
}
