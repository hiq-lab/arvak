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

    Classical registers are flattened into a single register ``c`` in
    declaration order, so clbit ``i`` of the Qiskit circuit is clbit ``i``
    of the Arvak circuit. Register names are not preserved.

    Args:
        circuit: Qiskit QuantumCircuit instance

    Returns:
        Arvak Circuit instance

    Raises:
        ImportError: If qiskit is not installed
        QiskitConversionError: If the circuit cannot be converted (unbound
            parameters, classical control flow, unsupported delay units...).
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
    """Replace opaque imports of Arvak's gate definitions by Qiskit gates."""
    from qiskit.circuit import library as lib

    for i, inst in enumerate(qc.data):
        op = inst.operation
        spec = _ARVAK_EMITTED_DEFS.get(op.name)
        if spec is None:
            continue
        cls = getattr(lib, spec[0])
        if type(op) is cls or len(op.params) != spec[1]:
            continue
        qc.data[i] = inst.replace(operation=cls(*op.params))
    return qc
