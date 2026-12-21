"""Qrisp integration: classical control (``op.c_if``) as Arvak if blocks.

Qrisp's classical control in ``QuantumCircuit`` is
``op.c_if(num_control, ctrl_state)`` (``ClControlledOperation``): the
operation runs iff its first ``num_control`` clbits equal ``ctrl_state``
(character ``j`` = clbit ``j``). Qrisp has no else branch and no
classically controlled measurement; the high-level ``QuantumVariable`` /
``QuantumSession`` API has no classical feed-forward outside Jasp, so
``c_if`` is the whole surface mapped here.

Oracle: Qrisp's own simulator (``QrispSimulatorBackend``, exact with
``shots=None``). Covered paths:

* ``qrisp_to_arvak`` / ``ArvakBackendClient`` on ``c_if`` with 1- and
  multi-bit controls, ``ctrl_state`` as string and int, non-contiguous
  and unmeasured control clbits, composite and 2-qubit base operations,
* ``arvak_to_qrisp`` on bit / register / else / nested blocks (exact
  equality of Qrisp's distribution of the converted circuit with the
  original Qrisp circuit after a round trip, and sampled agreement with
  ``arvak.run_sim`` for Arvak-built circuits),
* errors for measurements in blocks and over-wide else conditions.

Qrisp's simulator reports an extra outcome bit when a clbit that a
``c_if`` reads is measured again later (it defers the first measurement
onto an ancilla), so the oracle cases never re-measure a control clbit;
terminal measurements go to fresh clbits.
"""

from __future__ import annotations

import random

import pytest

pytest.importorskip("qrisp")

import arvak  # noqa: E402
from qrisp import QuantumCircuit  # noqa: E402
from qrisp.circuit import CXGate, HGate, RYGate, XGate, ZGate  # noqa: E402

from arvak.integrations.qrisp import arvak_to_qrisp, qrisp_to_arvak  # noqa: E402
from arvak.integrations.qrisp.converter import qrisp_to_qasm3  # noqa: E402

from .test_qrisp_equivalence import (  # noqa: E402
    SHOTS,
    _quiet,
    arvak_probs,
    assert_same_distribution,
    exact_probs,
    to_qrisp_keys,
)


def cif(qc, gate, qubits, clbits, state=-1):
    qc.append(gate.c_if(len(clbits), state), [qc.qubits[q] for q in qubits],
              [qc.clbits[c] for c in clbits])


def q_bit_state1():
    qc = QuantumCircuit(2, 2)
    qc.h(0)
    qc.measure(0, 0)
    cif(qc, XGate(), [1], [0])
    qc.measure(1, 1)
    return qc


def q_bit_state0():
    qc = QuantumCircuit(2, 2)
    qc.ry(1.1, 0)
    qc.measure(0, 0)
    cif(qc, RYGate(0.8), [1], [0], "0")
    qc.measure(1, 1)
    return qc


def q_two_bits_string():
    qc = QuantumCircuit(3, 3)
    qc.h(0)
    qc.h(1)
    qc.measure(0, 0)
    qc.measure(1, 1)
    cif(qc, XGate(), [2], [0, 1], "01")  # c0 = 0, c1 = 1
    qc.measure(2, 2)
    return qc


def q_two_bits_int_state():
    qc = QuantumCircuit(3, 3)
    qc.h(0)
    qc.ry(0.9, 1)
    qc.measure(0, 0)
    qc.measure(1, 1)
    cif(qc, RYGate(1.3), [2], [1, 0], 1)  # int state, LSB first: c1 = 1, c0 = 0
    qc.measure(2, 2)
    return qc


def q_non_contiguous():
    qc = QuantumCircuit(4, 4)
    qc.h(0)
    qc.h(2)
    qc.measure(0, 0)
    qc.measure(2, 2)
    cif(qc, XGate(), [3], [2, 0], "10")  # c2 = 1, c0 = 0
    qc.measure(3, 3)
    qc.measure(1, 1)
    return qc


def q_unmeasured_control():
    qc = QuantumCircuit(2, 2)
    cif(qc, XGate(), [0], [1], "0")  # c1 never written: reads 0 -> taken
    cif(qc, XGate(), [1], [1], "1")  # never taken
    qc.measure(0, 0)
    return qc


def q_two_qubit_and_composite():
    sub = QuantumCircuit(2)
    sub.h(0)
    sub.cx(0, 1)
    sub.rz(0.4, 1)
    composite = sub.to_gate("bellish")
    qc = QuantumCircuit(3, 3)
    qc.h(0)
    qc.measure(0, 0)
    cif(qc, CXGate(), [0, 1], [0])
    cif(qc, composite, [1, 2], [0], "0")
    qc.h(2)
    qc.measure(1, 1)
    qc.measure(2, 2)
    return qc


def q_teleportation():
    qc = QuantumCircuit(3, 3)
    qc.ry(1.234, 0)
    qc.h(1)
    qc.cx(1, 2)
    qc.cx(0, 1)
    qc.h(0)
    qc.measure(0, 0)
    qc.measure(1, 1)
    cif(qc, XGate(), [2], [1])
    cif(qc, ZGate(), [2], [0])
    qc.ry(-1.234, 2)
    qc.measure(2, 2)
    return qc


def q_reset_reuse():
    qc = QuantumCircuit(2, 2)
    qc.h(0)
    qc.measure(0, 0)
    qc.reset(0)
    cif(qc, XGate(), [0], [0])
    cif(qc, HGate(), [1], [0], "0")
    qc.measure(0, 1)
    return qc


CASES = {f.__name__[2:]: f for f in (
    q_bit_state1, q_bit_state0, q_two_bits_string, q_two_bits_int_state, q_non_contiguous,
    q_unmeasured_control, q_two_qubit_and_composite, q_teleportation, q_reset_reuse)}


@pytest.mark.parametrize("name", sorted(CASES))
def test_qrisp_to_arvak_matches_qrisp_simulator(name):
    _quiet()
    qc = CASES[name]()
    assert "if (" in qrisp_to_qasm3(qc)
    assert_same_distribution(exact_probs(qc), arvak_probs(qc), name)


@pytest.mark.parametrize("name", sorted(CASES))
def test_qrisp_roundtrip_is_exact(name):
    """Qrisp -> Arvak -> Qrisp: Qrisp's exact distributions are equal."""
    _quiet()
    qc = CASES[name]()
    back = arvak_to_qrisp(qrisp_to_arvak(qc))
    ref, got = exact_probs(qc), exact_probs(back)
    assert ref.keys() == got.keys(), (ref, got)
    for k in ref:
        assert abs(ref[k] - got[k]) < 1e-9, (k, ref, got)


def test_teleportation_is_deterministic():
    _quiet()
    probs = arvak_probs(q_teleportation(), shots=2000)
    assert all(k[0] == "0" for k in probs), probs  # clbit 2 leftmost


def test_condition_forms():
    q = qrisp_to_qasm3(q_bit_state0())
    assert "if (!c[0]) {" in q
    assert "if (c[{0, 1}] == 2) {" in qrisp_to_qasm3(q_two_bits_string())
    assert "if (c[{2, 0}] == 1) {" in qrisp_to_qasm3(q_non_contiguous())
    a = qrisp_to_arvak(q_non_contiguous())
    (blk,) = a.if_else_blocks()
    assert blk.condition.clbits == [2, 0] and blk.condition.value == 1


# ---------------------------------------------------------------------------
# Arvak -> Qrisp
# ---------------------------------------------------------------------------


def arvak_nested_else():
    qc = arvak.Circuit("n", num_qubits=3, num_clbits=6)
    qc.h(0).measure(0, 0).h(1).measure(1, 2)
    with qc.if_test(([0, 2], 2)) as else_:
        qc.x(2)
        with qc.if_test((0, 0)):
            qc.rx(0.5, 1)
    with else_:
        qc.ry(0.4, 2)
    with qc.if_test((1, 0)):  # c1 never measured: always taken
        qc.h(0)
    qc.measure(0, 3).measure(1, 4).measure(2, 5)
    return qc


def arvak_contradiction():
    qc = arvak.Circuit("x", num_qubits=2, num_clbits=2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        with qc.if_test((0, 0)):  # contradicts the outer condition
            qc.x(1)
        qc.h(1)
    return qc.measure(1, 1)


def arvak_bit_else_gates():
    qc = arvak.Circuit("b", num_qubits=3, num_clbits=3)
    qc.ry(1.0, 0).measure(0, 0).h(1)
    with qc.if_test((0, False)) as else_:
        qc.cz(1, 2).sx(1).rz(0.3, 2)
    with else_:
        qc.cx(1, 2).h(2)
    return qc.measure(1, 1).measure(2, 2)


ARVAK_CASES = {"nested_else": arvak_nested_else, "contradiction": arvak_contradiction,
               "bit_else_gates": arvak_bit_else_gates}


def arvak_sampled(qc_arvak, qq, shots=SHOTS) -> dict[str, float]:
    """Arvak ``run_sim`` distribution projected onto Qrisp's key format
    (only the clbits that ``qq`` measures)."""
    counts = {k.zfill(qc_arvak.num_clbits): v for k, v in arvak.run_sim(qc_arvak, shots).items()}
    return {k: v / shots for k, v in to_qrisp_keys(counts, qq).items()}


@pytest.mark.parametrize("name", sorted(ARVAK_CASES))
def test_arvak_to_qrisp_matches_run_sim(name):
    _quiet()
    qa = ARVAK_CASES[name]()
    qq = arvak_to_qrisp(qa)
    assert any(type(i.op).__name__ == "ClControlledOperation" for i in qq.data)
    assert_same_distribution(exact_probs(qq), arvak_sampled(qa, qq), name)


def test_arvak_to_qrisp_contradiction_is_dropped():
    qq = arvak_to_qrisp(arvak_contradiction())
    controlled = [i for i in qq.data if type(i.op).__name__ == "ClControlledOperation"]
    assert [i.op.base_op.name for i in controlled] == ["h"]


def test_arvak_to_qrisp_measure_in_block_raises():
    qc = arvak.Circuit("m", num_qubits=2, num_clbits=2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.measure(1, 1)
    with pytest.raises(NotImplementedError, match="inside an if/else block"):
        arvak_to_qrisp(qc)


def test_arvak_to_qrisp_wide_else_raises():
    from arvak.integrations.qrisp.converter import MAX_ELSE_CONDITION_BITS

    n = MAX_ELSE_CONDITION_BITS + 1
    qc = arvak.Circuit("w", num_qubits=n + 1, num_clbits=n)
    with qc.if_test((list(range(n)), 1)) as else_:
        qc.x(n)
    with else_:
        qc.h(n)
    with pytest.raises(NotImplementedError, match="else body"):
        arvak_to_qrisp(qc)


# ---------------------------------------------------------------------------
# Seeded random Qrisp circuits with c_if
# ---------------------------------------------------------------------------


def random_qrisp_circuit(rng: random.Random) -> QuantumCircuit:
    n = rng.randint(2, 4)
    qc = QuantumCircuit(n, 2 * n)
    measured: list[int] = []
    for _ in range(rng.randint(4, 10)):
        r = rng.random()
        q = rng.randrange(n)
        if r < 0.3:
            getattr(qc, rng.choice(["h", "x", "s", "t"]))(q)
        elif r < 0.45:
            getattr(qc, rng.choice(["rx", "ry", "rz"]))(rng.uniform(-3, 3), q)
        elif r < 0.55 and n > 1:
            a, b = rng.sample(range(n), 2)
            qc.cx(a, b)
        elif r < 0.75:
            if q not in measured:  # each mid-circuit clbit written once
                qc.measure(q, q)
                measured.append(q)
        elif measured:
            k = rng.randint(1, min(2, len(measured)))
            ctrl = rng.sample(measured, k)
            state = "".join(rng.choice("01") for _ in range(k))
            gate = rng.choice([XGate(), HGate(), RYGate(rng.uniform(-2, 2))])
            cif(qc, gate, [q], ctrl, state)
    for q in range(n):
        qc.measure(q, n + q)
    return qc


@pytest.mark.parametrize("seed", range(25))
def test_random_qrisp_circuit(seed):
    _quiet()
    qc = random_qrisp_circuit(random.Random(4000 + seed))
    assert_same_distribution(exact_probs(qc), arvak_probs(qc), f"seed{seed}")
    back = arvak_to_qrisp(qrisp_to_arvak(qc))
    ref, got = exact_probs(qc), exact_probs(back)
    assert ref.keys() == got.keys()
    assert all(abs(ref[k] - got[k]) < 1e-9 for k in ref)
