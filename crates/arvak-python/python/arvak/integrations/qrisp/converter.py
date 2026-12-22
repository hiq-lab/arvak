"""Qrisp circuit conversion utilities.

Qrisp -> Arvak
    The Qrisp circuit is flattened with ``qrisp.transpile`` (composite gates
    such as QFT blocks, ``mcx`` or arithmetic become elementary gates) and
    then emitted *directly* as OpenQASM 3.0 from Qrisp's instruction list.

    Earlier versions went through ``QuantumCircuit.qasm()`` (QASM 2.0, built
    by Qrisp's Qiskit converter) and a regex up-conversion. That path had
    three defects which the direct emitter fixes:

    * Qrisp's ``r(theta, phi)`` gate is simulated by Qrisp as
      ``U3(-theta, phi, -phi)`` but exported to Qiskit/QASM as Qiskit's
      ``RGate(theta, phi)``, a *different* unitary. Non-standard single-qubit
      gates are now emitted from the operation's own ``U3`` parameters, so
      Arvak runs exactly what Qrisp's simulator runs.
    * Circuits with several distinct global phases were exported with gate
      definitions named ``gphase_<id>`` that Arvak's parser rejects.
    * Every qubit/clbit became its own one-element register; the emitter
      now declares a single ``qubit[n] q`` and ``bit[m] c`` whose indices
      equal the positions in ``qc.qubits`` / ``qc.clbits``.

Arvak -> Qrisp
    Arvak's QASM 3.0 output is down-converted to QASM 2.0 and loaded with
    ``QuantumCircuit.from_qasm_str``. Qubit ``q[i]`` becomes ``qc.qubits[i]``
    and clbit ``c[j]`` becomes ``qc.clbits[j]``.

Classical feed-forward
    Qrisp's classical control is ``op.c_if(num_control, ctrl_state)``
    (``ClControlledOperation``): the operation runs iff its first
    ``num_control`` clbits equal ``ctrl_state`` (character ``j`` of the
    string is clbit ``j``). Qrisp -> Arvak emits it as an OpenQASM 3 ``if``
    block on those clbits. Arvak -> Qrisp turns every operation of an if
    block into ``c_if`` on the condition's clbits; nested blocks combine
    their conditions, and an else body becomes ``c_if`` on every other
    value of the condition clbits (at most :data:`MAX_ELSE_CONDITION_BITS`
    of them). Measurements and resets inside blocks have no Qrisp
    equivalent and raise ``NotImplementedError``.
"""

from __future__ import annotations

import math
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from qrisp import QuantumCircuit

    import arvak

_INSTALL_HINT = (
    "Qrisp is required for this operation. "
    "Install with: pip install 'arvak[qrisp]'"
)

# Qrisp single-qubit gate names whose Qrisp unitary equals the OpenQASM 3
# ``stdgates.inc`` gate of the mapped name (up to global phase).
_NAMED_1Q = {
    'h': 'h', 'x': 'x', 'y': 'y', 'z': 'z',
    's': 's', 's_dg': 'sdg', 't': 't', 't_dg': 'tdg',
    'sx': 'sx', 'sx_dg': 'sxdg',
}
_PARAM_1Q = {'rx': 'rx', 'ry': 'ry', 'rz': 'rz', 'p': 'p'}

# Controlled Paulis that Qrisp keeps as ``ControlledOperation`` after
# transpilation (single control).
_CONTROLLED_PAULI = {'x': 'cx', 'y': 'cy', 'z': 'cz'}

#: Largest condition width whose else body is expanded into one ``c_if``
#: per non-matching value.
MAX_ELSE_CONDITION_BITS = 4

# Bookkeeping operations without physical effect.
_SKIP = frozenset({'id', 'qb_alloc', 'qb_dealloc'})


def _require_qrisp() -> None:
    try:
        import qrisp  # noqa: F401
    except ImportError as exc:  # pragma: no cover - exercised without qrisp
        raise ImportError(_INSTALL_HINT) from exc


def _fmt(value: Any) -> str:
    """Format a gate parameter as an OpenQASM 3 expression."""
    try:
        number = float(value)
    except TypeError:
        # Symbolic (sympy) parameter: Arvak accepts free identifiers.
        return f'({value})'
    if not math.isfinite(number):
        raise ValueError(f'Non-finite gate parameter: {value!r}')
    return repr(number)


def _normalize_input(circuit) -> QuantumCircuit:
    """Accept a QuantumCircuit, QuantumSession or QuantumVariable."""
    from qrisp import QuantumCircuit, QuantumSession, QuantumVariable

    if isinstance(circuit, QuantumVariable):
        circuit = circuit.qs
    if isinstance(circuit, QuantumSession):
        circuit = circuit.compile()
    if not isinstance(circuit, QuantumCircuit):
        raise TypeError(
            'Expected a qrisp QuantumCircuit, QuantumSession or '
            f'QuantumVariable, got {type(circuit).__name__}'
        )
    return circuit


class _Emitter:
    """Emit a transpiled Qrisp circuit as OpenQASM 3.0 for Arvak."""

    def __init__(self, qc: QuantumCircuit):
        self.qc = qc
        self.qindex = {qb: i for i, qb in enumerate(qc.qubits)}
        self.cindex = {cb: i for i, cb in enumerate(qc.clbits)}
        self.lines: list[str] = []
        self.num_clbits = len(qc.clbits)
        self.has_measure = False

    def q(self, qubit) -> str:
        return f'q[{self.qindex[qubit]}]'

    def c(self, clbit) -> str:
        return f'c[{self.cindex[clbit]}]'

    def emit(self) -> str:
        for instr in self.qc.data:
            self._instruction(instr.op, list(instr.qubits), list(instr.clbits))
        header = ['OPENQASM 3.0;', 'include "stdgates.inc";']
        if self.qc.qubits:
            header.append(f'qubit[{len(self.qc.qubits)}] q;')
        if self.qc.clbits:
            header.append(f'bit[{len(self.qc.clbits)}] c;')
        return '\n'.join(header + self.lines) + '\n'

    # -- dispatch ---------------------------------------------------------

    def _instruction(self, op, qubits, clbits) -> None:
        from qrisp.circuit import ControlledOperation, U3Gate

        name = op.name
        if name in _SKIP:
            return
        if name == 'measure':
            self.has_measure = True
            self.lines.append(f'{self.c(clbits[0])} = measure {self.q(qubits[0])};')
        elif name == 'reset':
            self.lines.append(f'reset {self.q(qubits[0])};')
        elif name == 'barrier':
            if qubits:
                self.lines.append('barrier ' + ', '.join(self.q(x) for x in qubits) + ';')
        elif isinstance(op, U3Gate):
            self._u3(op, qubits[0])
        elif isinstance(op, ControlledOperation):
            self._controlled(op, qubits)
        elif type(op).__name__ == 'ClControlledOperation':
            self._cl_controlled(op, qubits, clbits)
        elif getattr(op, 'definition', None) is not None:
            self._definition(op, qubits, clbits)
        else:
            raise NotImplementedError(
                f'Cannot convert Qrisp operation {name!r} '
                f'({type(op).__name__}) on {op.num_qubits} qubit(s) to Arvak.'
            )

    def _u3(self, op, qubit) -> None:
        name = op.name
        target = self.q(qubit)
        if name == 'gphase':
            if op.global_phase != 0:
                self.lines.append(f'gphase({_fmt(op.global_phase)});')
            return
        if name in _NAMED_1Q:
            self.lines.append(f'{_NAMED_1Q[name]} {target};')
            return
        if name in _PARAM_1Q:
            self.lines.append(f'{_PARAM_1Q[name]}({_fmt(op.params[0])}) {target};')
            return
        # Any other single-qubit gate (u3, r, prx, *_dg variants, gates built
        # from unitaries, ...): emit Qrisp's own U3 parameters. Qrisp's U3
        # matrix convention equals OpenQASM's U(theta, phi, lambda).
        self.lines.append(
            f'U({_fmt(op.theta)}, {_fmt(op.phi)}, {_fmt(op.lam)}) {target};'
        )

    def _controlled(self, op, qubits) -> None:
        base = op.base_operation
        num_ctrl = len(qubits) - base.num_qubits
        ctrl_state = getattr(op, 'ctrl_state', '1' * num_ctrl)
        if num_ctrl == 1 and base.name in _CONTROLLED_PAULI:
            ctrl, target = qubits
            flip = ctrl_state[0] == '0'
            if flip:
                self.lines.append(f'x {self.q(ctrl)};')
            self.lines.append(
                f'{_CONTROLLED_PAULI[base.name]} {self.q(ctrl)}, {self.q(target)};'
            )
            if flip:
                self.lines.append(f'x {self.q(ctrl)};')
            return
        if getattr(op, 'definition', None) is not None:
            self._definition(op, qubits, [])
            return
        raise NotImplementedError(
            f'Cannot convert controlled Qrisp operation {op.name!r} '
            f'({num_ctrl} control(s), base {base.name!r}) to Arvak.'
        )

    def _cl_controlled(self, op, qubits, clbits) -> None:
        """``op.c_if(n, state)`` -> ``if (<first n clbits> == state) { op }``."""
        n = op.num_control
        state = op.ctrl_state
        controls = clbits[:n]
        outer, self.lines = self.lines, []
        try:
            self._instruction(op.base_op, qubits, clbits[n:])
            body = self.lines
        finally:
            self.lines = outer
        if not body:
            return
        if n == 1:
            cond = self.c(controls[0]) if state[0] == '1' else '!' + self.c(controls[0])
        else:
            value = sum(int(bit) << j for j, bit in enumerate(state))
            index = ', '.join(str(self.cindex[cb]) for cb in controls)
            cond = f'c[{{{index}}}] == {value}'
        self.lines.append(f'if ({cond}) {{')
        self.lines.extend('    ' + line for line in body)
        self.lines.append('}')

    def _definition(self, op, qubits, clbits) -> None:
        """Inline an operation's definition circuit (recursively)."""
        definition = op.definition
        qmap = dict(zip(definition.qubits, qubits))
        cmap = dict(zip(definition.clbits, clbits))
        for instr in definition.data:
            self._instruction(
                instr.op,
                [qmap[x] for x in instr.qubits],
                [cmap[x] for x in instr.clbits],
            )


def qrisp_to_qasm3(circuit) -> str:
    """Emit a Qrisp circuit as OpenQASM 3.0 understood by Arvak's parser.

    Args:
        circuit: Qrisp ``QuantumCircuit``, ``QuantumSession`` or
            ``QuantumVariable`` (whose session is compiled).

    Returns:
        OpenQASM 3.0 source with one ``qubit[n] q`` register (``q[i]`` is
        ``qc.qubits[i]``) and one ``bit[m] c`` register (``c[j]`` is
        ``qc.clbits[j]``).
    """
    return _emit(circuit)[0]


def _emit(circuit) -> tuple[str, _Emitter]:
    """Transpile and emit; also return the emitter (clbit/measure info)."""
    _require_qrisp()
    from qrisp import transpile

    qc = _normalize_input(circuit)
    # Flatten composite gates (QFT blocks, mcx, arithmetic) into elementary
    # gates; Arvak's QASM parser does not expand user-defined gate bodies.
    flat = transpile(qc)
    emitter = _Emitter(flat)
    return emitter.emit(), emitter


def qrisp_to_arvak(circuit) -> arvak.Circuit:
    """Convert a Qrisp QuantumCircuit or QuantumSession to an Arvak Circuit.

    Args:
        circuit: Qrisp ``QuantumCircuit``, ``QuantumSession`` or
            ``QuantumVariable``.

    Returns:
        Arvak Circuit. Qubit ``i`` is ``qc.qubits[i]``, clbit ``j`` is
        ``qc.clbits[j]``.

    Raises:
        ImportError: If qrisp is not installed.
        NotImplementedError: For operations Arvak cannot represent.

    Classically controlled operations (``op.c_if(...)``) become Arvak if
    blocks on their control clbits.

    Example:
        >>> from qrisp import QuantumCircuit
        >>> qc = QuantumCircuit(2)
        >>> qc.h(0)
        >>> qc.cx(0, 1)
        >>> arvak_circuit = qrisp_to_arvak(qc)
    """
    import arvak

    return arvak.from_qasm(qrisp_to_qasm3(circuit))


def arvak_to_qrisp(circuit: arvak.Circuit) -> QuantumCircuit:
    """Convert an Arvak Circuit to a Qrisp QuantumCircuit.

    Uses OpenQASM as interchange: Arvak emits QASM 3.0, which is
    down-converted to QASM 2.0 for Qrisp's importer.

    Args:
        circuit: Arvak Circuit instance.

    Returns:
        Qrisp QuantumCircuit.

    Raises:
        ImportError: If qrisp is not installed.
        NotImplementedError: For a measurement or reset inside an if/else
            block, or an else body on a condition wider than
            ``MAX_ELSE_CONDITION_BITS`` bits.

    If/else blocks become ``c_if`` operations on the condition's clbits.

    Example:
        >>> import arvak
        >>> qrisp_circuit = arvak_to_qrisp(arvak.Circuit.bell())
    """
    _require_qrisp()
    from qrisp import QuantumCircuit

    import arvak

    if circuit.has_control_flow():
        return _arvak_to_qrisp_feedforward(circuit)

    from .._qasm import qasm3_to_qasm2, split_global_phase

    qasm3_str, phase = split_global_phase(arvak.to_qasm(circuit))
    qc = QuantumCircuit.from_qasm_str(qasm3_to_qasm2(qasm3_str))
    if phase and qc.qubits:
        # QASM 2.0 has no global phase; re-apply it as Qrisp's gphase gate.
        qc.gphase(phase, qc.qubits[0])
    return qc


# ---------------------------------------------------------------------------
# Arvak -> Qrisp with if/else blocks
# ---------------------------------------------------------------------------

def _top_level_statements(qasm: str) -> list[str]:
    """Top-level OpenQASM 3 statements; gate definitions and if/else blocks
    are one statement each (set-index braces ``c[{0, 2}]`` are ignored)."""
    import re

    text = re.sub(r'//[^\n]*', '', qasm)
    text = re.sub(r'/\*.*?\*/', '', text, flags=re.S)
    stmts, buf, depth, square = [], [], 0, 0
    for i, ch in enumerate(text):
        buf.append(ch)
        if ch == '[':
            square += 1
        elif ch == ']':
            square -= 1
        elif square:
            continue
        elif ch == '{':
            depth += 1
        elif ch == '}':
            depth -= 1
            if depth == 0 and not re.match(r'\s*else\b', text[i + 1:]):
                stmts.append(''.join(buf).strip())
                buf = []
        elif ch == ';' and depth == 0:
            stmts.append(''.join(buf).strip()[:-1].strip())
            buf = []
    if ''.join(buf).strip():
        raise ValueError(f'Unterminated OpenQASM statement: {"".join(buf)!r}')
    return [st for st in stmts if st]


def _segments(circuit):
    """``(header, items)``: declarations and ``('ops', [stmt])`` /
    ``('if', IfElseOp)`` items in program order."""
    import re

    import arvak

    blocks = list(circuit.if_else_blocks())
    header: list[str] = []
    items: list = []
    k = 0
    for stmt in _top_level_statements(arvak.to_qasm(circuit)):
        if re.match(r'if\s*\(', stmt):
            items.append(('if', blocks[k]))
            k += 1
        elif stmt.startswith('let '):
            continue
        elif re.match(r'(OPENQASM|include|qubit|bit|gate|opaque)\b', stmt):
            header.append(stmt)
        elif items and items[-1][0] == 'ops':
            items[-1][1].append(stmt)
        else:
            items.append(('ops', [stmt]))
    return header, items


def _program(header: list[str], stmts: list[str]) -> str:
    return '\n'.join(s if s.endswith('}') else s + ';'
                     for s in header + stmts) + '\n'


def _condition_bits(condition) -> dict[int, int]:
    """Arvak condition as ``{clbit: required bit}``."""
    if condition.kind == 'bit':
        return {condition.clbits[0]: int(bool(condition.value))}
    return {c: (condition.value >> i) & 1 for i, c in enumerate(condition.clbits)}


def _merge(outer: dict | None, inner: dict) -> dict | None:
    """Conjunction of two clbit assignments; ``None`` if contradictory."""
    if outer is None:
        return None
    merged = dict(outer)
    for clbit, bit in inner.items():
        if merged.setdefault(clbit, bit) != bit:
            return None
    return merged


def _feedforward_instructions(circuit, cond: dict):
    """Yield ``(op, qubit indices, clbit indices)`` of ``circuit`` with every
    operation inside if blocks wrapped in ``c_if`` on ``cond``."""
    from qrisp import QuantumCircuit

    from .._qasm import qasm3_to_qasm2, split_global_phase

    header, items = _segments(circuit)
    for kind, payload in items:
        if kind == 'ops':
            text, phase = split_global_phase(_program(header, payload))
            part = QuantumCircuit.from_qasm_str(qasm3_to_qasm2(text))
            qidx = {qb: i for i, qb in enumerate(part.qubits)}
            cidx = {cb: i for i, cb in enumerate(part.clbits)}
            for instr in part.data:
                yield (instr.op, [qidx[x] for x in instr.qubits],
                       [cidx[x] for x in instr.clbits], cond)
            if phase:
                yield ('gphase', phase, None, cond)
            continue
        block = payload
        bits = _condition_bits(block.condition)
        yield from _feedforward_instructions(block.true_body, _merge(cond, bits))
        else_ops = list(_feedforward_instructions(block.false_body, {}))
        if not else_ops:
            continue
        clbits = list(bits)
        if len(clbits) > MAX_ELSE_CONDITION_BITS:
            raise NotImplementedError(
                f'An else body on a {len(clbits)}-bit condition cannot be '
                f'converted to Qrisp c_if (at most {MAX_ELSE_CONDITION_BITS} '
                'bits).'
            )
        for value in range(2 ** len(clbits)):
            other = {c: (value >> i) & 1 for i, c in enumerate(clbits)}
            if other == bits:
                continue
            for op, qs, cs, inner in _feedforward_instructions(
                    block.false_body, _merge(cond, other)):
                yield op, qs, cs, inner


def _arvak_to_qrisp_feedforward(circuit):
    from qrisp import QuantumCircuit

    qc = QuantumCircuit(circuit.num_qubits, circuit.num_clbits)
    phase = 0.0
    for op, qs, cs, cond in _feedforward_instructions(circuit, {}):
        if cond is None:
            continue  # contradictory nested condition: never runs
        if isinstance(op, str):
            if cond:
                continue  # never emitted inside bodies
            phase += qs
            continue
        if not cond:
            qc.append(op, [qc.qubits[i] for i in qs], [qc.clbits[i] for i in cs])
            continue
        if op.name in ('measure', 'reset') or cs:
            raise NotImplementedError(
                f'{op.name!r} inside an if/else block cannot be converted to '
                'Qrisp: c_if only conditions gates.'
            )
        controls = list(cond)
        state = ''.join(str(cond[c]) for c in controls)
        qc.append(op.c_if(len(controls), state),
                  [qc.qubits[i] for i in qs],
                  [qc.clbits[i] for i in controls])
    if phase and qc.qubits:
        qc.gphase(phase, qc.qubits[0])
    return qc
