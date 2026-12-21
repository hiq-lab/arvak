"""Stim export and logical-error-rate estimation (optional: stim, pymatching)."""

from __future__ import annotations

import functools
import math
from typing import Optional

import arvak

from ._circuits import MemoryCircuit
from ._errors import QecxError, QecxUnsupportedError, require
from ._noise import NoiseModel
from ._qasm import parse_qasm

__all__ = ["to_stim", "detector_samples", "logical_error_rate"]

_TWO = {"cx": "CX", "cnot": "CX", "cy": "CY", "cz": "CZ", "swap": "SWAP", "iswap": "ISWAP"}
_TOL = 1e-6


def _gate_matrix(name: str, params: tuple):
    """2x2 unitary of a single-qubit gate (OpenQASM 3 conventions)."""
    np = require("numpy")
    c = s = None
    if params:
        c, s = math.cos(params[0] / 2), math.sin(params[0] / 2)
    i = 1j
    fixed = {
        "id": [[1, 0], [0, 1]], "i": [[1, 0], [0, 1]],
        "x": [[0, 1], [1, 0]], "y": [[0, -i], [i, 0]], "z": [[1, 0], [0, -1]],
        "h": [[1 / math.sqrt(2), 1 / math.sqrt(2)], [1 / math.sqrt(2), -1 / math.sqrt(2)]],
        "s": [[1, 0], [0, i]], "sdg": [[1, 0], [0, -i]],
        "t": [[1, 0], [0, np.exp(i * math.pi / 4)]], "tdg": [[1, 0], [0, np.exp(-i * math.pi / 4)]],
        "sx": [[(1 + i) / 2, (1 - i) / 2], [(1 - i) / 2, (1 + i) / 2]],
        "sxdg": [[(1 - i) / 2, (1 + i) / 2], [(1 + i) / 2, (1 - i) / 2]],
    }
    if name in fixed:
        return np.array(fixed[name], dtype=complex)
    if name == "rz":
        return np.array([[np.exp(-i * params[0] / 2), 0], [0, np.exp(i * params[0] / 2)]])
    if name == "p":
        return np.array([[1, 0], [0, np.exp(i * params[0])]])
    if name == "rx":
        return np.array([[c, -i * s], [-i * s, c]])
    if name == "ry":
        return np.array([[c, -s], [s, c]])
    if name == "prx":  # prx(theta, phi) = rz(phi) rx(theta) rz(-phi)
        phi = params[1]
        return np.array([[c, -i * np.exp(-i * phi) * s], [-i * np.exp(i * phi) * s, c]])
    if name in ("u", "u3", "u2"):
        theta, phi, lam = params if name != "u2" else (math.pi / 2,) + tuple(params)
        c, s = math.cos(theta / 2), math.sin(theta / 2)
        return np.array([[c, -np.exp(i * lam) * s], [np.exp(i * phi) * s, np.exp(i * (phi + lam)) * c]])
    raise QecxUnsupportedError(f"gate {name!r} is not supported by the Stim export")


@functools.lru_cache(maxsize=1)
def _cliffords_1q() -> tuple:
    """The 24 single-qubit Cliffords as (unitary, Stim gate names)."""
    stim = require("stim")
    out = []
    for tab in stim.Tableau.iter_all(1):
        names = tuple(inst.name for inst in tab.to_circuit("elimination") for _ in inst.targets_copy())
        out.append((tab.to_unitary_matrix(endian="little"), names))
    return tuple(out)


def _rz(angle: float):
    np = require("numpy")
    return np.array([[np.exp(-0.5j * angle), 0], [0, np.exp(0.5j * angle)]])


def _quarter(angle: float) -> Optional[int]:
    k = angle / (math.pi / 2)
    return int(round(k)) % 4 if abs(k - round(k)) < _TOL else None


_RZ_QUARTERS = ((), ("S",), ("Z",), ("S_DAG",))


def _split_clifford_frame(u) -> tuple:
    """Write ``u = rz(beta) . C`` with C Clifford; return (C's Stim gates, beta)."""
    np = require("numpy")
    for mat, names in _cliffords_1q():
        d = u @ mat.conj().T
        if abs(d[0, 1]) < _TOL and abs(d[1, 0]) < _TOL:
            beta = float(np.angle(d[1, 1] / d[0, 0]))
            return names, beta
    raise QecxUnsupportedError(
        "a single-qubit gate sequence is not Clifford up to a Z rotation; "
        "Stim simulates Clifford circuits only"
    )


class _Frames:
    """Pending Z rotations per qubit (virtual-Z frames of compiled circuits).

    Arvak's IQM-basis output folds Z rotations into the phases of later ``prx``
    gates, so single gates such as ``prx(pi, pi/8)`` are not Clifford while the
    circuit is. A residual ``rz(beta)`` is carried forward until it can be
    resolved: it commutes with ``cz``, with the control of ``cx``/``cy`` and
    with a Z measurement, and is discarded by a reset.
    """

    def __init__(self, lines: list):
        self.lines = lines
        self.angle: dict = {}

    def gate(self, name: str, params: tuple, q: int) -> None:
        u = _gate_matrix(name, params) @ _rz(self.angle.pop(q, 0.0))
        names, beta = _split_clifford_frame(u)
        for g in names:
            self.lines.append(f"{g} {q}")
        self._set(q, beta)

    def _set(self, q: int, beta: float) -> None:
        k = _quarter(beta)
        if k is None:
            self.angle[q] = beta
        else:
            for g in _RZ_QUARTERS[k]:
                self.lines.append(f"{g} {q}")

    def flush(self, q: int) -> None:
        beta = self.angle.pop(q, None)
        if beta is not None:
            raise QecxUnsupportedError(
                f"non-Clifford Z rotation ({beta:.6g} rad) on qubit {q} cannot be moved past this gate"
            )

    def drop(self, q: int) -> None:
        self.angle.pop(q, None)

    def swap(self, a: int, b: int) -> None:
        fa, fb = self.angle.pop(a, None), self.angle.pop(b, None)
        if fa is not None:
            self.angle[b] = fa
        if fb is not None:
            self.angle[a] = fb


_PAULIS = {"I": [[1, 0], [0, 1]], "X": [[0, 1], [1, 0]], "Y": [[0, -1j], [1j, 0]], "Z": [[1, 0], [0, -1]]}


def _as_pauli(u) -> Optional[str]:
    """``"I"``/``"X"``/``"Y"``/``"Z"`` when the 2x2 unitary ``u`` is that Pauli up to phase."""
    np = require("numpy")
    for name, mat in _PAULIS.items():
        if abs(abs(np.trace(np.array(mat, dtype=complex).conj().T @ u)) / 2 - 1) < _TOL:
            return name
    return None


def _feedback_paulis(op) -> dict:
    """Map qubit -> Pauli for a block that Stim can express as measurement feedback.

    Stim's feedback is a Pauli controlled by one measurement record
    (``CX rec[-k] q``), so the block must test one clbit, have no else branch
    and a body of single-qubit gates whose product on every qubit is a Pauli
    up to phase (Arvak's compiled ``prx(pi, 0)`` counts as ``X``).
    """
    np = require("numpy")

    def reject(why: str):
        raise QecxUnsupportedError(f"feed-forward block not expressible in Stim: {why}")

    clbits, _ = op.condition
    if len(clbits) != 1:
        reject(f"condition reads {len(clbits)} clbits; Stim feedback tests one measurement")
    if op.false_ops:
        reject("the block has an else branch")
    unitaries: dict = {}
    for inner in op.true_ops:
        if inner.name == "barrier":
            continue
        if inner.is_block or inner.name in ("measure", "reset") or len(inner.qubits) != 1:
            reject(f"body contains {inner.name!r} on {len(inner.qubits)} qubit(s); only Pauli corrections are supported")
        q = inner.qubits[0]
        unitaries[q] = _gate_matrix(inner.name, inner.params) @ unitaries.get(q, np.eye(2, dtype=complex))
    out = {}
    for q, u in sorted(unitaries.items()):
        pauli = _as_pauli(u)
        if pauli is None:
            reject(f"the body on qubit {q} is not a Pauli")
        if pauli != "I":
            out[q] = pauli
    return out


def _source(circuit):
    """Normalise the input to ``(num_qubits, ops, memory_or_None)``."""
    if isinstance(circuit, MemoryCircuit):
        return circuit.num_qubits, circuit.ops, circuit
    if hasattr(circuit, "memory") and hasattr(circuit, "ops"):  # EmbedResult
        return circuit.num_qubits, circuit.ops, circuit.memory
    if isinstance(circuit, str):
        parsed = parse_qasm(circuit)
        return parsed.num_qubits, parsed.ops, None
    if isinstance(circuit, arvak.Circuit):
        parsed = parse_qasm(arvak.to_qasm(circuit))
        return parsed.num_qubits, parsed.ops, None
    if hasattr(circuit, "ops") and hasattr(circuit, "num_qubits"):  # OperationCircuit
        return circuit.num_qubits, circuit.ops, None
    raise TypeError(f"cannot convert {type(circuit).__name__} to Stim")


def to_stim(circuit, noise: Optional[NoiseModel] = None, *, detectors: bool = True):
    """Convert a Clifford circuit to a ``stim.Circuit`` with optional noise.

    Args:
        circuit: :class:`MemoryCircuit`, :class:`EmbedResult`, ``arvak.Circuit``,
            :class:`OperationCircuit` or OpenQASM 3 text. The circuit must be
            Clifford; single gates need not be (``prx(pi, pi/8)`` from Arvak's
            IQM basis is fine), as long as the leftover Z rotations cancel
            before a gate they do not commute with.
        noise: :class:`NoiseModel`, or None for a noiseless circuit.
        detectors: For memory experiments, add ``DETECTOR`` and
            ``OBSERVABLE_INCLUDE`` annotations (ignored for plain circuits).

    Feed-forward blocks become Stim measurement feedback (``CX rec[-k] q``,
    ``CY ...``, ``CZ ...``) when the block tests one clbit, has no else branch
    and its body is a Pauli on every qubit (up to phase); ``if (!b) P`` is
    written as ``P`` followed by the feedback. With ``noise``, each corrected
    qubit gets the single-qubit depolarizing error of a gate whether or not the
    branch runs (Stim cannot condition noise). Other blocks raise
    :class:`QecxUnsupportedError`.

    Measurement ``i`` of the Stim circuit is the ``i``-th measurement in program
    order; for memory experiments the detectors refer to classical bits, so they
    are correct after placement and after routing.
    """
    stim = require("stim")
    _, ops, memory = _source(circuit)
    # Built as Stim program text: one stim.Circuit(text) call is orders of
    # magnitude faster than Circuit.append per instruction.
    lines: list = []
    record: dict = {}
    count = 0
    frames = _Frames(lines)

    def dep1(q):
        if noise is not None:
            p = noise.p_1q(q)
            if p:
                lines.append(f"DEPOLARIZE1({p!r}) {q}")

    def two(gate, a, b):
        lines.append(f"{gate} {a} {b}")
        if noise is None:
            return
        p = noise.p_2q(a, b)
        if p:
            lines.append(f"DEPOLARIZE2({p!r}) {a} {b}")
        if noise.cx_as_cz and gate in ("CX", "CY"):
            dep1(b)
            dep1(b)

    for op in ops:
        name = op.name
        if name == "barrier":
            continue
        if name == "reset":
            q = op.qubits[0]
            frames.drop(q)
            lines.append(f"R {q}")
            if noise is not None and noise.p_init(q):
                lines.append(f"X_ERROR({noise.p_init(q)!r}) {q}")
        elif name == "measure":
            q = op.qubits[0]
            if noise is not None and noise.p_measure(q):
                lines.append(f"X_ERROR({noise.p_measure(q)!r}) {q}")
            frames.drop(q)  # a Z rotation does not change a Z measurement
            lines.append(f"M {q}")
            record[op.clbit] = count
            count += 1
        elif op.is_block:
            clbit, value = op.condition[0][0], op.condition[1]
            for q, pauli in _feedback_paulis(op).items():
                if clbit not in record:
                    # Never measured so far: the bit is 0, the branch is static.
                    if value == 0:
                        frames.gate(pauli.lower(), (), q)
                        dep1(q)
                    continue
                if value == 0:  # if (!b) P  ==  P; if (b) P
                    frames.gate(pauli.lower(), (), q)
                if pauli != "Z":
                    frames.flush(q)  # a pending Z rotation does not commute with X/Y
                lines.append(f"C{pauli} rec[{record[clbit] - count}] {q}")
                dep1(q)
        elif len(op.qubits) == 1:
            if name not in ("id", "i"):
                frames.gate(name, op.params, op.qubits[0])
                dep1(op.qubits[0])
        elif len(op.qubits) == 2 and name in _TWO:
            a, b = op.qubits
            if name in ("cx", "cnot", "cy"):
                frames.flush(b)  # Z frames commute with the control only
            elif name == "swap":
                frames.swap(a, b)
            elif name == "iswap":
                frames.flush(a)
                frames.flush(b)
            if name == "swap" and noise is not None:
                two("CX", a, b)
                two("CX", b, a)
                two("CX", a, b)
            else:
                two(_TWO[name], a, b)
        else:
            raise QecxUnsupportedError(
                f"operation {name!r} on {len(op.qubits)} qubits is not supported by the Stim export")

    for q in sorted(frames.angle):
        frames.flush(q)  # an unmeasured qubit must end in a stabilizer state
    if detectors and memory is not None:
        lines += _annotations(memory, record, count)
    return stim.Circuit("\n".join(lines))


def _annotations(mem: MemoryCircuit, record: dict, total: int) -> list:
    """DETECTOR / OBSERVABLE_INCLUDE lines for a memory experiment (appended at the end)."""
    code, basis = mem.code, mem.basis

    def rec(*clbits):
        try:
            return " ".join(f"rec[{record[b] - total}]" for b in clbits)
        except KeyError as exc:
            raise QecxError(f"clbit {exc.args[0]} is never measured in the circuit") from exc

    def deterministic(stab) -> bool:
        return all(p in ("I", basis) for p in stab.pauli)

    out = []
    syn = mem.syndrome_clbits
    for r in range(mem.rounds):
        for s, stab in enumerate(code.stabilizers):
            if r == 0:
                if deterministic(stab):
                    out.append(f"DETECTOR {rec(syn[0][s])}")
            else:
                out.append(f"DETECTOR {rec(syn[r][s], syn[r - 1][s])}")
    for s, stab in enumerate(code.stabilizers):
        if deterministic(stab):
            out.append(f"DETECTOR {rec(*[mem.data_clbits[q] for q in stab.support], syn[-1][s])}")
    logicals = code.logical_z if basis == "Z" else code.logical_x
    for i, op in enumerate(logicals):
        if any(p not in ("I", basis) for p in op):
            raise QecxUnsupportedError(
                f"logical {basis}{i} = {op} is not a pure {basis} operator; cannot read it from a "
                f"{basis}-basis data measurement"
            )
        support = [q for q, p in enumerate(op) if p != "I"]
        out.append(f"OBSERVABLE_INCLUDE({i}) {rec(*[mem.data_clbits[q] for q in support])}")
    return out


def detector_samples(circuit, noise: Optional[NoiseModel] = None, shots: int = 1000,
                     seed: Optional[int] = None):
    """Sample ``(detectors, observables)`` as boolean numpy arrays."""
    if shots < 1:
        raise QecxError("shots must be positive")
    c = to_stim(circuit, noise)
    sampler = c.compile_detector_sampler(seed=seed)
    return sampler.sample(shots, separate_observables=True)


def logical_error_rate(circuit, noise: NoiseModel, shots: int = 10_000,
                       seed: Optional[int] = None) -> float:
    """Estimate the logical error rate of a memory experiment with PyMatching.

    Builds the Stim circuit, derives its detector error model, decodes
    ``shots`` samples with minimum-weight perfect matching and returns the
    fraction of shots where any logical observable is predicted wrongly.

    Raises:
        QecxError: The circuit is not a memory experiment, or its error model
            is not matchable (e.g. color codes produce hyperedges; use a
            different decoder for those).
    """
    np = require("numpy")
    pymatching = require("pymatching")
    if shots < 1:
        raise QecxError("shots must be positive")
    _, _, memory = _source(circuit)
    if memory is None:
        raise QecxError("logical_error_rate needs a memory experiment (syndrome_circuit / embed result)")
    c = to_stim(circuit, noise)
    try:
        dem = c.detector_error_model(decompose_errors=True)
    except ValueError:
        dem = c.detector_error_model(decompose_errors=False)
    try:
        matcher = pymatching.Matching.from_detector_error_model(dem)
    except (ValueError, RuntimeError) as exc:
        raise QecxError(f"the error model is not decodable by matching: {exc}") from exc
    dets, obs = c.compile_detector_sampler(seed=seed).sample(shots, separate_observables=True)
    pred = matcher.decode_batch(dets)
    return float(np.mean(np.any(pred != obs, axis=1)))
