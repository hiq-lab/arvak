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
