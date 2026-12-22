"""Circuits from QECX codes: the file's own operation circuits and memory experiments."""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass, replace
from typing import Optional

import arvak

from ._code import QecxCode
from ._errors import QecxError, QecxUnsupportedError
from ._qasm import Op, emit_qasm, map_op, parse_qasm, walk_ops

__all__ = [
    "OperationCircuit",
    "MemoryCircuit",
    "operation_circuit",
    "syndrome_circuit",
    "count_ops",
    "LAYOUTS",
]

LAYOUTS = ("dedicated-ancilla", "shared-ancilla")


def count_ops(circuit) -> dict:
    """Count top-level instructions by name (``measure``, ``reset``, ``cx``, ``barrier``, ...).

    A feed-forward block counts once as ``if_else`` (as in Qiskit's
    ``count_ops``); the operations inside its bodies are not counted.

    Accepts an ``arvak.Circuit``, a QASM string, a :class:`MemoryCircuit` or an
    :class:`OperationCircuit`.
    """
    if hasattr(circuit, "ops") and not isinstance(circuit, str):
        ops = circuit.ops
    else:
        text = circuit if isinstance(circuit, str) else arvak.to_qasm(circuit)
        ops = parse_qasm(text).ops
    return dict(sorted(Counter(op.name for op in ops).items()))


@dataclass(frozen=True)
class OperationCircuit:
    """One operation variant of a QECX file as an Arvak circuit.

    Attributes:
        operation, key, variant: Where the circuit comes from in the file.
        qasm: The variant's OpenQASM 3 text, as stored in the file.
        qregs / cregs: ``{name: (offset, size)}`` of the flattened registers
            (declaration order, the convention ``arvak.from_qasm`` uses).
        fault_tolerant, description: Copied from the file.
    """

    operation: str
    key: Optional[str]
    variant: str
    qasm: str
    qregs: dict
    cregs: dict
    num_qubits: int
    num_clbits: int
    ops: tuple
    fault_tolerant: Optional[bool]
    description: str

    @property
    def flat_qasm(self) -> str:
        """The circuit as OpenQASM 3 on one ``q``/``c`` register (broadcasts expanded)."""
        return emit_qasm(self.num_qubits, self.num_clbits, self.ops)

    @property
    def circuit(self) -> "arvak.Circuit":
        """A fresh ``arvak.Circuit`` of the variant.

        Built from :attr:`flat_qasm`: register-wide gate calls such as
        ``cx q_ctrl, q_tgt;`` or ``measure q -> c;`` are expanded first, because
        ``arvak.from_qasm`` does not broadcast over registers. Qubit and clbit
        indices follow the declaration order (see :attr:`qregs`, :attr:`cregs`).
        """
        return arvak.from_qasm(self.flat_qasm)


def operation_circuit(code: QecxCode, operation: str = "syndrome_measurement",
                      key: Optional[str] = None, variant: Optional[str] = None,
                      shape: int = 0) -> OperationCircuit:
    """Return an operation variant of the file as an Arvak circuit.

    Args:
        code: A loaded :class:`QecxCode`.
        operation: Section name, e.g. ``"syndrome_measurement"``,
            ``"state_preparation"``, ``"data_measurement"``, ``"logical_gates"``.
        key: Sub-key for keyed sections (``"0"``/``"+"`` for state preparation,
            ``"Z"`` for data measurement, ``"cx"`` for a logical gate).
        variant: Variant name; the file's default when None.
        shape: Operand-shape index for logical gates/measurements with several shapes.

    Variants with classical feed-forward (``if (c[i]) { ... }``, e.g.
    ``knill_ec`` or ``reset_and_project``) import as circuits with
    ``if_else`` blocks; :attr:`OperationCircuit.ops` holds them as
    ``Op("if_else", ...)`` entries.

    Raises:
        QecxUnsupportedError: The variant has no QASM body, or uses classical
            control flow outside Arvak's subset (``while``, ``for``, ``switch``,
            ``&&``, classical assignment).
    """
    name, var = code.variant(operation, key, variant, shape)
    qasm = var.get("qasm")
    where = f"{operation}{'/' + key if key else ''}/{name}"
    if not isinstance(qasm, str):
        raise QecxUnsupportedError(f"{where}: variant has no QASM body")
    try:
        parsed = parse_qasm(qasm)
    except QecxUnsupportedError as exc:
        raise QecxUnsupportedError(f"{where}: {exc}") from exc
    try:
        arvak.from_qasm(emit_qasm(parsed.num_qubits, parsed.num_clbits, parsed.ops))
    except RuntimeError as exc:
        raise QecxUnsupportedError(f"{where}: arvak.from_qasm rejected the QASM: {exc}") from exc
    return OperationCircuit(
        operation=operation, key=key, variant=name, qasm=qasm,
        qregs={n: (o, s) for n, o, s in parsed.qregs},
        cregs={n: (o, s) for n, o, s in parsed.cregs},
        num_qubits=parsed.num_qubits, num_clbits=parsed.num_clbits, ops=parsed.ops,
        fault_tolerant=var.get("fault_tolerant"), description=str(var.get("description", "")),
    )


@dataclass(frozen=True)
class MemoryCircuit:
    """A QEC memory experiment with the bookkeeping a decoder needs.

    Detectors and observables refer to classical bits, so they stay valid when
    the circuit is placed or routed onto a device (qubits move, clbits do not).

    Attributes:
        code, rounds, basis, layout: How the circuit was built.
        num_qubits, num_clbits, ops: The circuit as a flat op list.
        data_qubits: Qubit holding data qubit ``i`` (None after routing).
        ancilla_qubits: Qubit measuring stabilizer ``s`` (None after routing).
        syndrome_clbits: ``syndrome_clbits[r][s]`` is the clbit of stabilizer
            ``s`` in round ``r``.
        data_clbits: Clbit of the final measurement of data qubit ``i``.
        placement: Logical qubit -> physical qubit, once embedded.
        routed: True when SWAP routing was needed to fit the device.
    """

    code: QecxCode
    rounds: int
    basis: str
    layout: str
    num_qubits: int
    num_clbits: int
    ops: tuple
    data_qubits: Optional[tuple]
    ancilla_qubits: Optional[tuple]
    syndrome_clbits: tuple
    data_clbits: tuple
    placement: Optional[tuple] = None
    routed: bool = False

    @property
    def qasm(self) -> str:
        return emit_qasm(self.num_qubits, self.num_clbits, self.ops)

    @property
    def circuit(self) -> "arvak.Circuit":
        """A fresh ``arvak.Circuit`` for this experiment."""
        return arvak.from_qasm(self.qasm)

    def count_ops(self) -> dict:
        return count_ops(self)

    @property
    def interaction_edges(self) -> tuple:
        """Distinct qubit pairs that share a two-qubit gate."""
        return tuple(sorted({tuple(sorted(op.qubits)) for op in walk_ops(self.ops)
                             if len(op.qubits) == 2 and op.name != "barrier" and not op.is_block}))

    def remap(self, placement, num_qubits: int) -> "MemoryCircuit":
        """Return the same experiment with qubit ``i`` moved to ``placement[i]``."""
        placement = tuple(int(p) for p in placement)
        if len(placement) != self.num_qubits or len(set(placement)) != len(placement):
            raise QecxError("placement must map every qubit to a distinct physical qubit")
        if max(placement, default=-1) >= num_qubits:
            raise QecxError("placement uses a qubit outside the device")
        ops = tuple(map_op(op, placement) for op in self.ops)
        def move(qs):
            return None if qs is None else tuple(placement[q] for q in qs)
        return replace(self, num_qubits=num_qubits, ops=ops, data_qubits=move(self.data_qubits),
                       ancilla_qubits=move(self.ancilla_qubits), placement=placement)


def _check_gates(code: QecxCode, s: int, order: tuple) -> list:
    """CNOT-family ops between ancilla 'A' and data qubits for one stabilizer (symbolic)."""
    stab = code.stabilizers[s]
    if sorted(order) != list(stab.support):
        raise QecxError(f"check_order of stabilizer {s} does not match its support")
    return [(stab.pauli[q], q) for q in order]


def syndrome_circuit(code: QecxCode, rounds: int = 1, layout: str = "dedicated-ancilla",
                     *, basis: str = "Z", num_ancillas: Optional[int] = None) -> MemoryCircuit:
    """Build a memory experiment: prepare, measure all checks ``rounds`` times, read out.

    Data qubits are ``0..n-1``. With ``layout="dedicated-ancilla"`` each check
    gets its own ancilla (qubit ``n + s``), so the circuit only needs the
    Tanner-graph connectivity and often fits a device without SWAPs. With
    ``layout="shared-ancilla"`` checks share ``num_ancillas`` ancillas (default:
    the size of the file's ``syndrome`` register), as in the file's own circuits.

    Checks run sequentially in :attr:`QecxCode.stabilizers` order, with the
    CNOT order of :attr:`QecxCode.check_order` (the file's hook-aware schedule
    when it defines one). Z checks use ``cx data->ancilla``, X checks
    ``h; cx ancilla->data; h``, mixed Pauli checks ``h; c-P ancilla->data; h``.

    Args:
        code: The code.
        rounds: Syndrome-measurement rounds (>= 1).
        layout: ``"dedicated-ancilla"`` or ``"shared-ancilla"``.
        basis: ``"Z"`` (prepare |0..0>, measure Z) or ``"X"`` (|+..+>, measure X).
        num_ancillas: Ancilla count for the shared layout.
    """
    if not isinstance(rounds, int) or isinstance(rounds, bool) or rounds < 1:
        raise QecxError(f"rounds must be a positive integer, got {rounds!r}")
    if layout not in LAYOUTS:
        raise QecxError(f"layout must be one of {LAYOUTS}, got {layout!r}")
    if basis not in ("Z", "X"):
        raise QecxError(f"basis must be 'Z' or 'X', got {basis!r}")
    if not code.stabilizers:
        raise QecxUnsupportedError("the code defines no stabilizer generators")
    n, m = code.n, len(code.stabilizers)
    if layout == "dedicated-ancilla":
        ancillas = tuple(n + s for s in range(m))
        num_anc = m
    else:
        num_anc = num_ancillas or code.syndrome_ancillas or m
        if num_anc < 1:
            raise QecxError("num_ancillas must be positive")
        ancillas = tuple(n + (s % num_anc) for s in range(m))
    gates = [_check_gates(code, s, tuple(code.check_order[s])) for s in range(m)]

    ops: list = [Op("reset", (q,)) for q in range(n)]
    if basis == "X":
        ops += [Op("h", (q,)) for q in range(n)]
    clbit, syndrome = 0, []
    for _ in range(rounds):
        row = []
        for s, stab in enumerate(code.stabilizers):
            a = ancillas[s]
            ops.append(Op("reset", (a,)))
            if stab.kind == "Z":
                ops += [Op("cx", (q, a)) for _, q in gates[s]]
            else:
                ops.append(Op("h", (a,)))
                ops += [Op({"X": "cx", "Y": "cy", "Z": "cz"}[p], (a, q)) for p, q in gates[s]]
                ops.append(Op("h", (a,)))
            ops.append(Op("measure", (a,), (), clbit))
            row.append(clbit)
            clbit += 1
        syndrome.append(tuple(row))
    if basis == "X":
        ops += [Op("h", (q,)) for q in range(n)]
    data_clbits = tuple(range(clbit, clbit + n))
    ops += [Op("measure", (q,), (), clbit + q) for q in range(n)]
    return MemoryCircuit(
        code=code, rounds=rounds, basis=basis, layout=layout,
        num_qubits=n + num_anc, num_clbits=clbit + n, ops=tuple(ops),
        data_qubits=tuple(range(n)), ancilla_qubits=ancillas,
        syndrome_clbits=tuple(syndrome), data_clbits=data_clbits,
    )
