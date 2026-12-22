"""PennyLane device for Arvak.

This module implements PennyLane's modern ``qml.devices.Device`` interface
on top of Arvak's native HAL backends. QNodes attach directly::

    dev = ArvakDevice(wires=2)

    @qml.qnode(dev)
    def circuit(x):
        qml.RX(x, wires=0)
        qml.CNOT(wires=[0, 1])
        return qml.expval(qml.PauliZ(0))

Execution is sampling-based: circuits are decomposed to Arvak's native
gate set and serialized to OpenQASM 3 (with diagonalizing rotations for
non-Z-basis observables), run on the selected
Arvak backend via ``arvak.backend_for(name)``, and all measurement
statistics (expval / var / probs / counts / sample) are computed from the
returned counts by PennyLane's ``measurements_from_counts`` machinery.
Non-commuting observables — e.g. molecular Hamiltonians — are split into
separate executions automatically. Parameter-shift gradients work, so
VQE optimization can run entirely on Arvak backends.

Any backend from ``arvak.list_backends()`` is available: ``sim`` (default,
local Rust statevector simulator), IQM, Scaleway, IBM, Quantinuum, AQT,
IonQ, … Hardware backends read credentials from the environment exactly
like the Qiskit and Qrisp integrations.
"""

from __future__ import annotations

import numbers
from typing import Optional

import pennylane as qml
from pennylane.devices import Device, ExecutionConfig
from pennylane.devices.preprocess import (
    measurements_from_counts,
    validate_device_wires,
    validate_measurements,
)
from pennylane.measurements import (
    CountsMP,
    ExpectationMP,
    ProbabilityMP,
    SampleMP,
    VarianceMP,
)
from pennylane.transforms import broadcast_expand, split_non_commuting
from pennylane.transforms.core import TransformProgram

try:  # PennyLane >= 0.41
    from pennylane.exceptions import DeviceError
except ImportError:  # pragma: no cover - older PennyLane
    from pennylane import DeviceError

from ._qasm3 import EXECUTION_EXCLUDED, decompose_to_native, needs_deferral, tape_to_qasm3

# Shots used when neither the tape nor the device specifies a count.
# This is a sampling device — there is no analytic mode; "no shots"
# falls back to this default.
DEFAULT_SHOTS = 1024


@qml.transform
def _ensure_shots(tape, default_shots: int = DEFAULT_SHOTS):
    """Give analytic tapes (shots=None) a concrete shot count.

    This device always samples. The downstream transforms
    (``split_non_commuting``, ``measurements_from_counts``) treat
    analytic tapes as pass-through, so shots must be set before they
    run. Tapes that already carry shots are left untouched.
    """
    if tape.shots.total_shots is None:
        tape = tape.copy(shots=default_shots)

    def null_postprocessing(results):
        return results[0]

    return [tape], null_postprocessing


@qml.transform
def _fill_measurement_wires(tape):
    """Give wire-less measurements (``qml.probs()``, ``qml.counts()``) the
    tape's wires. ``validate_device_wires`` only does this when the device
    has fixed wires; ``measurements_from_counts`` requires it always."""
    if all(m.obs is not None or len(m.wires) for m in tape.measurements):
        return [tape], lambda results: results[0]
    new_mps = [
        m if (m.obs is not None or len(m.wires)) else type(m)(wires=tape.wires, **(
            {"all_outcomes": m.all_outcomes} if isinstance(m, CountsMP) else {}))
        for m in tape.measurements
    ]
    return [tape.copy(measurements=new_mps)], lambda results: results[0]


@qml.transform
def _diagonalize_non_pauli(tape):
    """Rotate non-Pauli observables (``Hermitian``, …) into the Z basis.

    Works around a PennyLane bug: ``measurements_from_counts`` relies on
    ``diagonalize_measurements``, which leaves observables without a Pauli
    representation untouched, then evaluates their eigenvalues on
    computational-basis counts — silently returning wrong values. Here each
    such observable's diagonalizing gates are appended and the measurement
    is replaced by an eigenvalue-based one on the same wires.
    Must run after ``split_non_commuting`` (measurements are then
    qubit-wise commuting).
    """
    new_ops, new_mps = list(tape.operations), []
    for m in tape.measurements:
        obs = m.obs
        if obs is None or obs.pauli_rep is not None:
            new_mps.append(m)
            continue
        new_ops.extend(obs.diagonalizing_gates())
        new_mps.append(type(m)(eigvals=qml.math.asarray(obs.eigvals()), wires=obs.wires))
    if len(new_ops) == len(tape.operations):
        return [tape], lambda results: results[0]
    return [tape.copy(operations=new_ops, measurements=new_mps)], lambda results: results[0]


_SAMPLE_MEASUREMENTS = (ExpectationMP, VarianceMP, ProbabilityMP, SampleMP, CountsMP)


def _is_supported_measurement(mp) -> bool:
    """Measurements this sampling device can compute from counts."""
    return isinstance(mp, _SAMPLE_MEASUREMENTS)


@qml.transform
def _mid_circuit_measurements(tape, native: bool = False, num_wires=None):
    """Keep ``qml.measure`` / ``qml.cond`` native or defer them.

    On a backend with dynamic circuits (``native``) the tape is passed
    through unchanged and serialized with OpenQASM 3 ``measure`` / ``if``,
    unless a terminal measurement reads a mid-circuit measurement value
    (``qml.expval(m)``, ``qml.sample(m)``, ...) or a conditional is not
    exportable (:func:`needs_deferral`). Those cases, and every backend
    without dynamic circuits, use ``qml.defer_measurements`` (extra wires).

    Post-selection (``qml.measure(w, postselect=...)``) is not supported on
    any backend and raises :class:`~pennylane.exceptions.DeviceError`.
    """
    has_mcm = any(isinstance(op, (qml.ops.MidMeasure, qml.ops.Conditional))
                  for op in tape.operations)
    if not has_mcm:
        return [tape], lambda results: results[0]
    postselected = sorted(
        str(w) for op in tape.operations
        if isinstance(op, qml.ops.MidMeasure) and op.postselect is not None
        for w in op.wires
    )
    if postselected:
        raise DeviceError(
            "ArvakDevice does not support post-selected mid-circuit measurements "
            f"(qml.measure(..., postselect=...) on wire(s) {', '.join(postselected)}). "
            "Drop postselect and filter the samples, or use default.qubit with "
            "mcm_method='one-shot'."
        )
    keep = (
        native
        and all(getattr(m, 'mv', None) is None for m in tape.measurements)
        and not needs_deferral(tape)
    )
    if keep:
        return [tape], lambda results: results[0]
    return qml.defer_measurements(tape, allow_postselect=False, num_wires=num_wires)


class ArvakDevice(Device):
    """Arvak device implementing PennyLane's modern Device interface.

    Args:
        wires: Number of wires or an iterable of wire labels. ``None``
            (default) accepts any wires used by the circuit.
        shots: Default shot count for tapes that carry none. This device
            always samples; ``None`` means ``DEFAULT_SHOTS``.
        backend: Arvak backend name from ``arvak.list_backends()``
            (default: ``'sim'``).

    Example:
        >>> import pennylane as qml
        >>> from arvak.integrations.pennylane import ArvakDevice
        >>> dev = ArvakDevice(wires=2)
        >>> @qml.qnode(dev)
        ... def circuit(x):
        ...     qml.RX(x, wires=0)
        ...     qml.CNOT(wires=[0, 1])
        ...     return qml.expval(qml.PauliZ(0))
        >>> circuit(0.5)
    """

    name = "arvak.qpu"

    def __init__(self, wires=None, shots: Optional[int] = None,
                 backend: str = 'sim'):
        # `shots` is managed here, not by the base class — passing it to
        # Device.__init__ is deprecated since PennyLane 0.45.
        super().__init__(wires=wires)
        if shots is not None and (isinstance(shots, bool) or not isinstance(shots, numbers.Integral)
                                  or shots < 1):
            raise ValueError(
                f"shots must be a positive integer or None, got {shots!r}. "
                f"Use qml.set_shots on the QNode for shot vectors."
            )
        self._default_shots = shots if shots is not None else DEFAULT_SHOTS
        self.backend_name = backend
        self._native_backend = None

    @property
    def _native(self):
        """The underlying ``arvak.Backend``, created on first access.

        Lazy so that constructing a hardware device without credentials in
        the environment does not raise — the error surfaces on execution.
        """
        if self._native_backend is None:
            import arvak
            self._native_backend = arvak.backend_for(self.backend_name)
        return self._native_backend

    def _supports_dynamic_circuits(self) -> bool:
        """True if the backend executes OpenQASM 3 feed-forward."""
        try:
            return 'dynamic_circuits' in self._native.capabilities().features
        except Exception:  # noqa: BLE001 - e.g. missing credentials: defer
            return False

    def preprocess(self, execution_config: Optional[ExecutionConfig] = None):
        """Transform program applied to every tape before ``execute``.

        1. validate wires against the device wires,
        2. give analytic tapes the default shot count (sampling device),
        3. reject measurements that cannot come from samples (``qml.state``),
        4. keep mid-circuit measurements and ``qml.cond`` native on
           backends with dynamic circuits (``sim``), otherwise defer them
           (see :func:`_mid_circuit_measurements`; ``mcm_method="deferred"``
           always defers),
        5. expand parameter broadcasting into separate tapes,
        6. split non-commuting observables (Hamiltonians → several runs),
        7. diagonalize and reduce every measurement to one ``counts``
           (non-Pauli observables are diagonalized here first, see
           :func:`_diagonalize_non_pauli`),
        8. decompose to the gate set Arvak's QASM 3 parser accepts
           (after 7, so diagonalizing gates are decomposed too).
        """
        config = execution_config or ExecutionConfig()
        program = TransformProgram()
        program.add_transform(validate_device_wires, self.wires, name=self.name)
        program.add_transform(_ensure_shots, default_shots=self._default_shots)
        program.add_transform(_fill_measurement_wires)
        program.add_transform(
            validate_measurements,
            sample_measurements=_is_supported_measurement,
            name=self.name,
        )
        mcm_method = getattr(getattr(config, 'mcm_config', None), 'mcm_method', None)
        program.add_transform(
            _mid_circuit_measurements,
            native=mcm_method != 'deferred' and self._supports_dynamic_circuits(),
            num_wires=len(self.wires) if self.wires is not None else None,
        )
        program.add_transform(broadcast_expand)
        program.add_transform(split_non_commuting)
        program.add_transform(_diagonalize_non_pauli)
        program.add_transform(measurements_from_counts)
        program.add_transform(decompose_to_native, name=self.name,
                              exclude=EXECUTION_EXCLUDED)
        return program, config

    def execute(self, circuits, execution_config: Optional[ExecutionConfig] = None):
        is_single = isinstance(circuits, qml.tape.QuantumScript)
        if is_single:
            circuits = [circuits]
        results = [self._execute_tape(tape) for tape in circuits]
        return results[0] if is_single else tuple(results)

    def _execute_tape(self, tape):
        """Run one tape and return counts-derived results.

        A tape with a shot vector is run once per shot partition so each
        partition gets independent samples.
        """
        for m in tape.measurements:
            if not isinstance(m, CountsMP) or m.obs is not None:
                raise NotImplementedError(
                    f"ArvakDevice.execute received measurement {m}; expected "
                    f"counts on wires only. The preprocess transform program "
                    f"must run before execute — use this device through a "
                    f"QNode, or apply `dev.preprocess()[0]` to the tape manually."
                )

        qasm = tape_to_qasm3(tape, wire_order=tape.wires, measure_all=True)

        if tape.shots.has_partitioned_shots:
            return tuple(self._run_partition(tape, qasm, s) for s in tape.shots)
        shots = tape.shots.total_shots or self._default_shots
        return self._run_partition(tape, qasm, shots)

    def _run_partition(self, tape, qasm: str, shots: int):
        result = self._native.run(qasm, int(shots))

        # Arvak bitstrings put c[0] rightmost (HAL contract); c[i] holds
        # wire tape.wires[i]; native mid-circuit measurements use the bits
        # after those. PennyLane counts keys put the first wire leftmost —
        # reverse.
        n = len(tape.wires)
        width = n + sum(isinstance(op, qml.ops.MidMeasure) for op in tape.operations)
        pl_counts: dict[str, int] = {}
        for bitstring, count in result.counts.items():
            key = bitstring.replace(' ', '').zfill(width)[::-1][:n]
            pl_counts[key] = pl_counts.get(key, 0) + int(count)

        wire_order = list(tape.wires)
        out = []
        for m in tape.measurements:
            # Restrict the full-register counts to the measurement's wires.
            m_wires = m.wires if len(m.wires) else tape.wires
            idx = [wire_order.index(w) for w in m_wires]
            sub: dict[str, int] = {}
            for key, count in pl_counts.items():
                k = ''.join(key[i] for i in idx)
                sub[k] = sub.get(k, 0) + count
            if m.all_outcomes:
                for i in range(2 ** len(idx)):
                    sub.setdefault(format(i, f'0{len(idx)}b'), 0)
            out.append(sub)

        return out[0] if len(out) == 1 else tuple(out)

    def __repr__(self) -> str:
        return (f"<ArvakDevice(wires={self.wires}, "
                f"backend='{self.backend_name}', "
                f"shots={self._default_shots})>")


def create_device(backend: str = 'sim', **kwargs) -> ArvakDevice:
    """Create an Arvak device for PennyLane.

    Args:
        backend: Arvak backend name (default: 'sim')
        **kwargs: Additional device arguments (wires, shots, etc.)

    Returns:
        ArvakDevice instance

    Example:
        >>> dev = create_device('sim', wires=2, shots=1000)
    """
    return ArvakDevice(backend=backend, **kwargs)
