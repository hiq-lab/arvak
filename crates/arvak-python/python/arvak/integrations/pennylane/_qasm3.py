"""Direct PennyLane tape → OpenQASM 3.0 serializer for Arvak.

``qml.to_openqasm`` targets OpenQASM 2.0 + ``qelib1.inc``. Its output
contains gates Arvak's QASM 3 parser does not accept (``PhaseShift`` is
written as ``u1``, ``U2`` as ``u2``), it truncates nothing but cannot
express mid-circuit ``reset``, and it rejects every operation outside a
small table instead of decomposing to what the target understands.

This module serializes a tape straight to the QASM 3 dialect Arvak parses,
after decomposing it to :data:`NATIVE_OPS` — the PennyLane operations with
an exact Arvak counterpart. Wires are mapped by position in ``wire_order``
(default: ``tape.wires``), so non-integer and non-contiguous wire labels
work. Qubit ``wire_order[i]`` is ``q[i]`` and its terminal measurement goes
to ``c[i]``; mid-circuit measurements use the classical bits after that.

Classically conditioned operations (``qml.cond``) become OpenQASM 3 ``if``
blocks: the condition's ``MeasurementValue`` is tabulated over every
outcome of the (at most :data:`MAX_CONDITION_MEASUREMENTS`) mid-circuit
measurements it reads, and each satisfying outcome becomes a register
condition over their classical bits. The blocks of one ``Conditional`` are
mutually exclusive and contain no measurements, so their sequence is
exactly the conditional operation. Use :func:`conditional_is_native` to
decide whether a tape needs ``qml.defer_measurements`` instead.
"""

from __future__ import annotations

import math
from typing import Callable

import pennylane as qml
from pennylane.devices.preprocess import decompose

# PennyLane operation name → (QASM 3 gate name, number of parameters).
# Every entry is an exact match (no global-phase-only differences that
# could matter under control) of a gate in Arvak's QASM 3 parser.
NATIVE_GATES: dict[str, tuple[str, int]] = {
    "PauliX": ("x", 0),
    "PauliY": ("y", 0),
    "PauliZ": ("z", 0),
    "Hadamard": ("h", 0),
    "S": ("s", 0),
    "Adjoint(S)": ("sdg", 0),
    "T": ("t", 0),
    "Adjoint(T)": ("tdg", 0),
    "SX": ("sx", 0),
    "Adjoint(SX)": ("sxdg", 0),
    "RX": ("rx", 1),
    "RY": ("ry", 1),
    "RZ": ("rz", 1),
    "PhaseShift": ("p", 1),
    "U3": ("U", 3),
    "CNOT": ("cx", 0),
    "CY": ("cy", 0),
    "CZ": ("cz", 0),
    "CH": ("ch", 0),
    "SWAP": ("swap", 0),
    "ISWAP": ("iswap", 0),
    "ECR": ("ecr", 0),
    "ControlledPhaseShift": ("cp", 1),
    "CRX": ("crx", 1),
    "CRY": ("cry", 1),
    "CRZ": ("crz", 1),
    "IsingXX": ("rxx", 1),
    "IsingYY": ("ryy", 1),
    "IsingZZ": ("rzz", 1),
    "Toffoli": ("ccx", 0),
    "CSWAP": ("cswap", 0),
}

# Gates Arvak's parser accepts but its ``sim`` backend cannot execute
# ("Unhandled gate type in simulation"). The device decomposes them so
# circuits run on every backend; the converter keeps them (they are valid
# Arvak IR).
EXECUTION_EXCLUDED = frozenset({"CRX", "CRY", "IsingXX", "IsingYY", "IsingZZ", "ECR"})

#: A ``qml.cond`` reading more mid-circuit measurements than this is not
#: exported as if blocks (the condition is tabulated over all outcomes);
#: callers fall back to ``qml.defer_measurements``.
MAX_CONDITION_MEASUREMENTS = 6

# Operations handled specially by the serializer (no gate line, or a
# non-gate statement).
_SPECIAL_OPS = frozenset({"Identity", "GlobalPhase", "Barrier", "Snapshot",
                          "MidMeasure", "MidMeasureMP"})


def is_native(op: qml.operation.Operator, exclude=frozenset()) -> bool:
    """True if ``op`` serializes directly (no decomposition needed)."""
    if isinstance(op, qml.ops.MidMeasure):
        return True
    if isinstance(op, qml.ops.Conditional):
        return is_native(op.base, exclude)
    if op.name in exclude:
        return False
    return op.name in NATIVE_GATES or op.name in _SPECIAL_OPS


@qml.transform
def decompose_to_native(tape, name: str = "arvak", exclude=frozenset()):
    """Decompose ``tape`` (including state preparation) to native ops.

    Args:
        exclude: Native gate names to decompose anyway (e.g.
            :data:`EXECUTION_EXCLUDED` for execution on the sim backend).

    Returns ``(tapes, postprocessing)`` like any PennyLane transform; the
    batch always holds exactly one tape.
    """
    exclude = frozenset(exclude)
    return decompose(
        tape,
        stopping_condition=lambda op: is_native(op, exclude),
        skip_initial_state_prep=False,
        name=name,
    )


def conditional_is_native(op) -> bool:
    """True if a ``qml.cond`` operation can be exported as if blocks.

    The condition must read at most :data:`MAX_CONDITION_MEASUREMENTS`
    mid-circuit measurements and the conditioned operation must not be a
    measurement.
    """
    base = op.base
    while isinstance(base, qml.ops.Conditional):
        if len(base.meas_val.measurements) > MAX_CONDITION_MEASUREMENTS:
            return False
        base = base.base
    return (len(op.meas_val.measurements) <= MAX_CONDITION_MEASUREMENTS
            and not isinstance(base, qml.ops.MidMeasure))


def needs_deferral(tape) -> bool:
    """True if ``tape`` has a conditional that cannot be exported natively."""
    return any(isinstance(op, qml.ops.Conditional) and not conditional_is_native(op)
               for op in tape.operations)


def format_param(value) -> str:
    """Render a concrete gate parameter with full float precision."""
    try:
        x = float(qml.math.unwrap(value))
    except (TypeError, ValueError) as exc:
        raise ValueError(
            f"Gate parameter {value!r} is not a concrete real number; "
            f"bind all parameters before converting to Arvak."
        ) from exc
    if not math.isfinite(x):
        raise ValueError(f"Gate parameter {x!r} is not finite.")
    return repr(x)


def tape_to_qasm3(tape, wire_order=None, measure_all: bool = True) -> str:
    """Serialize a tape of native operations to Arvak-parsable OpenQASM 3.

    Args:
        tape: A ``QuantumScript`` whose operations satisfy :func:`is_native`
            (run :func:`decompose_to_native` first).
        wire_order: Wire labels in register order; defaults to
            ``tape.wires``. Wire ``wire_order[i]`` becomes ``q[i]``.
        measure_all: Append ``c[i] = measure q[i]`` for every qubit.

    Raises:
        ValueError: For non-native operations, post-selected mid-circuit
            measurements, conditionals on measurements outside the tape or
            beyond :data:`MAX_CONDITION_MEASUREMENTS`, or non-concrete
            parameters.
    """
    wires = qml.wires.Wires(wire_order if wire_order is not None else tape.wires)
    missing = [w for w in tape.wires if w not in wires]
    if missing:
        raise ValueError(f"Tape wires {missing} are not in wire_order {list(wires)}.")
    n = len(wires)

    def q(w) -> str:
        return f"q[{wires.index(w)}]"

    body: list[str] = []
    mcm_clbit: dict = {}
    for op in tape.operations:
        if isinstance(op, qml.ops.Conditional):
            body.extend(_conditional_lines(op, q, wires, mcm_clbit))
            continue
        body.extend(_op_lines(op, q, wires, n + len(mcm_clbit)))
        if isinstance(op, qml.ops.MidMeasure):
            mcm_clbit[op] = n + len(mcm_clbit)
    num_mcms = len(mcm_clbit)

    # Mid-circuit bits are numbered after the n terminal-measurement bits.
    num_clbits = n + num_mcms if (measure_all or num_mcms) else 0

    lines = ["OPENQASM 3.0;", 'include "stdgates.inc";']
    if n:
        lines.append(f"qubit[{n}] q;")
    if num_clbits:
        lines.append(f"bit[{num_clbits}] c;")
    lines.extend(body)
    if measure_all:
        lines.extend(f"c[{i}] = measure q[{i}];" for i in range(n))
    return "\n".join(lines) + "\n"


def _op_lines(op, q: Callable, wires, next_clbit: int) -> list[str]:
    """QASM statements for one native operation."""
    if isinstance(op, qml.ops.MidMeasure):
        if op.postselect is not None:
            raise ValueError(
                f"Post-selected mid-circuit measurement {op} cannot be "
                f"expressed in Arvak's IR."
            )
        out = [f"c[{next_clbit}] = measure {q(op.wires[0])};"]
        if op.reset:
            out.append(f"reset {q(op.wires[0])};")
        return out

    name = op.name
    if name in ("Identity", "Snapshot"):
        return []
    if name == "GlobalPhase":
        # PennyLane: GlobalPhase(phi) = exp(-i phi) I; QASM: gphase(g) = exp(i g).
        return [f"gphase({format_param(-qml.math.unwrap(op.data[0]))});"]
    if name == "Barrier":
        targets = op.wires if len(op.wires) else wires
        if not len(targets):
            return []
        return ["barrier " + ", ".join(q(w) for w in targets) + ";"]
    if name not in NATIVE_GATES:
        raise ValueError(
            f"Operation {name} is not native to Arvak; run "
            f"decompose_to_native() on the tape first."
        )

    gate, n_params = NATIVE_GATES[name]
    if len(op.data) != n_params:
        raise ValueError(f"{name} expected {n_params} parameter(s), got {len(op.data)}.")
    args = ", ".join(q(w) for w in op.wires)
    if n_params:
        params = ", ".join(format_param(p) for p in op.data)
        return [f"{gate}({params}) {args};"]
    return [f"{gate} {args};"]


def _conditional_lines(op, q: Callable, wires, mcm_clbit: dict) -> list[str]:
    """If blocks for a ``qml.cond`` operation (see module docstring)."""
    if not conditional_is_native(op):
        raise ValueError(
            f"Conditional {op} reads more than {MAX_CONDITION_MEASUREMENTS} "
            "mid-circuit measurements or conditions a measurement; apply "
            "qml.defer_measurements first."
        )
    mv = op.meas_val
    try:
        clbits = [mcm_clbit[m] for m in mv.measurements]
    except KeyError as exc:
        raise ValueError(
            f"Conditional {op} reads a mid-circuit measurement that does not "
            "precede it in the tape."
        ) from exc
    base = op.base
    if isinstance(base, qml.ops.Conditional):
        body = _conditional_lines(base, q, wires, mcm_clbit)
    else:
        body = _op_lines(base, q, wires, -1)
    if not body:
        return []
    outcomes = [(tuple(int(b) for b in branch), bool(value))
                for branch, value in mv.items()]
    hits = [branch for branch, value in outcomes if value]
    misses = [branch for branch, value in outcomes if not value]
    if not hits:
        return []
    if not misses:
        return list(body)
    if len(clbits) == 1:
        conds = [f"c[{clbits[0]}]" if hits[0][0] else f"!c[{clbits[0]}]"]
    else:
        reg = "c[{" + ", ".join(str(c) for c in clbits) + "}]"

        def value(branch):
            return sum(b << i for i, b in enumerate(branch))

        if len(misses) == 1:
            conds = [f"{reg} != {value(misses[0])}"]
        else:
            conds = [f"{reg} == {value(branch)}" for branch in hits]
    out: list[str] = []
    for cond in conds:
        out.append(f"if ({cond}) {{")
        out.extend("    " + line for line in body)
        out.append("}")
    return out
