"""Extensive oracle tests for the Qiskit <-> Arvak integration.

Oracle: Qiskit itself. Unitary circuits are compared with
``qiskit.quantum_info.Operator`` (equivalence up to global phase); measured
circuits with exact probabilities from ``Statevector`` or, for circuits with
mid-circuit measurement/reset, with Qiskit Aer. Arvak execution goes through
the native ``sim`` backend behind ``ArvakProvider``.

Sections
    1. Per-gate conversion (every standard + multi-controlled gate)
    2. Per-gate execution on Arvak's simulator
    3. Global phase / QASM3 coverage of the core importer & emitter
    4. Classical registers, bit order, endianness
    5. Mid-circuit measurement, reset, barriers, delay
    6. Parameters, custom gates, library circuits, control flow
    7. Edge sizes: empty, 1 qubit, wide
    8. Randomized round trips (hypothesis, derandomized)
    9. arvak.compile vs qiskit.transpile on coupling maps, levels 0-3
   10. ArvakBackend / Qiskit backend contract

Failing tests whose root cause is in Rust are marked
``xfail(strict=True, reason="core: ...")``.
"""

from __future__ import annotations

import itertools
import math

import numpy as np
import pytest

qiskit = pytest.importorskip("qiskit")
pytest.importorskip("qiskit_qasm3_import")

import arvak  # noqa: E402
from qiskit import (  # noqa: E402
    ClassicalRegister,
    QuantumCircuit,
    QuantumRegister,
    transpile,
)
from qiskit.circuit import Clbit, Parameter, ParameterVector, Qubit  # noqa: E402
from qiskit import qasm3 as qiskit_qasm3  # noqa: E402
from qiskit.circuit import library as lib  # noqa: E402
from qiskit.quantum_info import Operator, Statevector  # noqa: E402
from qiskit.transpiler import CouplingMap as QkCouplingMap  # noqa: E402

from arvak.integrations.qiskit import (  # noqa: E402
    ArvakBackend,
    ArvakProvider,
    arvak_to_qiskit,
    qiskit_to_arvak,
)
from arvak.integrations.qiskit.backend import (  # noqa: E402
    _IQM_COUPLING_GARNET_20Q,
    _format_counts,
    _register_sizes,
)
from arvak.integrations.qiskit.converter import (  # noqa: E402
    ARVAK_NATIVE_GATES,
    QiskitConversionError,
    prepare_for_arvak,
    qiskit_to_qasm3,
)

try:
    from hypothesis import HealthCheck, given, settings
    from hypothesis import strategies as st

    HAVE_HYPOTHESIS = True
except ImportError:  # pragma: no cover
    HAVE_HYPOTHESIS = False

try:
    from qiskit_aer import AerSimulator

    HAVE_AER = True
except ImportError:  # pragma: no cover
    HAVE_AER = False

needs_aer = pytest.mark.skipif(not HAVE_AER, reason="qiskit-aer not installed")
needs_hypothesis = pytest.mark.skipif(not HAVE_HYPOTHESIS, reason="hypothesis not installed")

SHOTS = 4000


# ---------------------------------------------------------------------------
# Oracle helpers
# ---------------------------------------------------------------------------

def assert_equiv(actual: QuantumCircuit, expected: QuantumCircuit, msg: str = "") -> None:
    """Operator equivalence up to global phase."""
    a, e = Operator(actual), Operator(expected)
    assert a.dim == e.dim, f"{msg}: dims {a.dim} != {e.dim}"
    assert a.equiv(e), f"{msg}: operators differ"


def roundtrip(qc: QuantumCircuit) -> QuantumCircuit:
    return arvak_to_qiskit(qiskit_to_arvak(qc))


def tvd(p: dict, q: dict) -> float:
    keys = set(p) | set(q)
    return 0.5 * sum(abs(p.get(k, 0.0) - q.get(k, 0.0)) for k in keys)


def shot_bound(support: int, shots: int = SHOTS) -> float:
    """Sampling-noise bound for TVD of a shot histogram vs exact probabilities.

    E[TVD] <= 0.5*sqrt(K/N); 3x plus a small floor keeps false alarms out
    while real bugs land at 0.25+.
    """
    return max(0.04, 3 * 0.5 * math.sqrt(max(support, 1) / shots))


def normalize(counts: dict) -> dict:
    total = sum(counts.values())
    return {k.replace(" ", ""): v / total for k, v in counts.items()}


def exact_probs(qc: QuantumCircuit) -> dict[str, float]:
    """Exact clbit distribution, including mid-circuit measurement and reset.

    Branching statevector simulation over the active qubits: every
    ``measure``/``reset`` splits each branch into its two outcomes with
    their exact probabilities. Clbit 0 is the rightmost key character, as
    in Qiskit counts. Unmeasured clbits read 0.
    """
    ops = []
    for inst in qc.data:
        name = inst.operation.name
        if name in ("barrier", "delay"):
            continue
        qs = [qc.find_bit(q).index for q in inst.qubits]
        cs = [qc.find_bit(c).index for c in inst.clbits]
        ops.append((inst.operation, name, qs, cs))
    active = sorted({q for *_, qs, _ in ops for q in qs})
    index = {q: i for i, q in enumerate(active)}
    n = max(len(active), 1)
    n_cl = qc.num_clbits
    branches = [(1.0, Statevector.from_label("0" * n), (0,) * n_cl)]
    for op, name, qs, cs in ops:
        local = [index[q] for q in qs]
        nxt = []
        for p, sv, bits in branches:
            if name in ("measure", "reset"):
                for outcome in (0, 1):
                    proj = np.zeros((2, 2))
                    proj[outcome, outcome] = 1.0
                    post = sv.evolve(Operator(proj), [local[0]])
                    weight = float(np.real(np.vdot(post.data, post.data)))
                    if weight < 1e-14:
                        continue
                    post = Statevector(post.data / np.sqrt(weight))
                    new_bits = bits
                    if name == "measure":
                        b = list(bits)
                        b[cs[0]] = outcome
                        new_bits = tuple(b)
                    elif outcome == 1:
                        post = post.evolve(lib.XGate(), [local[0]])
                    nxt.append((p * weight, post, new_bits))
            else:
                nxt.append((p, sv.evolve(op, local), bits))
        branches = nxt
    out: dict[str, float] = {}
    for p, _, bits in branches:
        key = "".join(str(b) for b in reversed(bits))
        out[key] = out.get(key, 0.0) + p
    return {k: v for k, v in out.items() if v > 1e-12}


def aer_counts(qc: QuantumCircuit, shots: int = SHOTS, seed: int = 11) -> dict:
    sim = AerSimulator(method="statevector")
    return sim.run(transpile(qc, sim, optimization_level=0), shots=shots,
                   seed_simulator=seed).result().get_counts()


@pytest.fixture(scope="module")
def sim_backend() -> ArvakBackend:
    return ArvakProvider().get_backend("sim")


def arvak_run(backend, qc, shots=SHOTS) -> dict:
    return backend.run(qc, shots=shots).result().get_counts()


def assert_dist_close(counts: dict, expected: dict, label: str, shots: int = SHOTS):
    got = normalize(counts)
    exp = {k.replace(" ", ""): v for k, v in expected.items()}
    d = tvd(got, exp)
    bound = shot_bound(len(set(got) | set(exp)), shots)
    assert d <= bound, f"{label}: tvd={d:.3f} > {bound:.3f}\n got={got}\n exp={exp}"


# ---------------------------------------------------------------------------
# Gate catalog: (id, n_qubits, n_params, factory(params) -> Gate)
# ---------------------------------------------------------------------------

GATES = [
    ("id", 1, 0, lambda p: lib.IGate()),
    ("x", 1, 0, lambda p: lib.XGate()),
    ("y", 1, 0, lambda p: lib.YGate()),
    ("z", 1, 0, lambda p: lib.ZGate()),
    ("h", 1, 0, lambda p: lib.HGate()),
    ("s", 1, 0, lambda p: lib.SGate()),
    ("sdg", 1, 0, lambda p: lib.SdgGate()),
    ("t", 1, 0, lambda p: lib.TGate()),
    ("tdg", 1, 0, lambda p: lib.TdgGate()),
    ("sx", 1, 0, lambda p: lib.SXGate()),
    ("sxdg", 1, 0, lambda p: lib.SXdgGate()),
    ("rx", 1, 1, lambda p: lib.RXGate(*p)),
    ("ry", 1, 1, lambda p: lib.RYGate(*p)),
    ("rz", 1, 1, lambda p: lib.RZGate(*p)),
    ("p", 1, 1, lambda p: lib.PhaseGate(*p)),
    ("u", 1, 3, lambda p: lib.UGate(*p)),
    ("u1", 1, 1, lambda p: lib.U1Gate(*p)),
    ("u2", 1, 2, lambda p: lib.U2Gate(*p)),
    ("u3", 1, 3, lambda p: lib.U3Gate(*p)),
    ("r", 1, 2, lambda p: lib.RGate(*p)),
    ("cx", 2, 0, lambda p: lib.CXGate()),
    ("cy", 2, 0, lambda p: lib.CYGate()),
    ("cz", 2, 0, lambda p: lib.CZGate()),
    ("ch", 2, 0, lambda p: lib.CHGate()),
    ("cs", 2, 0, lambda p: lib.CSGate()),
    ("csdg", 2, 0, lambda p: lib.CSdgGate()),
    ("csx", 2, 0, lambda p: lib.CSXGate()),
    ("cp", 2, 1, lambda p: lib.CPhaseGate(*p)),
    ("crx", 2, 1, lambda p: lib.CRXGate(*p)),
    ("cry", 2, 1, lambda p: lib.CRYGate(*p)),
    ("crz", 2, 1, lambda p: lib.CRZGate(*p)),
    ("cu", 2, 4, lambda p: lib.CUGate(*p)),
    ("cu1", 2, 1, lambda p: lib.CU1Gate(*p)),
    ("cu3", 2, 3, lambda p: lib.CU3Gate(*p)),
    ("swap", 2, 0, lambda p: lib.SwapGate()),
    ("iswap", 2, 0, lambda p: lib.iSwapGate()),
    ("dcx", 2, 0, lambda p: lib.DCXGate()),
    ("ecr", 2, 0, lambda p: lib.ECRGate()),
    ("rxx", 2, 1, lambda p: lib.RXXGate(*p)),
    ("ryy", 2, 1, lambda p: lib.RYYGate(*p)),
    ("rzz", 2, 1, lambda p: lib.RZZGate(*p)),
    ("rzx", 2, 1, lambda p: lib.RZXGate(*p)),
    ("xx_minus_yy", 2, 2, lambda p: lib.XXMinusYYGate(*p)),
    ("xx_plus_yy", 2, 2, lambda p: lib.XXPlusYYGate(*p)),
    ("ccx", 3, 0, lambda p: lib.CCXGate()),
    ("ccz", 3, 0, lambda p: lib.CCZGate()),
    ("cswap", 3, 0, lambda p: lib.CSwapGate()),
    ("rccx", 3, 0, lambda p: lib.RCCXGate()),
    ("c3x", 4, 0, lambda p: lib.C3XGate()),
    ("c3sx", 4, 0, lambda p: lib.C3SXGate()),
    ("rc3x", 4, 0, lambda p: lib.RC3XGate()),
    ("c4x", 5, 0, lambda p: lib.C4XGate()),
    ("mcx5", 6, 0, lambda p: lib.MCXGate(5)),
    ("mcphase3", 4, 1, lambda p: lib.MCPhaseGate(p[0], 3)),
    ("mcrz2", 3, 1, lambda p: lib.RZGate(p[0]).control(2, annotated=False)),
    ("mcry2", 3, 1, lambda p: lib.RYGate(p[0]).control(2, annotated=False)),
    ("mcry2_annotated", 3, 1, lambda p: lib.RYGate(p[0]).control(2, annotated=True)),
    ("ch_open_ctrl", 2, 0, lambda p: lib.HGate().control(1, ctrl_state=0, annotated=False)),
    ("ccx_ctrl_state_01", 3, 0,
     lambda p: lib.XGate().control(2, ctrl_state="01", annotated=False)),
    ("inverse_annotated", 2, 1,
     lambda p: lib.CRYGate(p[0]).inverse(annotated=True)),
    ("power_annotated", 1, 1, lambda p: lib.RXGate(p[0]).power(1.5, annotated=True)),
    ("global_phase_gate", 1, 1, lambda p: lib.GlobalPhaseGate(p[0])),
]
GATE_IDS = [g[0] for g in GATES]
_GATE_N = {g[0]: g[1] for g in GATES}

# Gates that, after conversion, hit a simulator kernel that does not exist.
# Empty since 3.0: the sim gained CRX/CRY/RXX/RYY/RZZ/ECR kernels.
SIM_MISSING: set[str] = set()


def _angles(rng, k):
    return [float(rng.uniform(-2 * np.pi, 2 * np.pi)) for _ in range(k)]


def _random_layer(qc: QuantumCircuit, rng) -> None:
    for q in range(qc.num_qubits):
        qc.u(*_angles(rng, 3), q)


def gate_circuit(gate_id: str, seed: int, extra: int = 1, reverse: bool = False):
    """Random U layer, the gate on scrambled qubits, another U layer."""
    _, n, k, factory = next(g for g in GATES if g[0] == gate_id)
    rng = np.random.default_rng(seed)
    width = max(n, 1) + extra
    qc = QuantumCircuit(width)
    _random_layer(qc, rng)
    qubits = list(rng.permutation(width)[:n]) if not reverse else list(range(width))[::-1][:n]
    gate = factory(_angles(rng, k))
    qc.append(gate, [int(q) for q in qubits] if gate.num_qubits else [])
    _random_layer(qc, rng)
    return qc


# ===========================================================================
# 1. Per-gate conversion
# ===========================================================================

class TestGateConversion:

    @pytest.mark.parametrize("gate_id", GATE_IDS)
    @pytest.mark.parametrize("seed", [1, 2])
    def test_roundtrip_operator_equivalent(self, gate_id, seed):
        qc = gate_circuit(gate_id, seed)
        assert_equiv(roundtrip(qc), qc, gate_id)

    @pytest.mark.parametrize("gate_id", GATE_IDS)
    def test_reversed_qubits_operator_equivalent(self, gate_id):
        """Gate on high->low qubit indices catches endianness slips."""
        qc = gate_circuit(gate_id, 7, extra=1, reverse=True)
        assert_equiv(roundtrip(qc), qc, gate_id)

    @pytest.mark.parametrize("gate_id", GATE_IDS)
    def test_bare_gate_operator_equivalent(self, gate_id):
        """Gate alone, no surrounding layers (exercises the bare definition)."""
        _, n, k, factory = next(g for g in GATES if g[0] == gate_id)
        qc = QuantumCircuit(max(n, 1))
        gate = factory([0.123 * (i + 1) for i in range(k)])
        qc.append(gate, list(range(gate.num_qubits)))
        assert_equiv(roundtrip(qc), qc, gate_id)

    def test_native_gates_are_not_rewritten(self):
        """Circuits using only native gates are exported without lowering."""
        rng = np.random.default_rng(3)
        qc = QuantumCircuit(3)
        for gate_id in sorted(ARVAK_NATIVE_GATES):
            _, n, k, factory = next(g for g in GATES if g[0] == gate_id)
            qc.append(factory(_angles(rng, k)), list(range(n)))
        assert prepare_for_arvak(qc) is qc

    def test_lowering_preserves_unitary_with_idle_qubits(self):
        """mcx synthesis must not borrow non-|0> qubits as clean ancillas.

        Regression: transpile() defaults to qubits_initially_zero=True and
        then synthesizes C3X with an idle qubit as a clean ancilla, which
        breaks the unitary when that qubit is not in |0>.
        """
        qc = QuantumCircuit(5)
        qc.h(range(5))
        qc.mcx([0, 1, 2], 3)
        assert_equiv(prepare_for_arvak(qc), qc, "prepare")
        assert_equiv(roundtrip(qc), qc, "roundtrip")

    @pytest.mark.parametrize("angle", [0.0, 1e-12, -1e-9, np.pi, -np.pi, 2 * np.pi,
                                       4 * np.pi + 0.1, 1e3, -123.456, np.pi / 3])
    def test_extreme_angles(self, angle):
        qc = QuantumCircuit(2)
        qc.h(0)
        qc.rx(angle, 0)
        qc.cp(angle, 0, 1)
        qc.u(angle, -angle, angle / 2, 1)
        qc.rzz(angle, 0, 1)
        assert_equiv(roundtrip(qc), qc, f"angle={angle}")

    def test_nan_angle_is_rejected_cleanly(self):
        qc = QuantumCircuit(1)
        qc.rz(float("nan"), 0)
        with pytest.raises(QiskitConversionError):
            qiskit_to_arvak(qc)


# ===========================================================================
# 2. Per-gate execution on Arvak's simulator
# ===========================================================================

def _sim_gate_params():
    for gid in GATE_IDS:
        assert gid not in SIM_MISSING
        yield pytest.param(gid, id=gid)


class TestGateExecution:

    @pytest.mark.parametrize("gate_id", list(_sim_gate_params()))
    def test_sim_distribution_matches_statevector(self, sim_backend, gate_id):
        qc = gate_circuit(gate_id, 5)
        qc.measure_all()
        counts = arvak_run(sim_backend, qc)
        assert sum(counts.values()) == SHOTS
        assert_dist_close(counts, exact_probs(qc), gate_id)

    @pytest.mark.parametrize("gate_id", list(_sim_gate_params()))
    def test_run_sim_direct_matches_statevector(self, gate_id):
        qc = gate_circuit(gate_id, 9)
        qc.measure_all()
        counts = arvak.run_sim(qiskit_to_arvak(qc), SHOTS)
        assert_dist_close(dict(counts), exact_probs(qc), gate_id)


# ===========================================================================
# 3. Core QASM3 importer/emitter coverage relevant to Qiskit
# ===========================================================================

class TestCoreQasm3Coverage:

    def test_global_phase_survives_roundtrip_exactly(self):
        qc = QuantumCircuit(1)
        qc.global_phase = 0.7
        qc.x(0)
        back = roundtrip(qc)
        assert np.allclose(Operator(back).data, Operator(qc).data)

    def test_global_phase_is_exported_as_gphase(self):
        qc = QuantumCircuit(1)
        qc.global_phase = 0.25
        qc.h(0)
        src = qiskit_to_qasm3(qc)
        assert "gphase(0.25);" in src
        arvak.from_qasm(src)  # accepted by the core importer

    @pytest.mark.parametrize("stmt", [
        "u1(0.3) q[0];",
        "u2(0.1, 0.2) q[0];",
        "cu(0.1, 0.2, 0.3, 0.4) q[0], q[1];",
    ])
    def test_stdgates_inc_gates_import(self, stmt):
        src = f'OPENQASM 3.0;\ninclude "stdgates.inc";\nqubit[2] q;\n{stmt}\n'
        # Oracle: Qiskit's own importer, compared including global phase.
        expected = Operator(qiskit_qasm3.loads(src))
        got = Operator(arvak_to_qiskit(arvak.from_qasm(src)))
        assert np.allclose(got.data, expected.data, atol=1e-10), stmt

    def test_user_gate_definition_import(self):
        src = ('OPENQASM 3.0;\ninclude "stdgates.inc";\n'
               'gate foo(t) a, b { rx(t) a; cx a, b; }\nqubit[2] q;\nfoo(0.3) q[0], q[1];\n')
        expected = Operator(qiskit_qasm3.loads(src))
        got = Operator(arvak_to_qiskit(arvak.from_qasm(src)))
        assert np.allclose(got.data, expected.data, atol=1e-10)

    def test_user_gates_work_through_converter(self):
        """Workaround for the above: the converter lowers custom gates."""
        inner = QuantumCircuit(2, name="foo")
        inner.rx(0.3, 0)
        inner.cx(0, 1)
        qc = QuantumCircuit(2)
        qc.append(inner.to_gate(), [1, 0])
        assert_equiv(roundtrip(qc), qc, "custom")


# ===========================================================================
# 4. Classical registers, bit order, endianness
# ===========================================================================

class TestBitOrder:

    @pytest.mark.parametrize("n", [1, 2, 3, 5])
    def test_x_on_each_qubit_is_little_endian(self, sim_backend, n):
        for q in range(n):
            qc = QuantumCircuit(n, n)
            qc.x(q)
            qc.measure(range(n), range(n))
            expected = "".join("1" if i == q else "0" for i in reversed(range(n)))
            assert arvak_run(sim_backend, qc, 20) == {expected: 20}, f"n={n} q={q}"

    def test_permuted_measurement_targets(self, sim_backend):
        """qubit i -> clbit perm[i] for every permutation of 3."""
        for perm in itertools.permutations(range(3)):
            qc = QuantumCircuit(3, 3)
            qc.x(0)
            qc.x(2)
            for q, c in enumerate(perm):
                qc.measure(q, c)
            exp = next(iter(exact_probs(qc)))
            assert arvak_run(sim_backend, qc, 10) == {exp: 10}, perm

    @needs_aer
    @pytest.mark.parametrize("sizes", [(1, 2), (2, 1), (1, 1, 1), (2, 2), (3, 1, 2)])
    def test_multi_register_counts_match_aer(self, sim_backend, sizes):
        n = sum(sizes)
        regs = [ClassicalRegister(s, f"r{i}") for i, s in enumerate(sizes)]
        qc = QuantumCircuit(QuantumRegister(n, "q"), *regs)
        rng = np.random.default_rng(sum(sizes) * 7)
        flips = rng.integers(0, 2, size=n)
        for q in range(n):
            if flips[q]:
                qc.x(q)
        targets = rng.permutation(n)
        for q in range(n):
            qc.measure(q, qc.clbits[int(targets[q])])
        aer = aer_counts(qc, shots=10)
        got = arvak_run(sim_backend, qc, 10)
        assert got == aer, f"{sizes}: arvak={got} aer={aer}"

    @needs_aer
    def test_measure_all_adds_register_with_space(self, sim_backend):
        qc = QuantumCircuit(2, 2)
        qc.x(1)
        qc.measure_all()
        assert arvak_run(sim_backend, qc, 10) == aer_counts(qc, 10) == {"10 00": 10}

    @needs_aer
    def test_registers_declared_out_of_order(self, sim_backend):
        b = ClassicalRegister(2, "b")
        a = ClassicalRegister(1, "a")
        qc = QuantumCircuit(QuantumRegister(3), b, a)
        qc.x(0)
        qc.x(2)
        qc.measure(0, a[0])
        qc.measure(1, b[0])
        qc.measure(2, b[1])
        assert arvak_run(sim_backend, qc, 10) == aer_counts(qc, 10)

    def test_loose_clbits(self, sim_backend):
        qc = QuantumCircuit([Qubit(), Qubit()], [Clbit(), Clbit()])
        qc.x(1)
        qc.measure(1, 0)
        assert arvak_run(sim_backend, qc, 10) == {"01": 10}

    def test_multiple_quantum_registers_flatten_in_order(self, sim_backend):
        a, b = QuantumRegister(2, "a"), QuantumRegister(1, "b")
        c = ClassicalRegister(3, "c")
        qc = QuantumCircuit(a, b, c)
        qc.x(b[0])
        qc.measure([a[0], a[1], b[0]], [0, 1, 2])
        assert arvak_run(sim_backend, qc, 10) == {"100": 10}
        assert qiskit_to_arvak(qc).num_qubits == 3

    def test_register_split_helpers(self):
        assert _format_counts({"0101": 3}, [1, 3]) == {"010 1": 3}
        assert _format_counts({"0101": 3}, None) == {"0101": 3}
        assert _format_counts({"01": 2}, [1, 3]) == {"01": 2}  # length mismatch left alone
        qc = QuantumCircuit(1)
        assert _register_sizes(qc) is None
        qc2 = QuantumCircuit(QuantumRegister(1), ClassicalRegister(2), ClassicalRegister(1))
        assert _register_sizes(qc2) == [2, 1]
        qc3 = QuantumCircuit(QuantumRegister(1), ClassicalRegister(1), [Clbit()])
        assert _register_sizes(qc3) is None


# ===========================================================================
# 5. Mid-circuit measurement, reset, barriers, delay
# ===========================================================================

class TestNonUnitary:

    def test_measure_reset_measure(self, sim_backend):
        qc = QuantumCircuit(1, 2)
        qc.x(0)
        qc.measure(0, 0)
        qc.reset(0)
        qc.measure(0, 1)
        assert arvak_run(sim_backend, qc, 20) == {"01": 20}

    def test_measure_flip_measure(self, sim_backend):
        qc = QuantumCircuit(1, 2)
        qc.measure(0, 0)
        qc.x(0)
        qc.measure(0, 1)
        assert arvak_run(sim_backend, qc, 20) == {"10": 20}

    def test_overwrite_same_clbit_last_wins(self, sim_backend):
        qc = QuantumCircuit(1, 1)
        qc.x(0)
        qc.measure(0, 0)
        qc.x(0)
        qc.measure(0, 0)
        assert arvak_run(sim_backend, qc, 20) == {"0": 20}

    def test_reset_from_superposition(self, sim_backend):
        qc = QuantumCircuit(2, 2)
        qc.h(0)
        qc.cx(0, 1)
        qc.reset(0)
        qc.measure([0, 1], [0, 1])
        counts = arvak_run(sim_backend, qc)
        assert set(counts) <= {"00", "10"}
        assert_dist_close(counts, {"00": 0.5, "10": 0.5}, "reset")

    @needs_aer
    def test_mid_circuit_collapse_matches_aer(self, sim_backend):
        qc = QuantumCircuit(3, 4)
        qc.h(0)
        qc.cx(0, 1)
        qc.measure(0, 0)
        qc.h(1)
        qc.measure(1, 1)
        qc.ry(0.7, 2)
        qc.cx(1, 2)
        qc.measure(2, 2)
        qc.reset(1)
        qc.measure(1, 3)
        exp = exact_probs(qc)
        assert tvd(normalize(aer_counts(qc, 20000)), exp) < 0.03, "harness: aer vs exact"
        assert_dist_close(arvak_run(sim_backend, qc), exp, "mid-circuit")

    def test_exact_oracle_handles_mid_circuit(self):
        """Harness self-check of the branching oracle against Aer."""
        if not HAVE_AER:
            pytest.skip("qiskit-aer not installed")
        for seed in range(5):
            qc = random_qiskit_circuit(4000 + seed, n=3, depth=8, pool=_COMPILE_POOL,
                                       measure=True)
            qc2 = QuantumCircuit(3, 6)
            qc2.compose(qc, clbits=[0, 1, 2], inplace=True)
            qc2.reset(1)
            qc2.h(1)
            qc2.measure([0, 1, 2], [3, 4, 5])
            assert tvd(normalize(aer_counts(qc2, 40000)), exact_probs(qc2)) < 0.03

    def test_barriers_preserved_in_roundtrip(self):
        qc = QuantumCircuit(4)
        qc.h(0)
        qc.barrier()
        qc.cx(0, 1)
        qc.barrier([0, 2, 3])
        qc.x(3)
        back = roundtrip(qc)
        assert back.count_ops().get("barrier", 0) == 2
        assert_equiv(back, qc, "barrier")

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_wide_barrier_through_routing_keeps_ops(self, level):
        """Regression target for #59 (SabreRouting dropped barriers >=3q)."""
        qc = QuantumCircuit(4, 4)
        qc.h(0)
        qc.cx(0, 3)
        qc.barrier([0, 1, 2])
        qc.x(1)
        qc.ry(0.4, 2)
        qc.cx(1, 3)
        qc.measure(range(4), range(4))
        compiled = arvak.compile(qiskit_to_arvak(qc), coupling_map=arvak.CouplingMap.linear(4),
                                 basis_gates=arvak.BasisGates.ibm(), optimization_level=level)
        back = arvak_to_qiskit(compiled)
        assert tvd(exact_probs(back), exact_probs(qc)) < 1e-6
        if level == 0:
            assert back.count_ops().get("barrier", 0) >= 1

    def test_delay_in_dt(self):
        qc = QuantumCircuit(1)
        qc.delay(100, 0, unit="dt")
        back = roundtrip(qc)
        delays = [i.operation for i in back.data if i.operation.name == "delay"]
        assert len(delays) == 1 and delays[0].duration == 100

    @pytest.mark.xfail(strict=True, reason="core: QASM3 importer rejects delay durations with time units")
    def test_delay_in_seconds(self):
        qc = QuantumCircuit(1)
        qc.delay(1e-6, 0, unit="s")
        qiskit_to_arvak(qc)

    def test_initialize_lowered_to_reset_and_gates(self, sim_backend):
        qc = QuantumCircuit(2, 2)
        qc.initialize([0, 0, 0, 1], [0, 1])
        qc.measure([0, 1], [0, 1])
        assert arvak_run(sim_backend, qc, 20) == {"11": 20}

    def test_state_preparation_matches(self, sim_backend):
        vec = np.array([1, 1j, -1, 0.5]) / np.linalg.norm([1, 1j, -1, 0.5])
        qc = QuantumCircuit(2)
        qc.append(lib.StatePreparation(vec), [0, 1])
        back = roundtrip(qc)
        assert Statevector(back).equiv(Statevector(vec))


# ===========================================================================
# 6. Parameters, custom gates, library circuits, control flow
# ===========================================================================

class TestParametersAndCustomGates:

    def test_unbound_parameter_raises_clear_error(self):
        theta = Parameter("θ")
        qc = QuantumCircuit(1)
        qc.rx(theta, 0)
        with pytest.raises(QiskitConversionError, match="unbound parameters"):
            qiskit_to_arvak(qc)

    def test_conversion_error_is_valueerror_and_runtimeerror(self):
        qc = QuantumCircuit(1)
        qc.rx(Parameter("a"), 0)
        with pytest.raises(ValueError):
            qiskit_to_arvak(qc)
        with pytest.raises(RuntimeError):
            qiskit_to_arvak(qc)

    def test_bound_parameter_vector(self):
        pv = ParameterVector("p", 6)
        qc = QuantumCircuit(3)
        for i in range(3):
            qc.ry(pv[i], i)
        qc.cx(0, 1)
        qc.crz(pv[3], 1, 2)
        qc.u(pv[4], pv[5], pv[4] * pv[5], 2)
        qc.global_phase = pv[0] / 2
        rng = np.random.default_rng(4)
        bound = qc.assign_parameters(rng.uniform(-3, 3, size=6))
        assert_equiv(roundtrip(bound), bound, "bound")

    def test_nested_custom_gates(self):
        inner = QuantumCircuit(2, name="inner")
        inner.h(0)
        inner.cs(0, 1)
        outer = QuantumCircuit(3, name="outer")
        outer.append(inner.to_gate(), [0, 2])
        outer.ccz(0, 1, 2)
        qc = QuantumCircuit(4)
        qc.h(range(4))
        qc.append(outer.to_gate(), [3, 1, 0])
        qc.append(outer.to_gate().control(1, annotated=False), [2, 0, 1, 3])
        qc.append(outer.to_gate().control(1, annotated=True), [0, 3, 2, 1])
        assert_equiv(roundtrip(qc), qc, "nested")

    def test_unitary_gate(self):
        from qiskit.quantum_info import random_unitary
        u = random_unitary(4, seed=1)
        qc = QuantumCircuit(3)
        qc.h(0)
        qc.unitary(u, [2, 0])
        assert_equiv(roundtrip(qc), qc, "unitary")

    @pytest.mark.parametrize("builder", [
        lambda: lib.QFTGate(4),
        lambda: lib.PauliEvolutionGate(
            __import__("qiskit.quantum_info", fromlist=["SparsePauliOp"]).SparsePauliOp(
                ["ZZI", "IZZ", "ZIZ", "XXX"], [0.3, -0.2, 0.5, 0.1]), time=0.7),
        lambda: lib.real_amplitudes(3, reps=2).assign_parameters(np.linspace(0, 1, 9)),
        lambda: lib.GraphStateGate(np.array([[0, 1, 1], [1, 0, 1], [1, 1, 0]])),
        lambda: lib.PermutationGate([2, 0, 1]),
    ], ids=["qft4", "pauli_evolution", "real_amplitudes", "graph_state", "permutation"])
    def test_library_objects(self, builder):
        obj = builder()
        n = obj.num_qubits
        qc = QuantumCircuit(n)
        qc.h(range(n))
        if isinstance(obj, QuantumCircuit):
            qc.compose(obj, inplace=True)
        else:
            qc.append(obj, range(n))
        assert_equiv(roundtrip(qc), qc, type(obj).__name__)

    @needs_aer
    def test_if_else_converts(self, sim_backend):
        """Formerly a strict xfail (no classical control flow in the core).
        Strengthened from "does not raise" to Aer equivalence."""
        qc = QuantumCircuit(2, 2)
        qc.h(0)
        qc.measure(0, 0)
        with qc.if_test((qc.clbits[0], 1)):
            qc.x(1)
        qc.measure(1, 1)
        a = qiskit_to_arvak(qc)
        assert a.has_control_flow()
        exact = {"00": 0.5, "11": 0.5}
        assert_dist_close(aer_counts(qc), exact, "if_else/aer")
        assert_dist_close(arvak_run(sim_backend, qc), exact, "if_else/arvak")
        assert_dist_close(dict(arvak.run_sim(a, SHOTS)), exact, "if_else/run_sim")
        back = roundtrip(qc)
        assert any(i.operation.name == "if_else" for i in back.data)
        assert_dist_close(aer_counts(back), exact, "if_else/roundtrip")

    @needs_aer
    def test_if_else_with_nonnative_body_converts(self, sim_backend):
        """Replaces test_if_else_error_is_conversion_error (its premise, that
        if/else is unsupported, no longer holds): the same circuit, with a
        non-native ``cs`` inside the block that the importer lowers inside
        the body, must now match Aer."""
        qc = QuantumCircuit(2, 2)
        qc.h(0)
        qc.h(1)
        qc.measure(0, 0)
        with qc.if_test((qc.clbits[0], 1)) as else_:
            qc.cs(0, 1)  # non-native inside the block: lowering recurses
            qc.h(1)
        with else_:
            qc.x(1)
            qc.h(1)
        qc.measure(1, 1)
        a = qiskit_to_arvak(qc)
        assert a.has_control_flow()
        exact = normalize(aer_counts(qc, shots=200_000))
        assert_dist_close(arvak_run(sim_backend, qc), exact, "cs-in-body/arvak")
        assert_dist_close(aer_counts(roundtrip(qc)), exact, "cs-in-body/roundtrip")

    @pytest.mark.parametrize("construct", ["while_loop", "for_loop", "switch_case", "logic_and"])
    def test_unsupported_control_flow_is_conversion_error(self, construct):
        """The error contract of the replaced test is kept for every
        construct outside the supported subset."""
        qc = QuantumCircuit(2, 2)
        qc.measure(0, 0)
        qc.measure(1, 1)
        if construct == "while_loop":
            with qc.while_loop((qc.clbits[0], 1)):
                qc.x(0)
                qc.measure(0, 0)
        elif construct == "for_loop":
            with qc.for_loop(range(2)):
                qc.x(0)
        elif construct == "switch_case":
            with qc.switch(qc.cregs[0]) as case:
                with case(0):
                    qc.x(0)
                with case(case.DEFAULT):
                    qc.z(0)
        else:
            from qiskit.circuit.classical import expr

            with qc.if_test(expr.logic_and(qc.clbits[0], qc.clbits[1])):
                qc.x(0)
        with pytest.raises(QiskitConversionError, match="nsupported"):
            qiskit_to_arvak(qc)


# ===========================================================================
# 7. Edge sizes
# ===========================================================================

class TestEdgeSizes:

    def test_empty_circuit_zero_qubits(self):
        qc = QuantumCircuit(0)
        a = qiskit_to_arvak(qc)
        assert a.num_qubits == 0 and a.num_clbits == 0

    def test_qubits_without_ops(self):
        qc = QuantumCircuit(3, 2)
        a = qiskit_to_arvak(qc)
        assert (a.num_qubits, a.num_clbits) == (3, 2)
        back = arvak_to_qiskit(a)
        assert (back.num_qubits, back.num_clbits) == (3, 2)

    def test_single_qubit(self, sim_backend):
        qc = QuantumCircuit(1, 1)
        qc.ry(2 * np.arcsin(np.sqrt(0.3)), 0)
        qc.measure(0, 0)
        assert_dist_close(arvak_run(sim_backend, qc), {"0": 0.7, "1": 0.3}, "1q")

    def test_wide_circuit_roundtrip_structure(self):
        n = 40
        qc = QuantumCircuit(n, n)
        qc.h(0)
        for i in range(n - 1):
            qc.cx(i, i + 1)
        qc.rz(0.1, n - 1)
        qc.measure(range(n), range(n))
        back = roundtrip(qc)
        assert back.num_qubits == n and back.num_clbits == n
        assert back.count_ops() == qc.count_ops()
        pairs = [(back.find_bit(i.qubits[0]).index, back.find_bit(i.qubits[1]).index)
                 for i in back.data if i.operation.name == "cx"]
        assert sorted(pairs) == [(i, i + 1) for i in range(n - 1)]

    def test_ghz_20_qubits_on_sim(self, sim_backend):
        n = 20
        qc = QuantumCircuit(n, n)
        qc.h(0)
        for i in range(n - 1):
            qc.cx(i, i + 1)
        qc.measure(range(n), range(n))
        counts = arvak_run(sim_backend, qc, 200)
        assert set(counts) <= {"0" * n, "1" * n}
        assert sum(counts.values()) == 200

    def test_too_wide_for_sim_raises(self, sim_backend):
        qc = QuantumCircuit(21, 21)
        qc.h(0)
        qc.measure(range(21), range(21))
        with pytest.raises(Exception):
            arvak_run(sim_backend, qc, 10)


# ===========================================================================
# 8. Randomized round trips
# ===========================================================================

# Pinned id list (not derived from GATES) so seeds stay meaningful when the
# catalog grows.
_RANDOM_POOL_IDS = [
    "id", "x", "y", "z", "h", "s", "sdg", "t", "tdg", "sx", "sxdg", "rx", "ry",
    "rz", "p", "u", "u1", "u2", "u3", "r", "cx", "cy", "cz", "ch", "cs", "csdg",
    "csx", "cp", "crx", "cry", "crz", "cu", "cu1", "cu3", "swap", "iswap", "dcx",
    "ecr", "rxx", "ryy", "rzz", "rzx", "xx_minus_yy", "xx_plus_yy", "ccx", "ccz",
    "cswap", "rccx", "c3x", "c3sx", "rc3x", "c4x", "mcphase3", "mcrz2", "mcry2",
    "ch_open_ctrl", "ccx_ctrl_state_01",
]
_RANDOM_POOL = [next(g for g in GATES if g[0] == gid) for gid in _RANDOM_POOL_IDS]


def random_qiskit_circuit(seed: int, n: int | None = None, depth: int | None = None,
                          pool=None, measure: bool = False, barriers: bool = True):
    rng = np.random.default_rng(seed)
    n = n or int(rng.integers(1, 6))
    depth = depth or int(rng.integers(1, 14))
    pool = [g for g in (pool or _RANDOM_POOL) if g[1] <= n]
    qc = QuantumCircuit(n, n if measure else 0)
    for _ in range(depth):
        gid, k, npar, factory = pool[int(rng.integers(len(pool)))]
        qubits = [int(q) for q in rng.permutation(n)[:k]]
        qc.append(factory(_angles(rng, npar)), qubits)
        if barriers and rng.random() < 0.1:
            qc.barrier(sorted(int(q) for q in rng.permutation(n)[: int(rng.integers(1, n + 1))]))
    if rng.random() < 0.3:
        qc.global_phase = float(rng.uniform(0, 2 * np.pi))
    if measure:
        qc.measure(range(n), [int(c) for c in rng.permutation(n)])
    return qc


if HAVE_HYPOTHESIS:
    _hyp = settings(max_examples=60, derandomize=True, deadline=None,
                    suppress_health_check=list(HealthCheck))

    class TestRandomized:

        @_hyp
        @given(seed=st.integers(0, 2**31 - 1))
        def test_random_roundtrip_operator(self, seed):
            qc = random_qiskit_circuit(seed)
            assert_equiv(roundtrip(qc), qc, f"seed={seed}")

        @_hyp
        @given(seed=st.integers(0, 2**31 - 1))
        def test_double_roundtrip_is_stable(self, seed):
            """qiskit->arvak->qiskit->arvak->qiskit keeps the unitary."""
            qc = random_qiskit_circuit(seed)
            once = roundtrip(qc)
            twice = roundtrip(once)
            assert_equiv(twice, qc, f"seed={seed}")

        @settings(max_examples=25, derandomize=True, deadline=None,
                  suppress_health_check=list(HealthCheck))
        @given(seed=st.integers(0, 2**31 - 1))
        def test_random_measured_on_sim(self, seed):
            backend = ArvakProvider().get_backend("sim")
            pool = [g for g in _RANDOM_POOL if g[0] not in SIM_MISSING]
            qc = random_qiskit_circuit(seed, pool=pool, measure=True)
            assert_dist_close(arvak_run(backend, qc), exact_probs(qc), f"seed={seed}")


def test_random_roundtrip_seeded_loop():
    """Seeded fallback that runs even without hypothesis."""
    for seed in range(40):
        qc = random_qiskit_circuit(1000 + seed)
        assert_equiv(roundtrip(qc), qc, f"seed={1000 + seed}")


def test_arvak_built_circuit_to_qiskit_matches_run_sim():
    """arvak -> qiskit direction with Arvak's own builder API."""
    c = arvak.Circuit("t", num_qubits=3, num_clbits=3)
    c.h(0).cx(0, 1).ry(0.3, 2).cp(0.5, 1, 2).iswap(0, 2).prx(0.2, 0.9, 1)
    c.u(0.1, 0.2, 0.3, 0).cswap(0, 1, 2)
    qc = arvak_to_qiskit(c)
    assert qc.num_qubits == 3
    ref = QuantumCircuit(3)
    ref.h(0)
    ref.cx(0, 1)
    ref.ry(0.3, 2)
    ref.cp(0.5, 1, 2)
    ref.iswap(0, 2)
    ref.r(0.2, 0.9, 1)
    ref.u(0.1, 0.2, 0.3, 0)
    ref.cswap(0, 1, 2)
    assert_equiv(qc.remove_final_measurements(inplace=False), ref, "arvak-built")
    ref.add_register(ClassicalRegister(3, "c"))
    ref.measure(range(3), range(3))
    for q in range(3):
        c.measure(q, q)
    assert_dist_close(dict(arvak.run_sim(c, SHOTS)), exact_probs(ref), "run_sim")


# ===========================================================================
# 9. arvak.compile vs qiskit.transpile on coupling maps
# ===========================================================================

def _grid(rows: int, cols: int) -> list[tuple[int, int]]:
    e = []
    for r in range(rows):
        for c in range(cols):
            i = r * cols + c
            if c + 1 < cols:
                e.append((i, i + 1))
            if r + 1 < rows:
                e.append((i, i + cols))
    return e


def _heavy_hex() -> tuple[int, list[tuple[int, int]]]:
    cm = QkCouplingMap.from_heavy_hex(3)
    return cm.size(), sorted({tuple(sorted(e)) for e in cm.get_edges()})


TOPOLOGIES = {
    "linear4": (4, [(i, i + 1) for i in range(3)]),
    "ring4": (4, [(0, 1), (1, 2), (2, 3), (3, 0)]),
    "star4": (4, [(0, 1), (0, 2), (0, 3)]),
    "grid2x3": (6, _grid(2, 3)),
    "garnet20": (20, list(_IQM_COUPLING_GARNET_20Q)),
    "heavyhex19": _heavy_hex(),
}
SMALL_TOPOLOGIES = ["linear4", "ring4", "star4"]
BASES = {
    "ibm": (lambda: arvak.BasisGates.ibm(), {"rz", "sx", "x", "cx", "id"}),
    "iqm": (lambda: arvak.BasisGates.iqm(), {"r", "prx", "cz"}),
    "heron": (lambda: arvak.BasisGates.heron(), {"rz", "sx", "x", "cz", "id", "rx", "rzz"}),
}
_COMPILE_POOL = [g for g in _RANDOM_POOL if g[1] <= 3]


def _compile(qc, topo, basis, level):
    n_phys, edges = TOPOLOGIES[topo]
    compiled = arvak.compile(
        qiskit_to_arvak(qc),
        coupling_map=arvak.CouplingMap.from_edge_list(n_phys, edges),
        basis_gates=BASES[basis][0](),
        optimization_level=level,
    )
    return arvak_to_qiskit(compiled)


def _check_structure(out: QuantumCircuit, topo: str, basis: str, label: str):
    _, edges = TOPOLOGIES[topo]
    und = {tuple(sorted(e)) for e in edges}
    allowed = BASES[basis][1] | {"measure", "barrier", "reset", "delay"}
    for inst in out.data:
        name = inst.operation.name
        assert name in allowed, f"{label}: gate {name} not in basis {basis}"
        if inst.operation.num_qubits == 2 and name != "barrier":
            pair = tuple(sorted(out.find_bit(q).index for q in inst.qubits))
            assert pair in und, f"{label}: {name} on non-edge {pair}"
        assert inst.operation.num_qubits <= 2 or name == "barrier", f"{label}: {name}"


def _measurements_terminal(qc: QuantumCircuit) -> bool:
    measured: set[int] = set()
    for inst in qc.data:
        qs = {qc.find_bit(q).index for q in inst.qubits}
        if inst.operation.name == "measure":
            measured |= qs
        elif inst.operation.name != "barrier" and measured & qs:
            return False
    return True


_PERM_CACHE: dict[int, list] = {}


def _perm_mats(n: int):
    if n not in _PERM_CACHE:
        _PERM_CACHE[n] = [Operator(lib.PermutationGate(list(p))).data
                          for p in itertools.permutations(range(n))]
    return _PERM_CACHE[n]


def equiv_up_to_permutations(compiled: QuantumCircuit, original: QuantumCircuit) -> bool:
    """compiled == P_out . U . P_in up to global phase, for some qubit perms."""
    u = Operator(original).data
    c = Operator(compiled).data
    dim = u.shape[0]
    mats = _perm_mats(original.num_qubits)
    for pin in mats:
        upin = u @ pin
        for pout in mats:
            if abs(abs(np.vdot(pout @ upin, c)) - dim) < 1e-6 * dim:
                return True
    return False


class TestCompileEquivalence:

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    @pytest.mark.parametrize("basis", list(BASES))
    @pytest.mark.parametrize("topo", SMALL_TOPOLOGIES)
    def test_unitary_equivalence_up_to_layout(self, topo, basis, level):
        for seed in range(3):
            qc = random_qiskit_circuit(500 + seed, n=4, depth=10, pool=_COMPILE_POOL)
            label = f"{topo}/{basis}/o{level}/seed{seed}"
            out = _compile(qc, topo, basis, level)
            _check_structure(out, topo, basis, label)
            assert equiv_up_to_permutations(out, qc), f"{label}: not equivalent"

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    @pytest.mark.parametrize("basis", list(BASES))
    @pytest.mark.parametrize("topo", list(TOPOLOGIES))
    def test_measured_distribution_exact(self, topo, basis, level):
        for seed in range(2):
            n = min(5, TOPOLOGIES[topo][0])
            qc = random_qiskit_circuit(900 + seed, n=n, depth=12, pool=_COMPILE_POOL,
                                       measure=True)
            label = f"{topo}/{basis}/o{level}/seed{seed}"
            out = _compile(qc, topo, basis, level)
            _check_structure(out, topo, basis, label)
            d = tvd(exact_probs(out), exact_probs(qc))
            assert d < 1e-6, f"{label}: tvd={d}"

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    @pytest.mark.parametrize("topo", SMALL_TOPOLOGIES)
    def test_matches_qiskit_transpile_on_same_constraints(self, topo, level):
        """Both compilers must implement the original unitary on the device."""
        n_phys, edges = TOPOLOGIES[topo]
        qc = random_qiskit_circuit(77 + level, n=4, depth=12, pool=_COMPILE_POOL)
        qk = transpile(qc, coupling_map=QkCouplingMap(edges + [(b, a) for a, b in edges]),
                       basis_gates=["rz", "sx", "x", "cx"], optimization_level=level,
                       seed_transpiler=3)
        assert Operator.from_circuit(qk).equiv(Operator(qc)), "harness: qiskit itself"
        out = _compile(qc, topo, "ibm", level)
        assert equiv_up_to_permutations(out, qc), f"{topo}/o{level}: arvak differs"

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_compiled_runs_on_sim(self, sim_backend, level):
        """Compiled output is exact, and the sim agrees on every circuit.

        Routing may leave a measurement before later SWAPs on the same
        physical qubit. Since 3.0 the simulator collapses at each
        measurement, so those circuits are compared too, not only the ones
        whose measurements stay terminal.
        """
        mid_circuit = 0
        for seed in range(6):
            qc = random_qiskit_circuit(31 + seed, n=4, depth=10, pool=_COMPILE_POOL,
                                       measure=True)
            out = _compile(qc, "garnet20", "iqm", level)
            assert tvd(exact_probs(out), exact_probs(qc)) < 1e-6, f"seed={seed}"
            assert_dist_close(arvak_run(sim_backend, out), exact_probs(qc),
                              f"o{level} seed={seed}")
            mid_circuit += not _measurements_terminal(out)
        # Not asserted: whether routing produced mid-circuit measurements
        # depends on the level; both kinds are covered when they occur.
        del mid_circuit

    def test_measurement_on_all_clbits_survives_compile(self):
        qc = QuantumCircuit(3, 3)
        qc.x(0)
        qc.measure(0, 2)
        qc.measure(1, 0)
        qc.measure(2, 1)
        for level in range(4):
            out = _compile(qc, "heavyhex19", "heron", level)
            assert exact_probs(out) == pytest.approx({"100": 1.0}), level


# ===========================================================================
# 10. Backend contract
# ===========================================================================

class TestBackendContract:

    def test_metadata(self, sim_backend):
        assert sim_backend.name
        assert sim_backend.num_qubits >= 20
        assert "cx" in sim_backend.basis_gates
        assert sim_backend.coupling_map is None
        assert sim_backend.max_circuits is None
        assert sim_backend.backend_version not in ("", "2.0.0")

    def test_target_matches_basis(self, sim_backend):
        target = sim_backend.target
        assert target.num_qubits == sim_backend.num_qubits
        names = set(target.operation_names)
        assert {"measure", "reset", "cx", "u", "r"} <= names
        assert target is sim_backend.target  # cached
        assert sim_backend.instruction_durations is not None
        assert sim_backend.dt is None

    def test_target_with_coupling_map(self):
        from arvak.integrations.qiskit.backend import _build_target
        t = _build_target(3, ["cz", "prx", "ccx"], [[0, 1], [1, 2]])
        assert set(t["cz"]) == {(0, 1), (1, 0), (1, 2), (2, 1)}
        assert set(t["r"]) == {(0,), (1,), (2,)}
        assert "ccx" not in t.operation_names
        assert t.build_coupling_map().get_edges()

    def test_transpile_with_backend_then_run(self, sim_backend):
        qc = QuantumCircuit(3, 3)
        qc.h(0)
        qc.cs(0, 1)
        qc.ccz(0, 1, 2)
        qc.mcx([0, 1], 2)
        qc.measure(range(3), range(3))
        t = transpile(qc, backend=sim_backend, optimization_level=1, seed_transpiler=1)
        assert set(t.count_ops()) <= set(sim_backend.target.operation_names) | {"barrier"}
        assert_dist_close(arvak_run(sim_backend, t), exact_probs(qc), "transpiled")

    def test_transpile_with_backend_rzx_then_run(self, sim_backend):
        qc = QuantumCircuit(2, 2)
        qc.h(0)
        qc.rzx(0.4, 0, 1)
        qc.ry(0.9, 1)
        qc.measure([0, 1], [0, 1])
        t = transpile(qc, backend=sim_backend, optimization_level=1, seed_transpiler=1)
        assert_dist_close(arvak_run(sim_backend, t), exact_probs(qc), "rzx transpiled")

    def test_run_list_tuple_and_result_lookup(self, sim_backend):
        a = QuantumCircuit(1, 1, name="zero")
        a.measure(0, 0)
        b = QuantumCircuit(1, 1, name="one")
        b.x(0)
        b.measure(0, 0)
        for batch in ([a, b], (a, b)):
            res = sim_backend.run(batch, shots=50).result()
            assert res.get_counts(0) == {"0": 50}
            assert res.get_counts(1) == {"1": 50}
            assert res.get_counts(-1) == {"1": 50}
            assert res.get_counts(b) == {"1": 50}
            assert res.get_counts("zero") == {"0": 50}
            assert res.get_counts() == {"0": 50}
            assert res.success is True

    def test_result_out_of_range_raises(self, sim_backend):
        qc = QuantumCircuit(1, 1)
        qc.measure(0, 0)
        res = sim_backend.run([qc, qc], shots=5).result()
        with pytest.raises(IndexError):
            res.get_counts(2)
        with pytest.raises(KeyError):
            res.get_counts(QuantumCircuit(1))
        with pytest.raises(KeyError):
            res.get_counts("nope")

    def test_get_counts_returns_copy(self, sim_backend):
        qc = QuantumCircuit(1, 1)
        qc.measure(0, 0)
        res = sim_backend.run(qc, shots=5).result()
        res.get_counts()["0"] = 999
        assert res.get_counts() == {"0": 5}

    @pytest.mark.parametrize("shots", [1, 7, 1000])
    def test_shot_total(self, sim_backend, shots):
        qc = QuantumCircuit(2, 2)
        qc.h([0, 1])
        qc.measure([0, 1], [0, 1])
        assert sum(arvak_run(sim_backend, qc, shots).values()) == shots

    def test_shots_none_defaults(self, sim_backend):
        qc = QuantumCircuit(1, 1)
        qc.measure(0, 0)
        assert sim_backend.run(qc, shots=None).result().get_counts() == {"0": 1024}

    @pytest.mark.parametrize("bad", [0, -1, 1.5, "10", True])
    def test_invalid_shots_rejected(self, sim_backend, bad):
        qc = QuantumCircuit(1, 1)
        qc.measure(0, 0)
        with pytest.raises(ValueError):
            sim_backend.run(qc, shots=bad)

    def test_job_lifecycle(self, sim_backend):
        qc = QuantumCircuit(1, 1)
        qc.measure(0, 0)
        job = sim_backend.run([qc, qc], shots=3)
        job.result()
        assert job.status() == "DONE"
        ids = job.job_id()
        assert isinstance(ids, list) and len(ids) == 2
        assert job.result() is not None  # cached second call
        single = sim_backend.run(qc, shots=3)
        assert isinstance(single.job_id(), str)

    def test_validate_accepts_nonnative_gates(self, sim_backend):
        qc = QuantumCircuit(2)
        qc.cs(0, 1)
        qc.append(lib.RZXGate(0.2), [0, 1])
        res = sim_backend.validate(qc)
        assert res is not None

    def test_backend_runs_nonnative_gates(self, sim_backend):
        """run() lowers cs/ccz/custom gates like the converter does."""
        inner = QuantumCircuit(2, name="bellish")
        inner.h(0)
        inner.cx(0, 1)
        qc = QuantumCircuit(3, 3)
        qc.append(inner.to_gate(), [0, 2])
        qc.ccz(0, 1, 2)
        qc.cs(0, 2)
        qc.measure(range(3), range(3))
        assert_dist_close(arvak_run(sim_backend, qc), exact_probs(qc), "nonnative")

    def test_provider_unknown_backend(self):
        with pytest.raises(ValueError, match="Unknown backend"):
            ArvakProvider().get_backend("definitely_not_a_backend")

    def test_provider_lists_sim(self):
        names = [b.name for b in ArvakProvider().backends()]
        assert names and all(isinstance(n, str) for n in names)
