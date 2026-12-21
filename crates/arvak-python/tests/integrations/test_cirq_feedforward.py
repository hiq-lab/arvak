"""Cirq integration: classically controlled operations (feed-forward).

Oracle: ``cirq.Simulator`` on the original Cirq circuit. Covered paths:

* ``cirq_to_arvak`` -> ``arvak.run_sim`` (``KeyCondition`` on 1- and
  multi-bit keys, conjunctions, ``SympyCondition`` with ``Eq``/``Ne``/
  ``And``/``Or``/``Not``/arithmetic, ``BitMaskKeyCondition``, inverted
  measurements, re-measured keys, controlled multi-qubit gates, controls
  inside sub-circuits, stacked controls),
* ``ArvakSampler`` on ``sim`` (per-key results, shot rows),
* ``arvak_to_cirq`` for Arvak-built blocks (bit / register / else / nested
  / never-measured clbits) against ``arvak.run_sim``, and the round trip
  ``arvak_to_cirq(cirq_to_arvak(c))`` on ``cirq.Simulator``,
* errors for what Cirq or Arvak cannot represent.

Deterministic feed-forward is compared exactly; stochastic cases use the
sampling bound of ``_ff_util``.
"""

from __future__ import annotations

import random
import re

import numpy as np
import pytest

cirq = pytest.importorskip("cirq")
sympy = pytest.importorskip("sympy")
pytest.importorskip("ply")

import arvak  # noqa: E402
from arvak.integrations._qasm import qasm2_to_qasm3  # noqa: E402
from arvak.integrations.cirq import ArvakSampler, arvak_to_cirq, cirq_to_arvak  # noqa: E402
from arvak.integrations.cirq._feedforward import cirq_feedforward_qasm3  # noqa: E402

from ._ff_util import (  # noqa: E402
    arvak_counts_by_clbit,
    assert_samples_match,
    tuple_key,
)

SHOTS = 20_000
Q = cirq.LineQubit.range(4)
a_, b_ = sympy.Symbol("a"), sympy.Symbol("b")


def key_layout(c: "cirq.Circuit", qubits) -> list[tuple[str, int]]:
    """``[(key, width), ...]`` in Arvak clbit order for ``cirq_to_arvak``."""
    flat = cirq.unroll_circuit_op(c, deep=True, tags_to_check=None)
    qasm, key_reg = cirq_feedforward_qasm3(flat, qubits, 15, qasm2_to_qasm3)
    inv = {reg: (key, width) for key, (reg, width) in key_reg.items()}
    return [inv[r] for r in re.findall(r"(?m)^bit\[\d+\] (\w+);", qasm)]


def cirq_hist(c, layout, shots=SHOTS, seed=1) -> dict[str, int]:
    """Cirq samples as clbit strings in Arvak clbit order (bit 0 first)."""
    res = cirq.Simulator(seed=seed).run(c, repetitions=shots)
    # records[k] is (shots, instances, width); the latest instance of a
    # re-measured key is what a classical register holds at the end.
    rows = np.concatenate([res.records[k][:, -1, :].reshape(shots, w) for k, w in layout],
                          axis=1)
    out: dict[str, int] = {}
    for row in rows:
        k = tuple_key(tuple(int(x) for x in row))
        out[k] = out.get(k, 0) + 1
    return out


def arvak_hist(circuit, shots=SHOTS) -> dict[str, int]:
    counts = arvak_counts_by_clbit(dict(arvak.run_sim(circuit, shots)), circuit.num_clbits)
    return {tuple_key(k): v for k, v in counts.items()}


def check_cirq_case(c, label, qubits=None):
    qubits = list(qubits or sorted(c.all_qubits()))
    layout = key_layout(c, qubits)
    ref = cirq_hist(c, layout)
    a = cirq_to_arvak(c, qubits=qubits)
    assert a.has_control_flow() or not any(cirq.control_keys(op) for op in c.all_operations())
    assert_samples_match(arvak_hist(a), ref, f"{label}/cirq_to_arvak", SHOTS, SHOTS)
    # Round trip: clbit i is key c_i in the returned circuit.
    back = arvak_to_cirq(a, qubits=qubits)
    keys = [f"c_{i}" for i in range(a.num_clbits)]
    measured = {str(k) for k in cirq.measurement_key_objs(back)}
    layout_back = [(k, 1) for k in keys if k in measured]
    ref_cols = [i for i, k in enumerate(keys) if k in measured]
    got = cirq_hist(back, layout_back, seed=2)
    ref_proj: dict[str, int] = {}
    for k, v in ref.items():
        kk = "".join(k[i] for i in ref_cols)
        ref_proj[kk] = ref_proj.get(kk, 0) + v
    assert_samples_match(got, ref_proj, f"{label}/roundtrip", SHOTS, SHOTS)
    return a


# ---------------------------------------------------------------------------
# Cirq -> Arvak
# ---------------------------------------------------------------------------


def _prep2():
    return [cirq.H(Q[0]), cirq.ry(1.1).on(Q[1]),
            cirq.measure(Q[0], key="a"), cirq.measure(Q[1], key="b")]


CASES = {
    "key_1bit": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.measure(Q[0], key="a"),
        cirq.X(Q[1]).with_classical_controls("a"), cirq.measure(Q[1], key="z")),
    "conjunction": lambda: cirq.Circuit(
        *_prep2(), cirq.X(Q[2]).with_classical_controls("a", "b"), cirq.measure(Q[2], key="z")),
    "stacked_controls": lambda: cirq.Circuit(
        *_prep2(),
        cirq.X(Q[2]).with_classical_controls("a").with_classical_controls(sympy.Eq(b_, 0)),
        cirq.measure(Q[2], key="z")),
    "sympy_eq0": lambda: cirq.Circuit(
        *_prep2(), cirq.ry(0.9).on(Q[2]).with_classical_controls(sympy.Eq(a_, 0)),
        cirq.measure(Q[2], key="z")),
    "sympy_or": lambda: cirq.Circuit(
        *_prep2(), cirq.X(Q[2]).with_classical_controls(sympy.Or(sympy.Eq(a_, 0), sympy.Eq(b_, 1))),
        cirq.measure(Q[2], key="z")),
    "sympy_not_and": lambda: cirq.Circuit(
        *_prep2(),
        cirq.X(Q[2]).with_classical_controls(sympy.Not(sympy.And(sympy.Eq(a_, 1), sympy.Eq(b_, 0)))),
        cirq.measure(Q[2], key="z")),
    "sympy_arith": lambda: cirq.Circuit(
        *_prep2(), cirq.X(Q[2]).with_classical_controls(sympy.Eq(a_ + 2 * b_, 2)),
        cirq.measure(Q[2], key="z")),
    "sympy_ne": lambda: cirq.Circuit(
        *_prep2(), cirq.X(Q[2]).with_classical_controls(sympy.Ne(a_, b_)),
        cirq.measure(Q[2], key="z")),
    "multibit_key_nonzero": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.H(Q[1]), cirq.measure(Q[0], Q[1], key="m"),
        cirq.X(Q[2]).with_classical_controls("m"), cirq.measure(Q[2], key="z")),
    "multibit_key_value": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.H(Q[1]), cirq.measure(Q[0], Q[1], key="m"),
        cirq.X(Q[2]).with_classical_controls(sympy.Eq(sympy.Symbol("m"), 1)),
        cirq.measure(Q[2], key="z")),
    "bitmask_condition": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.H(Q[1]), cirq.H(Q[2]), cirq.measure(*Q[:3], key="m"),
        cirq.X(Q[3]).with_classical_controls(
            cirq.BitMaskKeyCondition("m", bitmask=0b101, target_value=0b100, equal_target=True)),
        cirq.measure(Q[3], key="z")),
    "inverted_measurement": lambda: cirq.Circuit(
        cirq.ry(0.7).on(Q[0]), cirq.measure(Q[0], key="a", invert_mask=(True,)),
        cirq.X(Q[1]).with_classical_controls("a"), cirq.measure(Q[1], key="z")),
    "remeasured_key_latest_wins": lambda: cirq.Circuit(
        cirq.X(Q[0]), cirq.measure(Q[0], key="a"), cirq.X(Q[0]), cirq.measure(Q[0], key="a"),
        cirq.X(Q[1]).with_classical_controls("a"), cirq.measure(Q[1], key="z")),
    "controlled_two_qubit_gates": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.H(Q[1]), cirq.H(Q[2]), cirq.measure(Q[0], key="a"),
        cirq.FSimGate(0.4, 0.3).on(Q[1], Q[2]).with_classical_controls("a"),
        (cirq.ISWAP ** 0.5).on(Q[1], Q[2]).with_classical_controls(sympy.Eq(a_, 0)),
        cirq.CCZ(Q[0], Q[1], Q[2]).with_classical_controls("a"),
        cirq.H(Q[1]), cirq.H(Q[2]), cirq.measure(Q[1], Q[2], key="z")),
    "control_inside_subcircuit": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.measure(Q[0], key="a"),
        cirq.CircuitOperation(cirq.FrozenCircuit(
            cirq.X(Q[1]).with_classical_controls("a"), cirq.H(Q[2]))),
        cirq.measure(Q[1], Q[2], key="z")),
    "controlled_subcircuit": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.measure(Q[0], key="a"),
        cirq.CircuitOperation(cirq.FrozenCircuit(cirq.H(Q[1]), cirq.CNOT(Q[1], Q[2])))
        .with_classical_controls("a"),
        cirq.measure(Q[1], Q[2], key="z")),
    "teleportation": lambda: cirq.Circuit(
        cirq.ry(1.234).on(Q[0]), cirq.H(Q[1]), cirq.CNOT(Q[1], Q[2]),
        cirq.CNOT(Q[0], Q[1]), cirq.H(Q[0]),
        cirq.measure(Q[0], key="m0"), cirq.measure(Q[1], key="m1"),
        cirq.X(Q[2]).with_classical_controls("m1"), cirq.Z(Q[2]).with_classical_controls("m0"),
        cirq.ry(-1.234).on(Q[2]), cirq.measure(Q[2], key="out")),
    "reset_and_reuse": lambda: cirq.Circuit(
        cirq.H(Q[0]), cirq.measure(Q[0], key="a"), cirq.reset(Q[0]),
        cirq.X(Q[0]).with_classical_controls("a"), cirq.measure(Q[0], key="b")),
}


@pytest.mark.parametrize("name", sorted(CASES))
def test_cirq_to_arvak_matches_cirq_simulator(name):
    check_cirq_case(CASES[name](), name)


@pytest.mark.parametrize("name", sorted(set(CASES) - {"remeasured_key_latest_wins"}))
def test_sampler_matches_cirq_simulator(name):
    """(Re-measured keys are rejected by the sampler, see
    test_cirq_oracle.py::test_duplicate_key_rejected.)"""
    c = CASES[name]()
    keys = sorted(str(k) for k in cirq.measurement_key_objs(c))
    res = ArvakSampler("sim", seed=5).run(c, repetitions=SHOTS)
    ref = cirq.Simulator(seed=6).run(c, repetitions=SHOTS)
    for k in keys:
        assert res.measurements[k].shape == ref.measurements[k].shape

    def hist(r):
        rows = np.concatenate([r.measurements[k] for k in keys], axis=1)
        out: dict[str, int] = {}
        for row in rows:
            s = tuple_key(tuple(int(x) for x in row))
            out[s] = out.get(s, 0) + 1
        return out

    assert_samples_match(hist(res), hist(ref), f"{name}/sampler", SHOTS, SHOTS)


def test_teleportation_is_exact():
    c = CASES["teleportation"]()
    res = ArvakSampler("sim").run(c, repetitions=2000)
    assert res.measurements["out"].ravel().tolist() == [0] * 2000
    a = cirq_to_arvak(c)
    assert all(k.zfill(3)[0] == "0" for k in arvak.run_sim(a, 2000))  # clbit 2 = out


def test_remeasured_key_latest_wins_is_exact():
    """Both Cirq and Arvak read the latest measurement of a key."""
    c = CASES["remeasured_key_latest_wins"]()
    ref = cirq.Simulator().run(c, repetitions=50)
    assert ref.measurements["z"].ravel().tolist() == [0] * 50
    a = cirq_to_arvak(c)
    assert set(arvak.run_sim(a, 50)) == {"00"}


def test_emitted_structure():
    c = CASES["conjunction"]()
    qasm = arvak.to_qasm(cirq_to_arvak(c))
    assert qasm.count("if (") == 2  # nested decision tree a -> b
    c = CASES["multibit_key_nonzero"]()
    a = cirq_to_arvak(c)
    (blk,) = a.if_else_blocks()  # one register block (``m != 0``)
    assert blk.condition.kind == "register"
    assert len(blk.false_body.if_else_blocks()) == 0


def test_unmeasured_key_raises():
    c = cirq.Circuit(cirq.X(Q[0]).with_classical_controls("never"), cirq.measure(Q[0], key="z"))
    with pytest.raises(ValueError, match="never measures"):
        cirq_to_arvak(c)


def test_condition_bit_limit():
    from arvak.integrations.cirq._feedforward import MAX_CONDITION_BITS

    n = MAX_CONDITION_BITS + 1
    qs = cirq.LineQubit.range(n + 1)
    c = cirq.Circuit(cirq.measure(*qs[:n], key="m"),
                     cirq.X(qs[n]).with_classical_controls("m"), cirq.measure(qs[n], key="z"))
    with pytest.raises(ValueError, match="at most"):
        cirq_to_arvak(c)


# ---------------------------------------------------------------------------
# Arvak -> Cirq
# ---------------------------------------------------------------------------


def arvak_case_bit():
    qc = arvak.Circuit("bit", num_qubits=2, num_clbits=2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.x(1)
    qc.measure(1, 1)
    return qc


def arvak_case_register_else_nested():
    qc = arvak.Circuit("reg", num_qubits=3, num_clbits=3)
    qc.h(0).measure(0, 0).h(1).measure(1, 2)
    with qc.if_test(([0, 2], 2)) as else_:
        qc.x(2)
        with qc.if_test((0, 0)):
            qc.rx(0.5, 1)
    with else_:
        qc.ry(0.4, 2)
    qc.measure(0, 0).measure(1, 1).measure(2, 2)
    return qc


def arvak_case_unmeasured_bit():
    qc = arvak.Circuit("unmeasured", num_qubits=2, num_clbits=2)
    with qc.if_test((1, 0)):  # c1 never measured: always taken
        qc.x(0)
    with qc.if_test((1, 1)):  # never taken
        qc.x(1)
    qc.measure(0, 0)
    return qc


def arvak_case_false_and_gates():
    qc = arvak.Circuit("false", num_qubits=3, num_clbits=3)
    qc.ry(1.0, 0).measure(0, 0).h(1)
    with qc.if_test((0, False)) as else_:
        qc.cz(1, 2).prx(0.3, 0.2, 2).sx(1)
    with else_:
        qc.crz(0.7, 1, 2).h(2)
    qc.measure(1, 1).measure(2, 2)
    return qc


ARVAK_CASES = {
    "bit": arvak_case_bit,
    "register_else_nested": arvak_case_register_else_nested,
    "unmeasured_bit": arvak_case_unmeasured_bit,
    "false_and_gates": arvak_case_false_and_gates,
}


@pytest.mark.parametrize("name", sorted(ARVAK_CASES))
def test_arvak_to_cirq_matches_run_sim(name):
    qc = ARVAK_CASES[name]()
    c = arvak_to_cirq(qc)
    assert any(cirq.control_keys(op) for op in c.all_operations()) or name == "unmeasured_bit"
    measured = sorted({str(k) for k in cirq.measurement_key_objs(c)},
                      key=lambda k: int(k.split("_")[1]))
    cols = [int(k.split("_")[1]) for k in measured]
    got = cirq_hist(c, [(k, 1) for k in measured])
    ref: dict[str, int] = {}
    for k, v in arvak_hist(qc).items():
        kk = "".join(k[i] for i in cols)
        ref[kk] = ref.get(kk, 0) + v
    assert_samples_match(got, ref, f"{name}/arvak_to_cirq", SHOTS, SHOTS)


def test_arvak_to_cirq_unmeasured_condition_is_folded():
    c = arvak_to_cirq(arvak_case_unmeasured_bit())
    assert not any(cirq.control_keys(op) for op in c.all_operations())
    assert cirq.Simulator().run(c, repetitions=10).measurements["c_0"].ravel().tolist() == [1] * 10


def test_arvak_to_cirq_measure_in_block_raises():
    qc = arvak.Circuit("m", num_qubits=2, num_clbits=2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.measure(1, 1)
    with pytest.raises(ValueError, match="Measurement inside an if/else block"):
        arvak_to_cirq(qc)


# ---------------------------------------------------------------------------
# Seeded random Cirq circuits with classical controls
# ---------------------------------------------------------------------------


def random_cirq_circuit(rng: random.Random) -> "cirq.Circuit":
    n = rng.randint(2, 4)
    qs = cirq.LineQubit.range(n)
    ops = []
    keys: list[tuple[str, int]] = []
    for step in range(rng.randint(5, 12)):
        r = rng.random()
        q = rng.choice(qs)
        if r < 0.35:
            ops.append(rng.choice([cirq.H, cirq.X, cirq.S, cirq.T])(q))
        elif r < 0.5:
            ops.append(rng.choice([cirq.rx, cirq.ry, cirq.rz])(rng.uniform(-3, 3)).on(q))
        elif r < 0.6 and n > 1:
            x, y = rng.sample(qs, 2)
            ops.append(rng.choice([cirq.CNOT, cirq.CZ])(x, y))
        elif r < 0.8:
            width = rng.choice([1, 1, 2]) if n > 1 else 1
            mqs = rng.sample(qs, width)
            key = f"k{step}"
            ops.append(cirq.measure(*mqs, key=key))
            keys.append((key, width))
        elif keys:
            key, width = rng.choice(keys)
            sym = sympy.Symbol(key)
            cond = rng.choice([
                key,
                sympy.Eq(sym, rng.randrange(2 ** width)),
                sympy.Ne(sym, rng.randrange(2 ** width)),
            ])
            base = rng.choice([cirq.X(q), cirq.H(q), cirq.ry(rng.uniform(-2, 2)).on(q)])
            if len(keys) > 1 and rng.random() < 0.4:
                other, ow = rng.choice(keys)
                if other != key:
                    base = base.with_classical_controls(other)
            ops.append(base.with_classical_controls(cond))
    ops.append(cirq.measure(*qs, key="final"))
    return cirq.Circuit(ops)


@pytest.mark.parametrize("seed", range(30))
def test_random_cirq_circuit(seed):
    c = random_cirq_circuit(random.Random(7000 + seed))
    check_cirq_case(c, f"seed{seed}", qubits=sorted(c.all_qubits()))
