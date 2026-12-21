"""PennyLane circuit conversion utilities.

This module provides functions to convert between PennyLane and Arvak
circuit formats using OpenQASM as an interchange format. The
PennyLane → Arvak direction uses PennyLane's built-in ``qml.to_openqasm``
serializer (which decomposes composite operations itself); the reverse
direction parses the gate set Arvak's QASM3 emitter produces.
"""

from __future__ import annotations

import math
import re
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    import arvak


def pennylane_to_arvak(qnode_or_tape, *args, wire_labels=None, **kwargs) -> 'arvak.Circuit':
    """Convert a PennyLane QNode or QuantumTape to Arvak Circuit.

    This function uses OpenQASM 3 as an interchange format:
    1. Construct quantum tape from QNode or use provided tape
    2. Decompose to Arvak's native gate set and serialize to QASM 3
    3. Import QASM into Arvak

    Wire ``tape.wires[i]`` (or ``wire_labels[i]``) becomes Arvak qubit
    ``i`` and is measured into clbit ``i``; mid-circuit measurements use
    the clbits after those. ``qml.cond`` becomes Arvak if blocks on those
    clbits.

    Args:
        qnode_or_tape: PennyLane QNode or QuantumTape instance
        *args: Positional arguments to pass to the QNode (for parameterized circuits)
        wire_labels: Optional explicit wire order (e.g. the device wires),
            so idle wires are kept and qubit indices are stable.
        **kwargs: Keyword arguments to pass to the QNode

    Returns:
        Arvak Circuit instance

    Raises:
        ImportError: If pennylane is not installed
        ValueError: If circuit cannot be converted

    Example:
        >>> import pennylane as qml
        >>> dev = qml.device('default.qubit', wires=2)
        >>> @qml.qnode(dev)
        ... def circuit():
        ...     qml.Hadamard(wires=0)
        ...     qml.CNOT(wires=[0, 1])
        ...     return qml.expval(qml.PauliZ(0))
        >>> arvak_circuit = pennylane_to_arvak(circuit)
    """
    try:
        import pennylane as qml
    except ImportError:
        raise ImportError(
            "PennyLane is required for this operation. "
            "Install with: pip install pennylane>=0.32.0"
        )

    import arvak
    from ._qasm3 import decompose_to_native, needs_deferral, tape_to_qasm3

    # Handle QNode - construct the tape with the provided arguments
    if isinstance(qnode_or_tape, qml.QNode):
        from pennylane.workflow import construct_tape
        tape = construct_tape(qnode_or_tape)(*args, **kwargs)
    else:
        tape = qnode_or_tape

    # Mid-circuit measurements, resets and classical feed-forward
    # (qml.cond) are exported natively as measure / reset / if blocks. Only
    # a conditional that reads more than MAX_CONDITION_MEASUREMENTS
    # measurements (or conditions a measurement) is turned into quantum
    # control on extra wires with qml.defer_measurements.
    if needs_deferral(tape):
        (tape,), _ = qml.defer_measurements(tape)

    # Decompose to Arvak's native gate set (state preparation included);
    # observables' diagonalizing gates are an execution concern and are
    # not exported.
    (tape,), _ = decompose_to_native(tape)
    wire_order = tape.wires
    if wire_labels is not None:
        wire_order = qml.wires.Wires(wire_labels)

    return arvak.from_qasm(tape_to_qasm3(tape, wire_order=wire_order, measure_all=True))


def arvak_to_pennylane(circuit: 'arvak.Circuit', device_name: str = 'default.qubit'):
    """Convert Arvak Circuit to PennyLane QNode.

    This function uses OpenQASM as an interchange format:
    1. Export Arvak circuit to QASM
    2. Parse QASM and create PennyLane operations
    3. Return as QNode

    Args:
        circuit: Arvak Circuit instance
        device_name: PennyLane device to use (default: 'default.qubit')

    Returns:
        PennyLane QNode function

    Raises:
        ImportError: If pennylane is not installed
        ValueError: If the QASM contains a gate with no PennyLane mapping

    Example:
        >>> import arvak
        >>> arvak_circuit = arvak.Circuit.bell()
        >>> qnode = arvak_to_pennylane(arvak_circuit)
        >>> result = qnode()
    """
    try:
        import pennylane as qml
    except ImportError:
        raise ImportError(
            "PennyLane is required for this operation. "
            "Install with: pip install pennylane>=0.32.0"
        )

    qfunc = arvak_to_qfunc(circuit)
    num_wires = circuit.num_qubits
    # Mid-circuit measurements are deferred onto extra wires by PennyLane,
    # so the device must not be pinned to num_wires in that case.
    if qfunc.has_mid_circuit_measurements:
        dev = qml.device(device_name)
    else:
        dev = qml.device(device_name, wires=num_wires)

    @qml.qnode(dev)
    def qnode():
        qfunc()
        # PennyLane requires a return; <Z_i> on every wire.
        return [qml.expval(qml.PauliZ(i)) for i in range(num_wires)]

    return qnode


def _make_gate_table():
    """Gate-name → PennyLane-constructor table for the QASM gate set
    Arvak's QASM3 emitter produces. Each entry: (n_params, callable)."""
    import pennylane as qml

    def adj(op_cls):
        return lambda params, wires: qml.adjoint(op_cls(wires=wires))

    table = {
        # single-qubit, no params
        'id':    (0, lambda p, w: qml.Identity(wires=w)),
        'h':     (0, lambda p, w: qml.Hadamard(wires=w)),
        'x':     (0, lambda p, w: qml.PauliX(wires=w)),
        'y':     (0, lambda p, w: qml.PauliY(wires=w)),
        'z':     (0, lambda p, w: qml.PauliZ(wires=w)),
        's':     (0, lambda p, w: qml.S(wires=w)),
        'sdg':   (0, adj(qml.S)),
        't':     (0, lambda p, w: qml.T(wires=w)),
        'tdg':   (0, adj(qml.T)),
        'sx':    (0, lambda p, w: qml.SX(wires=w)),
        'sxdg':  (0, adj(qml.SX)),
        # single-qubit, parameterized
        'rx':    (1, lambda p, w: qml.RX(p[0], wires=w)),
        'ry':    (1, lambda p, w: qml.RY(p[0], wires=w)),
        'rz':    (1, lambda p, w: qml.RZ(p[0], wires=w)),
        'p':     (1, lambda p, w: qml.PhaseShift(p[0], wires=w)),
        'u3':    (3, lambda p, w: qml.U3(p[0], p[1], p[2], wires=w)),
        'u':     (3, lambda p, w: qml.U3(p[0], p[1], p[2], wires=w)),
        'u2':    (2, lambda p, w: qml.U2(p[0], p[1], wires=w)),
        'u1':    (1, lambda p, w: qml.PhaseShift(p[0], wires=w)),
        # prx(theta, phi) == Rz(phi) . Rx(theta) . Rz(-phi)
        'prx':   (2, lambda p, w: [qml.RZ(-p[1], wires=w),
                                   qml.RX(p[0], wires=w),
                                   qml.RZ(p[1], wires=w)]),
        # two-qubit
        'cx':    (0, lambda p, w: qml.CNOT(wires=w)),
        'cy':    (0, lambda p, w: qml.CY(wires=w)),
        'cz':    (0, lambda p, w: qml.CZ(wires=w)),
        'ch':    (0, lambda p, w: qml.CH(wires=w)),
        'swap':  (0, lambda p, w: qml.SWAP(wires=w)),
        'iswap': (0, lambda p, w: qml.ISWAP(wires=w)),
        'ecr':   (0, lambda p, w: qml.ECR(wires=w)),
        'cp':    (1, lambda p, w: qml.ControlledPhaseShift(p[0], wires=w)),
        'crx':   (1, lambda p, w: qml.CRX(p[0], wires=w)),
        'cry':   (1, lambda p, w: qml.CRY(p[0], wires=w)),
        'crz':   (1, lambda p, w: qml.CRZ(p[0], wires=w)),
        'rxx':   (1, lambda p, w: qml.IsingXX(p[0], wires=w)),
        'ryy':   (1, lambda p, w: qml.IsingYY(p[0], wires=w)),
        'rzz':   (1, lambda p, w: qml.IsingZZ(p[0], wires=w)),
        # three-qubit
        'ccx':   (0, lambda p, w: qml.Toffoli(wires=w)),
        'cswap': (0, lambda p, w: qml.CSWAP(wires=w)),
    }
    # Aliases accepted by Arvak's QASM 3 parser.
    for alias, name in (('i', 'id'), ('phase', 'p'), ('r', 'prx'),
                        ('cnot', 'cx'), ('cphase', 'cp'),
                        ('toffoli', 'ccx'), ('fredkin', 'cswap')):
        table[alias] = table[name]
    return table




_FUNCS = {
    'sin': math.sin, 'cos': math.cos, 'tan': math.tan,
    'exp': math.exp, 'ln': math.log, 'sqrt': math.sqrt,
}


def _parse_param(expr: str, parameters: dict | None = None) -> float:
    """Evaluate a QASM angle expression without ``eval``.

    Supports numbers, ``pi``/``π``/``tau``/``euler``, ``+ - * / **``,
    parentheses, the QASM 3 functions sin/cos/tan/exp/ln/sqrt and, via
    ``parameters``, named symbols.
    """
    import ast

    consts = {'pi': math.pi, 'π': math.pi, 'tau': math.tau, 'τ': math.tau,
              'euler': math.e, 'ℇ': math.e}
    bound = dict(parameters or {})

    def ev(node):
        if isinstance(node, ast.Expression):
            return ev(node.body)
        if isinstance(node, ast.Constant) and isinstance(node.value, (int, float)) \
                and not isinstance(node.value, bool):
            return float(node.value)
        if isinstance(node, ast.Name):
            if node.id in bound:
                return float(bound[node.id])
            if node.id in consts:
                return consts[node.id]
            raise ValueError(
                f"Unbound QASM parameter {node.id!r} in {expr!r}; pass "
                f"parameters={{'{node.id}': value}}."
            )
        if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.USub, ast.UAdd)):
            v = ev(node.operand)
            return -v if isinstance(node.op, ast.USub) else v
        if isinstance(node, ast.BinOp):
            a, b = ev(node.left), ev(node.right)
            if isinstance(node.op, ast.Add):
                return a + b
            if isinstance(node.op, ast.Sub):
                return a - b
            if isinstance(node.op, ast.Mult):
                return a * b
            if isinstance(node.op, ast.Div):
                return a / b
            if isinstance(node.op, ast.Pow):
                if abs(b) > 64:
                    raise ValueError(f"Exponent too large in {expr!r}")
                return a ** b
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Name) \
                and node.func.id in _FUNCS and len(node.args) == 1 and not node.keywords:
            return _FUNCS[node.func.id](ev(node.args[0]))
        raise ValueError(f"Unsupported QASM parameter expression: {expr!r}")

    text = expr.strip().replace('π', 'pi').replace('τ', 'tau').replace('ℇ', 'euler')
    if len(text) > 10_000:
        raise ValueError("QASM parameter expression too long")
    try:
        tree = ast.parse(text, mode='eval')
    except SyntaxError as exc:
        raise ValueError(f"Unsupported QASM parameter expression: {expr!r}") from exc
    value = ev(tree)
    if not math.isfinite(value):
        raise ValueError(f"QASM parameter {expr!r} is not finite")
    return value


def _split_statements(qasm_str: str) -> list[str]:
    """Split QASM source into statements.

    Comments are removed; a ``gate ... { ... }`` definition and an
    ``if (...) { ... } else { ... }`` block are one statement each even
    though their bodies contain semicolons. Braces of a set index
    (``c[{0, 2}]``) are not block braces.
    """
    text = re.sub(r'//[^\n]*', '', qasm_str)
    text = re.sub(r'/\*.*?\*/', '', text, flags=re.S)
    stmts, buf, depth, square = [], [], 0, 0
    for i, ch in enumerate(text):
        buf.append(ch)
        if ch == '[':
            square += 1
        elif ch == ']':
            square -= 1
        elif square:
            continue  # ``c[{0, 2}]`` set index: not a block brace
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
    tail = ''.join(buf).strip()
    if tail:
        raise ValueError(f"Unterminated QASM statement: {tail!r}")
    return [' '.join(st.split()) for st in stmts if st]


def _split_call(stmt: str):
    """Split ``name(params) args`` with balanced parentheses."""
    m = re.match(r'([A-Za-z_][A-Za-z0-9_]*)\s*', stmt)
    if not m:
        raise ValueError(f"Cannot parse QASM statement: {stmt!r}")
    name, rest = m.group(1), stmt[m.end():]
    params: list[str] = []
    if rest.startswith('('):
        depth, cur = 0, []
        for i, ch in enumerate(rest):
            if ch == '(':
                depth += 1
                if depth == 1:
                    continue
            elif ch == ')':
                depth -= 1
                if depth == 0:
                    params.append(''.join(cur))
                    rest = rest[i + 1:]
                    break
            if ch == ',' and depth == 1:
                params.append(''.join(cur))
                cur = []
            else:
                cur.append(ch)
        else:
            raise ValueError(f"Unbalanced parentheses in QASM statement: {stmt!r}")
    params = [p.strip() for p in params]
    if params == ['']:
        params = []
    return name, params, rest.strip()


def _parse_qasm(qasm_str: str, parameters: dict | None = None, blocks=None):
    """Parse QASM into (num_wires, [(kind, name, params, wires), ...]).

    ``kind`` is ``'gate'``, ``'barrier'``, ``'measure'``, ``'reset'``,
    ``'gphase'`` or ``'if'``. For ``'measure'`` the params slot holds the
    target clbit index (``[k]``, or ``[]`` without a target). An ``'if'``
    op is ``('if', condition, (true_ops, false_ops), wires)`` where
    ``condition`` is the ``arvak.Condition`` of the matching entry of
    ``blocks`` (the circuit's ``if_else_blocks()``, in program order) and
    the bodies are parsed from that block's body circuits.
    """
    table = _make_gate_table()
    qregs: dict[str, tuple[int, int]] = {}
    cregs: dict[str, tuple[int, int]] = {}
    num_wires = 0
    num_clbits = 0
    ops = []
    block_iter = iter(blocks or ())

    def resolve(arg: str) -> list[int]:
        m = re.fullmatch(r'([A-Za-z_]\w*)\s*(?:\[\s*(\d+)\s*\])?', arg.strip())
        if not m or m.group(1) not in qregs:
            raise ValueError(f"Unknown qubit operand {arg!r}")
        start, size = qregs[m.group(1)]
        if m.group(2) is None:
            return list(range(start, start + size))
        idx = int(m.group(2))
        if idx >= size:
            raise ValueError(f"Qubit index {arg!r} out of range (size {size})")
        return [start + idx]

    def resolve_list(args: str) -> list[int]:
        out: list[int] = []
        for a in args.split(','):
            if a.strip():
                out.extend(resolve(a))
        return out

    def resolve_clbits(arg: str) -> list[int]:
        m = re.fullmatch(r'([A-Za-z_]\w*)\s*(?:\[\s*(\d+)\s*\])?', arg.strip())
        if not m or m.group(1) not in cregs:
            raise ValueError(f"Unknown classical operand {arg!r}")
        start, size = cregs[m.group(1)]
        if m.group(2) is None:
            return list(range(start, start + size))
        return [start + int(m.group(2))]

    for stmt in _split_statements(qasm_str):
        m = re.fullmatch(r'bit\s*\[\s*(\d+)\s*\]\s*(\w+)', stmt) \
            or re.fullmatch(r'creg\s+(?P<n2>\w+)\s*\[\s*(?P<s2>\d+)\s*\]', stmt) \
            or re.fullmatch(r'bit\s+(?P<n3>\w+)', stmt)
        if m:
            groups = m.groupdict()
            if groups.get('n3'):
                name, size = groups['n3'], 1
            elif groups.get('n2'):
                name, size = groups['n2'], int(groups['s2'])
            else:
                size, name = int(m.group(1)), m.group(2)
            cregs[name] = (num_clbits, size)
            num_clbits += size
            continue
        if re.match(r'(OPENQASM|include|opaque\b|delay\b|delay\[|let\b)', stmt):
            continue
        m = re.fullmatch(r'qubit\s*\[\s*(\d+)\s*\]\s*(\w+)', stmt) \
            or re.fullmatch(r'qreg\s+(?P<n2>\w+)\s*\[\s*(?P<s2>\d+)\s*\]', stmt)
        if m:
            if m.re.pattern.startswith('qubit'):
                size, name = int(m.group(1)), m.group(2)
            else:
                size, name = int(m.group('s2')), m.group('n2')
            qregs[name] = (num_wires, size)
            num_wires += size
            continue
        m = re.fullmatch(r'qubit\s+(\w+)', stmt)
        if m:
            qregs[m.group(1)] = (num_wires, 1)
            num_wires += 1
            continue
        if stmt.startswith('gate '):
            # Definitions: Arvak emits bodies for gates PennyLane has natively.
            name = _split_call(stmt[5:])[0]
            if name.lower() not in table:
                raise ValueError(
                    f"QASM gate definition '{name}' has no PennyLane mapping"
                )
            continue
        if re.match(r'if\s*\(', stmt):
            block = next(block_iter, None)
            if block is None:
                raise ValueError(
                    "Classical control flow in raw QASM text is not "
                    "supported; if/else blocks convert from an Arvak "
                    f"circuit via arvak_to_qfunc: {stmt!r}"
                )
            true_ops = _parse_circuit(block.true_body, parameters)
            false_ops = _parse_circuit(block.false_body, parameters)
            wires = sorted({w for body in (true_ops, false_ops)
                            for w in _op_wires(body)})
            ops.append(('if', block.condition, (true_ops, false_ops), wires))
            continue
        m = re.match(r'(for|while|switch)\b', stmt)
        if m:
            raise ValueError(
                f"Classical control flow is not supported ({m.group(1)} "
                f"loops / switch; if/else is): {stmt!r}"
            )
        m = re.fullmatch(r'(.+?)\s*=\s*measure\s+(.+)', stmt) \
            or re.fullmatch(r'measure\s+(?P<q>.+?)\s*->\s*(?P<c>.+)', stmt)
        if m:
            if m.re.pattern.startswith('('):
                qargs, cargs = m.group(2), m.group(1)
            else:
                qargs, cargs = m.group('q'), m.group('c')
            wires = resolve_list(qargs)
            try:
                clbits = resolve_clbits(cargs)
            except ValueError:
                clbits = []
            if len(clbits) != len(wires):
                # Lenient for hand-written QASM 2 (``measure b -> c`` with
                # mismatched widths): the clbits are only needed to wire
                # if conditions, which Arvak's emitter never mismatches.
                clbits = [None] * len(wires)
            for w, k in zip(wires, clbits):
                ops.append(('measure', 'measure', [] if k is None else [k], [w]))
            continue
        if stmt.startswith('measure '):
            for w in resolve_list(stmt[len('measure '):]):
                ops.append(('measure', 'measure', [], [w]))
            continue
        if stmt.startswith('reset '):
            for w in resolve_list(stmt[len('reset '):]):
                ops.append(('reset', 'reset', [], [w]))
            continue
        if stmt == 'barrier' or stmt.startswith('barrier '):
            wires = resolve_list(stmt[len('barrier'):]) or list(range(num_wires))
            ops.append(('barrier', 'barrier', [], wires))
            continue

        name, pstrs, args = _split_call(stmt)
        lname = name.lower()
        params = [_parse_param(p, parameters) for p in pstrs]
        if lname == 'gphase':
            if len(params) != 1:
                raise ValueError(f"gphase expects 1 parameter: {stmt!r}")
            ops.append(('gphase', 'gphase', params, []))
            continue
        if lname not in table:
            raise ValueError(
                f"QASM gate '{name}' has no PennyLane mapping (line: {stmt!r})"
            )
        n_params = table[lname][0]
        if len(params) != n_params:
            raise ValueError(
                f"Gate '{name}' expects {n_params} parameter(s), "
                f"got {len(params)} (line: {stmt!r})"
            )
        ops.append(('gate', lname, params, resolve_list(args)))
    return num_wires, ops


def _parse_circuit(circuit, parameters: dict | None = None):
    """Parse an Arvak circuit (with its if/else blocks) into ops."""
    import arvak

    return _parse_qasm(arvak.to_qasm(circuit), parameters,
                       blocks=list(circuit.if_else_blocks()))[1]


def _op_wires(ops) -> set:
    """Every wire touched by ``ops`` (recursively through if blocks)."""
    wires: set = set()
    for kind, _, _, op_wires in ops:
        if kind != 'barrier':
            wires.update(op_wires)
    return wires


def _condition_clbits(ops) -> set:
    """Every clbit read by an if condition in ``ops`` (recursively)."""
    clbits: set = set()
    for kind, cond, params, _ in ops:
        if kind == 'if':
            clbits.update(cond.clbits)
            for body in params:
                clbits |= _condition_clbits(body)
    return clbits


def _condition_value(condition, latest: dict):
    """PennyLane condition for an Arvak condition.

    Returns ``True`` / ``False`` when it is static (it reads only clbits
    that were never measured, which read 0) or a ``MeasurementValue``.
    """
    if condition.kind == 'bit':
        pairs = [(condition.clbits[0], int(bool(condition.value)))]
    else:
        pairs = [(k, (condition.value >> i) & 1)
                 for i, k in enumerate(condition.clbits)]
    terms = []
    for clbit, bit in pairs:
        mv = latest.get(clbit)
        if mv is None:
            if bit:
                return False
            continue
        terms.append((mv, bit))
    if not terms:
        return True
    if len(terms) == 1:
        mv, bit = terms[0]
        return mv if bit else ~mv
    total = sum(mv * (2 ** i) for i, (mv, _) in enumerate(terms))
    return total == sum(bit << i for i, (_, bit) in enumerate(terms))


def _and(a, b):
    if a is None or a is True:
        return b
    if b is True:
        return a
    if a is False or b is False:
        return False
    return a & b


def _not(a):
    if isinstance(a, bool):
        return not a
    return ~a


def _apply_qasm_to_pennylane(qasm_str: str, num_wires: int | None = None,
                             parameters: dict | None = None, blocks=None):
    """Queue the operations of a QASM program in the active PennyLane context.

    Gates map 1:1 to PennyLane operations. A measurement followed by any
    later operation on the same qubit, or whose clbit a later if block
    reads, is a mid-circuit measurement and becomes ``qml.measure``;
    ``reset`` becomes ``qml.measure(reset=True)``. If blocks (``blocks`` is
    the circuit's ``if_else_blocks()``) become ``qml.cond`` on those
    measurement values; a clbit never measured reads 0. Terminal
    measurements are dropped — the caller chooses the PennyLane
    measurement process. Raises ``ValueError`` for anything that cannot be
    represented (e.g. a measurement or reset inside an if block) instead
    of silently dropping it.
    """
    _, ops = _parse_qasm(qasm_str, parameters, blocks=blocks)
    _apply_ops(ops, _make_gate_table(), latest={}, cond=None)


def _apply_ops(ops, table, latest: dict, cond) -> None:
    import pennylane as qml

    for i, (kind, name, params, wires) in enumerate(ops):
        if cond is False:
            return
        if kind == 'gate':
            def gate(name=name, params=params, wires=wires):
                table[name][1](params, wires if len(wires) > 1 else wires[0])
            if cond is None or cond is True:
                gate()
            else:
                qml.cond(cond, gate)()
        elif kind == 'barrier':
            if cond is None:
                qml.Barrier(wires=wires)
        elif kind == 'gphase':
            if cond is None:
                qml.GlobalPhase(-params[0])
        elif kind in ('reset', 'measure'):
            if cond is not None:
                raise ValueError(
                    f"A {kind} inside an if/else block cannot be converted "
                    "to PennyLane (qml.cond cannot condition measurements)."
                )
            if kind == 'reset':
                qml.measure(wires[0], reset=True)
                continue
            later = ops[i + 1:]
            clbit = params[0] if params else None
            if wires[0] in _op_wires(later) or (
                    clbit is not None and clbit in _condition_clbits(later)):
                mv = qml.measure(wires[0])
                if clbit is not None:
                    latest[clbit] = mv
        elif kind == 'if':
            value = _condition_value(name, latest)
            true_ops, false_ops = params
            _apply_ops(true_ops, table, latest, _and(cond, value))
            _apply_ops(false_ops, table, latest, _and(cond, _not(value)))


def arvak_to_qfunc(circuit: 'arvak.Circuit', parameters: dict | None = None):
    """Convert an Arvak Circuit to a PennyLane quantum function.

    The returned zero-argument callable queues the circuit's operations on
    wires ``0 .. num_qubits-1`` (Arvak qubit ``i`` → wire ``i``) and
    returns nothing, so it composes with ``qml.matrix``, ``qml.qnode`` and
    other quantum functions. Mid-circuit measurements become
    ``qml.measure`` and if/else blocks ``qml.cond`` on them.

    Args:
        circuit: Arvak Circuit instance.
        parameters: Values for symbolic gate parameters, by name.
    """
    import arvak
    import pennylane as qml

    qasm_str = arvak.to_qasm(circuit)
    blocks = list(circuit.if_else_blocks())
    # Build once eagerly so conversion errors surface here, not at execution.
    with qml.queuing.AnnotatedQueue() as q:
        _apply_qasm_to_pennylane(qasm_str, circuit.num_qubits, parameters, blocks)
    has_mcm = any(isinstance(op, (qml.ops.MidMeasure, qml.ops.Conditional))
                  for op in q.queue)

    def qfunc():
        _apply_qasm_to_pennylane(qasm_str, circuit.num_qubits, parameters, blocks)

    qfunc.num_wires = circuit.num_qubits
    qfunc.has_mid_circuit_measurements = has_mcm
    return qfunc
