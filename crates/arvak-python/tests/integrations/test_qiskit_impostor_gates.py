"""Regression tests for review findings on the 3.0.0 Qiskit integration.

* A user gate that shares the name of an Arvak-native gate (``iswap``,
  ``rzz``, ``ecr``, ...) must be converted through its own definition,
  not resolved by name to the standard gate's unitary.
* ``shots`` accepts numpy integers, like Qiskit's own backends.
"""

from __future__ import annotations

import numpy as np
import pytest

qiskit = pytest.importorskip("qiskit")

import arvak
from arvak.integrations.qiskit import ArvakProvider
from arvak.integrations.qiskit.converter import (
    arvak_to_qiskit,
    qiskit_to_arvak,
)
from qiskit import QuantumCircuit
from qiskit.circuit import Gate
from qiskit.quantum_info import Operator


def _user_gate(name: str, num_qubits: int, params=()) -> Gate:
    body = QuantumCircuit(num_qubits)
    body.h(0)
    body.rx(0.37, num_qubits - 1)
    if num_qubits > 1:
        body.cx(0, 1)
        body.ry(-1.1, 0)
    gate = Gate(name, num_qubits, list(params))
    gate.definition = body
    return gate


def _roundtrip_equiv(qc: QuantumCircuit) -> bool:
    back = arvak_to_qiskit(qiskit_to_arvak(qc))
    return Operator(back).equiv(Operator(qc), atol=1e-8)


@pytest.mark.parametrize(
    "name, nq, params",
    [
        ("iswap", 2, ()),
        ("ecr", 2, ()),
        ("rzz", 2, (0.4,)),
        ("cx", 2, ()),
        ("h", 1, ()),
        ("rx", 1, (0.9,)),
        ("u", 1, (0.1, 0.2, 0.3)),
    ],
)
def test_user_gate_with_native_name_keeps_its_definition(name, nq, params):
    qc = QuantumCircuit(2)
    qc.h(1)
    qc.append(_user_gate(name, nq, params), list(range(nq)))
    qc.t(0)
    assert _roundtrip_equiv(qc)


def test_impostor_nested_in_custom_gate():
    inner = _user_gate("iswap", 2)
    outer_body = QuantumCircuit(3)
    outer_body.append(inner, [2, 0])
    outer_body.cz(1, 2)
    outer = Gate("wrapper", 3, [])
    outer.definition = outer_body

    qc = QuantumCircuit(3)
    qc.x(0)
    qc.append(outer, [0, 1, 2])
    assert _roundtrip_equiv(qc)


def test_standard_native_gates_are_passed_through_unchanged():
    qc = QuantumCircuit(2)
    qc.iswap(0, 1)
    qc.rzz(0.3, 0, 1)
    qc.ecr(1, 0)
    text = arvak.to_qasm(qiskit_to_arvak(qc))
    for name in ("iswap", "rzz", "ecr"):
        assert name in text
    assert _roundtrip_equiv(qc)


@pytest.mark.parametrize("shots", [np.int64(64), np.int32(64), np.uint16(64)])
def test_backend_run_accepts_numpy_integer_shots(shots):
    qc = QuantumCircuit(1, 1)
    qc.x(0)
    qc.measure(0, 0)
    backend = ArvakProvider().get_backend("sim")
    counts = backend.run(qc, shots=shots).result().get_counts()
    assert counts == {"1": 64}


@pytest.mark.parametrize("shots", [0, -3, 2.0, "8", True, np.float64(4.0)])
def test_backend_run_still_rejects_invalid_shots(shots):
    qc = QuantumCircuit(1, 1)
    qc.measure(0, 0)
    with pytest.raises(ValueError):
        ArvakProvider().get_backend("sim").run(qc, shots=shots)


def test_sim_backend_name_round_trips_through_provider():
    provider = ArvakProvider()
    backend = provider.get_backend("sim")
    again = provider.get_backend(backend.name)
    assert again.name == backend.name
