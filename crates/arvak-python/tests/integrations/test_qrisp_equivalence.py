"""Oracle-equivalence tests for the Qrisp integration.

Qrisp's own simulator is the oracle throughout:

* unitary circuits: ``QuantumCircuit.get_unitary()`` of the original Qrisp
  circuit vs. the circuit after Qrisp -> Arvak -> Qrisp, equal up to global
  phase;
* measured circuits: exact Qrisp probabilities (``shots=None``) vs. Arvak's
  simulator counts (total-variation distance against the sampling null), or
  exact outcomes for deterministic circuits;
* high-level programs: ``get_measurement`` / ``multi_measurement`` on Qrisp's
  default backend vs. on ``ArvakBackendClient('sim')``.

Arvak -> Qrisp conversions of Arvak's own gate set are checked against
Qiskit's reading of the same OpenQASM (Qiskit is a Qrisp dependency).

Randomised tests are seeded (hypothesis with ``derandomize=True`` when
available, seeded loops otherwise) so failures reproduce.
"""

from __future__ import annotations

import math
import random
import warnings

import numpy as np
import pytest

qrisp = pytest.importorskip("qrisp")

import arvak
from arvak.integrations.qrisp import (
    ArvakBackendClient,
    ArvakProvider,
    arvak_to_qrisp,
    qrisp_to_arvak,
    qrisp_to_qasm3,
)
from arvak.integrations.qrisp import backend as backend_mod
from qrisp import QuantumCircuit

try:
    from hypothesis import given, settings
    from hypothesis import strategies as st

    HYPOTHESIS = True
except ImportError:  # pragma: no cover
    HYPOTHESIS = False

SHOTS = 4000
SEED = 20261221


# ---------------------------------------------------------------------------
# Oracle helpers
# ---------------------------------------------------------------------------


def _quiet():
    """Qrisp's simulator prints a progress bar; silence warnings only."""
    warnings.simplefilter("ignore")


def unitary(qc: QuantumCircuit) -> np.ndarray:
    return np.asarray(qc.get_unitary(), dtype=complex)


def equal_up_to_phase(u: np.ndarray, v: np.ndarray, atol: float = 1e-6) -> bool:
    if u.shape != v.shape:
        return False
    idx = np.argmax(np.abs(v))
    if abs(v.flat[idx]) < 1e-12:
        return np.allclose(u, v, atol=atol)
    phase = u.flat[idx] / v.flat[idx]
    if abs(abs(phase) - 1) > 1e-6:
        return False
    return np.allclose(u, v * phase, atol=atol)


def roundtrip(qc: QuantumCircuit) -> QuantumCircuit:
    return arvak_to_qrisp(qrisp_to_arvak(qc))


def assert_roundtrip_unitary(qc: QuantumCircuit, label: str = "") -> None:
    back = roundtrip(qc)
    assert back.num_qubits() == qc.num_qubits(), label
    assert equal_up_to_phase(unitary(back), unitary(qc)), (
        f"{label}: unitary changed by Qrisp -> Arvak -> Qrisp\n{qrisp_to_qasm3(qc)}"
    )


def exact_probs(qc: QuantumCircuit) -> dict[str, float]:
    """Exact outcome distribution from Qrisp's simulator (the oracle)."""
    from qrisp.interface import QrispSimulatorBackend

    res = QrispSimulatorBackend().run(qc.copy(), shots=None)
    return {k: float(v) for k, v in dict(res).items() if v > 1e-12}


def to_qrisp_keys(counts: dict, qc: QuantumCircuit) -> dict:
    """Project full-register keys (Qiskit convention, returned by Arvak and
    hardware backends) onto Qrisp-simulator keys, which contain only the
    *measured* clbits, highest clbit index leftmost."""
    m = len(qc.clbits)
    measured = sorted(
        {qc.clbits.index(ins.clbits[0]) for ins in qc.transpile().data
         if ins.op.name == "measure"},
        reverse=True,
    )
    out: dict = {}
    for key, value in counts.items():
        proj = "".join(key[m - 1 - j] for j in measured)
        out[proj] = out.get(proj, 0) + value
    return out


def arvak_probs(qc: QuantumCircuit, shots: int = SHOTS) -> dict[str, float]:
    counts = ArvakBackendClient("sim").run(qc, shots=shots)
    assert sum(counts.values()) == shots
    assert all(len(k) == len(qc.clbits) for k in counts)
    return {k: v / shots for k, v in to_qrisp_keys(counts, qc).items()}


def tvd(p: dict, q: dict) -> float:
    keys = set(p) | set(q)
    return 0.5 * sum(abs(p.get(k, 0.0) - q.get(k, 0.0)) for k in keys)


def tvd_bound(support: int, shots: int = SHOTS) -> float:
    """One-sample TVD null with generous slack; real bugs land at 0.3+."""
    return max(0.05, 2.0 * math.sqrt(max(support, 1) / (math.pi * shots)))


def assert_same_distribution(exact: dict, sampled: dict, label: str = "", shots: int = SHOTS):
    d = tvd(exact, sampled)
    bound = tvd_bound(len(set(exact) | set(sampled)), shots)
    assert d <= bound, f"{label}: tvd={d:.3f} > {bound:.3f}\nexact={exact}\nsampled={sampled}"


def measure_all(qc: QuantumCircuit) -> QuantumCircuit:
    out = qc.copy()
    for qb in out.qubits:
        out.measure(qb, out.add_clbit())
    return out


# ---------------------------------------------------------------------------
# Qrisp gate pool (every QuantumCircuit gate method)
# ---------------------------------------------------------------------------

def _angle(rng: random.Random) -> float:
    return rng.uniform(-2 * math.pi, 2 * math.pi)


# name -> (num_qubits, builder(qc, qubits, rng))
GATES = {
    "h": (1, lambda qc, q, r: qc.h(q[0])),
    "x": (1, lambda qc, q, r: qc.x(q[0])),
    "y": (1, lambda qc, q, r: qc.y(q[0])),
    "z": (1, lambda qc, q, r: qc.z(q[0])),
    "s": (1, lambda qc, q, r: qc.s(q[0])),
    "s_dg": (1, lambda qc, q, r: qc.s_dg(q[0])),
    "t": (1, lambda qc, q, r: qc.t(q[0])),
    "t_dg": (1, lambda qc, q, r: qc.t_dg(q[0])),
    "sx": (1, lambda qc, q, r: qc.sx(q[0])),
    "sx_dg": (1, lambda qc, q, r: qc.sx_dg(q[0])),
    "id": (1, lambda qc, q, r: qc.id(q[0])),
    "rx": (1, lambda qc, q, r: qc.rx(_angle(r), q[0])),
    "ry": (1, lambda qc, q, r: qc.ry(_angle(r), q[0])),
    "rz": (1, lambda qc, q, r: qc.rz(_angle(r), q[0])),
    "p": (1, lambda qc, q, r: qc.p(_angle(r), q[0])),
    "u3": (1, lambda qc, q, r: qc.u3(_angle(r), _angle(r), _angle(r), q[0])),
    "r": (1, lambda qc, q, r: qc.r(_angle(r), _angle(r), q[0])),
    "gphase": (1, lambda qc, q, r: qc.gphase(_angle(r), q[0])),
    "cx": (2, lambda qc, q, r: qc.cx(q[0], q[1])),
    "cy": (2, lambda qc, q, r: qc.cy(q[0], q[1])),
    "cz": (2, lambda qc, q, r: qc.cz(q[0], q[1])),
    "cp": (2, lambda qc, q, r: qc.cp(_angle(r), q[0], q[1])),
    "crx": (2, lambda qc, q, r: qc.crx(_angle(r), q[0], q[1])),
    "swap": (2, lambda qc, q, r: qc.swap(q[0], q[1])),
    "rxx": (2, lambda qc, q, r: qc.rxx(_angle(r), q[0], q[1])),
    "ryy": (2, lambda qc, q, r: qc.ryy(_angle(r), q[0], q[1])),
    "rzz": (2, lambda qc, q, r: qc.rzz(_angle(r), q[0], q[1])),
    "xxyy": (2, lambda qc, q, r: qc.xxyy(_angle(r), _angle(r), q[0], q[1])),
    "ccx": (3, lambda qc, q, r: qc.ccx(q[0], q[1], q[2])),
    "mcx3": (4, lambda qc, q, r: qc.mcx(q[:3], q[3])),
}
# Older Qrisp releases lack some gate methods (e.g. ``ryy`` before 0.9.x).
_METHOD = {"mcx3": "mcx", "s_dg": "s_dg"}
GATES = {k: v for k, v in GATES.items() if hasattr(QuantumCircuit, _METHOD.get(k, k))}


def random_qrisp_circuit(rng: random.Random, n: int, depth: int) -> QuantumCircuit:
    qc = QuantumCircuit(n)
    pool = [g for g, (k, _) in GATES.items() if k <= n]
    for _ in range(depth):
        name = rng.choice(pool)
        k, build = GATES[name]
        build(qc, rng.sample(range(n), k), rng)
    return qc


# ---------------------------------------------------------------------------
# 1. Qrisp -> Arvak -> Qrisp: every gate, random angles and placements
# ---------------------------------------------------------------------------


class TestGateCoverage:
    @pytest.mark.parametrize("name", sorted(GATES))
    @pytest.mark.parametrize("trial", range(3))
    def test_gate_roundtrip_unitary(self, name, trial):
        _quiet()
        k, build = GATES[name]
        n = max(k, 2) + 1
        rng = random.Random(SEED + 31 * trial + hash(name) % 1000)
        qc = QuantumCircuit(n)
        build(qc, rng.sample(range(n), k), rng)
        assert_roundtrip_unitary(qc, f"{name} trial {trial}")

    @pytest.mark.parametrize("name", sorted(GATES))
    def test_gate_inverse_roundtrip_unitary(self, name):
        """Inverse gates (``*_dg`` variants, negated params) convert too."""
        _quiet()
        k, build = GATES[name]
        n = max(k, 2)
        rng = random.Random(SEED + 7)
        inner = QuantumCircuit(n)
        build(inner, list(range(k)), rng)
        qc = QuantumCircuit(n)
        qc.append(inner.to_gate("blk").inverse(), qc.qubits)
        assert_roundtrip_unitary(qc, f"inverse {name}")

    def test_r_gate_follows_qrisp_simulator_semantics(self):
        """Qrisp simulates ``r(theta, phi)`` as ``U3(-theta, phi, -phi)``
        while its own QASM/Qiskit export uses Qiskit's ``RGate(theta, phi)``
        (a different unitary). Arvak must run what Qrisp's simulator runs."""
        _quiet()
        qc = QuantumCircuit(1)
        qc.r(0.37, 1.1, 0)
        assert_roundtrip_unitary(qc, "r")
        assert "U(-0.37, 1.1, -1.1)" in qrisp_to_qasm3(qc)

    def test_r_gate_measured_distribution(self):
        """r(theta, phi) followed by h: the distribution depends on phi."""
        _quiet()
        qc = QuantumCircuit(1, 1)
        qc.r(math.pi / 2, 0.0, 0)
        qc.s(0)
        qc.h(0)
        qc.measure(0, 0)
        assert_same_distribution(exact_probs(qc), arvak_probs(qc), "r-phase")

    def test_prx_gate_and_inverse(self):
        _quiet()
        from qrisp.circuit import PRXGate

        qc = QuantumCircuit(2)
        qc.append(PRXGate(0.3, 0.4), [0])
        qc.append(PRXGate(-1.2, 2.2).inverse(), [1])
        qc.cx(0, 1)
        assert_roundtrip_unitary(qc, "prx")

    def test_unitary_method_gate(self):
        """Gates built from an arbitrary 2x2 unitary (U3 with phase)."""
        _quiet()
        rng = np.random.default_rng(SEED)
        m = rng.normal(size=(2, 2)) + 1j * rng.normal(size=(2, 2))
        u, _ = np.linalg.qr(m)
        qc = QuantumCircuit(2)
        qc.unitary(u, 1)
        qc.cx(1, 0)
        assert_roundtrip_unitary(qc, "unitary")

    def test_composite_gate_is_flattened(self):
        _quiet()
        inner = QuantumCircuit(3)
        inner.h(0)
        inner.ccx(0, 1, 2)
        inner.rzz(0.4, 1, 2)
        gate = inner.to_gate("my_block")
        outer = QuantumCircuit(4)
        outer.append(gate, [3, 1, 0])
        outer.append(gate.inverse(), [0, 2, 1])
        src = qrisp_to_qasm3(outer)
        assert "my_block" not in src
        assert_roundtrip_unitary(outer, "composite")

    def test_controlled_composite_gate(self):
        _quiet()
        inner = QuantumCircuit(2)
        inner.h(0)
        inner.cx(0, 1)
        inner.rz(0.7, 1)
        qc = QuantumCircuit(4)
        qc.append(inner.to_gate("blk").control(2), [0, 1, 2, 3])
        assert_roundtrip_unitary(qc, "controlled composite")

    def test_gphase_survives_into_arvak_qasm(self):
        _quiet()
        qc = QuantumCircuit(1)
        qc.h(0)
        qc.gphase(0.25, 0)
        qc.gphase(-0.5, 0)
        src = qrisp_to_qasm3(qc)
        assert "gphase(0.25);" in src and "gphase(-0.5);" in src
        assert qrisp_to_arvak(qc).num_qubits == 1

    def test_multiple_distinct_global_phases(self):
        """Regression: the QASM 2.0 path emitted ``gphase_<id>`` gate
        definitions that Arvak rejected ('Unknown gate')."""
        _quiet()
        qc = QuantumCircuit(4, 2)
        qc.xxyy(0.3, 0.2, 0, 1)
        qc.mcx([0, 1, 2], 3)
        qc.gphase(0.3, 0)
        qc.measure([0, 1], [0, 1])
        arvak_circuit = qrisp_to_arvak(qc)
        assert arvak_circuit.num_qubits == 4
        assert_same_distribution(exact_probs(qc), arvak_probs(qc), "gphase mix")


# ---------------------------------------------------------------------------
# 2. Arvak -> Qrisp: every Arvak gate vs. Qiskit's reading of the QASM
# ---------------------------------------------------------------------------

_ARVAK_GATES = [
    "h q[{0}];", "x q[{0}];", "y q[{0}];", "z q[{0}];", "s q[{0}];",
    "sdg q[{0}];", "t q[{0}];", "tdg q[{0}];", "sx q[{0}];", "sxdg q[{0}];",
    "rx({a}) q[{0}];", "ry({a}) q[{0}];", "rz({a}) q[{0}];", "p({a}) q[{0}];",
    "U({a}, {b}, {c}) q[{0}];", "prx({a}, {b}) q[{0}];",
    "cx q[{0}], q[{1}];", "cy q[{0}], q[{1}];", "cz q[{0}], q[{1}];",
    "ch q[{0}], q[{1}];", "swap q[{0}], q[{1}];", "iswap q[{0}], q[{1}];",
    "ecr q[{0}], q[{1}];", "crx({a}) q[{0}], q[{1}];", "cry({a}) q[{0}], q[{1}];",
    "crz({a}) q[{0}], q[{1}];", "cp({a}) q[{0}], q[{1}];",
    "rxx({a}) q[{0}], q[{1}];", "ryy({a}) q[{0}], q[{1}];",
    "rzz({a}) q[{0}], q[{1}];",
    "ccx q[{0}], q[{1}], q[{2}];", "cswap q[{0}], q[{1}], q[{2}];",
]

# Reference definitions for Qiskit (iswap/ecr/prx are not in stdgates.inc).
_QISKIT_PRELUDE = """OPENQASM 3.0;
include "stdgates.inc";
gate prx(a, b) q { rz(-b) q; rx(a) q; rz(b) q; }
gate sxdg a { h a; sdg a; h a; }
gate iswap a, b { s a; s b; h a; cx a, b; cx b, a; h b; }
gate rzx_(t) a, b { h b; cx a, b; rz(t) b; cx a, b; h b; }
gate ecr a, b { rzx_(pi/4) a, b; x a; rzx_(-pi/4) a, b; }
gate rxx(t) a, b { h a; h b; cx a, b; rz(t) b; cx a, b; h a; h b; }
gate ryy(t) a, b { rx(pi/2) a; rx(pi/2) b; cx a, b; rz(t) b; cx a, b; rx(-pi/2) a; rx(-pi/2) b; }
gate rzz(t) a, b { cx a, b; rz(t) b; cx a, b; }
"""


def _gate_arity(template: str) -> int:
    return 3 if "{2}" in template else 2 if "{1}" in template else 1


def _qiskit_reference_unitary(body: str, n: int) -> np.ndarray:
    qiskit_qasm3 = pytest.importorskip("qiskit.qasm3")
    from qiskit.quantum_info import Operator

    src = _QISKIT_PRELUDE + f"qubit[{n}] q;\n" + body
    # Qrisp orders the unitary with qubit 0 most significant.
    return Operator(qiskit_qasm3.loads(src)).reverse_qargs().data


def _random_arvak_body(rng: random.Random, n: int, depth: int) -> str:
    lines = []
    pool = [g for g in _ARVAK_GATES if _gate_arity(g) <= n]
    for _ in range(depth):
        g = rng.choice(pool)
        qs = rng.sample(range(n), _gate_arity(g))
        lines.append(g.format(*qs, a=round(_angle(rng), 6), b=round(_angle(rng), 6),
                              c=round(_angle(rng), 6)))
    return "\n".join(lines) + "\n"


class TestArvakToQrisp:
    @pytest.mark.parametrize("template", _ARVAK_GATES)
    def test_arvak_gate_to_qrisp(self, template):
        _quiet()
        n = 3
        rng = random.Random(SEED + len(template))
        qs = rng.sample(range(n), _gate_arity(template))
        body = template.format(*qs, a=0.37, b=-1.3, c=2.1) + "\n"
        circuit = arvak.from_qasm(f"OPENQASM 3.0;\nqubit[{n}] q;\n{body}")
        qc = arvak_to_qrisp(circuit)
        assert equal_up_to_phase(unitary(qc), _qiskit_reference_unitary(body, n)), body

    @pytest.mark.parametrize("case", range(15))
    def test_random_arvak_circuits_to_qrisp(self, case):
        _quiet()
        rng = random.Random(SEED + 1000 + case)
        n = rng.randint(1, 4)
        body = _random_arvak_body(rng, n, rng.randint(1, 25))
        circuit = arvak.from_qasm(f"OPENQASM 3.0;\nqubit[{n}] q;\n{body}")
        qc = arvak_to_qrisp(circuit)
        assert equal_up_to_phase(unitary(qc), _qiskit_reference_unitary(body, n)), body
        # and back again: Arvak -> Qrisp -> Arvak -> Qrisp is stable
        assert equal_up_to_phase(unitary(roundtrip(qc)), unitary(qc)), body

    def test_builtin_circuits(self):
        _quiet()
        for circuit, n in [(arvak.Circuit.bell(), 2), (arvak.Circuit.ghz(5), 5),
                           (arvak.Circuit.qft(4), 4)]:
            qc = arvak_to_qrisp(circuit)
            assert qc.num_qubits() == n
            # bell/ghz measure; compare distributions with Arvak's own sim
            if circuit.num_clbits:
                exact = exact_probs(qc)
                counts = arvak.run_sim(circuit, SHOTS)
                assert_same_distribution(
                    exact, {k: v / SHOTS for k, v in counts.items()}, f"builtin {n}"
                )

    def test_measure_reset_barrier_preserved(self):
        _quiet()
        circuit = arvak.from_qasm(
            "OPENQASM 3.0;\nqubit[3] q;\nbit[3] c;\n"
            "x q[0];\nbarrier q[0], q[1], q[2];\nreset q[1];\n"
            "c[2] = measure q[0];\nc[0] = measure q[2];\n"
        )
        qc = arvak_to_qrisp(circuit)
        names = [ins.op.name for ins in qc.data]
        assert "barrier" in names and "reset" in names and names.count("measure") == 2
        # Qrisp's simulator keys only the measured clbits (c[2], c[0]).
        assert exact_probs(qc) == {"10": 1.0}


# ---------------------------------------------------------------------------
# 3. Multi-controlled gates, control states and ancilla methods
# ---------------------------------------------------------------------------


class TestMultiControlled:
    @pytest.mark.parametrize("method", ["gray", "gray_pt", "gray_pt_inv", "auto"])
    @pytest.mark.parametrize("n_ctrl", [1, 2, 3, 4, 5])
    def test_mcx_methods(self, method, n_ctrl):
        _quiet()
        qc = QuantumCircuit(n_ctrl + 1)
        qc.mcx(list(range(n_ctrl)), n_ctrl, method=method)
        if method in ("gray_pt", "gray_pt_inv") and n_ctrl > 1:
            # phase-tolerant variants are only equal on the computational
            # basis: compare classical action instead of the unitary.
            u, v = unitary(roundtrip(qc)), unitary(qc)
            assert np.allclose(np.abs(u), np.abs(v), atol=1e-6)
        else:
            assert_roundtrip_unitary(qc, f"mcx {method} {n_ctrl}")

    @pytest.mark.parametrize("n_ctrl", [1, 2, 3, 4])
    def test_mcx_ctrl_states(self, n_ctrl):
        _quiet()
        rng = random.Random(SEED + n_ctrl)
        for _ in range(3):
            state = "".join(rng.choice("01") for _ in range(n_ctrl))
            qc = QuantumCircuit(n_ctrl + 1)
            qc.mcx(list(range(n_ctrl)), n_ctrl, ctrl_state=state)
            assert_roundtrip_unitary(qc, f"mcx ctrl_state={state}")

    def test_mcx_gidney_with_ancilla_logic(self):
        _quiet()
        qc = QuantumCircuit(3)
        qc.mcx([0, 1], 2, method="gidney")
        u, v = unitary(roundtrip(qc)), unitary(qc)
        assert np.allclose(np.abs(u), np.abs(v), atol=1e-6)

    @pytest.mark.parametrize("gate", ["h", "rx", "ry", "p", "u3", "sx", "z"])
    @pytest.mark.parametrize("n_ctrl", [1, 2, 3])
    def test_controlled_single_qubit_gates(self, gate, n_ctrl):
        _quiet()
        from qrisp.circuit import HGate, PGate, RXGate, RYGate, SXGate, U3Gate, ZGate

        base = {
            "h": HGate(), "rx": RXGate(0.7), "ry": RYGate(-1.1), "p": PGate(0.4),
            "u3": U3Gate(0.3, -0.8, 1.9), "sx": SXGate(), "z": ZGate(),
        }[gate]
        rng = random.Random(SEED + n_ctrl)
        state = "".join(rng.choice("01") for _ in range(n_ctrl))
        qc = QuantumCircuit(n_ctrl + 1)
        qc.append(base.control(n_ctrl, ctrl_state=state), list(range(n_ctrl + 1)))
        assert_roundtrip_unitary(qc, f"c{n_ctrl}-{gate} state={state}")

    def test_mcx_toggles_target_on_basis_states(self):
        """Exact-outcome check of a 4-control Toffoli through Arvak's sim."""
        _quiet()
        for value in range(16):
            qc = QuantumCircuit(5, 5)
            for i in range(4):
                if value >> i & 1:
                    qc.x(i)
            qc.mcx([0, 1, 2, 3], 4)
            qc.measure(list(range(5)), list(range(5)))
            counts = ArvakBackendClient("sim").run(qc, shots=20)
            expected_target = 1 if value == 15 else 0
            expected = format(expected_target << 4 | value, "05b")
            assert counts == {expected: 20}, (value, counts)


# ---------------------------------------------------------------------------
# 4. Randomised (property-style) circuits
# ---------------------------------------------------------------------------


def _check_random_unitary(seed: int) -> None:
    _quiet()
    rng = random.Random(seed)
    n = rng.randint(1, 5)
    qc = random_qrisp_circuit(rng, n, rng.randint(0, 30))
    assert_roundtrip_unitary(qc, f"seed={seed}")


def _check_random_measured(seed: int) -> None:
    _quiet()
    rng = random.Random(seed)
    n = rng.randint(1, 5)
    qc = measure_all(random_qrisp_circuit(rng, n, rng.randint(1, 20)))
    assert_same_distribution(exact_probs(qc), arvak_probs(qc), f"seed={seed}")


if HYPOTHESIS:

    class TestRandomisedHypothesis:
        @settings(max_examples=60, deadline=None, derandomize=True)
        @given(seed=st.integers(min_value=0, max_value=2**31 - 1))
        def test_random_unitary_roundtrip(self, seed):
            _check_random_unitary(seed)

        @settings(max_examples=30, deadline=None, derandomize=True)
        @given(seed=st.integers(min_value=0, max_value=2**31 - 1))
        def test_random_measured_distribution(self, seed):
            _check_random_measured(seed)


class TestRandomisedSeeded:
    @pytest.mark.parametrize("seed", [SEED + i for i in range(25)])
    def test_random_unitary_roundtrip(self, seed):
        _check_random_unitary(seed)

    @pytest.mark.parametrize("seed", [SEED + 500 + i for i in range(12)])
    def test_random_measured_distribution(self, seed):
        _check_random_measured(seed)


# ---------------------------------------------------------------------------
# 5. Measurements, classical registers, bit ordering
# ---------------------------------------------------------------------------


class TestMeasurementSemantics:
    @pytest.mark.parametrize("case", range(20))
    def test_permuted_clbits_deterministic(self, case):
        """Random basis state, measured into a random clbit permutation with
        extra unmeasured clbits: exact match with Qrisp's simulator."""
        _quiet()
        rng = random.Random(SEED + 2000 + case)
        n = rng.randint(1, 6)
        m = n + rng.randint(0, 3)
        qc = QuantumCircuit(n, m)
        for i in range(n):
            if rng.random() < 0.5:
                qc.x(i)
        measured = rng.sample(range(n), rng.randint(1, n))
        targets = rng.sample(range(m), len(measured))
        for q, c in zip(measured, targets):
            qc.measure(q, c)
        expected = exact_probs(qc)
        assert len(expected) == 1
        counts = ArvakBackendClient("sim").run(qc, shots=50)
        # Arvak returns the full classical register (unmeasured bits = 0) ...
        assert len(counts) == 1 and len(next(iter(counts))) == m
        assert all(next(iter(counts))[m - 1 - j] == "0" for j in set(range(m)) - set(targets))
        # ... whose measured bits equal Qrisp's simulator outcome.
        assert to_qrisp_keys(counts, qc) == {next(iter(expected)): 50}

    def test_clbit_zero_is_rightmost(self):
        _quiet()
        qc = QuantumCircuit(2, 2)
        qc.x(0)
        qc.measure([0, 1], [0, 1])
        assert ArvakBackendClient("sim").run(qc, shots=10) == {"01": 10}

    def test_same_qubit_measured_twice_into_two_clbits(self):
        _quiet()
        qc = QuantumCircuit(1, 2)
        qc.x(0)
        qc.measure(0, 0)
        qc.measure(0, 1)
        counts = ArvakBackendClient("sim").run(qc, shots=10)
        assert counts == {"11": 10}
        assert to_qrisp_keys(counts, qc) == exact_counts(qc, 10)

    def test_no_measurement_returns_zero_clbits(self):
        _quiet()
        qc = QuantumCircuit(2)
        qc.x(0)
        assert ArvakBackendClient("sim").run(qc, shots=7) == {"": 7}
        qc2 = QuantumCircuit(2, 3)
        qc2.x(0)
        assert ArvakBackendClient("sim").run(qc2, shots=7) == {"000": 7}

    def test_reset_then_measure(self):
        _quiet()
        qc = QuantumCircuit(2, 2)
        qc.x(0)
        qc.h(1)
        qc.reset(0)
        qc.reset(1)
        qc.measure([0, 1], [0, 1])
        assert ArvakBackendClient("sim").run(qc, shots=30) == {"00": 30}

    def test_measure_then_gate_on_other_qubit(self):
        _quiet()
        qc = QuantumCircuit(2, 2)
        qc.x(0)
        qc.measure(0, 0)
        qc.cx(0, 1)
        qc.measure(1, 1)
        assert ArvakBackendClient("sim").run(qc, shots=10) == {"11": 10}

    @pytest.mark.xfail(
        strict=True,
        reason="core: simulator reads mid-circuit measurements from the final "
        "state (adapters/arvak-adapter-sim clbit_readout)",
    )
    def test_mid_circuit_measure_then_reset(self):
        _quiet()
        qc = QuantumCircuit(1, 2)
        qc.x(0)
        qc.measure(0, 0)
        qc.reset(0)
        qc.measure(0, 1)
        assert exact_probs(qc) == {"01": 1.0}
        assert ArvakBackendClient("sim").run(qc, shots=10) == {"01": 10}

    @pytest.mark.xfail(
        strict=True,
        reason="core: simulator reads mid-circuit measurements from the final "
        "state (adapters/arvak-adapter-sim clbit_readout)",
    )
    def test_mid_circuit_measure_then_flip(self):
        _quiet()
        qc = QuantumCircuit(1, 2)
        qc.x(0)
        qc.measure(0, 0)
        qc.x(0)
        qc.measure(0, 1)
        assert exact_probs(qc) == {"01": 1.0}
        assert ArvakBackendClient("sim").run(qc, shots=10) == {"01": 10}

    @pytest.mark.xfail(
        strict=True,
        reason="core: simulator reads mid-circuit measurements from the final "
        "state (adapters/arvak-adapter-sim clbit_readout)",
    )
    def test_mid_circuit_measure_collapses_superposition(self):
        """h; measure -> c0; h; measure -> c1 gives uniform 4 outcomes."""
        _quiet()
        qc = QuantumCircuit(1, 2)
        qc.h(0)
        qc.measure(0, 0)
        qc.h(0)
        qc.measure(0, 1)
        assert_same_distribution(exact_probs(qc), arvak_probs(qc), "mid-circuit collapse")

    def test_classically_controlled_op_rejected(self):
        _quiet()
        from qrisp.circuit import XGate

        qc = QuantumCircuit(2, 1)
        qc.measure(0, 0)
        qc.append(XGate().c_if(), [1], [0])
        with pytest.raises(NotImplementedError, match="feed-forward"):
            qrisp_to_qasm3(qc)


def exact_counts(qc: QuantumCircuit, shots: int) -> dict[str, int]:
    probs = exact_probs(qc)
    assert len(probs) == 1, probs
    return {next(iter(probs)): shots}


# ---------------------------------------------------------------------------
# 6. Barriers (regression target for #59: SabreRouting barriers >= 3 qubits)
# ---------------------------------------------------------------------------


class TestBarriers:
    def test_barrier_emitted(self):
        _quiet()
        qc = QuantumCircuit(4)
        qc.h(0)
        qc.barrier([0, 1, 2])
        qc.barrier(qc.qubits)
        src = qrisp_to_qasm3(qc)
        assert "barrier q[0], q[1], q[2];" in src
        assert "barrier q[0], q[1], q[2], q[3];" in src

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_wide_barrier_then_single_qubit_ops_routed(self, level):
        """Issue #59: ops behind a >= 3-qubit barrier must survive routing."""
        _quiet()
        qc = QuantumCircuit(4, 4)
        qc.h(0)
        qc.cx(0, 3)
        qc.barrier(qc.qubits)
        qc.x(1)
        qc.x(2)
        qc.barrier([1, 2, 3])
        qc.z(3)
        qc.measure(list(range(4)), list(range(4)))
        compiled = arvak.compile(
            qrisp_to_arvak(qc), coupling_map=arvak.CouplingMap.linear(4),
            basis_gates=arvak.BasisGates.iqm(), optimization_level=level,
        )
        assert exact_probs(arvak_to_qrisp(compiled)) == pytest.approx(exact_probs(qc))


# ---------------------------------------------------------------------------
# 7. Edge-case shapes
# ---------------------------------------------------------------------------


class TestShapes:
    def test_empty_circuit(self):
        _quiet()
        qc = QuantumCircuit(0)
        circuit = qrisp_to_arvak(qc)
        assert circuit.num_qubits == 0
        assert ArvakBackendClient("sim").run(qc, shots=5) == {"": 5}

    def test_idle_qubits_kept(self):
        _quiet()
        qc = QuantumCircuit(5, 1)
        qc.x(4)
        qc.measure(4, 0)
        circuit = qrisp_to_arvak(qc)
        assert circuit.num_qubits == 5 and circuit.num_clbits == 1
        assert ArvakBackendClient("sim").run(qc, shots=10) == {"1": 10}

    def test_single_qubit_measured(self):
        _quiet()
        qc = QuantumCircuit(1, 1)
        qc.ry(1.234, 0)
        qc.measure(0, 0)
        assert_same_distribution(exact_probs(qc), arvak_probs(qc), "1q ry")

    def test_wide_ghz_20_qubits(self):
        _quiet()
        n = 20
        qc = QuantumCircuit(n, n)
        qc.h(0)
        for i in range(n - 1):
            qc.cx(i, i + 1)
        qc.measure(list(range(n)), list(range(n)))
        counts = ArvakBackendClient("sim").run(qc, shots=1000)
        assert set(counts) <= {"0" * n, "1" * n}
        assert sum(counts.values()) == 1000
        assert min(counts.values()) > 350

    def test_conversion_beyond_simulator_limit(self):
        _quiet()
        n = 40
        qc = QuantumCircuit(n, n)
        for i in range(n - 1):
            qc.cx(i, i + 1)
        qc.measure(list(range(n)), list(range(n)))
        circuit = qrisp_to_arvak(qc)
        assert circuit.num_qubits == n and circuit.num_clbits == n
        with pytest.raises(RuntimeError, match="20"):
            ArvakBackendClient("sim").run(qc, shots=10)

    def test_symbolic_parameters_convert(self):
        _quiet()
        import sympy

        theta, phi = sympy.symbols("theta phi")
        qc = QuantumCircuit(2)
        qc.rx(theta, 0)
        qc.p(2 * phi + 1, 1)
        qc.cx(0, 1)
        src = qrisp_to_qasm3(qc)
        assert "theta" in src and "phi" in src
        assert qrisp_to_arvak(qc).num_qubits == 2

    def test_non_finite_parameter_rejected(self):
        _quiet()
        qc = QuantumCircuit(1)
        qc.rx(float("nan"), 0)
        with pytest.raises(ValueError, match="Non-finite"):
            qrisp_to_qasm3(qc)

    def test_rejects_non_circuit(self):
        with pytest.raises(TypeError):
            qrisp_to_qasm3("OPENQASM 2.0;")

    def test_accepts_session_and_variable(self):
        _quiet()
        from qrisp import QuantumVariable, cx, h

        qv = QuantumVariable(3)
        h(qv[0])
        cx(qv[0], qv[1])
        a = qrisp_to_arvak(qv)
        b = qrisp_to_arvak(qv.qs)
        assert a.num_qubits == b.num_qubits >= 3


# ---------------------------------------------------------------------------
# 8. Compilation with coupling maps, optimisation levels 0-3
# ---------------------------------------------------------------------------


def _grid_edges(rows: int, cols: int) -> list[tuple[int, int]]:
    edges = []
    for r in range(rows):
        for c in range(cols):
            i = r * cols + c
            if c + 1 < cols:
                edges.append((i, i + 1))
            if r + 1 < rows:
                edges.append((i, i + cols))
    return edges


# IQM Garnet (20 qubits, square lattice), 0-indexed.
GARNET_EDGES = [
    (0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9),
    (5, 6), (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10),
    (9, 14), (10, 11), (10, 15), (11, 16), (12, 13), (13, 14), (13, 17),
    (14, 15), (14, 18), (15, 16), (15, 19), (16, 19)
]

# IBM Falcon heavy-hex (27 qubits).
HEAVY_HEX_EDGES = [
    (0, 1), (1, 2), (1, 4), (2, 3), (3, 5), (4, 7), (5, 8), (6, 7), (7, 10),
    (8, 9), (8, 11), (10, 12), (11, 14), (12, 13), (12, 15), (13, 14),
    (14, 16), (15, 18), (16, 19), (17, 18), (18, 21), (19, 20), (19, 22),
    (21, 23), (22, 25), (23, 24), (24, 25), (25, 26),
]

TOPOLOGIES = {
    "linear5": (5, [(i, i + 1) for i in range(4)]),
    "grid3x3": (9, _grid_edges(3, 3)),
    "garnet20": (20, GARNET_EDGES),
    "heavyhex27": (27, HEAVY_HEX_EDGES),
}


def _compile(qc: QuantumCircuit, topology: str, level: int, basis: str):
    n, edges = TOPOLOGIES[topology]
    return arvak.compile(
        qrisp_to_arvak(qc),
        coupling_map=arvak.CouplingMap.from_edge_list(n, edges),
        basis_gates=getattr(arvak.BasisGates, basis)(),
        optimization_level=level,
    )


def _has_post_measurement_ops(qasm: str) -> bool:
    """True if any physical qubit is acted on after being measured."""
    import re

    measured: set[str] = set()
    for line in qasm.splitlines():
        m = re.match(r"\s*\w+\[\d+\]\s*=\s*measure\s+(q\[\d+\])", line)
        if m:
            measured.add(m.group(1))
            continue
        if line.lstrip().startswith(("gate ", "barrier")):
            continue
        if measured & set(re.findall(r"q\[\d+\]", line)):
            return True
    return False


class TestCompile:
    @pytest.mark.parametrize("topology", sorted(TOPOLOGIES))
    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_random_circuit_compiled_matches_oracle(self, topology, level):
        """Exact Qrisp probabilities of the compiled circuit equal those of
        the input (measurements absorb the final layout permutation)."""
        _quiet()
        rng = random.Random(SEED + 3000 + level + 10 * len(topology))
        n = rng.randint(3, 5)
        qc = measure_all(random_qrisp_circuit(rng, n, 18))
        basis = "iqm" if topology in ("garnet20", "grid3x3") else "ibm"
        compiled = _compile(qc, topology, level, basis)
        exact = exact_probs(qc)
        got = exact_probs(arvak_to_qrisp(compiled))
        keys = set(exact) | set(got)
        assert all(abs(exact.get(k, 0) - got.get(k, 0)) < 1e-6 for k in keys), (
            f"{topology} o{level}: {exact} vs {got}"
        )

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_compiled_runs_on_arvak_sim(self, level):
        _quiet()
        rng = random.Random(SEED + 4000 + level)
        qc = measure_all(random_qrisp_circuit(rng, 4, 15))
        compiled = _compile(qc, "garnet20", level, "iqm")
        if _has_post_measurement_ops(arvak.to_qasm(compiled)):
            pytest.xfail("core: simulator reads mid-circuit measurements from the "
                         "final state (see test_terminal_measurements_compiled_on_arvak_sim)")
        counts = arvak.run_sim(compiled, SHOTS)
        assert_same_distribution(
            exact_probs(qc), {k: v / SHOTS for k, v in counts.items()}, f"garnet o{level}"
        )

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_terminal_measurements_compiled_is_correct(self, level):
        """The router hoists ``measure q[1]`` and then swaps another qubit's
        state through q[1]. The compiled circuit itself is correct (Qrisp's
        simulator agrees) ..."""
        _quiet()
        qc = QuantumCircuit(3, 3)
        qc.x(2)
        qc.cx(2, 0)
        qc.measure([0, 1, 2], [0, 1, 2])
        compiled = arvak.compile(
            qrisp_to_arvak(qc), coupling_map=arvak.CouplingMap.linear(3),
            basis_gates=arvak.BasisGates.iqm(), optimization_level=level,
        )
        assert exact_probs(arvak_to_qrisp(compiled)) == {"101": 1.0}

    @pytest.mark.xfail(
        strict=True,
        reason="core: simulator reads mid-circuit measurements from the final "
        "state; routing reuses measured qubits as SWAP intermediaries",
    )
    def test_terminal_measurements_compiled_on_arvak_sim(self):
        """... but Arvak's simulator reads c[1] from the *final* state of the
        physical qubit, i.e. after the SWAP, and reports '111'."""
        _quiet()
        qc = QuantumCircuit(3, 3)
        qc.x(2)
        qc.cx(2, 0)
        qc.measure([0, 1, 2], [0, 1, 2])
        compiled = arvak.compile(
            qrisp_to_arvak(qc), coupling_map=arvak.CouplingMap.linear(3),
            basis_gates=arvak.BasisGates.iqm(), optimization_level=0,
        )
        assert arvak.run_sim(compiled, 50) == {"101": 50}

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_quantum_float_adder_compiled(self, level):
        _quiet()
        from qrisp import QuantumFloat

        a = QuantumFloat(2)
        a[:] = 2
        b = QuantumFloat(2)
        b[:] = 1
        c = a + b
        qc = c.qs.compile()
        for qb in c.reg:
            qc.measure(qb, qc.add_clbit())
        compiled = _compile(qc, "grid3x3", level, "iqm") if qc.num_qubits() <= 9 else None
        if compiled is None:
            pytest.skip("adder needs more than 9 qubits")
        assert exact_probs(arvak_to_qrisp(compiled)) == pytest.approx(exact_probs(qc))


# ---------------------------------------------------------------------------
# 9. High-level Qrisp programs: get_measurement through Arvak vs. Qrisp
# ---------------------------------------------------------------------------


@pytest.fixture
def arvak_sim():
    backend = ArvakBackendClient("sim")
    backend.update_options(shots=SHOTS)
    return backend


def _decoded_tvd(native: dict, via_arvak: dict) -> float:
    keys = set(native) | set(via_arvak)
    return 0.5 * sum(abs(native.get(k, 0) - via_arvak.get(k, 0)) for k in keys)


def _assert_program(program, backend, label):
    _quiet()
    native = dict(program(None))
    via_arvak = dict(program(backend))
    d = _decoded_tvd(native, via_arvak)
    bound = tvd_bound(len(set(native) | set(via_arvak)))
    assert d <= bound, f"{label}: tvd={d:.3f}\nqrisp={native}\narvak={via_arvak}"
    if len(native) == 1:
        assert via_arvak == native, label


class TestHighLevelPrograms:
    def test_quantum_float_arithmetic(self, arvak_sim):
        from qrisp import QuantumFloat

        def add(be):
            a = QuantumFloat(3)
            a[:] = 3
            b = QuantumFloat(3)
            b[:] = 4
            return (a + b).get_measurement(backend=be)

        def mul(be):
            a = QuantumFloat(3)
            a[:] = 3
            b = QuantumFloat(3)
            b[:] = 2
            return (a * b).get_measurement(backend=be)

        def signed(be):
            a = QuantumFloat(3, signed=True)
            a[:] = -3
            b = QuantumFloat(3, -1, signed=True)
            b[:] = 1.5
            return (a + b).get_measurement(backend=be)

        _assert_program(add, arvak_sim, "add")
        _assert_program(mul, arvak_sim, "mul")
        _assert_program(signed, arvak_sim, "signed fractional add")

    def test_superposition_arithmetic(self, arvak_sim):
        from qrisp import QuantumFloat, h

        def prog(be):
            a = QuantumFloat(3)
            h(a)
            return (a + 1).get_measurement(backend=be)

        _assert_program(prog, arvak_sim, "uniform + 1")

    def test_multi_measurement_uses_measurement_result(self, arvak_sim):
        """multi_measurement reads MeasurementResult internals; Arvak's
        result type must satisfy them."""
        from qrisp import QuantumFloat, h, multi_measurement

        def prog(be):
            a = QuantumFloat(2)
            h(a)
            b = QuantumFloat(2)
            b[:] = 1
            c = a + b
            return multi_measurement([a, c], backend=be)

        _assert_program(prog, arvak_sim, "multi_measurement")

    def test_condition_environment(self, arvak_sim):
        from qrisp import QuantumBool, QuantumFloat, h, multi_measurement, x

        def prog(be):
            a = QuantumFloat(2)
            h(a)
            r = QuantumBool()
            with a == 2:
                x(r)
            return multi_measurement([a, r], backend=be)

        _assert_program(prog, arvak_sim, "with a == 2")

    def test_comparison_and_uncomputation(self, arvak_sim):
        from qrisp import QuantumFloat, h, multi_measurement

        def prog(be):
            a = QuantumFloat(3)
            h(a)
            r = a < 3
            return multi_measurement([a, r], backend=be)

        _assert_program(prog, arvak_sim, "a < 3")

    def test_auto_uncompute(self, arvak_sim):
        from qrisp import QuantumBool, auto_uncompute, h, mcx, multi_measurement, x

        @auto_uncompute
        def and3(a, b, c):
            t = QuantumBool()
            mcx([a, b, c], t)
            return t

        def prog(be):
            a, b, c = QuantumBool(), QuantumBool(), QuantumBool()
            h(a)
            h(b)
            x(c)
            r = and3(a, b, c)
            return multi_measurement([a, b, r], backend=be)

        _assert_program(prog, arvak_sim, "auto_uncompute")

    def test_explicit_uncompute_and_ancilla_reuse(self, arvak_sim):
        from qrisp import QuantumBool, QuantumFloat, cx, h, mcx, multi_measurement

        def prog(be):
            a = QuantumFloat(3)
            h(a)
            out = QuantumBool()
            for _ in range(2):  # allocate/uncompute twice -> qubit recycling
                anc = QuantumBool()
                mcx(a[:2], anc)
                cx(anc, out)
                anc.uncompute()
            return multi_measurement([a, out], backend=be)

        _assert_program(prog, arvak_sim, "uncompute + reuse")

    def test_gidney_mcx_pair(self, arvak_sim):
        from qrisp import QuantumBool, cx, h, mcx, multi_measurement

        def prog(be):
            a, b = QuantumBool(), QuantumBool()
            h(a)
            h(b)
            t = QuantumBool()
            mcx([a, b], t, method="gidney")
            res = QuantumBool()
            cx(t, res)
            mcx([a, b], t, method="gidney_inv")
            t.delete()
            return multi_measurement([a, b, res], backend=be)

        _assert_program(prog, arvak_sim, "gidney")

    def test_invert_and_conjugate(self, arvak_sim):
        from qrisp import QuantumFloat, conjugate, h, invert, multi_measurement, p, x

        def prep(qf):
            h(qf[0])
            x(qf[1])

        def prog(be):
            a = QuantumFloat(3)
            with conjugate(prep)(a):
                p(0.7, a[2])
            b = QuantumFloat(2)
            x(b[0])
            with invert():
                x(b[0])
            return multi_measurement([a, b], backend=be)

        _assert_program(prog, arvak_sim, "conjugate / invert")

    def test_qpe(self, arvak_sim):
        from qrisp import QPE, QuantumVariable, p, x

        def prog(be):
            def U(qv):
                p(0.375 * 2 * np.pi, qv)

            qv = QuantumVariable(1)
            x(qv)
            return QPE(qv, U, precision=3).get_measurement(backend=be)

        _assert_program(prog, arvak_sim, "QPE")

    def test_grover(self, arvak_sim):
        from qrisp import QuantumFloat
        from qrisp.grover import grovers_alg, tag_state

        def prog(be):
            qf = QuantumFloat(3)
            grovers_alg(qf, lambda q: tag_state({q: 3}))
            return qf.get_measurement(backend=be)

        _assert_program(prog, arvak_sim, "grover")

    def test_quantum_array(self, arvak_sim):
        from qrisp import QuantumArray, QuantumFloat

        def prog(be):
            qa = QuantumArray(qtype=QuantumFloat(2), shape=(2,))
            qa[0][:] = 1
            qa[1][:] = 2
            return qa.get_measurement(backend=be)

        _assert_program(prog, arvak_sim, "QuantumArray")

    def test_quantum_char_and_string(self, arvak_sim):
        from qrisp import QuantumChar

        def prog(be):
            c = QuantumChar()
            c[:] = "q"
            return c.get_measurement(backend=be)

        _assert_program(prog, arvak_sim, "QuantumChar")


class TestJasp:
    """Jasp's ``backend_sampler`` consumes ``Backend.run`` results via
    ``raw.items()``; sampling through Arvak must match Qrisp's simulator."""

    def test_backend_sampler_sample_and_expectation(self):
        pytest.importorskip("jax")
        _quiet()
        from qrisp import QuantumFloat, h, measure, x
        from qrisp.interface import QrispSimulatorBackend

        jasp = pytest.importorskip("qrisp.jasp")
        if not hasattr(jasp, "backend_sampler"):
            pytest.skip("qrisp.jasp.backend_sampler needs a newer Qrisp")
        backend_sampler = jasp.backend_sampler
        expectation_value = jasp.expectation_value
        sample = jasp.sample

        def kernel():
            qf = QuantumFloat(3)
            h(qf[0])
            x(qf[2])
            return measure(qf)

        results = {}
        for label, be in [("qrisp", QrispSimulatorBackend()), ("arvak", ArvakBackendClient("sim"))]:
            @backend_sampler(backend=be)
            def main():
                return sample(kernel, shots=SHOTS)()

            @backend_sampler(backend=be)
            def ev():
                return expectation_value(kernel, shots=SHOTS)()

            samples = np.asarray(main())
            assert samples.shape == (SHOTS,)
            results[label] = (set(np.unique(samples).tolist()), float(ev()))
        assert results["arvak"][0] == results["qrisp"][0] == {4.0, 5.0}
        assert abs(results["arvak"][1] - 4.5) < 0.1


# ---------------------------------------------------------------------------
# 10. Backend wrapper API
# ---------------------------------------------------------------------------


def _bell() -> QuantumCircuit:
    qc = QuantumCircuit(2, 2)
    qc.h(0)
    qc.cx(0, 1)
    qc.measure([0, 1], [0, 1])
    return qc


class TestBackendAPI:
    def test_run_returns_dict_and_measurement_result(self):
        counts = ArvakBackendClient("sim").run(_bell(), shots=100)
        assert isinstance(counts, dict)
        from qrisp.interface import MeasurementResult

        assert isinstance(counts, MeasurementResult)
        assert set(counts) <= {"00", "11"} and sum(counts.values()) == 100

    def test_is_qrisp_backend(self):
        from qrisp.interface import Backend

        assert isinstance(ArvakBackendClient("sim"), Backend)

    def test_construction_emits_no_deprecation_warning(self):
        with warnings.catch_warnings():
            warnings.simplefilter("error")
            ArvakBackendClient("sim")

    def test_batch_run(self):
        qcs = [_bell(), _bell()]
        x = QuantumCircuit(1, 1)
        x.x(0)
        x.measure(0, 0)
        qcs.append(x)
        results = ArvakBackendClient("sim").run(qcs, shots=64)
        assert isinstance(results, list) and len(results) == 3
        assert results[2] == {"1": 64}
        assert all(sum(r.values()) == 64 for r in results)

    def test_run_async_job(self):
        from qrisp.interface import JobStatus

        backend = ArvakBackendClient("sim")
        job = backend.run_async([_bell()], shots=[50])
        assert job.status() == JobStatus.DONE and job.done()
        assert job.job_id and job.job_id.startswith("arvak-")
        assert job.backend is backend
        assert job.cancel() is False
        assert sum(job.result().get_counts(0).values()) == 50

    def test_per_circuit_shots(self):
        job = ArvakBackendClient("sim").run_async([_bell(), _bell()], shots=[10, 30])
        totals = [sum(c.values()) for c in job.result().all_counts]
        assert totals == [10, 30]

    def test_per_circuit_shots_length_mismatch(self):
        with pytest.raises(ValueError):
            ArvakBackendClient("sim").run_async([_bell()], shots=[10, 30])

    def test_failed_job_raises_on_result(self):
        from qrisp.interface import JobStatus

        n = 25  # beyond the built-in simulator's 20-qubit limit
        qc = QuantumCircuit(n, 1)
        qc.measure(0, 0)
        job = ArvakBackendClient("sim").run_async(qc)
        assert job.status() == JobStatus.ERROR
        with pytest.raises(RuntimeError, match="20"):
            job.result()

    @pytest.mark.parametrize("bad", [0, -5, 1.5, True, "10"])
    def test_invalid_shots_rejected(self, bad):
        with pytest.raises((TypeError, ValueError)):
            ArvakBackendClient("sim").run(_bell(), shots=bad)

    def test_shots_option(self):
        backend = ArvakBackendClient("sim")
        assert backend.options["shots"] == backend_mod.DEFAULT_SHOTS
        backend.update_options(shots=77)
        assert sum(backend.run(_bell()).values()) == 77
        with pytest.raises(AttributeError):
            backend.update_options(token="x")

    def test_token_argument_is_deprecated(self):
        with pytest.warns(DeprecationWarning, match="token"):
            ArvakBackendClient("sim").run(_bell(), 10, "secret")

    def test_runs_quantum_session_directly(self):
        from qrisp import QuantumVariable, x

        qv = QuantumVariable(2)
        x(qv[1])
        qc = qv.qs.compile()
        qc.measure(qc.qubits[:2], [qc.add_clbit(), qc.add_clbit()])
        counts = ArvakBackendClient("sim").run(qc, shots=10)
        assert counts == {"10": 10}

    def test_invalid_backend_name(self):
        with pytest.raises(ValueError):
            ArvakBackendClient("")

    def test_unknown_backend_fails_at_run_not_construction(self):
        backend = ArvakBackendClient("definitely_not_a_backend")
        with pytest.raises(RuntimeError, match="unknown backend"):
            backend.run(_bell(), shots=10)

    def test_provider_caches_clients(self):
        provider = ArvakProvider()
        assert provider.get_backend("sim") is provider.get_backend("sim")
        assert provider.backends(name="sim") == [provider.get_backend("sim")]
        assert provider.backends(name="nope") == []

    def test_legacy_alias_resolution(self, monkeypatch):
        monkeypatch.setenv("IQM_COMPUTER", "garnet")
        monkeypatch.setenv("SCALEWAY_PLATFORM", "QPU-EMERALD-54PQ")
        assert backend_mod._resolve_backend_name("iqm") == "iqm_garnet"
        assert backend_mod._resolve_backend_name("scaleway") == "scaleway_emerald"
        assert backend_mod._resolve_backend_name("sim") == "sim"

    def test_repr(self):
        assert repr(ArvakBackendClient("sim")) == "<ArvakBackendClient('arvak_sim')>"
