"""Qrisp backend client for Arvak.

This module plugs Arvak's native HAL backends into Qrisp's backend
interface, so Qrisp programs (including the high-level ``QuantumVariable`` /
``get_measurement`` API) can execute on any backend known to
``arvak.backend_for()``.

It implements Qrisp's abstract :class:`qrisp.interface.Backend` (Qrisp >=
0.9): ``run(circuits, shots=None)`` and ``run_async`` returning a finished
:class:`ArvakJob`. For backwards compatibility the client still derives from
Qrisp's deprecated ``VirtualBackend`` while that class exists, without
triggering its deprecation warning.

Circuits are converted with :func:`arvak.integrations.qrisp.converter.
qrisp_to_qasm3`, which emits Qrisp's exact gate semantics as OpenQASM 3.0.
All submission, compilation (routing + gate translation), status polling,
and result decoding happen in the native Rust adapters via PyO3.

Backend names are the same as on the Qiskit side (``arvak.list_backends()``):
``sim``, ``iqm_sirius``, ``scaleway_garnet``, ``ibm_marrakesh``,
``quantinuum_h2_emulator``, ``aqt_offline_sim``, ``ionq_simulator``, ...

Two legacy aliases remain supported:
  - ``'iqm'``      -> ``iqm_<IQM_COMPUTER>``          (default: ``iqm_sirius``)
  - ``'scaleway'`` -> ``scaleway_<SCALEWAY_PLATFORM>`` (default: ``scaleway_garnet``)

Hardware backends read their credentials from the environment exactly like
the Qiskit integration (``IQM_TOKEN``, ``SCALEWAY_SECRET_KEY`` /
``SCALEWAY_PROJECT_ID`` / ``SCALEWAY_SESSION_ID``, ``IBM_API_KEY`` /
``IBM_SERVICE_CRN``, ``QUANTINUUM_EMAIL`` / ``QUANTINUUM_PASSWORD``,
``AQT_TOKEN``, ``IONQ_API_KEY``).
"""

from __future__ import annotations

import numbers
import os
import uuid
import warnings
from collections.abc import Sequence

from .converter import _emit

# Shots used when the caller passes shots=None and the backend's ``shots``
# option is unchanged. The native HAL layer needs a
# concrete integer; Arvak backends are shot-based, never analytic.
DEFAULT_SHOTS = 1024

# Scaleway QaaS platform identifiers -> arvak registry machine names.
_SCALEWAY_PLATFORM_TO_MACHINE = {
    'QPU-GARNET-20PQ': 'garnet',
    'QPU-SIRIUS-24PQ': 'sirius',
    'QPU-EMERALD-54PQ': 'emerald',
}

# Aliases kept for backwards compatibility with the pre-2.0 integration.
_LEGACY_ALIASES = ('iqm', 'scaleway')

try:  # Qrisp >= 0.9: abstract Backend / Job API
    from qrisp.interface import Backend as _QrispBackend
    from qrisp.interface import Job as _QrispJob
    from qrisp.interface import JobResult as _JobResult
    from qrisp.interface import JobStatus as _JobStatus
    from qrisp.interface import MeasurementResult as _MeasurementResult
except ImportError as exc:  # pragma: no cover - exercised with qrisp < 0.9
    raise ImportError(
        "arvak's Qrisp integration requires qrisp >= 0.9 (the "
        "qrisp.interface.Backend API). Upgrade with: pip install -U 'qrisp>=0.9'"
    ) from exc

try:
    from qrisp.interface import VirtualBackend as _Base
except ImportError:  # VirtualBackend is deprecated and will be removed
    _Base = _QrispBackend


def _resolve_backend_name(name: str) -> str:
    """Map legacy alias names to arvak registry names.

    Reads ``IQM_COMPUTER`` / ``SCALEWAY_PLATFORM`` from the environment for
    the legacy aliases; registry names pass through unchanged.
    """
    if name == 'iqm':
        return f"iqm_{os.environ.get('IQM_COMPUTER', 'sirius')}"
    if name == 'scaleway':
        platform = os.environ.get('SCALEWAY_PLATFORM', 'QPU-GARNET-20PQ')
        machine = _SCALEWAY_PLATFORM_TO_MACHINE.get(platform, 'garnet')
        return f'scaleway_{machine}'
    return name


def _validate_shots(shots) -> int | None:
    if shots is None:
        return None
    if isinstance(shots, bool) or not isinstance(shots, numbers.Integral):
        raise TypeError(f"'shots' must be a positive integer, got {type(shots).__name__!r}")
    if shots <= 0:
        raise ValueError(f"'shots' must be a positive integer, got {shots!r}")
    return int(shots)  # numpy integers are accepted


class ArvakCounts(dict, _MeasurementResult):
    """Bitstring counts from an Arvak backend.

    A plain ``dict`` (as returned by the pre-3.0 integration) that is
    also a Qrisp :class:`~qrisp.interface.MeasurementResult`, so Qrisp's
    ``multi_measurement``, ``get_measurement`` and Jasp samplers accept
    it unchanged.
    """

    def __init__(self, counts: dict):
        dict.__init__(self, counts)
        _MeasurementResult.__init__(self)
        self._inject(dict(counts))

    __eq__ = dict.__eq__
    __ne__ = dict.__ne__
    __repr__ = dict.__repr__
    __hash__ = None


class ArvakJob(_QrispJob):
    """Synchronous Qrisp job executed on an Arvak native backend.

    The native call runs inside :meth:`submit`, so the job is in a
    terminal state (``DONE`` or ``ERROR``) when ``run_async`` returns.
    """

    def __init__(self, backend: ArvakBackendClient, circuits: list,
                 shots: list[int]):
        super().__init__(backend=backend, job_id=f'arvak-{uuid.uuid4().hex[:12]}')
        self._circuits = circuits
        self._shots = shots
        self._result_data = None

    def submit(self) -> None:
        self._last_known_status = _JobStatus.RUNNING
        try:
            counts = [
                self._backend._execute(qc, shots)
                for qc, shots in zip(self._circuits, self._shots)
            ]
            self._result_data = _JobResult(counts)
            self._last_known_status = _JobStatus.DONE
        except Exception as exc:  # noqa: BLE001 - stored, re-raised by result()
            self._failure_cause = exc
            self._last_known_status = _JobStatus.ERROR

    def result(self, timeout: float | None = None):
        self._raise_for_status(self._last_known_status)
        return self._result_data

    def cancel(self) -> bool:
        return False

    def status(self):
        return self._last_known_status


class ArvakBackendClient(_Base):
    """Arvak backend client for Qrisp.

    Can be passed anywhere Qrisp expects a backend, most importantly to
    ``QuantumVariable.get_measurement(backend=...)``.

    Example (simulator)::

        >>> from qrisp import QuantumVariable, h, cx
        >>> from arvak.integrations.qrisp import ArvakBackendClient
        >>> backend = ArvakBackendClient('sim')
        >>> qv = QuantumVariable(2)
        >>> h(qv[0]); cx(qv[0], qv[1])
        >>> qv.get_measurement(backend=backend)
        {'00': 0.5, '11': 0.5}

    Example (IQM Resonance, requires credentials)::

        >>> import os
        >>> os.environ['IQM_TOKEN'] = '<your-resonance-token>'
        >>> backend = ArvakBackendClient('iqm_sirius')
        >>> counts = backend.run(qc, shots=1024)
    """

    def __init__(self, backend_name: str = 'sim'):
        """Initialize the Arvak backend client.

        Args:
            backend_name: Any name from ``arvak.list_backends()`` (e.g.
                          ``'sim'``, ``'iqm_sirius'``, ``'ibm_marrakesh'``)
                          or a legacy alias (``'iqm'``, ``'scaleway'``).
                          (default: ``'sim'``)

        Construction is cheap and never touches the network; the native
        backend (and its credential check) is created lazily on first use.
        """
        if not isinstance(backend_name, str) or not backend_name:
            raise ValueError(f'backend_name must be a non-empty string, got {backend_name!r}')
        # Initialise the abstract Backend directly: VirtualBackend's own
        # __init__ only emits a deprecation warning and stores run_func.
        _QrispBackend.__init__(self, name=f'arvak_{backend_name}')
        self.run_func = self._run_qasm
        self.backend_name = backend_name
        self._native_backend = None
        if backend_name == 'sim':
            self.description = 'Arvak Rust statevector simulator'
        else:
            self.description = (
                f'Arvak native backend ({_resolve_backend_name(backend_name)})'
            )

    @classmethod
    def _default_options(cls):
        """Runtime options (Qrisp >= 0.9): shot-based execution only."""
        return {'shots': DEFAULT_SHOTS}

    @property
    def _native(self):
        """The underlying ``arvak.Backend``, created on first access.

        Lazy so that constructing a hardware client without credentials in
        the environment does not raise; the error surfaces at ``run()``.
        """
        if self._native_backend is None:
            import arvak
            self._native_backend = arvak.backend_for(
                _resolve_backend_name(self.backend_name)
            )
        return self._native_backend

    # -- execution core ---------------------------------------------------

    def _default_shots(self) -> int:
        return self.options.get('shots') or DEFAULT_SHOTS

    def _execute(self, qc, shots: int | None) -> dict[str, int]:
        """Convert one Qrisp circuit and run it natively; return counts.

        A circuit without measurements yields all-zero classical bits (the
        empty string if it has no clbits, matching Qrisp's simulator);
        Arvak's native backends would instead report the qubit register.
        """
        qasm3, info = _emit(qc)
        shots = shots or self._default_shots()
        if not info.has_measure:
            return {'0' * info.num_clbits: shots}
        result = self._native.run(qasm3, shots)
        return dict(result.counts)

    def _run_qasm(self, qasm2_str: str, shots: int | None = None,
                  token: str = '') -> dict[str, int]:
        """Legacy ``run_func``: QASM 2.0 in, counts out.

        Kept for callers that use the VirtualBackend ``run_func`` hook
        directly. Prefer :meth:`run`, which preserves Qrisp's exact gate
        semantics (the QASM 2.0 export of Qrisp's ``r`` gate does not).
        """
        from .._qasm import qasm2_to_qasm3

        qasm3_str = qasm2_to_qasm3(qasm2_str)
        result = self._native.run(qasm3_str, shots or self._default_shots())
        return dict(result.counts)

    # -- Qrisp backend API --------------------------------------------------

    @staticmethod
    def _normalize_circuits(circuits):
        from qrisp import QuantumCircuit, QuantumSession, QuantumVariable

        single = isinstance(circuits, (QuantumCircuit, QuantumSession, QuantumVariable))
        if single:
            return True, [circuits]
        if not isinstance(circuits, Sequence) or isinstance(circuits, (str, bytes)):
            raise TypeError(
                'Expected a qrisp QuantumCircuit, QuantumSession, '
                f'QuantumVariable or a sequence of them, got {type(circuits).__name__}'
            )
        return False, list(circuits)

    def run_async(self, circuits, shots=None):
        """Execute one or more circuits and return a finished ArvakJob.

        Args:
            circuits: QuantumCircuit (or QuantumSession) or a sequence.
            shots: ``int``, per-circuit ``list[int]`` or ``None`` for the
                   backend's ``shots`` option.
        """
        self._check_circuit_limit(circuits)
        _, circuit_list = self._normalize_circuits(circuits)
        if isinstance(shots, list):
            self._validate_shots_length(shots, circuit_list)
            shot_list = [_validate_shots(s) or self._default_shots() for s in shots]
        else:
            n = _validate_shots(shots) or self._default_shots()
            shot_list = [n] * len(circuit_list)
        job = ArvakJob(self, circuit_list, shot_list)
        job.submit()
        return job

    def run(self, circuits, shots: int | None = None, token: str | None = None):
        """Run Qrisp circuit(s) on the configured Arvak backend.

        For ``'sim'`` the circuit executes locally in Rust with no network
        calls. For hardware backends the circuit is compiled (routing +
        basis translation) and submitted by the native Rust adapter.

        Args:
            circuits: Qrisp QuantumCircuit, QuantumSession or
                      QuantumVariable, or a sequence of them.
            shots:    Number of measurement shots. ``None`` (as passed by
                      Qrisp's high-level API) uses the ``shots`` option
                      (default ``DEFAULT_SHOTS``).
            token:    Deprecated and ignored; credentials come from the
                      environment.

        Returns:
            :class:`ArvakCounts` (a ``dict`` of bitstring -> count that is
            also a Qrisp ``MeasurementResult``) for a single circuit, or a
            list of them for a sequence. Bitstrings cover the full
            classical register in Qiskit order (clbit 0 is the rightmost
            character; unmeasured clbits read 0). Qrisp's own simulator
            instead keys only the measured clbits; Qrisp's high-level API
            (``get_measurement``, ``multi_measurement``) handles both.

        Raises:
            RuntimeError: For hardware backends if required credentials are
                          not set in the environment.
            NotImplementedError: For circuits Arvak cannot represent.
        """
        if token:
            warnings.warn(
                "ArvakBackendClient.run(token=...) is ignored; credentials "
                "are read from the environment.",
                DeprecationWarning,
                stacklevel=2,
            )
        single, circuit_list = self._normalize_circuits(circuits)
        self._validate_shots(shots)
        job = self.run_async(circuit_list, shots)
        results = [ArvakCounts(c) for c in job.result().all_counts]
        return results[0] if single else results

    def __repr__(self) -> str:
        return f"<ArvakBackendClient('{self.name}')>"


class ArvakProvider:
    """Arvak backend provider for Qrisp.

    Allows Qrisp programs to discover and use Arvak backends. The available
    names come directly from the native registry (``arvak.list_backends()``)
    plus the legacy aliases ``'iqm'`` and ``'scaleway'``.

    Example::

        >>> from arvak.integrations.qrisp import ArvakProvider
        >>> provider = ArvakProvider()
        >>> backend = provider.get_backend('sim')
        >>> all_backends = provider.backends()
    """

    def __init__(self):
        self._backends = {}

    def get_backend(self, name: str = 'sim') -> ArvakBackendClient:
        """Get a specific backend by name.

        Args:
            name: Any name from ``arvak.list_backends()`` or a legacy alias
                  (``'iqm'``, ``'scaleway'``). (default: ``'sim'``)

        Returns:
            ArvakBackendClient instance (cached per provider).

        Raises:
            ValueError: If the backend name is not recognised.
        """
        available = self._available_backend_names()
        if name not in available:
            raise ValueError(
                f"Unknown backend: {name!r}. "
                f"Available backends: {', '.join(sorted(available))}"
            )
        if name not in self._backends:
            self._backends[name] = ArvakBackendClient(name)
        return self._backends[name]

    def backends(self, name: str | None = None, **filters) -> list[ArvakBackendClient]:
        """Get list of available backends.

        Args:
            name: Optional filter: return only the backend with this name.
            **filters: Additional filters (currently unused).

        Returns:
            List of ArvakBackendClient instances. Construction is lazy and
            credential-free, so this is safe without any vendor tokens set.
        """
        for backend_name in self._available_backend_names():
            if backend_name not in self._backends:
                self._backends[backend_name] = ArvakBackendClient(backend_name)

        if name:
            backend = self._backends.get(name)
            return [backend] if backend else []

        return list(self._backends.values())

    @staticmethod
    def _available_backend_names() -> list[str]:
        """All supported backend names: native registry + legacy aliases."""
        import arvak
        return list(arvak.list_backends()) + list(_LEGACY_ALIASES)

    def __repr__(self) -> str:
        return f"<ArvakProvider(backends={self._available_backend_names()})>"
