"""Cirq circuit conversion utilities.

This module provides functions to convert between Cirq and Arvak circuit formats
using OpenQASM as an interchange format.

Classically controlled operations (``with_classical_controls`` with
``KeyCondition``, ``SympyCondition`` or ``BitMaskKeyCondition``) convert in
both directions; see :mod:`arvak.integrations.cirq._feedforward`.
"""

from __future__ import annotations

import re
from typing import TYPE_CHECKING, Sequence

# Shared QASM 2.0 ↔ 3.0 helpers now live in integrations/_qasm.py; the
# underscore aliases stay importable from here for existing callers.
from .._qasm import qasm2_to_qasm3 as _qasm2_to_qasm3
from .._qasm import qasm3_to_qasm2 as _qasm3_to_qasm2
from .._qasm import split_global_phase as _split_global_phase

if TYPE_CHECKING:
    import cirq
    import arvak

# Significant digits for angles in the emitted OpenQASM. Cirq's default
# (10) loses ~1e-10 per rotation, which accumulates in deep circuits and
# breaks 1e-12-level unitary round-trips; 15 is the float64 limit.
QASM_PRECISION = 15


_BARRIER_RE = re.compile(r'^\s*(barrier|delay)\b[^;]*;\s*$')


def _strip_barriers(qasm: str) -> str:
    """Drop ``barrier`` and ``delay`` statements: Cirq's QASM 2.0
    importer rejects both. They are identities on the ideal circuit, so
    dropping them preserves the unitary and the measurement statistics
    (only scheduling hints are lost)."""
    return '\n'.join(l for l in qasm.splitlines() if not _BARRIER_RE.match(l))


_U2_RE = re.compile(r'^(\s*)u2\(([^;]*?)\)(\s)', re.M)


def _rewrite_legacy_gates(qasm: str) -> str:
    """Rewrite qelib1 gates that ``cirq.qasm`` emits but Arvak's QASM 3
    parser does not know: ``u2(phi, lam) == u3(pi/2, phi, lam)``."""
    return _U2_RE.sub(r'\1u3(pi/2,\2)\3', qasm)


def cirq_to_arvak(circuit: 'cirq.AbstractCircuit',
                  qubits: 'Sequence[cirq.Qid] | None' = None) -> 'arvak.Circuit':
    """Convert a Cirq Circuit to Arvak Circuit.

    This function uses OpenQASM as an interchange format:
    1. Export Cirq circuit to QASM 2.0
    2. Import QASM into Arvak

    Args:
        circuit: Cirq Circuit instance (all parameters resolved).
        qubits: Optional explicit qubit order. Qubit ``qubits[i]`` becomes
            Arvak qubit ``i``; idle qubits listed here are kept, so the
            Arvak circuit has exactly ``len(qubits)`` qubits. Defaults to
            ``sorted(circuit.all_qubits())`` (idle qubits are dropped).

    Returns:
        Arvak Circuit instance. A classically controlled operation becomes
        one or more if blocks on the classical register of each
        measurement key it reads (``m_<key>``).

    Raises:
        ImportError: If cirq is not installed
        ValueError: If circuit cannot be converted (unresolved parameters,
            a condition on a key that is never measured, or on more than
            ``MAX_CONDITION_BITS`` bits)

    Example:
        >>> import cirq
        >>> qubits = cirq.LineQubit.range(2)
        >>> circuit = cirq.Circuit(
        ...     cirq.H(qubits[0]),
        ...     cirq.CNOT(qubits[0], qubits[1])
        ... )
        >>> arvak_circuit = cirq_to_arvak(circuit)
    """
    try:
        import cirq
    except ImportError:
        raise ImportError(
            "Cirq is required for this operation. "
            "Install with: pip install cirq>=1.0.0"
        )

    import arvak

    # Convert Cirq circuit to OpenQASM 2.0, then up-convert to 3.0
    # (Arvak's parser only supports QASM 3.0 declaration syntax)
    if cirq.is_parameterized(circuit):
        missing = sorted(cirq.parameter_names(circuit))
        raise ValueError(
            f"Circuit has unresolved parameters {missing}; resolve them "
            "with cirq.resolve_parameters(circuit, {...}) before converting."
        )
    if not isinstance(circuit, cirq.Circuit):
        circuit = cirq.Circuit(circuit)
    if qubits is None:
        qubit_order = sorted(circuit.all_qubits())
    else:
        qubit_order = list(qubits)
        if len(set(qubit_order)) != len(qubit_order):
            raise ValueError("qubits contains duplicates")
        missing_q = circuit.all_qubits() - set(qubit_order)
        if missing_q:
            raise ValueError(
                f"qubits does not cover circuit qubits {sorted(missing_q)}"
            )
    from ._feedforward import cirq_feedforward_qasm3, has_classical_controls

    if has_classical_controls(circuit):
        qasm3_str, _ = cirq_feedforward_qasm3(
            circuit, qubit_order, QASM_PRECISION,
            lambda q2: _rewrite_legacy_gates(_qasm2_to_qasm3(q2)),
        )
    else:
        qasm2_str = circuit.to_qasm(precision=QASM_PRECISION,
                                    qubit_order=qubit_order)
        qasm3_str = _rewrite_legacy_gates(_qasm2_to_qasm3(qasm2_str))

    # Import into Arvak
    arvak_circuit = arvak.from_qasm(qasm3_str)

    return arvak_circuit


def arvak_to_cirq(circuit: 'arvak.Circuit',
                  qubits: 'Sequence[cirq.Qid] | None' = None) -> 'cirq.Circuit':
    """Convert Arvak Circuit to Cirq Circuit.

    This function uses OpenQASM as an interchange format:
    1. Export Arvak circuit to QASM 3.0
    2. Down-convert to QASM 2.0 (Cirq only supports 2.0)
    3. Import QASM into Cirq

    Args:
        circuit: Arvak Circuit instance
        qubits: Optional target qubits; Arvak qubit ``i`` becomes
            ``qubits[i]``. Defaults to ``cirq.NamedQubit('q_i')``.
            Pass the same list given to :func:`cirq_to_arvak` to get the
            original qubits back after a round trip.

    Returns:
        Cirq Circuit instance. Measurements are keyed per classical bit
        (``'c_0'``, ``'c_1'``, ...). Operations inside if/else blocks carry
        the block's condition on those keys (``with_classical_controls``);
        else bodies carry the negated condition.

    Raises:
        ImportError: If cirq is not installed
        ValueError: If circuit cannot be converted, e.g. an if/else block
            contains a measurement (Cirq cannot classically control a
            measurement)

    Example:
        >>> import arvak
        >>> arvak_circuit = arvak.Circuit.bell()
        >>> cirq_circuit = arvak_to_cirq(arvak_circuit)
    """
    try:
        import cirq
    except ImportError:
        raise ImportError(
            "Cirq is required for this operation. "
            "Install with: pip install cirq>=1.0.0"
        )

    try:
        from cirq.contrib.qasm_import import circuit_from_qasm
    except ImportError as e:
        if "ply" in str(e):
            raise ImportError(
                "Cirq's QASM import requires the 'ply' package. "
                "Install with: pip install arvak[cirq]"
            ) from e
        raise

    import arvak

    if circuit.has_control_flow():
        cirq_circuit, global_phase = _arvak_to_cirq_feedforward(
            circuit, circuit_from_qasm)
    else:
        cirq_circuit, global_phase = _qasm3_to_cirq(
            arvak.to_qasm(circuit), circuit_from_qasm)
    if global_phase:
        # QASM 2.0 cannot carry Arvak's gphase; re-attach it losslessly.
        import numpy as np
        cirq_circuit = cirq_circuit + cirq.Moment(
            cirq.global_phase_operation(np.exp(1j * global_phase)))

    if qubits is not None:
        qubits = list(qubits)
        if len(qubits) < circuit.num_qubits:
            raise ValueError(
                f"qubits has {len(qubits)} entries but the Arvak circuit "
                f"has {circuit.num_qubits} qubits"
            )
        mapping = {cirq.NamedQubit(f'q_{i}'): q for i, q in enumerate(qubits)}
        cirq_circuit = cirq_circuit.transform_qubits(
            lambda q: mapping.get(q, q)
        )

    return cirq_circuit


def _qasm3_to_cirq(qasm3: str, circuit_from_qasm):
    """Straight-line Arvak OpenQASM 3 -> (Cirq circuit, global phase)."""
    import cirq

    qasm3_str, global_phase = _split_global_phase(qasm3)
    qasm2_str = _strip_barriers(_qasm3_to_qasm2(qasm3_str))
    cirq_circuit = circuit_from_qasm(qasm2_str)
    # Custom gate definitions (e.g. Arvak's ``prx``) import as
    # parameterised CircuitOperations, on which cirq.unitary fails to
    # resolve symbolic sub-expressions like ``rz(-p1)``. Inline them.
    cirq_circuit = cirq.unroll_circuit_op(cirq_circuit, deep=True,
                                          tags_to_check=None)
    return cirq_circuit, global_phase


def _arvak_to_cirq_feedforward(circuit, circuit_from_qasm):
    """Arvak circuit with if/else blocks -> (Cirq circuit, global phase)."""
    import cirq

    from ._feedforward import clbit_keys, segments

    header, _ = segments(circuit)
    keys = clbit_keys(header)
    measured: set[str] = set()
    out = cirq.Circuit()
    phase = 0.0
    for op in _feedforward_ops(circuit, keys, measured, circuit_from_qasm,
                               top=True):
        if isinstance(op, float):
            phase += op
        else:
            out.append(op)
    return out, phase


def _feedforward_ops(circuit, keys, measured, circuit_from_qasm, top=False):
    """Yield the Cirq operations (and top-level phases) of ``circuit``."""
    import sympy

    from ._feedforward import condition_expr, cirq_condition, program_text, segments

    header, items = segments(circuit)
    for kind, payload in items:
        if kind == 'ops':
            part, phase = _qasm3_to_cirq(program_text(header, payload),
                                         circuit_from_qasm)
            for op in part.all_operations():
                keys_here = {str(k) for k in cirq_measurement_keys(op)}
                if keys_here and not top:
                    raise ValueError(
                        "Measurement inside an if/else block cannot be "
                        "converted to Cirq: Cirq does not classically "
                        "control measurements."
                    )
                measured |= keys_here
                yield op
            if phase and top:
                yield float(phase)
            continue
        block = payload
        cond = condition_expr(block.condition, keys, measured)
        for body, expr in ((block.true_body, cond),
                           (block.false_body, sympy.Not(cond))):
            expr = sympy.simplify_logic(expr)
            if expr is sympy.false:
                continue
            for op in _feedforward_ops(body, keys, measured, circuit_from_qasm):
                if isinstance(op, float):
                    continue
                if expr is sympy.true:
                    yield op
                else:
                    yield op.with_classical_controls(cirq_condition(expr))


def cirq_measurement_keys(op):
    import cirq

    return cirq.measurement_key_objs(op)
