"""PennyLane integration: ``qml.measure`` + ``qml.cond`` (feed-forward).

Oracle: ``default.qubit`` with mid-circuit measurements. The exact
reference is ``default.qubit`` analytic with ``mcm_method="tree-traversal"``
(branch enumeration); ``mcm_method="one-shot"`` (sampled, PennyLane's
hardware-like semantics) is checked against it too. ``"deferred"`` is not
used as the reference: for a nested ``qml.cond`` PennyLane 0.45's
``defer_measurements`` drops the inner condition (see
``test_pennylane_deferred_nested_cond_disagrees``), while one-shot and
tree-traversal agree with Arvak. Covered paths:

* ``ArvakDevice`` on ``sim`` keeps mid-circuit measurements and
  ``qml.cond`` native (no deferral wires) and matches the oracle; it still
  defers when a measurement process reads a mid-circuit value, for
  ``mcm_method="deferred"`` and on backends without dynamic circuits,
* ``pennylane_to_arvak`` emits if blocks (``m``, ``~m``, ``m0 & m1``,
  ``m0 + 2*m1 == 2``, true/false functions, non-native conditioned ops,
  resets) checked with ``arvak.run_sim``,
* ``arvak_to_qfunc`` / ``arvak_to_pennylane`` turn Arvak blocks into
  ``qml.cond`` (bit / register / else / nested / never-measured clbits).
"""

from __future__ import annotations

import random

import numpy as np
import pytest

pennylane = pytest.importorskip("pennylane")
import pennylane as qml  # noqa: E402

import arvak  # noqa: E402
from arvak.integrations.pennylane import ArvakDevice, arvak_to_qfunc, pennylane_to_arvak  # noqa: E402
import arvak.integrations.pennylane.backend as pl_backend  # noqa: E402

from ._ff_util import arvak_counts_by_clbit, bound, tvd  # noqa: E402

SHOTS = 20_000


def exact_probs(qfunc, wires):
    @qml.qnode(qml.device("default.qubit", wires=None), mcm_method="tree-traversal")
    def node():
        qfunc()
        return qml.probs(wires=wires)

    return np.asarray(node())


def one_shot_probs(qfunc, wires, shots=4000, seed=3):
    node = qml.QNode(lambda: (qfunc(), qml.probs(wires=wires))[1],
                     qml.device("default.qubit", seed=seed), mcm_method="one-shot")
    return np.asarray(qml.set_shots(node, shots=shots)())


def device_probs(qfunc, wires, n_wires, backend="sim", **qnode_kw):
    dev = ArvakDevice(wires=n_wires, shots=SHOTS, backend=backend)

    @qml.qnode(dev, **qnode_kw)
    def node():
        qfunc()
        return qml.probs(wires=wires)

    return np.asarray(node())


def as_dict(p) -> dict[int, float]:
    return {i: float(x) for i, x in enumerate(p) if x > 1e-12}


def assert_probs_close(sampled, exact, shots, label):
    exact_d, got_d = as_dict(exact), as_dict(sampled)
    if len(exact_d) == 1:
        assert got_d == exact_d, f"{label}: deterministic {exact_d}, got {got_d}"
        return
    d = tvd(got_d, exact_d)
    b = bound(len(set(exact_d) | set(got_d)), shots)
    assert d <= b, f"{label}: tvd={d:.4f} > {b:.4f}\nexact={exact}\ngot={sampled}"


def arvak_wire_probs(circuit, wires, shots=SHOTS):
    """Distribution of clbits ``wires`` (PennyLane order, first wire MSB)."""
    counts = arvak_counts_by_clbit(dict(arvak.run_sim(circuit, shots)), circuit.num_clbits)
    p = np.zeros(2 ** len(wires))
    for bits, n in counts.items():
        idx = int("".join(str(bits[w]) for w in wires), 2)
        p[idx] += n / shots
    return p


# ---------------------------------------------------------------------------
# Cases (3 data wires; probs on all of them)
# ---------------------------------------------------------------------------


def case_bit():
    qml.Hadamard(0)
    m = qml.measure(0)
    qml.cond(m, qml.PauliX)(1)
    qml.RY(0.3, 2)


def case_not():
    qml.RY(1.1, 0)
    m = qml.measure(0)
    qml.cond(~m, qml.RY)(0.8, wires=1)
    qml.Hadamard(2)


def case_and():
    qml.Hadamard(0)
    qml.RY(1.2, 1)
    m0, m1 = qml.measure(0), qml.measure(1)
    qml.cond(m0 & m1, qml.PauliX)(2)


def case_arith():
    qml.Hadamard(0)
    qml.Hadamard(1)
    m0, m1 = qml.measure(0), qml.measure(1, reset=True)
    qml.cond(m0 + 2 * m1 == 2, qml.Rot)(0.1, 0.9, 0.3, wires=2)
    qml.Hadamard(1)


def case_true_false_fns():
    qml.Hadamard(0)
    qml.Hadamard(1)
    m0, m1 = qml.measure(0), qml.measure(1)
    qml.cond(m0 | m1, lambda: qml.CRX(0.9, wires=[0, 2]), lambda: qml.RY(1.3, 2))()


def case_reset_and_reuse():
    qml.Hadamard(0)
    m = qml.measure(0, reset=True)
    qml.cond(m, qml.PauliX)(0)
    qml.cond(~m, qml.Hadamard)(1)
    qml.CNOT([1, 2])


def case_nested_cond():
    qml.Hadamard(0)
    qml.Hadamard(1)
    m0 = qml.measure(0)
    m1 = qml.measure(1)

    def inner():
        qml.cond(m1, qml.RY)(0.7, wires=2)

    qml.cond(m0, inner)()


def case_teleport():
    qml.RY(1.234, 0)
    qml.Hadamard(1)
    qml.CNOT([1, 2])
    qml.CNOT([0, 1])
    qml.Hadamard(0)
    m0, m1 = qml.measure(0), qml.measure(1)
    qml.cond(m1, qml.PauliX)(2)
    qml.cond(m0, qml.PauliZ)(2)
    qml.RY(-1.234, 2)


def case_four_measurements():
    for w in range(4):
        qml.Hadamard(w)
    ms = [qml.measure(w) for w in range(4)]
    qml.cond((ms[0] + ms[1] + ms[2] + ms[3]) == 2, qml.PauliX)(4)


CASES = {f.__name__[5:]: f for f in (case_bit, case_not, case_and, case_arith,
                                     case_true_false_fns, case_reset_and_reuse,
                                     case_nested_cond, case_teleport)}


@pytest.mark.parametrize("name", sorted(CASES))
def test_device_native_matches_default_qubit(name, monkeypatch):
    f = CASES[name]
    wires = [0, 1, 2]
    exact = exact_probs(f, wires)
    assert_probs_close(one_shot_probs(f, wires), exact, 4000, f"{name}/one-shot-oracle")
    seen = []
    orig = pl_backend.ArvakDevice._execute_tape

    def spy(self, tape):
        seen.append(tape)
        return orig(self, tape)

    monkeypatch.setattr(pl_backend.ArvakDevice, "_execute_tape", spy)
    got = device_probs(f, wires, n_wires=3)
    assert_probs_close(got, exact, SHOTS, f"{name}/ArvakDevice")
    # Native path: mid-circuit measurements reach the backend, no extra wire.
    assert all(any(isinstance(op, qml.ops.MidMeasure) for op in t.operations) for t in seen)
    assert all(set(t.wires) <= {0, 1, 2} for t in seen)


def test_device_four_measurement_condition():
    wires = [0, 1, 2, 3, 4]
    exact = exact_probs(case_four_measurements, wires)
    got = device_probs(case_four_measurements, wires, n_wires=5)
    assert_probs_close(got, exact, SHOTS, "4-mcm")


def test_device_teleportation_is_exact():
    got = device_probs(case_teleport, [2], n_wires=3)
    assert got.tolist() == [1.0, 0.0]


def test_device_expval_of_mcm_falls_back_to_deferral():
    """``qml.expval(m)`` reads a mid-circuit value: deferred, still right."""
    dev = ArvakDevice(wires=3, shots=SHOTS)

    def f():
        qml.RY(1.0, 0)
        m = qml.measure(0)
        qml.cond(m, qml.PauliX)(1)
        return qml.expval(m), qml.expval(qml.PauliZ(1))

    got = qml.qnode(dev)(f)()
    ref = qml.qnode(qml.device("default.qubit"), mcm_method="deferred")(f)()
    p1 = np.sin(0.5) ** 2
    assert abs(float(ref[0]) - p1) < 1e-9
    assert abs(float(got[0]) - p1) < 0.03
    assert abs(float(got[1]) - float(ref[1])) < 0.05



@pytest.mark.parametrize("mcm_method", [None, "deferred"])
def test_device_postselect_raises_named_error(mcm_method):
    """Post-selection is rejected with an Arvak error naming it, on every path."""
    from pennylane.exceptions import DeviceError

    dev = ArvakDevice(wires=3, shots=100)

    def f():
        qml.PauliX(0)
        m = qml.measure(0, postselect=1)
        qml.cond(m, qml.PauliX)(1)
        return qml.counts(wires=[0, 1, 2])

    kwargs = {} if mcm_method is None else {"mcm_method": mcm_method}
    with pytest.raises(DeviceError, match=r"ArvakDevice does not support post-selected.*wire\(s\) 0"):
        qml.qnode(dev, **kwargs)(f)()

def test_device_mcm_method_deferred_forces_deferral(monkeypatch):
    seen = []
    orig = pl_backend.ArvakDevice._execute_tape
    monkeypatch.setattr(pl_backend.ArvakDevice, "_execute_tape",
                        lambda self, t: (seen.append(t), orig(self, t))[1])
    exact = exact_probs(case_and, [0, 1, 2])
    got = device_probs(case_and, [0, 1, 2], n_wires=3, mcm_method="deferred")
    assert_probs_close(got, exact, SHOTS, "deferred")
    assert not any(isinstance(op, qml.ops.MidMeasure) for t in seen for op in t.operations)


def test_device_without_dynamic_circuits_defers(monkeypatch):
    monkeypatch.setattr(pl_backend.ArvakDevice, "_supports_dynamic_circuits", lambda self: False)
    seen = []
    orig = pl_backend.ArvakDevice._execute_tape
    monkeypatch.setattr(pl_backend.ArvakDevice, "_execute_tape",
                        lambda self, t: (seen.append(t), orig(self, t))[1])
    exact = exact_probs(case_bit, [0, 1, 2])
    got = device_probs(case_bit, [0, 1, 2], n_wires=3)
    assert_probs_close(got, exact, SHOTS, "no-dynamic")
    assert not any(isinstance(op, qml.ops.MidMeasure) for t in seen for op in t.operations)


def test_pennylane_deferred_nested_cond_disagrees():
    """Documents why the oracle is tree-traversal: PennyLane's deferred
    method applies the nested RY whenever m0 = 1 (ignoring m1), while its
    one-shot and tree-traversal methods (and Arvak) require m0 = m1 = 1."""

    def node(method):
        return np.asarray(qml.QNode(lambda: (case_nested_cond(), qml.probs(wires=[0, 1, 2]))[1],
                                    qml.device("default.qubit"), mcm_method=method)())

    tree, deferred = node("tree-traversal"), node("deferred")
    assert tree[5] == pytest.approx(0.0, abs=1e-12)  # m0=1, m1=0: no RY
    assert deferred[5] > 0.02


# ---------------------------------------------------------------------------
# pennylane_to_arvak
# ---------------------------------------------------------------------------


@pytest.mark.parametrize("name", sorted(CASES))
def test_pennylane_to_arvak_blocks_match_default_qubit(name):
    f = CASES[name]
    tape = qml.tape.make_qscript(lambda: (f(), qml.probs(wires=[0, 1, 2]))[1])()
    c = pennylane_to_arvak(tape, wire_labels=[0, 1, 2])
    assert c.has_control_flow()
    assert c.num_qubits == 3  # no deferral wires
    exact = exact_probs(f, [0, 1, 2])
    assert_probs_close(arvak_wire_probs(c, [0, 1, 2]), exact, SHOTS, f"{name}/pl->arvak")


def test_pennylane_to_arvak_condition_forms():
    def f():
        qml.Hadamard(0)
        qml.Hadamard(1)
        m0, m1 = qml.measure(0), qml.measure(1)
        qml.cond(m0, qml.PauliX)(2)          # bit
        qml.cond(~m1, qml.PauliX)(2)         # !bit
        qml.cond(m0 & m1, qml.PauliZ)(2)     # one register value
        qml.cond(m0 | m1, qml.PauliY)(2)     # all but one value: !=

    tape = qml.tape.make_qscript(f)()
    qasm = arvak.to_qasm(pennylane_to_arvak(tape, wire_labels=[0, 1, 2]))
    assert "if (c[3]) {" in qasm
    assert "if (!c[4]) {" in qasm
    assert "== 3) {" in qasm
    assert "== 0) {" in qasm and "} else {" in qasm  # ``!= 0`` canonicalised


def test_pennylane_to_arvak_statically_false_condition_is_dropped():
    def f():
        qml.Hadamard(0)
        m = qml.measure(0)
        qml.cond(m & ~m, qml.PauliX)(1)

    c = pennylane_to_arvak(qml.tape.make_qscript(f)(), wire_labels=[0, 1])
    assert not c.has_control_flow()


# ---------------------------------------------------------------------------
# arvak_to_qfunc / arvak_to_pennylane
# ---------------------------------------------------------------------------


def arvak_nested():
    qc = arvak.Circuit("t", num_qubits=3, num_clbits=3)
    qc.h(0).measure(0, 0).h(1).measure(1, 2)
    with qc.if_test(([0, 2], 2)) as else_:
        qc.x(2)
        with qc.if_test((0, 0)):
            qc.rx(0.5, 1)
    with else_:
        qc.ry(0.4, 2)
    with qc.if_test((1, 0)):  # c1 never measured: always taken
        qc.h(0)
    qc.measure(0, 0).measure(1, 1).measure(2, 2)
    return qc


def arvak_bit_else():
    qc = arvak.Circuit("b", num_qubits=2, num_clbits=2)
    qc.ry(1.0, 0).measure(0, 0)
    with qc.if_test((0, 1)) as else_:
        qc.cx(0, 1)
        qc.ry(0.3, 1)
    with else_:
        qc.h(1)
        qc.cz(0, 1)
    qc.measure(1, 1)
    return qc


def arvak_register_full():
    qc = arvak.Circuit("r", num_qubits=4, num_clbits=4)
    qc.h(0).h(1).h(2).measure(0, 0).measure(1, 1).measure(2, 2)
    with qc.if_test(([0, 1, 2], 5)):
        qc.x(3)
    qc.measure(3, 3)
    return qc


ARVAK_CASES = {"nested": arvak_nested, "bit_else": arvak_bit_else,
               "register_full": arvak_register_full}


@pytest.mark.parametrize("name", sorted(ARVAK_CASES))
def test_arvak_to_qfunc_matches_run_sim(name):
    qc = ARVAK_CASES[name]()
    f = arvak_to_qfunc(qc)
    assert f.has_mid_circuit_measurements
    wires = list(range(qc.num_qubits))
    exact = exact_probs(f, wires)
    assert_probs_close(arvak_wire_probs(qc, wires), exact, SHOTS, f"{name}/arvak->pl")


def test_arvak_to_qfunc_queues_conditionals():
    with qml.queuing.AnnotatedQueue() as q:
        arvak_to_qfunc(arvak_bit_else())()
    ops = q.queue
    assert sum(isinstance(op, qml.ops.MidMeasure) for op in ops) == 1
    assert sum(isinstance(op, qml.ops.Conditional) for op in ops) == 4


def test_arvak_to_qfunc_unmeasured_condition_is_static():
    qc = arvak.Circuit("u", num_qubits=1, num_clbits=1)
    with qc.if_test((0, 1)):
        qc.x(0)  # never taken
    with qc.if_test((0, 0)):
        qc.h(0)  # always taken
    with qml.queuing.AnnotatedQueue() as q:
        arvak_to_qfunc(qc)()
    assert [op.name for op in q.queue] == ["Hadamard"]


def test_arvak_to_qfunc_measure_in_block_raises():
    qc = arvak.Circuit("m", num_qubits=2, num_clbits=2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.measure(1, 1)
    with pytest.raises(ValueError, match="inside an if/else block"):
        arvak_to_qfunc(qc)


def test_roundtrip_pennylane_arvak_pennylane():
    tape = qml.tape.make_qscript(lambda: (case_arith(), qml.probs(wires=[0, 1, 2]))[1])()
    c = pennylane_to_arvak(tape, wire_labels=[0, 1, 2])
    back = arvak_to_qfunc(c)
    exact = exact_probs(case_arith, [0, 1, 2])
    assert np.allclose(exact_probs(back, [0, 1, 2]), exact, atol=1e-9)


# ---------------------------------------------------------------------------
# Seeded random Arvak dynamic circuits -> PennyLane, and back
# ---------------------------------------------------------------------------


def random_arvak_circuit(rng: random.Random):
    """Random dynamic circuit; nested blocks are built with the explicit
    ``if_else(cond, true_body, false_body)`` form (an ``else_`` context of
    a block nested in a body is broken in the core, see
    ``test_ff_core_xfail.py``)."""
    n = rng.randint(2, 4)
    qc = arvak.Circuit("r", num_qubits=n, num_clbits=n)
    measured: list[int] = []

    def gate(circ):
        q = rng.randrange(n)
        r = rng.random()
        if r < 0.4:
            getattr(circ, rng.choice(["h", "x", "s", "t", "sx"]))(q)
        elif r < 0.7:
            getattr(circ, rng.choice(["rx", "ry", "rz"]))(rng.uniform(-3, 3), q)
        elif n > 1:
            a, b = rng.sample(range(n), 2)
            getattr(circ, rng.choice(["cx", "cz"]))(a, b)

    def body(depth):
        circ = arvak.Circuit("b", num_qubits=n, num_clbits=n)
        for _ in range(rng.randint(1, 3)):
            gate(circ)
        if depth == 0 and rng.random() < 0.4:
            block(circ, 1)
        return circ

    def block(circ, depth):
        if rng.random() < 0.5 or len(measured) < 2:
            cond = (rng.choice(measured), rng.randint(0, 1))
        else:
            cond = (rng.sample(measured, 2), rng.randrange(4))
        false_body = body(depth) if rng.random() < 0.5 else None
        circ.if_else(cond, body(depth), false_body)

    for _ in range(rng.randint(3, 8)):
        if rng.random() < 0.3:
            q = rng.randrange(n)
            qc.measure(q, q)
            if q not in measured:
                measured.append(q)
        elif measured and rng.random() < 0.4:
            block(qc, 0)
        else:
            gate(qc)
    if not measured:
        qc.h(0).measure(0, 0)
        measured.append(0)
    block(qc, 0)
    for q in range(n):
        qc.measure(q, q)
    return qc


@pytest.mark.parametrize("seed", range(25))
def test_random_arvak_circuit_to_pennylane(seed):
    qc = random_arvak_circuit(random.Random(5000 + seed))
    wires = list(range(qc.num_qubits))
    exact = exact_probs(arvak_to_qfunc(qc), wires)
    assert_probs_close(arvak_wire_probs(qc, wires), exact, SHOTS, f"seed{seed}")
