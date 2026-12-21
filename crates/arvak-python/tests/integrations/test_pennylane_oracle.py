"""Oracle-equivalence, property and regression tests for the PennyLane integration.

PennyLane's own ``default.qubit`` is the oracle throughout:

* unitary circuits: ``qml.matrix`` of the circuit after conversion must
  equal the original up to global phase (and, as an independent third-party
  oracle for Arvak's QASM semantics, Qiskit's ``Operator`` of
  ``arvak.to_qasm``),
* sampled execution on ``ArvakDevice`` (Arvak's Rust ``sim`` backend) is
  compared with ``default.qubit`` analytic results under statistical
  tolerances (≈5σ),
* deterministic circuits must give exact outcomes.

Randomized tests use seeded ``numpy`` generators so failures reproduce.
"""

from __future__ import annotations

import math
import zlib

import numpy as np
import pytest

pennylane = pytest.importorskip("pennylane")
import pennylane as qml  # noqa: E402

import arvak  # noqa: E402
from arvak.integrations.pennylane import (  # noqa: E402
    ArvakDevice,
    arvak_to_pennylane,
    arvak_to_qfunc,
    pennylane_to_arvak,
)
from arvak.integrations.pennylane._qasm3 import (  # noqa: E402
    NATIVE_GATES,
    decompose_to_native,
    format_param,
    tape_to_qasm3,
)
from arvak.integrations.pennylane.backend import DEFAULT_SHOTS  # noqa: E402
from arvak.integrations.pennylane.converter import (  # noqa: E402
    _apply_qasm_to_pennylane,
    _parse_param,
    _parse_qasm,
)

try:
    from qiskit import qasm3 as qiskit_qasm3
    from qiskit.quantum_info import Operator

    qiskit_qasm3.loads('OPENQASM 3.0;\ninclude "stdgates.inc";\nqubit[1] q;\nh q[0];')
    QISKIT_ORACLE = True
except Exception:  # pragma: no cover - optional oracle
    QISKIT_ORACLE = False

needs_qiskit = pytest.mark.skipif(not QISKIT_ORACLE, reason="qiskit qasm3 import not available")


# ---------------------------------------------------------------------------
# helpers
# ---------------------------------------------------------------------------

def equal_up_to_phase(u, v, atol=1e-8) -> bool:
    u, v = np.asarray(u), np.asarray(v)
    if u.shape != v.shape:
        return False
    i = int(np.argmax(np.abs(u)))
    if abs(u.flat[i]) < 1e-12:
        return np.allclose(u, v, atol=atol)
    phase = v.flat[i] / u.flat[i]
    return abs(abs(phase) - 1) < 1e-6 and np.allclose(u * phase, v, atol=atol)


def tape_matrix(tape, wire_order):
    return qml.matrix(tape, wire_order=wire_order)


def arvak_matrix(circuit):
    """Unitary of an Arvak circuit via the PennyLane converter (wire i = qubit i)."""
    n = circuit.num_qubits
    return qml.matrix(arvak_to_qfunc(circuit), wire_order=list(range(n)))()


def qiskit_matrix(circuit):
    """Unitary of an Arvak circuit via Qiskit's QASM 3 importer (big-endian)."""
    qc = qiskit_qasm3.loads(arvak.to_qasm(circuit))
    qc.remove_final_measurements()
    return Operator(qc).reverse_qargs().data


def unitary_tape(ops):
    return qml.tape.QuantumScript(ops, [])


def exact_probs(ops, wires):
    dev = qml.device("default.qubit", wires=wires)
    tape = qml.tape.QuantumScript(ops, [qml.probs(wires=wires)])
    return np.asarray(qml.execute([tape], dev)[0])


def tvd(p, q) -> float:
    return 0.5 * float(np.sum(np.abs(np.asarray(p) - np.asarray(q))))


def counts_to_probs(counts: dict, n: int, shots: int) -> np.ndarray:
    """Arvak counts (clbit 0 rightmost) → PennyLane-ordered probabilities
    (clbit 0 = most significant)."""
    p = np.zeros(2 ** n)
    for bits, c in counts.items():
        key = bits.zfill(n)[::-1][:n]
        p[int(key, 2)] += c
    return p / shots


def run_qnode_pair(qfunc, wires, shots, *args):
    """Evaluate ``qfunc`` on ArvakDevice (shots) and default.qubit (analytic)."""
    dev = ArvakDevice(wires=wires, shots=shots)
    ref = qml.device("default.qubit", wires=wires)
    return qml.QNode(qfunc, dev)(*args), qml.QNode(qfunc, ref)(*args)


# Gate catalogue: (constructor, num_params, num_wires).
NATIVE_CATALOGUE = [
    (qml.PauliX, 0, 1), (qml.PauliY, 0, 1), (qml.PauliZ, 0, 1),
    (qml.Hadamard, 0, 1), (qml.S, 0, 1), (qml.T, 0, 1), (qml.SX, 0, 1),
    (lambda wires: qml.adjoint(qml.S(wires)), 0, 1),
    (lambda wires: qml.adjoint(qml.T(wires)), 0, 1),
    (lambda wires: qml.adjoint(qml.SX(wires)), 0, 1),
    (qml.RX, 1, 1), (qml.RY, 1, 1), (qml.RZ, 1, 1), (qml.PhaseShift, 1, 1),
    (qml.U3, 3, 1),
    (qml.CNOT, 0, 2), (qml.CY, 0, 2), (qml.CZ, 0, 2), (qml.CH, 0, 2),
    (qml.SWAP, 0, 2), (qml.ISWAP, 0, 2), (qml.ECR, 0, 2),
    (qml.ControlledPhaseShift, 1, 2), (qml.CRX, 1, 2), (qml.CRY, 1, 2),
    (qml.CRZ, 1, 2), (qml.IsingXX, 1, 2), (qml.IsingYY, 1, 2),
    (qml.IsingZZ, 1, 2),
    (qml.Toffoli, 0, 3), (qml.CSWAP, 0, 3),
]

NON_NATIVE_CATALOGUE = [
    (qml.Rot, 3, 1), (qml.U2, 2, 1),
    (qml.IsingXY, 1, 2), (qml.PSWAP, 1, 2), (qml.SISWAP, 0, 2),
    (qml.CRot, 3, 2), (qml.SingleExcitation, 1, 2),
    (qml.MultiRZ, 1, 3), (qml.CCZ, 0, 3),
    (lambda *p, wires: qml.PauliRot(*p, "XYZ", wires=wires), 1, 3),
    (lambda *p, wires: qml.ctrl(qml.RY(*p, wires=wires[-1]), control=wires[:-1]), 1, 3),
    (lambda wires: qml.MultiControlledX(wires=wires), 0, 3),
    (lambda wires: qml.MultiControlledX(wires=wires), 0, 4),
    (lambda wires: qml.MultiControlledX(wires=wires, control_values=[1, 0, 1]), 0, 4),
    (lambda *p, wires: qml.ctrl(qml.PhaseShift(*p, wires=wires[-1]), control=wires[:-1]), 1, 4),
    (qml.DoubleExcitation, 1, 4),
    (lambda *p, wires: qml.adjoint(qml.CRot(*p, wires=wires)), 3, 2),
]


def _catalogue_id(entry):
    ctor, k, n = entry
    name = getattr(ctor, "__name__", "lambda")
    return f"{name}-{k}p-{n}q"


def build(ctor, n_params, wires, rng):
    params = rng.uniform(-2 * np.pi, 2 * np.pi, n_params)
    return ctor(*params, wires=wires)


def random_ops(rng, n_wires, depth, catalogue=NATIVE_CATALOGUE + NON_NATIVE_CATALOGUE):
    ops = []
    usable = [e for e in catalogue if e[2] <= n_wires]
    for _ in range(depth):
        ctor, k, n = usable[rng.integers(len(usable))]
        wires = list(rng.choice(n_wires, size=n, replace=False))
        ops.append(build(ctor, k, [int(w) for w in wires], rng))
    return ops


# ---------------------------------------------------------------------------
# 1. serializer unit tests
# ---------------------------------------------------------------------------

class TestSerializer:

    def test_native_gate_table_matches_arvak_parser(self):
        """Every native gate name parses in Arvak and round-trips."""
        rng = np.random.default_rng(0)
        for ctor, k, n in NATIVE_CATALOGUE:
            op = build(ctor, k, list(range(n)), rng)
            qasm = tape_to_qasm3(unitary_tape([op]), wire_order=range(n), measure_all=False)
            circuit = arvak.from_qasm(qasm)
            assert circuit.num_qubits == n
            assert op.name in NATIVE_GATES

    def test_param_full_precision(self):
        assert format_param(0.1) == "0.1"
        assert format_param(1e-7) == "1e-07"
        assert float(format_param(np.float32(0.3))) == float(np.float32(0.3))
        x = 0.123456789012345678
        assert float(format_param(x)) == x

    @pytest.mark.parametrize("bad", [float("nan"), float("inf"), -float("inf")])
    def test_non_finite_param_raises(self, bad):
        with pytest.raises(ValueError, match="finite"):
            format_param(bad)

    def test_non_native_op_rejected_without_decompose(self):
        tape = unitary_tape([qml.Rot(0.1, 0.2, 0.3, wires=0)])
        with pytest.raises(ValueError, match="not native"):
            tape_to_qasm3(tape)

    def test_postselect_rejected(self):
        tape = unitary_tape([qml.Hadamard(0), qml.ops.MidMeasure(0, postselect=1)])
        with pytest.raises(ValueError, match="Post-selected"):
            tape_to_qasm3(tape)

    def test_wire_labels_map_by_position(self):
        tape = unitary_tape([qml.CNOT(wires=["b", "a"]), qml.RX(0.5, wires="z")])
        qasm = tape_to_qasm3(tape, wire_order=["a", "b", "z"])
        assert "cx q[1], q[0];" in qasm
        assert "rx(0.5) q[2];" in qasm
        assert "c[2] = measure q[2];" in qasm

    def test_missing_wire_in_wire_order_raises(self):
        tape = unitary_tape([qml.PauliX("x")])
        with pytest.raises(ValueError, match="not in wire_order"):
            tape_to_qasm3(tape, wire_order=["y"])

    def test_global_phase_sign(self):
        qasm = tape_to_qasm3(unitary_tape([qml.GlobalPhase(0.25, wires=0), qml.PauliX(0)]))
        assert "gphase(-0.25);" in qasm
        arvak.from_qasm(qasm)  # parses

    def test_barrier_and_identity(self):
        tape = unitary_tape([qml.Hadamard(0), qml.Barrier(wires=[0, 1]),
                             qml.Identity(1), qml.CNOT([0, 1])])
        qasm = tape_to_qasm3(tape, measure_all=False)
        assert "barrier q[0], q[1];" in qasm
        assert "id" not in qasm.split("qubit")[1]
        arvak.from_qasm(qasm)

    def test_mid_circuit_measure_and_reset_bits(self):
        tape = unitary_tape([qml.Hadamard(0), qml.ops.MidMeasure(0, reset=True),
                             qml.ops.MidMeasure(1)])
        qasm = tape_to_qasm3(tape)
        assert "bit[4] c;" in qasm
        assert "c[2] = measure q[0];\nreset q[0];" in qasm
        assert "c[3] = measure q[1];" in qasm
        c = arvak.from_qasm(qasm)
        assert c.num_clbits == 4

    def test_decompose_includes_state_prep(self):
        tape = unitary_tape([qml.BasisState(np.array([1, 0, 1]), wires=range(3))])
        (out,), _ = decompose_to_native(tape)
        assert all(op.name in NATIVE_GATES or op.name == "Identity" for op in out.operations)
        assert equal_up_to_phase(tape_matrix(tape, range(3))[:, 0],
                                 tape_matrix(out, range(3))[:, 0])


# ---------------------------------------------------------------------------
# 2. PennyLane → Arvak: unitary equivalence per gate and for random circuits
# ---------------------------------------------------------------------------

ALL_GATES = NATIVE_CATALOGUE + NON_NATIVE_CATALOGUE


class TestPennyLaneToArvakUnitary:

    @pytest.mark.parametrize("entry", ALL_GATES, ids=[_catalogue_id(e) for e in ALL_GATES])
    @pytest.mark.parametrize("seed", [1, 2, 3])
    def test_gate_unitary_roundtrip(self, entry, seed):
        rng = np.random.default_rng(seed)
        ctor, k, n = entry
        op = build(ctor, k, list(range(n)), rng)
        tape = unitary_tape([op])
        circuit = pennylane_to_arvak(tape, wire_labels=list(range(n)))
        assert circuit.num_qubits == n
        assert equal_up_to_phase(tape_matrix(tape, range(n)), arvak_matrix(circuit))

    @needs_qiskit
    @pytest.mark.parametrize("entry", ALL_GATES, ids=[_catalogue_id(e) for e in ALL_GATES])
    def test_gate_unitary_qiskit_oracle(self, entry):
        rng = np.random.default_rng(7)
        ctor, k, n = entry
        op = build(ctor, k, list(range(n)), rng)
        tape = unitary_tape([op])
        circuit = pennylane_to_arvak(tape, wire_labels=list(range(n)))
        assert equal_up_to_phase(tape_matrix(tape, range(n)), qiskit_matrix(circuit))

    @pytest.mark.parametrize("seed", range(25))
    def test_random_circuit_roundtrip(self, seed):
        rng = np.random.default_rng(1000 + seed)
        n = int(rng.integers(1, 5))
        ops = random_ops(rng, n, depth=int(rng.integers(1, 12)))
        tape = unitary_tape(ops)
        circuit = pennylane_to_arvak(tape, wire_labels=list(range(n)))
        assert equal_up_to_phase(tape_matrix(tape, range(n)), arvak_matrix(circuit))

    @needs_qiskit
    @pytest.mark.parametrize("seed", range(10))
    def test_random_circuit_qiskit_oracle(self, seed):
        rng = np.random.default_rng(2000 + seed)
        n = int(rng.integers(2, 5))
        ops = random_ops(rng, n, depth=10)
        tape = unitary_tape(ops)
        circuit = pennylane_to_arvak(tape, wire_labels=list(range(n)))
        assert equal_up_to_phase(tape_matrix(tape, range(n)), qiskit_matrix(circuit))

    def test_phase_shift_no_longer_u1(self):
        """Regression: qml.to_openqasm wrote PhaseShift as u1, which Arvak rejects."""
        tape = unitary_tape([qml.Hadamard(0), qml.PhaseShift(0.3, wires=0)])
        circuit = pennylane_to_arvak(tape)
        assert "p(0.3)" in arvak.to_qasm(circuit)

    def test_qft_template(self):
        tape = unitary_tape([qml.QFT(wires=range(4))])
        circuit = pennylane_to_arvak(tape, wire_labels=range(4))
        assert equal_up_to_phase(tape_matrix(tape, range(4)), arvak_matrix(circuit))

    def test_qubit_unitary_random(self):
        from scipy.stats import unitary_group
        u = unitary_group.rvs(4, random_state=11)
        tape = unitary_tape([qml.QubitUnitary(u, wires=[0, 1])])
        circuit = pennylane_to_arvak(tape, wire_labels=[0, 1])
        assert equal_up_to_phase(u, arvak_matrix(circuit), atol=1e-7)

    def test_qnode_with_trainable_args(self):
        from pennylane import numpy as pnp

        @qml.qnode(qml.device("default.qubit", wires=2))
        def circuit(x):
            qml.RX(x[0], wires=0)
            qml.CRY(x[1], wires=[0, 1])
            return qml.expval(qml.PauliZ(1))

        x = pnp.array([0.3, 1.1], requires_grad=True)
        c = pennylane_to_arvak(circuit, x)
        ref = unitary_tape([qml.RX(0.3, 0), qml.CRY(1.1, [0, 1])])
        assert equal_up_to_phase(tape_matrix(ref, [0, 1]), arvak_matrix(c))

    def test_conditional_is_native(self):
        """Replaces test_conditional_is_deferred (its premise, that qml.cond
        must be deferred onto quantum control, no longer holds): the
        conditional becomes an if block, no extra wire is added, and the
        distribution equals default.qubit exactly (deterministic pairs)."""
        with qml.queuing.AnnotatedQueue() as q:
            qml.Hadamard(0)
            m = qml.measure(0)
            qml.cond(m, qml.PauliX)(1)
        tape = qml.tape.QuantumScript.from_queue(q)
        c = pennylane_to_arvak(tape)
        assert c.has_control_flow()
        assert c.num_qubits == 2  # no deferral wire
        assert "cx" not in arvak.to_qasm(c)
        counts = arvak.run_sim(c, 4000)
        # c[2] is the mid-circuit bit; q0 == q1 == mid-circuit outcome.
        assert set(counts) <= {"000", "111"}
        assert min(counts.get("000", 0), counts.get("111", 0)) > 1700

    def test_conditional_many_measurements_falls_back_to_deferral(self):
        """A condition on more than MAX_CONDITION_MEASUREMENTS measurements
        still takes the deferral path, and it stays correct."""
        from arvak.integrations.pennylane._qasm3 import MAX_CONDITION_MEASUREMENTS

        k = MAX_CONDITION_MEASUREMENTS + 1
        with qml.queuing.AnnotatedQueue() as q:
            for w in range(k):
                qml.PauliX(w)
            ms = [qml.measure(w) for w in range(k)]
            parity = ms[0]
            for m in ms[1:]:
                parity = parity + m
            qml.cond(parity == k, qml.PauliX)(k)
        tape = qml.tape.QuantumScript.from_queue(q)
        c = pennylane_to_arvak(tape)
        assert not c.has_control_flow()
        # deferred: no mid-circuit clbits, only the terminal ones
        assert c.num_clbits == c.num_qubits
        counts = arvak.run_sim(c, 200)
        (key,) = counts
        # every data qubit (and the target) reads 1
        assert key[-(k + 1):] == "1" * (k + 1)

    def test_wire_labels_keep_idle_wires(self):
        tape = unitary_tape([qml.PauliX(2)])
        c = pennylane_to_arvak(tape, wire_labels=[0, 1, 2])
        assert c.num_qubits == 3
        assert arvak.run_sim(c, 10) == {"100": 10}

    def test_default_wire_order_is_first_appearance(self):
        """Documented (wart): without wire_labels, qubit i = tape.wires[i]."""
        tape = unitary_tape([qml.PauliX(3), qml.PauliZ(0)])
        c = pennylane_to_arvak(tape)
        assert c.num_qubits == 2
        assert arvak.run_sim(c, 10) == {"01": 10}


# ---------------------------------------------------------------------------
# 3. Arvak → PennyLane
# ---------------------------------------------------------------------------

def _arvak_builder_circuits():
    """One small Arvak circuit per builder method (exercising the emitter)."""
    out = []
    one = ["x", "y", "z", "h", "s", "sdg", "t", "tdg", "sx"]
    for g in one:
        c = arvak.Circuit(g, 1)
        getattr(c, g)(0)
        out.append((g, c))
    for g, args in [("rx", (0.37, 0)), ("ry", (-1.2, 0)), ("rz", (2.5, 0)),
                    ("p", (0.7, 0)), ("u", (0.1, 0.2, 0.3, 0)), ("prx", (0.4, 1.3, 0))]:
        c = arvak.Circuit(g, 1)
        c.h(0)
        getattr(c, g)(*args)
        out.append((g, c))
    for g, args in [("cx", (0, 1)), ("cy", (0, 1)), ("cz", (0, 1)), ("swap", (0, 1)),
                    ("iswap", (0, 1)), ("cp", (0.9, 0, 1)), ("crz", (1.7, 1, 0))]:
        c = arvak.Circuit(g, 2)
        c.h(0)
        c.ry(0.3, 1)
        getattr(c, g)(*args)
        out.append((g, c))
    for g in ["ccx", "cswap"]:
        c = arvak.Circuit(g, 3)
        c.h(0)
        c.h(1)
        c.ry(0.4, 2)
        getattr(c, g)(0, 1, 2)
        out.append((g, c))
    out.append(("qft5", arvak.Circuit.qft(5)))
    out.append(("ghz4", arvak.Circuit.ghz(4)))
    return out


ARVAK_CIRCUITS = _arvak_builder_circuits()


class TestArvakToPennyLane:

    @needs_qiskit
    @pytest.mark.parametrize("name,circuit", ARVAK_CIRCUITS, ids=[n for n, _ in ARVAK_CIRCUITS])
    def test_builder_gate_matches_qiskit_oracle(self, name, circuit):
        assert equal_up_to_phase(qiskit_matrix(circuit), arvak_matrix(circuit))

    @needs_qiskit
    @pytest.mark.parametrize("src", [
        "U(0.1, 0.2, 0.3) q[0];",
        "prx(0.1, 0.2) q[0];\necr q[0], q[1];",
        "iswap q[0], q[1];\nsxdg q[1];",
        "rxx(0.3) q[0], q[1];\nryy(-0.7) q[1], q[0];\nrzz(1.1) q[0], q[1];",
        "rz(-(pi/2+0.1)) q[0];\ncp(2*pi/3) q[0], q[1];",
        "crx(0.2) q[0], q[1];\ncry(0.4) q[1], q[0];\nch q[0], q[1];",
        "rx(1e-7) q[0];\nry(-0.0) q[1];",
    ])
    def test_emitted_constructs_match_qiskit_oracle(self, src):
        circuit = arvak.from_qasm(f"OPENQASM 3.0;\nqubit[2] q;\n{src}")
        assert equal_up_to_phase(qiskit_matrix(circuit), arvak_matrix(circuit))

    def test_constant_math_function_in_arvak_parser(self):
        """Regression (fixed in 3.0): constant math-function arguments."""
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[1] q;\nry(sin(0.3)) q[0];")
        assert equal_up_to_phase(qml.matrix(qml.RY(math.sin(0.3), 0)), arvak_matrix(c))

    def test_U_gate_regression(self):
        """Regression: Arvak emits uppercase ``U``; the parser rejected it."""
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[1] q;\nU(0.1, 0.2, 0.3) q[0];")
        assert equal_up_to_phase(qml.matrix(qml.U3(0.1, 0.2, 0.3, wires=0)), arvak_matrix(c))

    def test_gate_definitions_regression(self):
        """Regression: ``gate prx(...) {...}`` header lines broke the parser."""
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[2] q;\nprx(0.1, 0.2) q[0];\necr q[0], q[1];")
        assert "gate prx" in arvak.to_qasm(c)
        result = arvak_to_pennylane(c)()
        assert np.isclose(result[0], -math.cos(0.1))

    def test_nested_parentheses_regression(self):
        # Since 3.0 the emitter folds constant expressions to literals, so a
        # symbolic angle is needed to make it emit nested parentheses.
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[1] q;\nrz(-((t/2)+0.1)) q[0];")
        assert "(((" in arvak.to_qasm(c)
        qf = arvak_to_qfunc(c, parameters={"t": np.pi})
        assert equal_up_to_phase(qml.matrix(qml.RZ(-(np.pi / 2 + 0.1), wires=0)),
                                 qml.matrix(qf, wire_order=[0])())

    def test_symbolic_parameter_binding(self):
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[1] q;\nrx(theta) q[0];")
        with pytest.raises(ValueError, match="Unbound QASM parameter 'theta'"):
            arvak_to_qfunc(c)
        qf = arvak_to_qfunc(c, parameters={"theta": 0.8})
        assert equal_up_to_phase(qml.matrix(qml.RX(0.8, 0)), qml.matrix(qf, wire_order=[0])())

    def test_delay_and_barrier_tolerated(self):
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[2] q;\nh q[0];\nbarrier q[0], q[1];"
                            "\ndelay[10dt] q[0];\ncx q[0], q[1];")
        with qml.queuing.AnnotatedQueue() as q:
            arvak_to_qfunc(c)()
        names = [op.name for op in q.queue]
        assert names == ["Hadamard", "Barrier", "CNOT"]

    def test_mid_circuit_measure_and_reset(self):
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[1] q;\nbit[2] c;\nx q[0];\n"
                            "c[0] = measure q[0];\nreset q[0];\nc[1] = measure q[0];")
        qf = arvak_to_qfunc(c)
        assert qf.has_mid_circuit_measurements
        assert np.allclose(arvak_to_pennylane(c)(), [1.0])  # reset → |0>

    def test_mid_circuit_measure_collapses(self):
        """H; measure; H must give 50/50, not the coherent |0>."""
        c = arvak.from_qasm("OPENQASM 3.0;\nqubit[1] q;\nbit[2] c;\nh q[0];\n"
                            "c[0] = measure q[0];\nh q[0];\nc[1] = measure q[0];")
        assert np.allclose(arvak_to_pennylane(c)(), [0.0], atol=1e-9)

    def test_terminal_measurements_dropped(self):
        with qml.queuing.AnnotatedQueue() as q:
            arvak_to_qfunc(arvak.Circuit.bell())()
        assert [op.name for op in q.queue] == ["Hadamard", "CNOT"]

    @pytest.mark.parametrize("src,match", [
        ("gate foo a { h a; }\nfoo q[0];", "gate definition 'foo'"),
        ("fancy q[0];", "no PennyLane mapping"),
        ("rx(0.1, 0.2) q[0];", "expects 1 parameter"),
        ("h q[5];", "out of range"),
        ("h r[0];", "Unknown qubit operand"),
        ("if (c[0] == 1) x q[0];", "control flow"),
        ("rx(__import__('os')) q[0];", "Unsupported|Unbound"),
        ("rx(2**100000) q[0];", "Exponent too large"),
        ("h q[0]", "Unterminated"),
    ])
    def test_parser_errors(self, src, match):
        qasm = f"OPENQASM 3.0;\nqubit[2] q;\nbit[1] c;\n{src}"
        with pytest.raises(ValueError, match=match):
            with qml.queuing.AnnotatedQueue():
                _apply_qasm_to_pennylane(qasm, 2)

    @pytest.mark.parametrize("expr,value", [
        ("pi", math.pi), ("-pi/4", -math.pi / 4), ("2*pi/3", 2 * math.pi / 3),
        ("((pi / 2.0) + 0.1)", math.pi / 2 + 0.1), ("1e-7", 1e-7), ("π", math.pi),
        ("tau", math.tau), ("sqrt(2)", math.sqrt(2)), ("-(((0.5)))", -0.5), ("2**3", 8.0),
    ])
    def test_param_expressions(self, expr, value):
        assert math.isclose(_parse_param(expr), value)

    def test_qasm2_registers(self):
        qasm = ('OPENQASM 2.0;\ninclude "qelib1.inc";\nqreg a[1];\nqreg b[2];\ncreg c[3];\n'
                'x b[1];\ncx b[1], a[0];\nmeasure a[0] -> c[0];\nmeasure b -> c;')
        n, ops = _parse_qasm(qasm)
        assert n == 3
        assert ops[0] == ("gate", "x", [], [2])
        assert ops[1] == ("gate", "cx", [], [2, 0])

    def test_empty_circuit(self):
        c = arvak.Circuit("empty", 2)
        assert np.allclose(arvak_to_pennylane(c)(), [1.0, 1.0])

    @pytest.mark.parametrize("seed", range(10))
    def test_roundtrip_random(self, seed):
        """PennyLane → Arvak → PennyLane keeps the unitary."""
        rng = np.random.default_rng(3000 + seed)
        n = int(rng.integers(1, 5))
        tape = unitary_tape(random_ops(rng, n, depth=8))
        c = pennylane_to_arvak(tape, wire_labels=range(n))
        back = qml.tape.make_qscript(arvak_to_qfunc(c))()
        assert equal_up_to_phase(tape_matrix(tape, range(n)), tape_matrix(back, range(n)))


# ---------------------------------------------------------------------------
# 4. ArvakDevice: measurements vs default.qubit
# ---------------------------------------------------------------------------

SHOTS = 20_000
TOL = 5 / math.sqrt(SHOTS)  # 5σ for a ±1-valued observable


def _ansatz(x):
    qml.RY(x[0], wires=0)
    qml.RX(x[1], wires=1)
    qml.CNOT(wires=[0, 1])
    qml.RZ(x[2], wires=2)
    qml.Hadamard(wires=2)
    qml.CRY(x[3], wires=[1, 2])


PAULI_WORDS = [
    qml.PauliZ(0), qml.PauliX(1), qml.PauliY(2),
    qml.PauliZ(0) @ qml.PauliZ(1), qml.PauliX(0) @ qml.PauliY(2),
    qml.PauliY(0) @ qml.PauliX(1) @ qml.PauliZ(2), qml.Identity(1),
]


class TestDeviceMeasurements:

    @pytest.mark.parametrize("obs", PAULI_WORDS, ids=lambda o: str(o))
    def test_expval_pauli_words(self, obs):
        x = np.array([0.4, -1.1, 0.7, 2.0])

        def qf(x):
            _ansatz(x)
            return qml.expval(obs)
        got, ref = run_qnode_pair(qf, 3, SHOTS, x)
        assert abs(got - ref) < TOL

    @pytest.mark.parametrize("obs", PAULI_WORDS[:6], ids=lambda o: str(o))
    def test_var_pauli_words(self, obs):
        x = np.array([0.4, -1.1, 0.7, 2.0])

        def qf(x):
            _ansatz(x)
            return qml.var(obs)
        got, ref = run_qnode_pair(qf, 3, SHOTS, x)
        assert abs(got - ref) < 2 * TOL

    def test_hamiltonian_and_sum_ops(self):
        H = qml.Hamiltonian([0.5, -0.8, 1.2, 0.3],
                            [qml.Identity(0), qml.PauliZ(0) @ qml.PauliZ(1),
                             qml.PauliX(2), qml.PauliY(0) @ qml.PauliY(1)])
        S = 0.7 * qml.PauliX(0) + qml.prod(qml.PauliZ(1), qml.PauliY(2)) - 0.2 * qml.PauliZ(2)
        x = np.array([0.3, 0.9, -0.4, 1.3])

        def qf(x):
            _ansatz(x)
            return qml.expval(H), qml.expval(S)
        got, ref = run_qnode_pair(qf, 3, SHOTS, x)
        assert abs(got[0] - ref[0]) < 3 * TOL
        assert abs(got[1] - ref[1]) < 3 * TOL

    def test_hermitian_observable(self):
        rng = np.random.default_rng(5)
        a = rng.normal(size=(4, 4)) + 1j * rng.normal(size=(4, 4))
        h = (a + a.conj().T) / 4
        x = np.array([0.3, 0.9, -0.4, 1.3])

        def qf(x):
            _ansatz(x)
            return qml.expval(qml.Hermitian(h, wires=[0, 2]))
        got, ref = run_qnode_pair(qf, 3, SHOTS, x)
        scale = np.max(np.abs(np.linalg.eigvalsh(h)))
        assert abs(got - ref) < TOL * scale * 2

    @pytest.mark.parametrize("wires", [[0], [2, 0], [0, 1, 2], [1, 2]])
    def test_probs_wire_subsets(self, wires):
        x = np.array([0.3, 0.9, -0.4, 1.3])

        def qf(x):
            _ansatz(x)
            return qml.probs(wires=wires)
        got, ref = run_qnode_pair(qf, 3, SHOTS, x)
        assert tvd(got, ref) < 0.03

    def test_probs_of_observable(self):
        def qf():
            qml.Hadamard(0)
            return qml.probs(op=qml.PauliX(0))
        got, ref = run_qnode_pair(qf, 1, 500)
        assert np.allclose(got, [1, 0])

    def test_sample_and_counts(self):
        def qf():
            qml.PauliX(1)
            qml.Hadamard(2)
            return (qml.sample(wires=[0, 1]), qml.sample(qml.PauliZ(1)),
                    qml.counts(wires=[1, 0]), qml.counts(qml.PauliZ(0) @ qml.PauliZ(1)))
        dev = ArvakDevice(wires=3, shots=300)
        s_bits, s_obs, c_bits, c_obs = qml.QNode(qf, dev)()
        assert np.asarray(s_bits).shape == (300, 2)
        assert np.all(np.asarray(s_bits) == [0, 1])
        assert np.all(np.asarray(s_obs) == -1)
        assert c_bits == {"10": 300}
        assert {float(k): int(v) for k, v in c_obs.items()} == {-1.0: 300}

    def test_counts_all_outcomes(self):
        @qml.qnode(ArvakDevice(wires=2, shots=50))
        def qf():
            qml.PauliX(0)
            return qml.counts(all_outcomes=True)
        assert qf() == {"00": 0, "01": 0, "10": 50, "11": 0}

    def test_state_rejected(self):
        @qml.qnode(ArvakDevice(wires=1))
        def qf():
            return qml.state()
        with pytest.raises(qml.exceptions.DeviceError, match="not accepted"):
            qf()


# ---------------------------------------------------------------------------
# 5. wire labels and bit ordering
# ---------------------------------------------------------------------------

class TestWiresAndOrdering:

    @pytest.mark.parametrize("n", [1, 2, 3, 5, 8])
    def test_one_hot_bit_ordering(self, n):
        for k in range(n):
            @qml.qnode(ArvakDevice(wires=n, shots=20))
            def qf():
                qml.PauliX(k)
                return qml.probs(wires=range(n)), qml.sample(wires=range(n))
            probs, sample = qf()
            expected = np.zeros(2 ** n)
            expected[1 << (n - 1 - k)] = 1
            assert np.allclose(probs, expected), (n, k)
            assert np.all(np.asarray(sample).reshape(20, n)[:, k] == 1)

    def test_string_wire_labels(self):
        wires = ["anc", "data", "x"]

        def qf():
            qml.PauliX("x")
            qml.Hadamard("anc")
            qml.CNOT(wires=["anc", "data"])
            return qml.probs(wires=["x", "data"]), qml.expval(qml.PauliZ("x"))
        got, ref = run_qnode_pair(qf, wires, 4000)
        assert tvd(got[0], ref[0]) < 0.04
        assert got[1] == -1.0

    def test_noncontiguous_int_labels(self):
        def qf():
            qml.PauliX(7)
            qml.CNOT(wires=[7, 1])
            return qml.probs(wires=[1, 3, 7])
        dev = ArvakDevice(wires=[3, 7, 1], shots=100)
        assert np.allclose(qml.QNode(qf, dev)(), [0, 0, 0, 0, 0, 1, 0, 0])

    def test_device_without_wires(self):
        @qml.qnode(ArvakDevice(shots=100))
        def qf():
            qml.PauliX("q")
            return qml.probs()
        assert np.allclose(qf(), [0, 1])

    def test_wire_not_on_device_rejected(self):
        @qml.qnode(ArvakDevice(wires=2))
        def qf():
            qml.PauliX(5)
            return qml.probs()
        with pytest.raises(qml.wires.WireError):
            qf()

    def test_measure_idle_wire(self):
        @qml.qnode(ArvakDevice(wires=3, shots=100))
        def qf():
            qml.PauliX(0)
            return qml.expval(qml.PauliZ(2)), qml.probs(wires=[2])
        e, p = qf()
        assert e == 1.0 and np.allclose(p, [1, 0])

    def test_empty_circuit(self):
        @qml.qnode(ArvakDevice(wires=2, shots=64))
        def qf():
            return qml.probs(wires=[0, 1])
        assert np.allclose(qf(), [1, 0, 0, 0])

    def test_wide_ghz(self):
        n = 16

        @qml.qnode(ArvakDevice(wires=n, shots=400))
        def qf():
            qml.Hadamard(0)
            for i in range(n - 1):
                qml.CNOT(wires=[i, i + 1])
            return qml.counts()
        counts = qf()
        assert set(counts) <= {"0" * n, "1" * n}
        assert sum(counts.values()) == 400


# ---------------------------------------------------------------------------
# 6. shots, shot vectors, analytic mode, batching
# ---------------------------------------------------------------------------

class TestShotsAndBatching:

    def test_analytic_tape_uses_default_shots(self):
        @qml.qnode(ArvakDevice(wires=1))
        def qf():
            qml.Hadamard(0)
            return qml.sample(wires=0)
        assert np.asarray(qf()).shape == (DEFAULT_SHOTS,)

    def test_device_shots_and_set_shots_override(self):
        def qf():
            return qml.sample(wires=0)
        dev = ArvakDevice(wires=1, shots=33)
        assert np.asarray(qml.QNode(qf, dev)()).shape == (33,)
        assert np.asarray(qml.set_shots(qml.QNode(qf, dev), shots=17)()).shape == (17,)

    @pytest.mark.parametrize("bad", [0, -5, 1.5, True, "10"])
    def test_invalid_device_shots(self, bad):
        with pytest.raises(ValueError, match="positive integer"):
            ArvakDevice(wires=1, shots=bad)

    def test_numpy_int_shots_accepted(self):
        assert ArvakDevice(wires=1, shots=np.int64(10))._default_shots == 10

    def test_shot_vector_regression(self):
        """Regression: shot vectors crashed ('str' object has no attribute 'items')."""
        dev = ArvakDevice(wires=2)

        @qml.set_shots(shots=[100, (200, 2)])
        @qml.qnode(dev)
        def qf():
            qml.PauliX(0)
            return qml.expval(qml.PauliZ(0)), qml.sample(wires=[0, 1]), qml.probs(wires=[1])
        res = qf()
        assert len(res) == 3
        for (e, s, p), n in zip(res, [100, 200, 200]):
            assert e == -1.0
            assert np.asarray(s).shape == (n, 2)
            assert np.allclose(p, [1, 0])

    def test_shot_vector_structure_matches_default_qubit(self):
        def qf():
            qml.Hadamard(0)
            return qml.expval(qml.PauliZ(0)), qml.probs(wires=[0])
        a = qml.set_shots(qml.QNode(qf, ArvakDevice(wires=1)), shots=[10, 20])()
        b = qml.set_shots(qml.QNode(qf, qml.device("default.qubit", wires=1)), shots=[10, 20])()
        assert len(a) == len(b) == 2
        assert all(len(x) == len(y) for x, y in zip(a, b))
        assert all(np.shape(x[1]) == np.shape(y[1]) for x, y in zip(a, b))

    def test_parameter_broadcasting_regression(self):
        """Regression: broadcasted parameters were written into QASM as arrays."""
        @qml.qnode(ArvakDevice(wires=1, shots=500))
        def qf(x):
            qml.RX(x, wires=0)
            return qml.expval(qml.PauliZ(0))
        res = qf(np.array([0.0, np.pi, np.pi / 2]))
        assert np.shape(res) == (3,)
        assert res[0] == 1.0 and res[1] == -1.0 and abs(res[2]) < 0.25

    def test_batch_execute(self):
        dev = ArvakDevice(wires=2, shots=SHOTS)
        ref = qml.device("default.qubit", wires=2)
        rng = np.random.default_rng(9)
        tapes = [qml.tape.QuantumScript(random_ops(rng, 2, 6),
                                        [qml.expval(qml.PauliZ(0) @ qml.PauliX(1)),
                                         qml.probs(wires=[1])])
                 for _ in range(6)]
        got = qml.execute(tapes, dev)
        want = qml.execute(tapes, ref)
        assert len(got) == 6
        for g, w in zip(got, want):
            assert abs(g[0] - w[0]) < TOL
            assert tvd(g[1], w[1]) < 0.03

    def test_execute_rejects_unpreprocessed_tape(self):
        dev = ArvakDevice(wires=1)
        tape = qml.tape.QuantumScript([qml.PauliX(0)], [qml.expval(qml.PauliZ(0))], shots=10)
        with pytest.raises(NotImplementedError, match="preprocess"):
            dev.execute(tape)

    def test_manual_preprocess_then_execute(self):
        dev = ArvakDevice(wires=1, shots=50)
        tape = qml.tape.QuantumScript([qml.PauliX(0)], [qml.expval(qml.PauliZ(0))])
        program, _ = dev.preprocess()
        tapes, fn = program((tape,))
        assert fn(dev.execute(tapes))[0] == -1.0


# ---------------------------------------------------------------------------
# 7. mid-circuit measurements on the device
# ---------------------------------------------------------------------------

class TestDeviceMidCircuit:

    def test_measure_and_cond_regression(self):
        """Regression: qml.measure + qml.cond failed to parse in Arvak."""
        def qf():
            qml.Hadamard(0)
            m = qml.measure(0)
            qml.cond(m, qml.PauliX)(1)
            return qml.probs(wires=[0, 1])
        got = qml.QNode(qf, ArvakDevice(shots=8000))()
        ref = qml.QNode(qf, qml.device("default.qubit"))()
        assert tvd(got, ref) < 0.03

    def test_reset_regression(self):
        @qml.qnode(ArvakDevice(shots=200))
        def qf():
            qml.PauliX(0)
            qml.measure(0, reset=True)
            return qml.probs(wires=[0])
        assert np.allclose(qf(), [1, 0])

    def test_measurement_value_statistics(self):
        def qf():
            qml.RY(1.0, wires=0)
            m = qml.measure(0)
            return qml.expval(m), qml.probs(op=m)
        got = qml.QNode(qf, ArvakDevice(shots=SHOTS))()
        ref = qml.QNode(qf, qml.device("default.qubit"))()
        assert abs(got[0] - ref[0]) < TOL
        assert tvd(got[1], ref[1]) < 0.03

    def test_postselect_rejected(self):
        @qml.qnode(ArvakDevice(shots=10))
        def qf():
            qml.Hadamard(0)
            qml.measure(0, postselect=1)
            return qml.probs(wires=[0])
        with pytest.raises(Exception, match="(?i)postselect"):
            qf()


# ---------------------------------------------------------------------------
# 8. gradients
# ---------------------------------------------------------------------------

class TestGradients:

    def test_parameter_shift_matches_analytic(self):
        from pennylane import numpy as pnp
        H = qml.Hamiltonian([1.0, 0.5], [qml.PauliZ(0) @ qml.PauliZ(1), qml.PauliX(2)])

        def qf(x):
            _ansatz(x)
            return qml.expval(H)
        x = pnp.array([0.4, -1.1, 0.7, 2.0], requires_grad=True)
        dev = ArvakDevice(wires=3, shots=SHOTS)
        g = qml.grad(qml.QNode(qf, dev, diff_method="parameter-shift"))(x)
        g_ref = qml.grad(qml.QNode(qf, qml.device("default.qubit", wires=3)))(x)
        assert np.allclose(g, g_ref, atol=0.06)

    def test_jacobian_multi_output(self):
        from pennylane import numpy as pnp

        def qf(x):
            qml.RX(x[0], wires=0)
            qml.RY(x[1], wires=1)
            qml.CNOT(wires=[0, 1])
            return qml.probs(wires=[1])
        x = pnp.array([0.6, 1.2], requires_grad=True)
        j = qml.jacobian(qml.QNode(qf, ArvakDevice(wires=2, shots=SHOTS),
                                   diff_method="parameter-shift"))(x)
        j_ref = qml.jacobian(qml.QNode(qf, qml.device("default.qubit", wires=2)))(x)
        assert np.shape(j) == np.shape(j_ref)
        assert np.allclose(j, j_ref, atol=0.04)

    def test_best_diff_method_is_parameter_shift(self):
        from pennylane import numpy as pnp

        @qml.qnode(ArvakDevice(wires=1, shots=SHOTS))
        def qf(x):
            qml.RX(x, wires=0)
            return qml.expval(qml.PauliZ(0))
        g = qml.grad(qf)(pnp.array(0.9, requires_grad=True))
        assert abs(g + math.sin(0.9)) < 0.05


# ---------------------------------------------------------------------------
# 9. templates
# ---------------------------------------------------------------------------

class TestTemplates:

    @pytest.mark.parametrize("seed", [0, 1, 2])
    def test_strongly_entangling_layers(self, seed):
        rng = np.random.default_rng(seed)
        w = rng.uniform(0, 2 * np.pi, qml.StronglyEntanglingLayers.shape(n_layers=2, n_wires=3))

        def qf(w):
            qml.StronglyEntanglingLayers(w, wires=range(3))
            return qml.expval(qml.PauliZ(0) @ qml.PauliX(2)), qml.probs(wires=[0, 1, 2])
        got, ref = run_qnode_pair(qf, 3, SHOTS, w)
        assert abs(got[0] - ref[0]) < TOL
        assert tvd(got[1], ref[1]) < 0.04

    def test_qaoa_maxcut_layers(self):
        import networkx as nx
        graph = nx.cycle_graph(4)
        cost_h, mixer_h = qml.qaoa.maxcut(graph)

        def qf(params):
            for w in range(4):
                qml.Hadamard(w)
            for gamma, alpha in params:
                qml.qaoa.cost_layer(gamma, cost_h)
                qml.qaoa.mixer_layer(alpha, mixer_h)
            return qml.expval(cost_h)
        params = np.array([[0.5, 0.3], [0.2, 0.7]])
        got, ref = run_qnode_pair(qf, 4, SHOTS, params)
        assert abs(got - ref) < 4 * 5 * TOL / 2  # 4 ZZ terms with coeff 0.5

    @pytest.mark.parametrize("template", ["angle", "amplitude", "basic", "qft", "grover",
                                          "trotter", "basis"])
    def test_misc_templates(self, template):
        n = 3
        feats = np.array([0.3, -0.8, 1.4])

        def qf():
            if template == "angle":
                qml.AngleEmbedding(feats, wires=range(n), rotation="Y")
            elif template == "amplitude":
                qml.AmplitudeEmbedding(np.arange(1, 9, dtype=float), wires=range(n),
                                       normalize=True)
            elif template == "basic":
                qml.BasicEntanglerLayers(np.array([[0.4, 0.5, 0.6]]), wires=range(n))
            elif template == "qft":
                qml.BasisState(np.array([1, 0, 1]), wires=range(n))
                qml.QFT(wires=range(n))
            elif template == "grover":
                for w in range(n):
                    qml.Hadamard(w)
                qml.GroverOperator(wires=range(n))
            elif template == "trotter":
                H = qml.Hamiltonian([0.4, 0.7], [qml.PauliX(0) @ qml.PauliX(1),
                                                 qml.PauliZ(1) @ qml.PauliZ(2)])
                qml.ApproxTimeEvolution(H, 0.8, 2)
            elif template == "basis":
                qml.BasisState(np.array([0, 1, 1]), wires=range(n))
            return qml.probs(wires=range(n))
        got, ref = run_qnode_pair(qf, n, SHOTS)
        assert tvd(got, ref) < 0.04


# ---------------------------------------------------------------------------
# 10. randomized device-vs-oracle distribution tests
# ---------------------------------------------------------------------------

class TestRandomizedDevice:

    @pytest.mark.parametrize("seed", range(15))
    def test_random_circuit_distribution(self, seed):
        rng = np.random.default_rng(5000 + seed)
        n = int(rng.integers(1, 5))
        ops = random_ops(rng, n, depth=int(rng.integers(1, 15)))
        tape = qml.tape.QuantumScript(ops, [qml.probs(wires=range(n))], shots=8000)
        got = qml.execute([tape], ArvakDevice(wires=n))[0]
        want = exact_probs(ops, list(range(n)))
        assert tvd(got, want) < 0.05, (seed, [op.name for op in ops])

    @pytest.mark.parametrize("seed", range(10))
    def test_random_pauli_expval(self, seed):
        rng = np.random.default_rng(6000 + seed)
        n = 3
        ops = random_ops(rng, n, depth=10)
        paulis = [qml.Identity, qml.PauliX, qml.PauliY, qml.PauliZ]
        word = qml.prod(*[paulis[rng.integers(4)](w) for w in range(n)])
        tape = qml.tape.QuantumScript(ops, [qml.expval(word)], shots=SHOTS)
        got = qml.execute([tape], ArvakDevice(wires=n))[0]
        want = qml.execute([tape.copy(shots=None)], qml.device("default.qubit", wires=n))[0]
        assert abs(got - want) < TOL


# ---------------------------------------------------------------------------
# 11. compile with coupling maps (PennyLane → Arvak → compile → oracle)
# ---------------------------------------------------------------------------

def _grid(rows, cols):
    edges = []
    for r in range(rows):
        for c in range(cols):
            i = r * cols + c
            if c + 1 < cols:
                edges.append((i, i + 1))
            if r + 1 < rows:
                edges.append((i, i + cols))
    return arvak.CouplingMap.from_edge_list(rows * cols, edges)


GARNET_EDGES = [(0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9),
                (5, 6), (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10),
                (9, 14), (10, 11), (10, 15), (11, 16), (12, 13), (13, 14), (13, 17),
                (14, 15), (14, 18), (15, 16), (15, 19), (17, 18), (18, 19)]
FALCON_EDGES = [(0, 1), (1, 2), (1, 4), (2, 3), (3, 5), (4, 7), (5, 8), (6, 7), (7, 10),
                (8, 9), (8, 11), (10, 12), (11, 14), (12, 13), (12, 15), (13, 14),
                (14, 16), (15, 18), (16, 19), (17, 18), (18, 21), (19, 20), (19, 22),
                (21, 23), (22, 25), (23, 24), (24, 25), (25, 26)]

COUPLING_MAPS = {
    "linear5": lambda: arvak.CouplingMap.linear(5),
    "grid3x3": lambda: _grid(3, 3),
    "garnet20": lambda: arvak.CouplingMap.from_edge_list(20, GARNET_EDGES),
    "heavyhex27": lambda: arvak.CouplingMap.from_edge_list(27, FALCON_EDGES),
}
BASES = {
    "none": lambda: None,
    "iqm": lambda: arvak.BasisGates.iqm(),
    "ibm": lambda: arvak.BasisGates.ibm(),
}


def compiled_clbit_probs(circuit):
    """Exact clbit distribution of an Arvak circuit, evaluated by default.qubit.

    Every measurement becomes ``qml.measure`` (so measurements followed by
    SWAPs collapse correctly) and the result is ``probs`` over the clbits in
    order c[0], c[1], ... (c[0] most significant, PennyLane convention).
    Only touched physical qubits are simulated.
    """
    table_ops = _parse_qasm(arvak.to_qasm(circuit))[1]
    from arvak.integrations.pennylane.converter import _make_gate_table
    table = _make_gate_table()
    clbit_of = []
    for line in arvak.to_qasm(circuit).splitlines():
        line = line.strip()
        if "= measure" in line:
            clbit_of.append(int(line.split("]")[0].split("[")[1]))

    def qf():
        mvals = {}
        k = 0
        for kind, name, params, wires in table_ops:
            if kind == "gate":
                table[name][1](params, wires if len(wires) > 1 else wires[0])
            elif kind == "measure":
                mvals[clbit_of[k]] = qml.measure(wires[0])
                k += 1
            elif kind == "reset":
                qml.measure(wires[0], reset=True)
        return qml.probs(op=[mvals[i] for i in sorted(mvals)])
    return np.asarray(qml.QNode(qf, qml.device("default.qubit"))())


class TestCompileEquivalence:

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    @pytest.mark.parametrize("cmap", list(COUPLING_MAPS))
    @pytest.mark.parametrize("basis", list(BASES))
    def test_compiled_distribution_exact(self, level, cmap, basis):
        rng = np.random.default_rng(zlib.crc32(f"{level}-{cmap}-{basis}".encode()))
        n = 4
        ops = random_ops(rng, n, depth=8)
        tape = unitary_tape(ops)
        circuit = pennylane_to_arvak(tape, wire_labels=range(n))
        compiled = arvak.compile(circuit, coupling_map=COUPLING_MAPS[cmap](),
                                 basis_gates=BASES[basis](), optimization_level=level)
        want = exact_probs(ops, list(range(n)))
        got = compiled_clbit_probs(compiled)
        assert np.allclose(got, want, atol=1e-7), (level, cmap, basis)

    @pytest.mark.parametrize("level", [0, 1])
    @pytest.mark.parametrize("cmap", ["linear5", "grid3x3"])
    def test_compiled_on_sim(self, level, cmap):
        rng = np.random.default_rng(level * 10 + len(cmap))
        n = 3
        ops = random_ops(rng, n, depth=6)
        circuit = pennylane_to_arvak(unitary_tape(ops), wire_labels=range(n))
        compiled = arvak.compile(circuit, coupling_map=COUPLING_MAPS[cmap](),
                                 optimization_level=level)
        shots = 8000
        got = counts_to_probs(arvak.run_sim(compiled, shots), n, shots)
        assert tvd(got, exact_probs(ops, list(range(n)))) < 0.05

    def test_barrier_survives_routing(self):
        """Regression target for #59: 3q barrier + 1q ops behind it."""
        ops = [qml.Hadamard(0), qml.Barrier(wires=[0, 1, 2]), qml.PauliX(2),
               qml.CNOT([0, 2]), qml.RY(0.4, 1)]
        circuit = pennylane_to_arvak(unitary_tape(ops), wire_labels=range(3))
        for level in range(4):
            compiled = arvak.compile(circuit, coupling_map=arvak.CouplingMap.linear(3),
                                     optimization_level=level)
            got = compiled_clbit_probs(compiled)
            assert np.allclose(got, exact_probs(ops, [0, 1, 2]), atol=1e-7), level

    def test_sim_counts_after_routing_with_measure_then_swap(self):
        """Regression (fixed in 3.0): the sim collapses at measurements."""
        ops = [qml.RY(0.3, 2), qml.CNOT([2, 3]), qml.Hadamard(0), qml.CNOT([0, 1])]
        circuit = pennylane_to_arvak(unitary_tape(ops), wire_labels=range(4))
        compiled = arvak.compile(circuit, coupling_map=arvak.CouplingMap.linear(4),
                                 optimization_level=2)
        # the compiled circuit itself is correct …
        want = exact_probs(ops, [0, 1, 2, 3])
        assert np.allclose(compiled_clbit_probs(compiled), want, atol=1e-7)
        # … and the simulator reports it correctly
        shots = 8000
        got = counts_to_probs(arvak.run_sim(compiled, shots), 4, shots)
        assert tvd(got, want) < 0.05


# ---------------------------------------------------------------------------
# 12. native mid-circuit measurement export (core sim semantics)
# ---------------------------------------------------------------------------

class TestNativeMidCircuitExport:

    def test_reset_semantics_on_sim(self):
        tape = unitary_tape([qml.PauliX(0), qml.ops.MidMeasure(0, reset=True)])
        c = pennylane_to_arvak(tape)
        assert c.num_clbits == 2
        counts = arvak.run_sim(c, 200)
        # clbit 0 = final value of wire 0, which reset forces to 0
        assert all(bits[-1] == "0" for bits in counts)

    def test_mid_circuit_measure_value_on_sim(self):
        """Regression (fixed in 3.0): the sim collapses at measurements."""
        tape = unitary_tape([qml.PauliX(0), qml.ops.MidMeasure(0), qml.PauliX(0)])
        c = pennylane_to_arvak(tape)
        # c[1] (mid-circuit) must be 1, c[0] (final) must be 0 → "10"
        assert arvak.run_sim(c, 100) == {"10": 100}


# ---------------------------------------------------------------------------
# 13. plugin / construction
# ---------------------------------------------------------------------------

class TestPlugin:

    def test_qml_device_entry_point(self):
        dev = qml.device("arvak.qpu", wires=2, shots=10)
        assert isinstance(dev, ArvakDevice)
        assert dev._default_shots == 10

    def test_repr_contains_backend(self):
        assert "backend='sim'" in repr(ArvakDevice(wires=1))

    def test_unknown_backend_raises_on_execute(self):
        dev = ArvakDevice(wires=1, backend="no_such_backend")

        @qml.qnode(dev)
        def qf():
            return qml.probs(wires=[0])
        with pytest.raises(Exception):
            qf()
