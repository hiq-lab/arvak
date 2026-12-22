"""QECX interoperability: QEC codes in Haiqu's open QEC Exchange format.

QECX (``pip install python-qecx``, Apache-2.0) describes a quantum
error-correcting code — stabilizers, logical operators, register template —
together with circuits for its operations (state preparation, syndrome
measurement, logical gates). This module turns such files into Arvak circuits
and back, and evaluates them on a concrete device:

* :func:`load` / :func:`export` — read and write QECX documents
  (``load(export(code)) == code``); :meth:`QecxCode.from_stabilizers` authors new ones.
* :func:`operation_circuit` — any operation variant of the file as an ``arvak.Circuit``.
* :func:`syndrome_circuit` — a hardware-friendly memory experiment with one
  ancilla per check (``layout="dedicated-ancilla"``) or the file's shared ancillas.
* :func:`embed` — SWAP-free placement on a coupling map when one exists,
  optionally the placement with the lowest calibrated error; otherwise
  ``arvak.compile`` routing (checked for dropped operations).
* :func:`to_stim` / :func:`logical_error_rate` — Stim circuits with uniform or
  per-qubit/per-coupler noise (:class:`NoiseModel`), decoded with PyMatching.
  Needs ``stim`` and ``pymatching``.

Example:
    >>> import qecx
    >>> from arvak.integrations import qecx as aq
    >>> code = aq.load(qecx.examples.path("rotated_surface_d3.qecx"))
    >>> mem = aq.syndrome_circuit(code, rounds=3)
    >>> placed = aq.embed(mem, garnet_edges)          # SWAP-free on IQM Garnet
    >>> noise = aq.NoiseModel.from_calibration("garnet_cal.json")
    >>> aq.logical_error_rate(placed, noise, shots=100_000)

Optional dependencies are imported lazily; importing this module needs only Arvak.
"""

from __future__ import annotations

from ._circuits import (
    LAYOUTS,
    MemoryCircuit,
    OperationCircuit,
    count_ops,
    operation_circuit,
    syndrome_circuit,
)
from ._code import OperationVariantInfo, QecxCode, Stabilizer, export, load, pauli_commutes
from ._embed import EmbedResult, coupling_edges, embed, placements
from ._errors import (
    QecxEmbeddingError,
    QecxError,
    QecxUnsupportedError,
    QecxValidationError,
)
from ._noise import NoiseModel
from ._stim import detector_samples, logical_error_rate, to_stim

__all__ = [
    # codes
    "QecxCode",
    "Stabilizer",
    "OperationVariantInfo",
    "load",
    "export",
    "pauli_commutes",
    # circuits
    "OperationCircuit",
    "MemoryCircuit",
    "operation_circuit",
    "syndrome_circuit",
    "count_ops",
    "LAYOUTS",
    # placement
    "EmbedResult",
    "embed",
    "placements",
    "coupling_edges",
    # noise / stim
    "NoiseModel",
    "to_stim",
    "detector_samples",
    "logical_error_rate",
    # errors
    "QecxError",
    "QecxValidationError",
    "QecxUnsupportedError",
    "QecxEmbeddingError",
]
