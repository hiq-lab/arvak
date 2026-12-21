"""Qiskit circuit conversion utilities.

This module provides functions to convert between Qiskit and Arvak circuit formats
using OpenQASM 3.0 as an interchange format.

Qiskit -> Arvak
    Qiskit's QASM3 exporter emits user ``gate`` definitions for every
    operation outside ``stdgates.inc`` (``cs``, ``csx``, ``ccz``, ``mcx``,
    ``rzx``, custom gates, ``UnitaryGate`` ...), and it cannot export
    ``initialize``/``StatePreparation`` at all. Arvak's QASM3 importer only
    understands a fixed set of builtin gates, so before exporting we rewrite
    every operation that Arvak does not know natively into that set with
    Qiskit's own basis translator. Circuits that only use native gates are
    exported unchanged. The circuit's global phase is carried over with the
    ``gphase`` builtin, which Qiskit's exporter drops.

Arvak -> Qiskit
    Arvak emits QASM3 with ``gate`` definitions for its non-``stdgates.inc``
    gates and Qiskit's importer reads them back.

Classical feed-forward
    ``if_test`` / ``IfElseOp`` converts in both directions: conditions on a
    clbit, on a register (``(creg, value)`` or ``expr.equal(creg, value)``),
    ``expr.logic_not(bit)``, ``!=``, a register used as a bool
    (``expr.cast(creg, Bool())`` = ``creg != 0``, ``expr.logic_not(creg)`` =
    ``creg == 0``), else branches and nested blocks. Other
    control flow (``while_loop``, ``for_loop``, ``switch_case``, ``box``),
    classical variables / ``store`` and conditions outside that subset
    (``&&``, ``||``, comparisons, bitwise arithmetic) raise
    :class:`QiskitConversionError` naming the construct.
"""

from __future__ import annotations

from typing import TYPE_CHECKING

if TYPE_CHECKING:  # pragma: no cover
    from qiskit import QuantumCircuit

    import arvak


class QiskitConversionError(ValueError, RuntimeError):
    """A circuit could not be converted between Qiskit and Arvak.

    Subclasses both :class:`ValueError` (the documented contract) and
    :class:`RuntimeError` (what the native parser raised before 3.0), so
    existing ``except`` clauses for either keep working.
    """


#: Qiskit instruction names that Arvak's QASM3 importer understands with the
#: same name and the same matrix as Qiskit (verified against
#: ``qiskit.quantum_info.Operator`` in ``tests/integrations``).
ARVAK_NATIVE_GATES: frozenset[str] = frozenset({
    "id", "x", "y", "z", "h", "s", "sdg", "t", "tdg", "sx", "sxdg",
    "rx", "ry", "rz", "p", "u", "u3", "r",
    "cx", "cy", "cz", "ch", "cp", "crx", "cry", "crz",
    "swap", "iswap", "ecr", "rxx", "ryy", "rzz",
    "ccx", "cswap",
})

#: Non-unitary / directive instructions that are passed through untouched.
ARVAK_NATIVE_DIRECTIVES: frozenset[str] = frozenset({
    "measure", "reset", "barrier", "delay",
})

#: Native gates that lowering never *introduces*. Arvak imports them when the
#: user wrote them, but they are kept out of the lowering target so that
#: lowered circuits only use gates every Arvak backend (including the
#: built-in statevector simulator) can execute.
_NOT_LOWERING_TARGETS: frozenset[str] = frozenset({
    "rxx", "ryy", "rzz", "ecr", "crx", "cry", "iswap", "r",
})

#: Arvak emits QASM3 ``gate`` definitions for these non-``stdgates.inc``
#: gates. Qiskit's importer turns them into opaque custom gates named like
#: the standard ones, which breaks ``.control()``/``.inverse()`` precision
#: (the definitions are only exact up to global phase) and makes a second
#: export rename them (``ryy_0``). They are mapped back to Qiskit's
#: standard gate classes after import.
_ARVAK_EMITTED_DEFS = {
    "sxdg": ("SXdgGate", 0),
    "iswap": ("iSwapGate", 0),
    "ecr": ("ECRGate", 0),
    "rxx": ("RXXGate", 1),
    "ryy": ("RYYGate", 1),
    "rzz": ("RZZGate", 1),
    "prx": ("RGate", 2),
}

_CONTROL_FLOW = frozenset({"if_else", "while_loop", "for_loop", "switch_case", "box"})

#: Control flow Arvak's IR cannot express (only ``if_else`` is supported).
_UNSUPPORTED_CONTROL_FLOW = _CONTROL_FLOW - {"if_else"}


def _import_qiskit_qasm3():
    try:
        from qiskit import qasm3
    except ImportError as exc:  # pragma: no cover - guarded by registry
        raise ImportError(
            "Qiskit is required for this operation. "
            "Install with: pip install qiskit>=2.0.0"
        ) from exc
    return qasm3


def _unsupported_ops(circuit) -> set[str]:
    """Names of operations (recursively, through control flow) Arvak lacks."""
    native = ARVAK_NATIVE_GATES | ARVAK_NATIVE_DIRECTIVES
    missing: set[str] = set()
    for inst in circuit.data:
        op = inst.operation
        if op.name in _CONTROL_FLOW:
            for block in op.blocks:
                missing |= _unsupported_ops(block)
        elif op.name not in native:
            missing.add(op.name)
    return missing


def _check_control_flow(circuit) -> None:
    """Reject classical constructs Arvak cannot represent, naming them.

    Runs before lowering and export so the error names the construct
    instead of coming from deep inside Qiskit's exporter or Arvak's parser.
    Conditions of ``if_else`` blocks are validated by Arvak's parser, which
    names the offending expression (e.g. ``c[0] && c[1]``).
    """
    num_vars = getattr(circuit, "num_vars", 0) + getattr(circuit, "num_stretches", 0)
    if num_vars:
        raise QiskitConversionError(
            f"Unsupported classical construct in circuit '{circuit.name}': "
            "classical variables (expr.Var / store) have no Arvak equivalent; "
            "only if/else on clbits and registers is supported."
        )
    for inst in circuit.data:
        op = inst.operation
        if op.name in _UNSUPPORTED_CONTROL_FLOW:
            raise QiskitConversionError(
                f"Unsupported control flow '{op.name}' in circuit "
                f"'{circuit.name}': Arvak supports classical if/else "
                "feed-forward (if_test) only."
            )
        if op.name == "store":
            raise QiskitConversionError(
                f"Unsupported classical construct 'store' in circuit "
                f"'{circuit.name}': Arvak has no classical assignment."
            )
        if op.name == "if_else":
            for block in op.blocks:
                if block is not None:
                    _check_control_flow(block)


def _has_overlapping_cregs(circuit) -> bool:
    seen: set = set()
    for reg in circuit.cregs:
        for bit in reg:
            if bit in seen:
                return True
            seen.add(bit)
    return False


def _register_condition(cond):
    """``(register, value)`` if ``cond`` compares a whole register, else None."""
    from qiskit.circuit import ClassicalRegister
    from qiskit.circuit.classical import expr

    if isinstance(cond, tuple):
        target, value = cond
        if isinstance(target, ClassicalRegister):
            return target, int(value), False
        return None

    def strip(e):
        while isinstance(e, expr.Cast):
            e = e.operand
        return e

    if isinstance(cond, expr.Binary) and cond.op in (expr.Binary.Op.EQUAL,
                                                       expr.Binary.Op.NOT_EQUAL):
        left, right = strip(cond.left), strip(cond.right)
        if isinstance(right, expr.Var) and isinstance(left, expr.Value):
            left, right = right, left
        if (isinstance(left, expr.Var) and isinstance(left.var, ClassicalRegister)
                and isinstance(right, expr.Value)):
            return left.var, int(right.value), cond.op == expr.Binary.Op.NOT_EQUAL
    return None


def _register_truthiness(cond):
    """``(register, negated)`` if ``cond`` tests a whole register as a bool.

    Qiskit writes ``expr.cast(reg, Bool())`` (true when any bit is set) and
    ``expr.logic_not(reg)`` (true when every bit is clear); they are exported
    as ``bool(reg)`` / ``!reg``, which Arvak's parser does not accept.
    """
    from qiskit.circuit import ClassicalRegister
    from qiskit.circuit.classical import expr, types

    if not isinstance(cond, expr.Expr):
        return None
    negated = False
    while isinstance(cond, expr.Unary) and cond.op == expr.Unary.Op.LOGIC_NOT:
        negated = not negated
        cond = cond.operand
    if (isinstance(cond, expr.Cast) and cond.type.kind is types.Bool
            and isinstance(cond.operand, expr.Var)
            and isinstance(cond.operand.var, ClassicalRegister)):
        return cond.operand.var, negated
    return None


def _has_register_truthiness(circuit) -> bool:
    for inst in circuit.data:
        op = inst.operation
        if op.name not in _CONTROL_FLOW:
            continue
        if op.name == "if_else" and _register_truthiness(op.condition) is not None:
            return True
        if any(b is not None and _has_register_truthiness(b) for b in op.blocks):
            return True
    return False


def _rewrite_register_truthiness(circuit):
    """Copy of ``circuit`` with ``bool(reg)`` / ``!reg`` written as comparisons.

    ``bool(reg)`` becomes ``reg != 0`` and ``!reg`` becomes ``reg == 0``;
    both are in Arvak's supported condition subset and mean the same thing.
    """
    from qiskit.circuit import IfElseOp
    from qiskit.circuit.classical import expr

    def rebuild(circ):
        out = circ.copy_empty_like()
        for inst in circ.data:
            op = inst.operation
            if op.name not in _CONTROL_FLOW:
                out.append(op, inst.qubits, inst.clbits, copy=False)
                continue
            blocks = [None if b is None else rebuild(b) for b in op.blocks]
            if op.name == "if_else":
                cond = op.condition
                truth = _register_truthiness(cond)
                if truth is not None:
                    register, negated = truth
                    cond = (expr.equal(register, 0) if negated
                            else expr.not_equal(register, 0))
                op = IfElseOp(cond, blocks[0], blocks[1] if len(blocks) > 1 else None,
                              label=op.label)
            else:
                op = op.replace_blocks(blocks)
            out.append(op, inst.qubits, inst.clbits, copy=False)
        return out

    return rebuild(circuit)


def _without_overlapping_registers(circuit):
    """Copy of ``circuit`` with loose clbits instead of overlapping registers.

    Qiskit's OpenQASM 3 exporter cannot write overlapping classical
    registers (they arise e.g. when ``arvak_to_qiskit`` imports a condition
    on a slice ``c[1:2]``, which Qiskit models as a second register over
    the same bits). The copy keeps qubits and clbits in order but drops
    every classical register; each condition on a whole register becomes a
    chain of nested single-bit conditions, which reads the same bits before
    either body runs and is therefore equivalent (else bodies are repeated
    on every mismatching path).
    """
    from qiskit import QuantumCircuit
    from qiskit.circuit import IfElseOp

    def rebuild(circ, qubits, clbits):
        out = QuantumCircuit(list(qubits), list(clbits))
        out.global_phase = circ.global_phase
        qmap = dict(zip(circ.qubits, qubits))
        cmap = dict(zip(circ.clbits, clbits))
        for inst in circ.data:
            op = inst.operation
            qargs = [qmap[q] for q in inst.qubits]
            cargs = [cmap[c] for c in inst.clbits]
            if op.name != "if_else":
                out.append(op, qargs, cargs, copy=False)
                continue
            bodies = [None if b is None else rebuild(b, qargs, cargs) for b in op.blocks]
            true_body = bodies[0]
            false_body = bodies[1] if len(bodies) > 1 else None
            reg = _register_condition(op.condition)
            if reg is None:
                out.append(IfElseOp(op.condition, true_body, false_body), qargs, cargs)
                continue
            register, value, negated = reg
            if negated:
                true_body, false_body = false_body, true_body
            empty = QuantumCircuit(list(qargs), list(cargs))
            out.append(_bit_chain(register, value, true_body or empty, false_body,
                                  qargs, cargs), qargs, cargs)
        return out

    return rebuild(circuit, circuit.qubits, circuit.clbits)


def _bit_chain(register, value, true_body, false_body, qargs, cargs):
    """Nested ``IfElseOp`` testing every bit of ``register == value``."""
    from qiskit import QuantumCircuit
    from qiskit.circuit import IfElseOp

    op = None
    body = true_body
    for i in reversed(range(len(register))):
        bit = register[i]
        op = IfElseOp((bit, (value >> i) & 1), body,
                      None if false_body is None else false_body.copy())
        if i:
            body = QuantumCircuit(list(qargs), list(cargs))
            body.append(op, list(qargs), list(cargs))
    return op


#: Recursion bound when inlining user gate definitions.
_MAX_INLINE_DEPTH = 32


def _standard_gate_map():
    from qiskit.circuit.library import get_standard_gate_name_mapping

    return get_standard_gate_name_mapping()


def _is_standard(op, standard) -> bool:
    """True if ``op`` is Qiskit's standard gate of that name, not a look-alike."""
    ref = standard.get(op.name)
    return ref is not None and getattr(op, "base_class", type(op)) is ref.base_class


def _is_impostor(op, standard) -> bool:
    """A user gate that shares the name of an Arvak-native gate.

    Arvak's importer resolves gates by name and ignores definitions, so such
    a gate would silently become the standard gate's unitary.
    """
    return op.name in ARVAK_NATIVE_GATES and not _is_standard(op, standard)


def _contains_impostor(circuit, standard, depth: int = 0) -> bool:
    for inst in circuit.data:
        op = inst.operation
        if op.name in _CONTROL_FLOW:
            if any(_contains_impostor(b, standard, depth) for b in op.blocks):
                return True
            continue
        if _is_impostor(op, standard):
            return True
        if (
            depth < _MAX_INLINE_DEPTH
            and not _is_standard(op, standard)
            and getattr(op, "definition", None) is not None
            and _contains_impostor(op.definition, standard, depth + 1)
        ):
            return True
    return False


def _inline_user_gates(circuit, standard):
    """Copy of ``circuit`` with every non-standard gate replaced by its body.

    Only used when a user gate shadows an Arvak-native name: after inlining,
    no operation in the circuit carries a native name it does not deserve,
    and Qiskit's basis translator lowers the rest as usual.
    """
    from qiskit.circuit import Gate

    out = circuit.copy_empty_like()

    def emit(op, qargs, cargs, depth):
        inline = (
            isinstance(op, Gate)
            and op.name not in _CONTROL_FLOW
            and not _is_standard(op, standard)
        )
        if not inline:
            out.append(op, qargs, cargs, copy=False)
            return
        definition = op.definition
        if definition is None or depth >= _MAX_INLINE_DEPTH:
            raise QiskitConversionError(
                f"Gate '{op.name}' is not Qiskit's standard '{op.name}' and "
                "has no definition Arvak could use"
            )
        if definition.global_phase:
            out.global_phase += definition.global_phase
        for inner in definition.data:
            emit(
                inner.operation,
                [qargs[definition.find_bit(q).index] for q in inner.qubits],
                [cargs[definition.find_bit(c).index] for c in inner.clbits],
                depth + 1,
            )

    for inst in circuit.data:
        emit(inst.operation, list(inst.qubits), list(inst.clbits), 0)
    return out


def _lower_to_native(circuit):
    """Rewrite operations Arvak does not know into Arvak's native gate set."""
    from qiskit import transpile
    from qiskit.circuit import CONTROL_FLOW_OP_NAMES

    # ``barrier`` is always kept by the transpiler; Qiskit rejects it as an
    # explicit basis entry.
    basis = sorted(
        (ARVAK_NATIVE_GATES | ARVAK_NATIVE_DIRECTIVES | set(CONTROL_FLOW_OP_NAMES))
        - {"barrier"} - _NOT_LOWERING_TARGETS
    )
    # No coupling map and no backend: transpile applies no layout, so qubit
    # and clbit identities, registers and order are preserved.
    # ``qubits_initially_zero=False``: the conversion must preserve the
    # unitary, not only the action on |0...0>. With the default (True),
    # high-level synthesis borrows idle qubits as *clean* ancillas for
    # ``mcx`` & co., which is wrong as soon as the converted circuit is
    # composed after other gates.
    return transpile(
        circuit,
        basis_gates=basis,
        optimization_level=0,
        qubits_initially_zero=False,
    )


def prepare_for_arvak(circuit: QuantumCircuit) -> QuantumCircuit:
    """Return a circuit that only uses operations Arvak imports natively.

    Raises:
        QiskitConversionError: if the circuit has unbound parameters or
            cannot be lowered to Arvak's gate set.
    """
    if circuit.parameters:
        names = ", ".join(sorted(p.name for p in circuit.parameters))
        raise QiskitConversionError(
            f"Circuit '{circuit.name}' has unbound parameters ({names}). "
            "Arvak circuits are numeric; bind them first with "
            "circuit.assign_parameters({...})."
        )
    _check_control_flow(circuit)
    if _has_register_truthiness(circuit):
        circuit = _rewrite_register_truthiness(circuit)
    if _has_overlapping_cregs(circuit):
        circuit = _without_overlapping_registers(circuit)
    standard = _standard_gate_map()
    if _contains_impostor(circuit, standard):
        circuit = _inline_user_gates(circuit, standard)
    unsupported = _unsupported_ops(circuit)
    if unsupported:
        try:
            circuit = _lower_to_native(circuit)
        except Exception as exc:  # noqa: BLE001 - re-raised with context
            raise QiskitConversionError(
                f"Cannot lower circuit '{circuit.name}' to Arvak's gate set "
                f"(unsupported: {sorted(unsupported)}): {exc}"
            ) from exc
    return circuit


def qiskit_to_qasm3(circuit: QuantumCircuit) -> str:
    """Serialize a Qiskit circuit to OpenQASM 3 that Arvak can import.

    Non-native operations are lowered first (see :func:`prepare_for_arvak`)
    and a non-zero global phase is emitted as ``gphase(θ);``.
    """
    qasm3 = _import_qiskit_qasm3()
    prepared = prepare_for_arvak(circuit)
    try:
        qasm_str = qasm3.dumps(prepared)
    except Exception as exc:  # noqa: BLE001 - QASM3ExporterError and friends
        raise QiskitConversionError(
            f"Qiskit cannot export circuit '{circuit.name}' to OpenQASM 3: {exc}"
        ) from exc

    phase = float(prepared.global_phase)
    if phase and "gphase" not in qasm_str:
        if not qasm_str.endswith("\n"):
            qasm_str += "\n"
        qasm_str += f"gphase({phase!r});\n"
    return qasm_str


def qiskit_to_arvak(circuit: QuantumCircuit) -> arvak.Circuit:
    """Convert a Qiskit QuantumCircuit to Arvak Circuit.

    This function uses OpenQASM 3.0 as an interchange format:
    1. Lower operations Arvak does not know natively (custom gates,
       ``UnitaryGate``, ``mcx``, ``cs``, ``initialize`` ...) with Qiskit's
       basis translator
    2. Export the Qiskit circuit to QASM3
    3. Import QASM3 into Arvak

    Classical registers are flattened into a single register ``c``. Register
    names are not preserved; a condition on a Qiskit register becomes a
    register condition on the same clbits, so feed-forward semantics never
    depend on clbit order.

    Clbit order: when every clbit belongs to exactly one register and the
    registers were added in clbit order (the normal case, including
    ``QuantumCircuit(n, m)``), clbit ``i`` of the Qiskit circuit is clbit
    ``i`` of the Arvak circuit; loose bits keep their order too. Otherwise
    (a register built from existing bits in an order that differs from
    ``circuit.clbits``) Qiskit's OpenQASM 3 exporter declares the bits in
    register order and the Arvak
    clbit indices, and the count keys ``ArvakBackend.run`` returns, follow
    that order instead of ``circuit.clbits``.

    ``if_test`` / ``IfElseOp`` blocks (clbit or register conditions,
    ``logic_not``, ``!=``, else branches, nesting, measurements inside
    bodies) become Arvak if/else blocks.

    Args:
        circuit: Qiskit QuantumCircuit instance

    Returns:
        Arvak Circuit instance

    Raises:
        ImportError: If qiskit is not installed
        QiskitConversionError: If the circuit cannot be converted (unbound
            parameters, loops / switch / box, classical variables,
            conditions outside the supported subset, unsupported delay
            units...).
            Subclass of ``ValueError`` and ``RuntimeError``.

    Example:
        >>> from qiskit import QuantumCircuit
        >>> qc = QuantumCircuit(2)
        >>> qc.h(0)
        >>> qc.cx(0, 1)
        >>> arvak_circuit = qiskit_to_arvak(qc)
    """
    import arvak

    qasm_str = qiskit_to_qasm3(circuit)
    try:
        return arvak.from_qasm(qasm_str)
    except RuntimeError as exc:
        raise QiskitConversionError(
            f"Arvak cannot import circuit '{circuit.name}': {exc}"
        ) from exc


def arvak_to_qiskit(circuit: arvak.Circuit) -> QuantumCircuit:
    """Convert Arvak Circuit to Qiskit QuantumCircuit.

    This function uses OpenQASM 3.0 as an interchange format:
    1. Export Arvak circuit to QASM3
    2. Import QASM3 into Qiskit

    Args:
        circuit: Arvak Circuit instance

    Returns:
        Qiskit QuantumCircuit instance

    Raises:
        ImportError: If qiskit is not installed
        QiskitConversionError: If circuit cannot be converted

    Example:
        >>> import arvak
        >>> arvak_circuit = arvak.Circuit.bell()
        >>> qiskit_circuit = arvak_to_qiskit(arvak_circuit)
    """
    qasm3 = _import_qiskit_qasm3()

    import arvak

    # Export Arvak circuit to OpenQASM 3.0
    qasm_str = arvak.to_qasm(circuit)

    # Inject 'include "stdgates.inc";' if not present (Qiskit requires it)
    if 'stdgates.inc' not in qasm_str:
        qasm_str = qasm_str.replace(
            'OPENQASM 3.0;',
            'OPENQASM 3.0;\ninclude "stdgates.inc";',
            1
        )

    try:
        qiskit_circuit = qasm3.loads(qasm_str)
    except Exception as exc:  # noqa: BLE001 - QASM3ImporterError and friends
        raise QiskitConversionError(
            f"Qiskit cannot import Arvak circuit '{circuit.name}': {exc}"
        ) from exc
    return _restore_standard_gates(qiskit_circuit)


def _restore_standard_gates(qc):
    """Replace opaque imports of Arvak's gate definitions by Qiskit gates.

    Recurses into the blocks of ``if_else`` operations.
    """
    from qiskit.circuit import library as lib

    for i, inst in enumerate(qc.data):
        op = inst.operation
        if op.name in _CONTROL_FLOW:
            blocks = [_restore_standard_gates(b) for b in op.blocks]
            qc.data[i] = inst.replace(operation=op.replace_blocks(blocks))
            continue
        spec = _ARVAK_EMITTED_DEFS.get(op.name)
        if spec is None:
            continue
        cls = getattr(lib, spec[0])
        if type(op) is cls or len(op.params) != spec[1]:
            continue
        qc.data[i] = inst.replace(operation=cls(*op.params))
    return qc
