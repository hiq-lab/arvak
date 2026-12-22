"""Cirq sampler for Arvak.

This module implements Cirq's ``cirq.Sampler`` interface on top of Arvak's
native HAL backends. ``ArvakSampler`` is a real Sampler subclass, so it
works anywhere Cirq expects one (``sampler.sample``, ``run_batch``, pandas
result data, plotting helpers, …) and returns standard ``cirq.ResultDict``
objects.

Circuits are serialized to OpenQASM with ``cirq.qasm`` (plus OpenQASM 3
``if`` blocks for classically controlled operations) and executed via
``arvak.backend_for(name)`` — any backend from ``arvak.list_backends()``
works: ``sim`` (default, local Rust statevector simulator), IQM, Scaleway,
IBM, Quantinuum, AQT, IonQ, … Hardware backends read credentials from the
environment exactly like the Qiskit / Qrisp / PennyLane integrations.
"""

from __future__ import annotations

import re
import warnings
from typing import Optional, Sequence

import cirq
import numpy as np


class ArvakSampler(cirq.Sampler):
    """Arvak sampler implementing Cirq's ``cirq.Sampler`` interface.

    Args:
        backend_name: Arvak backend name from ``arvak.list_backends()``
            (default: ``'sim'``). Construction is cheap and credential-free;
            hardware backends resolve lazily on first run.
        seed: Optional seed (int, ``np.random.Generator``,
            ``np.random.RandomState`` or ``None``)
            for the shot-order shuffle. Arvak backends report aggregated
            counts; the sampler expands them into per-shot rows in a
            random order (like ``cirq.Simulator``) so that consumers which
            look at shot order — running averages, batching — see
            exchangeable samples. Measurement *statistics* come from the
            backend and are not affected by this seed.

    Example:
        >>> from arvak.integrations.cirq import ArvakSampler
        >>> import cirq
        >>>
        >>> qubits = cirq.LineQubit.range(2)
        >>> circuit = cirq.Circuit(
        ...     cirq.H(qubits[0]),
        ...     cirq.CNOT(qubits[0], qubits[1]),
        ...     cirq.measure(*qubits, key='result')
        ... )
        >>>
        >>> sampler = ArvakSampler('sim')
        >>> result = sampler.run(circuit, repetitions=1000)
        >>> print(result.histogram(key='result'))
    """

    def __init__(self, backend_name: str = 'sim',
                 seed: 'int | np.random.RandomState | np.random.Generator | None' = None):
        self.backend_name = backend_name
        self.name = f'arvak_{backend_name}'
        self._native_backend = None
        if isinstance(seed, (np.random.RandomState, np.random.Generator)):
            self._prng = seed
        else:
            self._prng = np.random.default_rng(seed)

    @property
    def _native(self):
        """The underlying ``arvak.Backend``, created on first access."""
        if self._native_backend is None:
            import arvak
            self._native_backend = arvak.backend_for(self.backend_name)
        return self._native_backend

    def run_sweep(self, program: 'cirq.AbstractCircuit',
                  params: 'cirq.Sweepable',
                  repetitions: int = 1) -> Sequence['cirq.Result']:
        """Run the circuit for every parameter resolver in the sweep.

        Args:
            program: Cirq circuit to execute. Mid-circuit measurements
                and classically controlled operations need a backend with
                dynamic circuits (``sim``); otherwise all measurements
                must be terminal.
            params: Parameters to sweep over (``None`` for none).
            repetitions: Number of shots per resolver (``>= 0``).

        Returns:
            List of ``cirq.ResultDict``, one per resolver.

        Raises:
            ValueError: on negative repetitions, unresolved symbols,
                missing or duplicate measurement keys, or mid-circuit
                measurement / classical control on a backend without
                dynamic circuits.
        """
        if isinstance(repetitions, bool) or not isinstance(
                repetitions, (int, np.integer)):
            raise TypeError(
                f"repetitions must be an int, got {type(repetitions).__name__}"
            )
        if repetitions < 0:
            raise ValueError(
                f"repetitions must be >= 0, got {repetitions}"
            )
        results = []
        for resolver in cirq.to_resolvers(params):
            resolved = cirq.resolve_parameters(program, resolver)
            if cirq.is_parameterized(resolved):
                missing = sorted(cirq.parameter_names(resolved))
                raise ValueError(
                    f"Circuit has unresolved parameters {missing}; pass "
                    "values via params=... (e.g. cirq.ParamResolver)."
                )
            measurements = self._sample(resolved, int(repetitions))
            results.append(
                cirq.ResultDict(params=resolver, measurements=measurements)
            )
        return results

    @staticmethod
    def _strip_measurements(program: 'cirq.AbstractCircuit'):
        """Flatten sub-circuits and collect measurement metadata.

        Returns ``(circuit, key_qubits, key_invert)`` where ``circuit`` has
        every ``invert_mask`` removed from its measurement gates.
        ``cirq.qasm`` emits an inverted measurement as ``x; measure; x``,
        which relies on mid-circuit measurement semantics that not every
        Arvak backend honours — the inversion is instead applied
        classically to the returned bits, which is exactly equivalent.
        """
        flat = cirq.unroll_circuit_op(
            cirq.Circuit(program) if not isinstance(program, cirq.Circuit)
            else program,
            deep=True, tags_to_check=None,
        )
        key_qubits: dict[str, tuple] = {}
        key_invert: dict[str, 'np.ndarray'] = {}

        def strip(op: 'cirq.Operation') -> 'cirq.Operation':
            gate = op.gate
            if not isinstance(gate, cirq.MeasurementGate):
                if cirq.is_measurement(op):
                    raise ValueError(
                        f"Unsupported measurement operation {op!r}; only "
                        "cirq.measure / cirq.MeasurementGate is supported."
                    )
                return op
            key = gate.key
            if key in key_qubits:
                raise ValueError(
                    f"Duplicate measurement key {key!r} is not supported."
                )
            key_qubits[key] = tuple(op.qubits)
            key_invert[key] = np.array(
                gate.full_invert_mask(), dtype=np.int8
            )
            plain = cirq.MeasurementGate(
                num_qubits=gate.num_qubits(),
                key=gate.mkey,
                qid_shape=cirq.qid_shape(gate),
                confusion_map=gate.confusion_map or None,
            )
            return plain.on(*op.qubits)

        stripped = flat.map_operations(strip)
        return stripped, key_qubits, key_invert

    def _supports(self, feature: str) -> bool:
        try:
            return feature in self._native.capabilities().features
        except Exception:  # noqa: BLE001 - unknown capabilities: be conservative
            return False

    def _sample(self, program: 'cirq.AbstractCircuit',
                repetitions: int) -> dict[str, 'np.ndarray']:
        """Execute one resolved circuit; return per-key measurement arrays.

        The circuit is exported to OpenQASM (one classical register per
        measurement key) and run on the native backend. Arvak returns
        counts keyed by the concatenated classical bits — declaration
        order, bit 0 rightmost — which are mapped back to each key.

        Mid-circuit measurements and classically controlled operations
        run on backends that advertise ``mid_circuit_measurement`` /
        ``dynamic_circuits`` (e.g. ``sim``); other backends only accept
        terminal measurements.
        """
        flat = cirq.unroll_circuit_op(
            cirq.Circuit(program) if not isinstance(program, cirq.Circuit)
            else program,
            deep=True, tags_to_check=None,
        )
        stripped, key_qubits, key_invert = self._strip_measurements(flat)
        controlled = any(cirq.control_keys(op) for op in stripped.all_operations())
        mid_circuit = not stripped.are_all_measurements_terminal()
        if controlled and not self._supports('dynamic_circuits'):
            raise ValueError(
                f"Backend '{self.backend_name}' only supports terminal "
                "measurements; classically controlled operations need a "
                "backend with dynamic circuits (e.g. 'sim')."
            )
        if mid_circuit and not (self._supports('mid_circuit_measurement')
                                or self._supports('dynamic_circuits')):
            raise ValueError(
                f"Backend '{self.backend_name}' only supports terminal "
                "measurements; mid-circuit measurement needs a backend "
                "with dynamic circuits (e.g. 'sim')."
            )
        if not key_qubits:
            raise ValueError(
                "Circuit has no measurements — add cirq.measure(...) "
                "before sampling."
            )

        if repetitions == 0:
            return {
                key: np.zeros((0, len(qs)), dtype=np.int8)
                for key, qs in key_qubits.items()
            }

        # cirq.qasm indexes qubits in sorted order
        ordered_qubits = sorted(stripped.all_qubits())
        if controlled or mid_circuit:
            qasm3, key_clbits, total_clbits = self._dynamic_qasm(
                flat, ordered_qubits)
            # Inverted measurements are exported as x; measure; x, so the
            # recorded bit (and every condition on it) is already inverted.
            key_invert = {k: np.zeros_like(v) for k, v in key_invert.items()}
        else:
            qasm3, key_clbits, total_clbits = self._terminal_qasm(
                stripped, ordered_qubits, key_qubits)

        result = self._native.run(qasm3, repetitions)

        counts = [(bs.replace(' ', '').zfill(total_clbits), int(n))
                  for bs, n in result.counts.items() if int(n) > 0]
        weights = np.array([n for _, n in counts], dtype=np.int64)
        shots = int(weights.sum())
        perm = self._prng.permutation(shots)

        measurements: dict[str, np.ndarray] = {}
        for key, qubits in key_qubits.items():
            # String index of each of this key's bits, in key qubit order.
            cols = [total_clbits - 1 - c for c in key_clbits[key]]
            table = np.array(
                [[int(bs[c]) for c in cols] for bs, _ in counts],
                dtype=np.int8,
            ).reshape(len(counts), len(qubits))
            rows = np.repeat(table, weights, axis=0)[perm]
            measurements[key] = rows ^ key_invert[key]
        return measurements

    @staticmethod
    def _terminal_qasm(program, ordered_qubits, key_qubits):
        """QASM 3 and the global clbit of every key bit (terminal only)."""
        from .._qasm import qasm2_to_qasm3
        from .converter import QASM_PRECISION

        qasm2 = program.to_qasm(precision=QASM_PRECISION,
                                qubit_order=ordered_qubits)

        # Global classical-bit index for each measured QASM qubit index.
        # cirq.qasm declares one creg per measurement key; Arvak's counts
        # bitstring concatenates all classical bits in declaration order
        # with bit 0 rightmost.
        creg_offset: dict[str, int] = {}
        total_clbits = 0
        qubit_to_clbit: dict[int, int] = {}
        for line in qasm2.splitlines():
            line = line.strip()
            m = re.match(r'creg\s+(\w+)\[(\d+)\];', line)
            if m:
                creg_offset[m.group(1)] = total_clbits
                total_clbits += int(m.group(2))
                continue
            m = re.match(r'measure\s+\w+\[(\d+)\]\s*->\s*(\w+)\[(\d+)\];', line)
            if m:
                qubit_to_clbit[int(m.group(1))] = \
                    creg_offset[m.group(2)] + int(m.group(3))
        qubit_index = {q: i for i, q in enumerate(ordered_qubits)}
        key_clbits = {
            key: [qubit_to_clbit[qubit_index[q]] for q in qubits]
            for key, qubits in key_qubits.items()
        }
        return qasm2_to_qasm3(qasm2), key_clbits, total_clbits

    @staticmethod
    def _dynamic_qasm(program, ordered_qubits):
        """QASM 3 with if blocks and the global clbits of every key."""
        from .._qasm import qasm2_to_qasm3
        from ._feedforward import cirq_feedforward_qasm3
        from .converter import QASM_PRECISION, _rewrite_legacy_gates

        qasm3, key_reg = cirq_feedforward_qasm3(
            program, ordered_qubits, QASM_PRECISION,
            lambda q2: _rewrite_legacy_gates(qasm2_to_qasm3(q2)),
        )
        offset: dict[str, int] = {}
        total_clbits = 0
        for m in re.finditer(r'(?m)^\s*bit\[(\d+)\]\s+(\w+);', qasm3):
            offset[m.group(2)] = total_clbits
            total_clbits += int(m.group(1))
        key_clbits = {
            key: [offset[reg] + i for i in range(width)]
            for key, (reg, width) in key_reg.items()
        }
        return qasm3, key_clbits, total_clbits

    def __repr__(self) -> str:
        return f"<ArvakSampler('{self.name}')>"


class ArvakEngine:
    """Arvak engine for Cirq.

    Thin convenience wrapper that hands out :class:`ArvakSampler`
    instances via an Engine-shaped ``get_sampler`` call.
    """

    def __init__(self, backend_name: str = 'sim'):
        warnings.warn(
            "ArvakEngine is deprecated since arvak 3.0 and will be removed in "
            "4.0: it ignores processor_id and only wraps ArvakSampler. Use "
            "ArvakSampler(backend_name) directly.",
            DeprecationWarning,
            stacklevel=2,
        )
        self.backend_name = backend_name
        self._sampler = ArvakSampler(backend_name)

    def get_sampler(self, processor_id: Optional[str] = None) -> ArvakSampler:
        """Get a sampler for this engine."""
        return self._sampler

    def __repr__(self) -> str:
        return f"<ArvakEngine(backend='{self.backend_name}')>"
