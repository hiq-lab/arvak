"""Classical feed-forward between Cirq and Arvak.

Cirq -> Arvak
    ``cirq.to_qasm`` (OpenQASM 2.0) can only express one single-bit
    condition per operation, so circuits with classically controlled
    operations are emitted here. Every ``ClassicallyControlledOperation``
    is replaced by a marker gate before Cirq's QASM writer runs; the marker
    line is then replaced by an OpenQASM 3 ``if`` block whose body is the
    QASM Cirq writes for the operation without its controls.

    The condition (a conjunction of ``KeyCondition`` / ``SympyCondition`` /
    ``BitMaskKeyCondition``) is evaluated by Cirq itself on every value of
    the measurement keys it reads, and emitted as a decision tree of
    register-equality blocks over the keys' classical registers. The
    blocks of one operation are mutually exclusive and Cirq forbids
    measurements inside controlled operations, so the sequence of blocks
    is exactly the original operation.

Arvak -> Cirq
    Arvak's OpenQASM 3 is split at its top-level ``if`` blocks. Straight
    line parts go through the regular OpenQASM 2 importer; the bodies of a
    block are converted recursively and every body operation gets the
    block's condition (``cirq.KeyCondition`` / ``cirq.SympyCondition`` on
    the per-clbit keys ``c_i``) via ``with_classical_controls``. Else
    bodies get the negated condition.
"""

from __future__ import annotations

import itertools
import re
from typing import TYPE_CHECKING, Callable, Sequence

if TYPE_CHECKING:  # pragma: no cover
    import cirq

    import arvak

#: Upper bound on the total number of classical bits a single Cirq
#: condition may read (the condition is tabulated over all their values).
MAX_CONDITION_BITS = 12

_MARKER = '__arvak_if_{}__'
_MARKER_RE = re.compile(r'^\s*//\s*__arvak_if_(\d+)__\s*$')
_HEADER_RE = re.compile(r'^(OPENQASM|include|qubit|bit|qreg|creg|gate|opaque)\b')


# ---------------------------------------------------------------------------
# Cirq -> Arvak
# ---------------------------------------------------------------------------


def has_classical_controls(circuit: 'cirq.AbstractCircuit') -> bool:
    import cirq

    return any(cirq.control_keys(op) for op in circuit.all_operations())


def _marker_gate(num_qubits: int, index: int):
    import cirq

    class _IfMarker(cirq.Gate):
        def _num_qubits_(self) -> int:
            return num_qubits

        def _qasm_(self, args, qubits):  # noqa: D401 - Cirq protocol
            return f'// {_MARKER.format(index)}\n'

    return _IfMarker()


class _Emitter:
    """Emit a Cirq circuit with classical controls as Arvak OpenQASM 3."""

    def __init__(self, qubit_order: Sequence['cirq.Qid'], precision: int,
                 to_qasm3: Callable[[str], str]):
        self.qubit_order = tuple(qubit_order)
        self.precision = precision
        self.to_qasm3 = to_qasm3
        self.gate_defs: dict[str, list[str]] = {}
        self.key_reg: dict[str, tuple[str, int]] = {}

    # -- QASM generation ------------------------------------------------

    def program(self, circuit: 'cirq.Circuit') -> str:
        header, body = self._lines(circuit, top=True)
        defs = [line for block in self.gate_defs.values() for line in block]
        return '\n'.join(header + defs + body) + '\n'

    def _lines(self, circuit: 'cirq.Circuit', top: bool = False):
        import cirq

        controlled: list['cirq.ClassicallyControlledOperation'] = []

        def mark(op):
            if isinstance(op, cirq.ClassicallyControlledOperation):
                controlled.append(op)
                return _marker_gate(len(op.qubits), len(controlled) - 1).on(*op.qubits)
            return op

        marked = circuit.map_operations(mark)
        out = cirq.QasmOutput(
            operations=marked.all_operations(), qubits=self.qubit_order,
            header='', precision=self.precision, version='2.0',
        )
        if top:
            bitcount = out.args.meas_key_bitcount
            self.key_reg = {
                key: (reg, bitcount[reg])
                for key, reg in out.args.meas_key_id_map.items()
            }
        qasm3 = self.to_qasm3(str(out))

        header: list[str] = []
        body: list[str] = []
        gate_def: list[str] | None = None
        for line in qasm3.splitlines():
            stripped = line.strip()
            if gate_def is not None:
                gate_def.append(line)
                if stripped.endswith('}'):
                    gate_def = None
                continue
            m = _MARKER_RE.match(line)
            if m:
                body.extend(self._block(controlled[int(m.group(1))]))
                continue
            if stripped.startswith('gate '):
                name = stripped.split()[1].split('(')[0]
                gate_def = [line]
                self.gate_defs.setdefault(name, gate_def)
                if stripped.endswith('}'):
                    gate_def = None
                continue
            if _HEADER_RE.match(stripped):
                header.append(line)
                continue
            if not stripped or stripped.startswith('//'):
                continue
            body.append(line)
        return header, body

    # -- conditions -----------------------------------------------------

    def _block(self, op: 'cirq.ClassicallyControlledOperation') -> list[str]:
        import cirq

        conditions = list(op.classical_controls)
        keys: list[str] = []
        for cond in conditions:
            for key in cond.keys:
                name = str(key)
                if name not in self.key_reg:
                    raise ValueError(
                        f"Classical control of {op!r} reads measurement key "
                        f"{name!r}, which the circuit never measures."
                    )
                if name not in keys:
                    keys.append(name)
        widths = [self.key_reg[k][1] for k in keys]
        if sum(widths) > MAX_CONDITION_BITS:
            raise ValueError(
                f"Classical control of {op!r} reads {sum(widths)} bits; at "
                f"most {MAX_CONDITION_BITS} are supported."
            )
        satisfied = {
            values
            for values in itertools.product(
                *[itertools.product((0, 1), repeat=w) for w in widths])
            if self._holds(conditions, keys, values)
        }
        _, body = self._lines(cirq.Circuit(op.without_classical_controls()))
        return self._tree(keys, (), satisfied, body)

    @staticmethod
    def _holds(conditions, keys, values) -> bool:
        """Evaluate Cirq's own condition objects on one key assignment."""
        import cirq

        records = {cirq.MeasurementKey.parse_serialized(k): [tuple(v)]
                   for k, v in zip(keys, values)}
        measured = {mk: [tuple(cirq.LineQubit.range(len(v[0])))]
                    for mk, v in records.items()}
        store = cirq.ClassicalDataDictionaryStore(
            _records=records, _measured_qubits=measured)
        return all(cond.resolve(store) for cond in conditions)

    def _tree(self, keys, prefix, satisfied, body) -> list[str]:
        """Decision tree over ``keys`` that runs ``body`` on ``satisfied``."""
        consistent = {v for v in satisfied if v[:len(prefix)] == prefix}
        if not consistent:
            return []
        total = 1
        for key in keys[len(prefix):]:
            total *= 2 ** self.key_reg[key][1]
        if len(consistent) == total:
            return list(body)
        key = keys[len(prefix)]
        reg, width = self.key_reg[key]
        children = {}
        for bits in itertools.product((0, 1), repeat=width):
            children[bits] = self._tree(keys, prefix + (bits,), satisfied, body)
        empty = [b for b, lines in children.items() if not lines]
        full = [b for b, lines in children.items() if lines == list(body)]
        out: list[str] = []
        if len(empty) == 1 and len(full) == len(children) - 1 and width > 1:
            # Every value but one runs the body: one ``!=`` block.
            out.append(f'if ({reg} != {_arvak_value(empty[0])}) {{')
            out.extend('    ' + line for line in body)
            out.append('}')
            return out
        for bits, lines in children.items():
            if not lines:
                continue
            out.append(f'if ({_condition_text(reg, width, bits)}) {{')
            out.extend('    ' + line for line in lines)
            out.append('}')
        return out


def _arvak_value(bits: tuple[int, ...]) -> int:
    """Cirq key bits (first measured qubit = register bit 0) as an int."""
    return sum(b << i for i, b in enumerate(bits))


def _condition_text(reg: str, width: int, bits: tuple[int, ...]) -> str:
    if width == 1:
        return f'{reg}[0]' if bits[0] else f'!{reg}[0]'
    return f'{reg} == {_arvak_value(bits)}'


def check_key_widths(circuit: 'cirq.AbstractCircuit') -> None:
    """A key measured several times must always have the same width."""
    import cirq

    widths: dict[str, int] = {}
    for op in circuit.all_operations():
        gate = getattr(op, 'gate', None)
        if isinstance(gate, cirq.MeasurementGate):
            key = str(gate.mkey)
            if widths.setdefault(key, gate.num_qubits()) != gate.num_qubits():
                raise ValueError(
                    f"Measurement key {key!r} is measured with different "
                    "numbers of qubits; this cannot be represented."
                )


def cirq_feedforward_qasm3(circuit: 'cirq.Circuit',
                           qubit_order: Sequence['cirq.Qid'],
                           precision: int,
                           to_qasm3: Callable[[str], str]):
    """OpenQASM 3 for a Cirq circuit with classically controlled ops.

    Returns ``(qasm3, key_reg)`` where ``key_reg`` maps every measurement
    key to its ``(register name, width)`` in the emitted program.
    """
    import cirq

    flat = cirq.unroll_circuit_op(circuit, deep=True, tags_to_check=None)
    check_key_widths(flat)
    emitter = _Emitter(qubit_order, precision, to_qasm3)
    program = emitter.program(flat)
    return program, emitter.key_reg


# ---------------------------------------------------------------------------
# Arvak -> Cirq
# ---------------------------------------------------------------------------


def _strip_comments(text: str) -> str:
    text = re.sub(r'//[^\n]*', '', text)
    return re.sub(r'/\*.*?\*/', '', text, flags=re.S)


def top_level_statements(qasm: str) -> list[str]:
    """Split OpenQASM 3 into top-level statements.

    A ``gate`` definition and an ``if (...) { ... } else { ... }`` block
    are one statement each; braces of a set index (``c[{0, 2}]``) are not
    block braces. Statements keep their text without the trailing ``;``.
    """
    text = _strip_comments(qasm)
    stmts: list[str] = []
    buf: list[str] = []
    depth = 0
    square = 0
    i = 0
    while i < len(text):
        ch = text[i]
        buf.append(ch)
        if ch == '[':
            square += 1
        elif ch == ']':
            square -= 1
        elif square:
            pass  # ``c[{0, 2}]`` set index: not a block brace
        elif ch == '{':
            depth += 1
        elif ch == '}':
            depth -= 1
            if depth == 0:
                m = re.match(r'\s*else\b', text[i + 1:])
                if m is None:
                    stmts.append(''.join(buf).strip())
                    buf = []
        elif ch == ';' and depth == 0:
            stmts.append(''.join(buf).strip()[:-1].strip())
            buf = []
        i += 1
    tail = ''.join(buf).strip()
    if tail:
        raise ValueError(f"Unterminated OpenQASM statement: {tail!r}")
    return [s for s in stmts if s]


def segments(circuit: 'arvak.Circuit'):
    """Split an Arvak circuit at its top-level if/else blocks.

    Returns ``(header, items)``: ``header`` is the list of declaration
    statements (``let`` aliases dropped), ``items`` a list of
    ``('ops', [statement, ...])`` and ``('if', arvak.IfElseOp)`` in program
    order.
    """
    import arvak

    blocks = list(circuit.if_else_blocks())
    header: list[str] = []
    items: list = []
    k = 0
    for stmt in top_level_statements(arvak.to_qasm(circuit)):
        if re.match(r'if\s*\(', stmt):
            items.append(('if', blocks[k]))
            k += 1
        elif stmt.startswith('let '):
            continue
        elif _HEADER_RE.match(stmt):
            header.append(stmt)
        else:
            if items and items[-1][0] == 'ops':
                items[-1][1].append(stmt)
            else:
                items.append(('ops', [stmt]))
    if k != len(blocks):  # pragma: no cover - emitter/IR invariant
        raise ValueError(
            f"Found {k} if blocks in the OpenQASM but the circuit has "
            f"{len(blocks)}."
        )
    return header, items


def program_text(header: list[str], stmts: list[str]) -> str:
    def end(s: str) -> str:
        return s if s.endswith('}') else s + ';'

    return '\n'.join(end(s) for s in header + stmts) + '\n'


def clbit_keys(header: list[str]) -> list[str]:
    """Cirq measurement key of every Arvak clbit (``<creg>_<i>``)."""
    keys: list[str] = []
    for stmt in header:
        m = re.fullmatch(r'bit\s*\[\s*(\d+)\s*\]\s*(\w+)', stmt)
        if m:
            keys.extend(f'{m.group(2)}_{i}' for i in range(int(m.group(1))))
            continue
        m = re.fullmatch(r'bit\s+(\w+)', stmt)
        if m:
            keys.append(f'{m.group(1)}_0')
    return keys


def condition_expr(condition, keys: list[str], measured: set[str]):
    """Sympy expression of an Arvak condition over Cirq keys.

    Clbits that were never measured read 0 and are folded in, so the
    result may be ``sympy.true`` / ``sympy.false``.
    """
    import sympy

    if condition.kind == 'bit':
        clbits, values = condition.clbits, [int(bool(condition.value))]
    else:
        clbits = condition.clbits
        values = [(condition.value >> i) & 1 for i in range(len(clbits))]
    terms = []
    for clbit, value in zip(clbits, values):
        key = keys[clbit]
        if key not in measured:
            if value:
                return sympy.false
            continue
        terms.append(sympy.Eq(sympy.Symbol(key), value))
    return sympy.And(*terms)


def cirq_condition(expr):
    """A Cirq condition for a sympy boolean expression over keys."""
    import cirq
    import sympy

    if isinstance(expr, sympy.Eq) and expr.rhs == 1:
        return cirq.KeyCondition(cirq.MeasurementKey(str(expr.lhs)))
    return cirq.SympyCondition(expr)
