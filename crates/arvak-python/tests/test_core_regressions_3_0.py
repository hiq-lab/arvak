"""Regression tests for core fixes made while integrating the 3.0 release.

Every check uses a framework's own simulator or gate library as the oracle
(Qiskit ``Operator`` / ``qiskit_qasm3`` importer, Qrisp ``get_unitary``,
``cirq.unitary``), and compares unitaries INCLUDING global phase where the
fix is about the phase.
"""

from __future__ import annotations

import importlib.metadata
import random

import numpy as np
import pytest

import arvak

qiskit = pytest.importorskip("qiskit")
pytest.importorskip("qiskit_qasm3_import")

from qiskit import QuantumCircuit  # noqa: E402
from qiskit import qasm3 as qiskit_qasm3  # noqa: E402
from qiskit.circuit import library as lib  # noqa: E402
from qiskit.quantum_info import Operator  # noqa: E402

from arvak.integrations.qiskit import arvak_to_qiskit  # noqa: E402

HDR = 'OPENQASM 3.0;\ninclude "stdgates.inc";\n'


def _arvak_operator(src: str) -> np.ndarray:
    return Operator(arvak_to_qiskit(arvak.from_qasm(src))).data


def _gate_operator(gate, n: int) -> np.ndarray:
    qc = QuantumCircuit(n)
    qc.append(gate, list(range(n)))
    return Operator(qc).data


# ---------------------------------------------------------------------------
# QASM3 importer: stdgates / qelib1 prelude (cu, cu3, cs, csdg, csx, ccz,
# rzx, dcx) against Qiskit's own gate classes, phase included.
# ---------------------------------------------------------------------------

def _prelude_cases(seed: int):
    rng = random.Random(seed)
    t, p, lam, g = (rng.uniform(-2 * np.pi, 2 * np.pi) for _ in range(4))
    return [
        (f"cu3({t}, {p}, {lam}) q[0], q[1];", lib.CU3Gate(t, p, lam), 2),
        (f"cu({t}, {p}, {lam}, {g}) q[0], q[1];", lib.CUGate(t, p, lam, g), 2),
        ("cs q[0], q[1];", lib.CSGate(), 2),
        ("csdg q[0], q[1];", lib.CSdgGate(), 2),
        ("csx q[0], q[1];", lib.CSXGate(), 2),
        ("ccz q[0], q[1], q[2];", lib.CCZGate(), 3),
        (f"rzx({t}) q[0], q[1];", lib.RZXGate(t), 2),
        ("dcx q[0], q[1];", lib.DCXGate(), 2),
        (f"u1({t}) q[0];", lib.U1Gate(t), 1),
        (f"u2({p}, {lam}) q[0];", lib.U2Gate(p, lam), 1),
        (f"cu1({t}) q[0], q[1];", lib.CU1Gate(t), 2),
    ]


@pytest.mark.parametrize("seed", range(8))
def test_prelude_gates_match_qiskit_exactly(seed):
    for stmt, gate, n in _prelude_cases(seed):
        src = f"{HDR}qubit[{n}] q;\n{stmt}\n"
        got = _arvak_operator(src)
        want = _gate_operator(gate, n)
        assert np.allclose(got, want, atol=1e-10), f"seed={seed}: {stmt}"


def test_prelude_gates_survive_compile_to_hardware_bases():
    src = (f"{HDR}qubit[3] q;\nh q[0];\ncs q[0], q[1];\nrzx(0.4) q[1], q[2];\n"
           "ccz q[0], q[1], q[2];\ndcx q[2], q[0];\ncu(0.3, 0.2, -0.5, 0.9) q[1], q[0];\n")
    ref = QuantumCircuit(3)
    ref.h(0)
    ref.append(lib.CSGate(), [0, 1])
    ref.append(lib.RZXGate(0.4), [1, 2])
    ref.append(lib.CCZGate(), [0, 1, 2])
    ref.append(lib.DCXGate(), [2, 0])
    ref.append(lib.CUGate(0.3, 0.2, -0.5, 0.9), [1, 0])
    u_virt = Operator(ref).data
    for basis in ("iqm", "ibm", "heron"):
        for level in range(4):
            c, init, final = arvak.compile_with_layout(
                arvak.from_qasm(src), coupling_map=arvak.CouplingMap.linear(3),
                basis_gates=getattr(arvak.BasisGates, basis)(), optimization_level=level)
            init_map = [init.get_physical(v) for v in range(3)]
            final_map = [final.get_physical(v) for v in range(3)]
            u_phys = Operator(arvak_to_qiskit(c)).data
            assert _equal_up_to_layout(u_phys, u_virt, init_map, final_map), (
                f"{basis} o{level}: init={init_map} final={final_map}")


def _equal_up_to_layout(u_phys, u_virt, init, final, atol=1e-7):
    """U_phys P_init == e^{i phi} P_final U_virt (layouts map virtual -> physical)."""
    n = len(init)

    def permute_index(idx, perm):
        out = 0
        for v in range(n):
            if (idx >> v) & 1:
                out |= 1 << perm[v]
        return out

    dim = 1 << n
    mapped = np.zeros((dim, dim), dtype=complex)
    for col in range(dim):
        for row in range(dim):
            mapped[permute_index(row, final), permute_index(col, init)] = u_virt[row, col]
    inner = np.vdot(mapped.flatten(), u_phys.flatten())
    if abs(inner) < 1e-12:
        return False
    return np.allclose(mapped * (inner / abs(inner)), u_phys, atol=atol)


# ---------------------------------------------------------------------------
# QASM3 importer: register broadcasting for multi-qubit gates.
# ---------------------------------------------------------------------------

def test_multi_qubit_broadcast_matches_qiskit():
    src = (f"{HDR}qubit[2] a;\nqubit[2] b;\nh a;\ncx a, b;\ncz a, b[1];\n"
           "crz(0.3) a, b;\n")
    got = _arvak_operator(src)
    want = Operator(qiskit_qasm3.loads(src)).data
    assert np.allclose(got, want, atol=1e-10)


def test_broadcast_size_mismatch_is_rejected():
    with pytest.raises(Exception, match="broadcast"):
        arvak.from_qasm(f"{HDR}qubit[2] a;\nqubit[3] b;\ncx a, b;\n")


# ---------------------------------------------------------------------------
# Global phase through the QASM 2 bridge (Qrisp, Cirq).
# ---------------------------------------------------------------------------

PHASED_SRC = f"{HDR}qubit[1] q;\ngphase(0.7);\nh q[0];\nrz(0.3) q[0];\n"


def test_global_phase_reaches_qiskit_exactly():
    want = Operator(qiskit_qasm3.loads(PHASED_SRC)).data
    assert np.allclose(_arvak_operator(PHASED_SRC), want, atol=1e-12)


def test_global_phase_reaches_qrisp_exactly():
    pytest.importorskip("qrisp")
    from arvak.integrations.qrisp import arvak_to_qrisp

    want = Operator(qiskit_qasm3.loads(PHASED_SRC)).data
    got = arvak_to_qrisp(arvak.from_qasm(PHASED_SRC)).get_unitary()
    assert np.allclose(np.asarray(got, dtype=complex), want, atol=1e-6)


def test_global_phase_reaches_cirq_exactly():
    cirq = pytest.importorskip("cirq")
    from arvak.integrations.cirq import arvak_to_cirq

    want = Operator(qiskit_qasm3.loads(PHASED_SRC)).data
    got = cirq.unitary(arvak_to_cirq(arvak.from_qasm(PHASED_SRC)))
    assert np.allclose(got, want, atol=1e-10)


def test_qasm2_bridge_strips_gphase_and_reports_it():
    from arvak.integrations._qasm import qasm3_to_qasm2, split_global_phase

    text, phase = split_global_phase(arvak.to_qasm(arvak.from_qasm(PHASED_SRC)))
    assert "gphase" not in text
    assert phase == pytest.approx(0.7)
    assert "gphase" not in qasm3_to_qasm2(arvak.to_qasm(arvak.from_qasm(PHASED_SRC)))
    with pytest.raises(ValueError, match="gphase"):
        split_global_phase("OPENQASM 3.0;\ngphase(theta);\n")


# ---------------------------------------------------------------------------
# Python API robustness.
# ---------------------------------------------------------------------------

@pytest.mark.parametrize("edges", [[(0, 5)], [(7, 1)], [(1, 1)]])
def test_coupling_map_rejects_bad_edges_instead_of_aborting(edges):
    # Used to abort the interpreter (Rust index panic under panic="abort").
    with pytest.raises(ValueError):
        arvak.CouplingMap.from_edge_list(2, edges)


def test_version_matches_package_metadata():
    assert arvak.__version__ == importlib.metadata.version("arvak")


@pytest.mark.parametrize("level", [0, 1, 2, 3])
def test_measure_all_compiles_on_coupling_map(level):
    c = arvak.Circuit("m", 4)
    c.h(0)
    c.cx(0, 3)
    c.x(2)
    c.measure_all()
    out = arvak.compile(c, coupling_map=arvak.CouplingMap.linear(4),
                        basis_gates=arvak.BasisGates.iqm(), optimization_level=level)
    counts = arvak.run_sim(out, 4000)
    assert set(counts) <= {"0100", "1101"}, counts
    assert 1700 <= counts.get("1101", 0) <= 2300, counts


def test_identity_products_compile_away():
    src = f"{HDR}qubit[1] q;\nh q[0];\nh q[0];\n"
    for level in range(1, 4):
        out = arvak.to_qasm(arvak.compile(arvak.from_qasm(src), optimization_level=level))
        assert "ry(" not in out and "rz(" not in out, out


def test_sim_runs_sparse_wide_routed_circuit_quickly():
    """4 active qubits on a 20-qubit device with a SWAP behind a measurement
    used to simulate 4000 trajectories of 2^20 amplitudes (minutes)."""
    import time

    src = (f"{HDR}qubit[20] q;\nbit[2] c;\nh q[11];\ncx q[11], q[12];\n"
           "c[0] = measure q[11];\nswap q[11], q[13];\nc[1] = measure q[11];\n")
    start = time.perf_counter()
    counts = arvak.run_sim(arvak.from_qasm(src), 4000)
    assert time.perf_counter() - start < 5
    # c[1] reads q13's original |0>, so it is always 0.
    assert set(counts) <= {"00", "01"}
    assert 1700 <= counts.get("01", 0) <= 2300


def test_pulser_import_raises_instead_of_returning_empty_circuit():
    from arvak.integrations.pulser.converter import pulser_to_arvak

    class FakeSequence:
        def to_abstract_repr(self):
            return '{"register": [{"name": "q0"}, {"name": "q1"}]}'

    with pytest.raises(NotImplementedError):
        pulser_to_arvak(FakeSequence())
    with pytest.raises(TypeError):
        pulser_to_arvak(object())


@pytest.mark.parametrize("compile_fn", ["compile", "compile_with_layout"])
@pytest.mark.parametrize("level", [4, 7, 255])
def test_optimization_level_above_three_is_rejected(compile_fn, level):
    c = arvak.Circuit("t", num_qubits=2)
    c.h(0)
    c.cx(0, 1)
    with pytest.raises(ValueError, match="optimization_level"):
        getattr(arvak, compile_fn)(c, optimization_level=level)


@pytest.mark.parametrize("level", [0, 1, 2, 3])
def test_optimization_levels_zero_to_three_still_compile(level):
    c = arvak.Circuit("t", num_qubits=2)
    c.h(0)
    c.cx(0, 1)
    out = arvak.compile(c, optimization_level=level)
    assert Operator(arvak_to_qiskit(out)).equiv(Operator(arvak_to_qiskit(c)))
