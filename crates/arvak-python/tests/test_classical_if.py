"""Classical if/else feed-forward (dynamic circuits).

Oracles (design doc §13):

* An exact branching simulator for Qiskit circuits with ``if_else``
  (``exact_dist`` below: every measurement/reset splits a branch into its
  two outcomes with their exact probabilities; blocks select a body from the
  branch's classical bits). It is itself checked against Qiskit Aer on every
  case, so Aer is the reference and the exact distribution only removes
  sampling noise from the comparisons.
* Arvak's simulator (``arvak.run_sim``) on the converted circuit,
  uncompiled and compiled at levels 0-3 on linear / star / IQM Garnet
  coupling maps with IQM, IBM Heron and universal bases.
* The round trip ``arvak_to_qiskit`` -> Aer.

Deterministic feed-forward is compared exactly (a single outcome with all
shots); stochastic cases use a sampling bound derived from the support size
(TVD <= max(0.02, 4 * 0.5 * sqrt(K / shots))).
"""

from __future__ import annotations

import math
import random

import numpy as np
import pytest

qiskit = pytest.importorskip("qiskit")
pytest.importorskip("qiskit_qasm3_import")
qiskit_aer = pytest.importorskip("qiskit_aer")

import arvak  # noqa: E402
from arvak import Circuit, Condition  # noqa: E402
from qiskit import ClassicalRegister, QuantumCircuit, QuantumRegister, transpile  # noqa: E402
from qiskit.circuit import library as lib  # noqa: E402
from qiskit.circuit.classical import expr  # noqa: E402
from qiskit.quantum_info import Operator, Statevector  # noqa: E402
from qiskit_aer import AerSimulator  # noqa: E402

from arvak.integrations.qiskit import arvak_to_qiskit, qiskit_to_arvak  # noqa: E402

SHOTS = 20_000
COMPILED_SHOTS = 8_000

GARNET_EDGES = [
    (a - 1, b - 1)
    for a, b in [
        (1, 2), (1, 4), (2, 5), (3, 4), (3, 8), (4, 5), (4, 9), (5, 6), (5, 10),
        (6, 7), (6, 11), (7, 12), (8, 9), (8, 13), (9, 10), (9, 14), (10, 11),
        (10, 15), (11, 12), (11, 16), (12, 17), (13, 14), (14, 15), (14, 18),
        (15, 16), (15, 19), (16, 17), (16, 20), (18, 19), (19, 20),
    ]
]


# ---------------------------------------------------------------------------
# Oracle helpers
# ---------------------------------------------------------------------------


def _cond_value(cond, bits, cmap):
    """Evaluate a Qiskit if_else condition on a branch's classical bits."""
    if isinstance(cond, expr.Expr):
        return bool(_expr_value(cond, bits, cmap))
    target, value = cond
    if isinstance(target, ClassicalRegister):
        v = sum(bits[cmap[b]] << i for i, b in enumerate(target))
        return v == value
    return bits[cmap[target]] == int(value)


def _expr_value(e, bits, cmap):
    if isinstance(e, expr.Var):
        var = e.var
        if isinstance(var, ClassicalRegister):
            return sum(bits[cmap[b]] << i for i, b in enumerate(var))
        return bits[cmap[var]]
    if isinstance(e, expr.Value):
        return int(e.value)
    if isinstance(e, expr.Cast):
        return _expr_value(e.operand, bits, cmap)
    if isinstance(e, expr.Unary):
        v = _expr_value(e.operand, bits, cmap)
        if e.op in (expr.Unary.Op.LOGIC_NOT, expr.Unary.Op.BIT_NOT):
            return int(not v)
    if isinstance(e, expr.Binary):
        a = _expr_value(e.left, bits, cmap)
        b = _expr_value(e.right, bits, cmap)
        if e.op == expr.Binary.Op.EQUAL:
            return int(a == b)
        if e.op == expr.Binary.Op.NOT_EQUAL:
            return int(a != b)
    raise NotImplementedError(f"exact_dist: unsupported expression {e!r}")


def exact_dist(qc: QuantumCircuit) -> dict[str, float]:
    """Exact clbit distribution of a (possibly dynamic) Qiskit circuit.

    Keys are clbit strings with clbit 0 rightmost (no register spaces);
    unmeasured clbits read 0.
    """
    n = qc.num_qubits
    top_q = {b: i for i, b in enumerate(qc.qubits)}
    top_c = {b: i for i, b in enumerate(qc.clbits)}

    def run(circ, qmap, cmap, branches):
        for inst in circ.data:
            op = inst.operation
            name = op.name
            qs = [qmap[q] for q in inst.qubits]
            cs = [cmap[c] for c in inst.clbits]
            if name in ("barrier", "delay"):
                continue
            if name == "if_else":
                true_block, false_block = op.blocks[0], (op.blocks[1] if len(op.blocks) > 1 else None)
                taken, other = [], []
                for br in branches:
                    (taken if _cond_value(op.condition, br[2], cmap) else other).append(br)
                out = []
                for block, sub in ((true_block, taken), (false_block, other)):
                    if not sub:
                        continue
                    if block is None:
                        out.extend(sub)
                        continue
                    bq = {b: qmap[o] for b, o in zip(block.qubits, inst.qubits)}
                    bc = dict(cmap)
                    bc.update({b: cmap[o] for b, o in zip(block.clbits, inst.clbits)})
                    out.extend(run(block, bq, bc, sub))
                branches = out
                continue
            nxt = []
            for p, sv, bits in branches:
                if name in ("measure", "reset"):
                    for outcome in (0, 1):
                        proj = np.zeros((2, 2))
                        proj[outcome, outcome] = 1.0
                        post = sv.evolve(Operator(proj), [qs[0]])
                        w = float(np.real(np.vdot(post.data, post.data)))
                        if w < 1e-14:
                            continue
                        post = Statevector(post.data / math.sqrt(w))
                        nb = bits
                        if name == "measure":
                            nb = list(bits)
                            nb[cs[0]] = outcome
                            nb = tuple(nb)
                        elif outcome == 1:
                            post = post.evolve(lib.XGate(), [qs[0]])
                        nxt.append((p * w, post, nb))
                else:
                    nxt.append((p, sv.evolve(op, qs), bits))
            branches = nxt
        return branches

    start = [(1.0, Statevector.from_label("0" * max(n, 1)), (0,) * qc.num_clbits)]
    out: dict[str, float] = {}
    for p, _, bits in run(qc, top_q, top_c, start):
        key = "".join(str(b) for b in reversed(bits))
        out[key] = out.get(key, 0.0) + p
    return {k: v for k, v in out.items() if v > 1e-12}


def aer_counts(qc: QuantumCircuit, shots: int = SHOTS, seed: int = 7) -> dict:
    # One thread: the suite runs under pytest-xdist, and Aer's default
    # OpenMP fan-out oversubscribes the cores (20x slower).
    sim = AerSimulator(method="statevector", max_parallel_threads=1)
    counts = sim.run(transpile(qc, sim, optimization_level=0), shots=shots,
                     seed_simulator=seed).result().get_counts()
    return {k.replace(" ", ""): v for k, v in counts.items()}


def normalize(counts: dict) -> dict:
    total = sum(counts.values())
    return {k.replace(" ", ""): v / total for k, v in counts.items()}


def tvd(p: dict, q: dict) -> float:
    return 0.5 * sum(abs(p.get(k, 0.0) - q.get(k, 0.0)) for k in set(p) | set(q))


def bound(support: int, shots: int) -> float:
    # E[TVD] <= 0.5 * sqrt(K / N); 4x keeps false alarms out across the ~1500
    # sampled comparisons of this file while real bugs land at 0.1+.
    return max(0.02, 4 * 0.5 * math.sqrt(max(support, 1) / shots))


def assert_matches(counts: dict, exact: dict, label: str, shots: int):
    """Sampled counts agree with the exact distribution.

    Deterministic distributions must be hit by every shot.
    """
    counts = {k.replace(" ", ""): v for k, v in counts.items()}
    if len(exact) == 1:
        (key,) = exact
        assert counts == {key: shots}, f"{label}: deterministic {key} expected, got {counts}"
        return
    d = tvd(normalize(counts), exact)
    b = bound(len(set(counts) | set(exact)), shots)
    assert d <= b, f"{label}: tvd={d:.4f} > {b:.4f}\n got={normalize(counts)}\n exact={exact}"


def arvak_counts(circuit: Circuit, shots: int) -> dict:
    return dict(arvak.run_sim(circuit, shots))


def compile_targets(n: int):
    garnet = arvak.CouplingMap.from_edge_list(20, GARNET_EDGES)
    maps = [
        ("linear", arvak.CouplingMap.linear(n + 1)),
        ("star", arvak.CouplingMap.star(n + 1)),
        ("garnet", garnet),
    ]
    bases = [
        ("iqm", arvak.BasisGates.iqm()),
        ("heron", arvak.BasisGates.heron()),
        ("universal", arvak.BasisGates.universal()),
    ]
    return maps, bases


def check_all_paths(qc: QuantumCircuit, label: str, compiled: str = "all", rng=None):
    """Aer vs exact, Arvak (uncompiled + compiled) vs exact, round trip vs exact."""
    exact = exact_dist(qc)
    assert abs(sum(exact.values()) - 1) < 1e-9
    assert_matches(aer_counts(qc), exact, f"{label}/aer-vs-exact", SHOTS)

    a = qiskit_to_arvak(qc)
    assert a.has_control_flow(), f"{label}: conversion lost the blocks"
    assert_matches(arvak_counts(a, SHOTS), exact, f"{label}/arvak", SHOTS)

    back = arvak_to_qiskit(a)
    assert_matches(aer_counts(back, seed=13), exact, f"{label}/roundtrip-aer", SHOTS)

    maps, bases = compile_targets(qc.num_qubits)
    configs = [
        (m, b, lvl) for m in maps for b in bases for lvl in range(4)
    ]
    if compiled == "one":
        configs = [rng.choice(configs)]
    for (mname, cmap), (bname, basis), level in configs:
        c = arvak.compile(a, coupling_map=cmap, basis_gates=basis, optimization_level=level)
        assert c.has_control_flow(), f"{label}: compile dropped the blocks"
        assert_matches(
            arvak_counts(c, COMPILED_SHOTS),
            exact,
            f"{label}/compiled[{mname},{bname},o{level}]",
            COMPILED_SHOTS,
        )


# ---------------------------------------------------------------------------
# Hand-written dynamic circuits (Qiskit Aer oracle)
# ---------------------------------------------------------------------------


def teleportation(theta=1.234):
    qc = QuantumCircuit(3, 3)
    qc.ry(theta, 0)
    qc.h(1)
    qc.cx(1, 2)
    qc.cx(0, 1)
    qc.h(0)
    qc.measure(0, 0)
    qc.measure(1, 1)
    with qc.if_test((qc.clbits[1], 1)):
        qc.x(2)
    with qc.if_test((qc.clbits[0], 1)):
        qc.z(2)
    qc.ry(-theta, 2)  # undo the input preparation: c2 is always 0
    qc.measure(2, 2)
    return qc


def entanglement_swapping():
    qc = QuantumCircuit(4, 4)
    qc.h(0)
    qc.cx(0, 1)
    qc.h(2)
    qc.cx(2, 3)
    qc.cx(1, 2)
    qc.h(1)
    qc.measure(1, 0)
    qc.measure(2, 1)
    with qc.if_test((qc.clbits[1], 1)):
        qc.x(3)
    with qc.if_test((qc.clbits[0], 1)):
        qc.z(3)
    qc.measure(0, 2)
    qc.measure(3, 3)  # c2 == c3 always
    return qc


def repeat_until_success_step():
    qc = QuantumCircuit(2, 2)
    qc.h(0)
    qc.cx(0, 1)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        qc.x(1)  # recovery: target always ends in |0>
    qc.measure(1, 1)
    return qc


def active_reset():
    qc = QuantumCircuit(1, 2)
    qc.ry(1.1, 0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        qc.x(0)
    qc.measure(0, 1)
    return qc


def parity_correction_register():
    q = QuantumRegister(3, "q")
    syn = ClassicalRegister(2, "syn")
    out = ClassicalRegister(1, "out")
    qc = QuantumCircuit(q, syn, out)
    qc.x(1)
    qc.measure(1, syn[1])
    qc.h(0)
    qc.measure(0, syn[0])
    with qc.if_test((syn, 2)):  # syn[0]=0, syn[1]=1
        qc.x(2)
    qc.measure(2, out[0])
    return qc


def else_branch():
    qc = QuantumCircuit(2, 2)
    qc.ry(0.9, 0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 0)) as else_:
        qc.ry(1.7, 1)
    with else_:
        qc.rx(0.4, 1)
    qc.measure(1, 1)
    return qc


def nested_blocks():
    qc = QuantumCircuit(3, 3)
    qc.h(0)
    qc.h(1)
    qc.measure(0, 0)
    qc.measure(1, 1)
    with qc.if_test((qc.clbits[0], 1)) as else_:
        with qc.if_test((qc.clbits[1], 1)) as inner_else:
            qc.x(2)
        with inner_else:
            qc.ry(0.6, 2)
    with else_:
        qc.h(2)
    qc.measure(2, 2)
    return qc


def measure_in_body():
    qc = QuantumCircuit(3, 3)
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        qc.h(1)
        qc.measure(1, 1)  # written inside the body, read by the next block
    with qc.if_test((qc.clbits[1], 1)):
        qc.x(2)
    qc.measure(2, 2)
    return qc


def register_slice_condition():
    q = QuantumRegister(3, "q")
    c = ClassicalRegister(2, "c")
    d = ClassicalRegister(2, "d")
    qc = QuantumCircuit(q, c, d)
    qc.h(0)
    qc.h(1)
    qc.measure(0, d[0])
    qc.measure(1, d[1])
    with qc.if_test((d, 1)):  # becomes c[2:3] == 1 after flattening
        qc.x(2)
    qc.measure(2, c[0])
    return qc


def logic_not_condition():
    qc = QuantumCircuit(2, 2)
    qc.ry(1.3, 0)
    qc.measure(0, 0)
    with qc.if_test(expr.logic_not(qc.clbits[0])):
        qc.x(1)
    qc.measure(1, 1)
    return qc


def unmeasured_bit_reads_zero():
    qc = QuantumCircuit(1, 2)
    with qc.if_test((qc.clbits[1], 0)) as else_:
        qc.x(0)
    with else_:
        qc.h(0)
    qc.measure(0, 0)
    return qc


def distant_two_qubit_body():
    qc = QuantumCircuit(4, 4)
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)) as else_:
        qc.h(3)
        qc.cx(3, 1)
        qc.cx(1, 2)
    with else_:
        qc.x(2)
        qc.cz(2, 3)
    qc.measure(1, 1)
    qc.measure(2, 2)
    qc.measure(3, 3)
    return qc


def whole_register_condition():
    qc = QuantumCircuit(3, 2)
    qc.h(0)
    qc.h(1)
    qc.measure(0, 0)
    qc.measure(1, 1)
    with qc.if_test((qc.cregs[0], 3)):
        qc.x(2)
    with qc.if_test((qc.cregs[0], 0)):
        qc.ry(0.5, 2)
    qc.measure(2, 0)
    return qc


def reset_and_measure_in_else():
    qc = QuantumCircuit(2, 3)
    qc.h(0)
    qc.cx(0, 1)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)) as else_:
        qc.reset(1)
    with else_:
        qc.x(1)
        qc.measure(1, 2)
    qc.measure(1, 1)
    return qc


HAND_WRITTEN = [
    teleportation,
    entanglement_swapping,
    repeat_until_success_step,
    active_reset,
    parity_correction_register,
    else_branch,
    nested_blocks,
    measure_in_body,
    register_slice_condition,
    logic_not_condition,
    unmeasured_bit_reads_zero,
    distant_two_qubit_body,
    whole_register_condition,
    reset_and_measure_in_else,
]


@pytest.mark.parametrize("builder", HAND_WRITTEN, ids=lambda f: f.__name__)
def test_hand_written_dynamic_circuit(builder):
    check_all_paths(builder(), builder.__name__)


def test_teleportation_is_exact():
    exact = exact_dist(teleportation())
    assert all(k[0] == "0" for k in exact), exact
    counts = arvak_counts(qiskit_to_arvak(teleportation()), SHOTS)
    assert all(k[0] == "0" for k in counts), counts


def test_entanglement_swapping_correlates():
    counts = arvak_counts(qiskit_to_arvak(entanglement_swapping()), SHOTS)
    assert all(k[0] == k[1] for k in counts), counts


def test_non_contiguous_register_condition():
    """Built natively (Qiskit cannot export a non-contiguous register); the
    emitter writes a `let` alias which Qiskit imports."""
    c = Circuit("nc", 3, 3)
    c.h(0).h(1)
    c.measure(0, 0).measure(1, 2)
    t = Circuit("t", 3, 3)
    t.x(2)
    f = Circuit("f", 3, 3)
    f.ry(0.8, 2)
    c.if_else(Condition.register([2, 0], 1), t, f)  # c2 = 1, c0 = 0
    c.measure(2, 1)
    assert "let _cond0 = c[{2, 0}];" in arvak.to_qasm(c)
    qc = arvak_to_qiskit(c)
    exact = exact_dist(qc)
    assert_matches(aer_counts(qc), exact, "nc/aer", SHOTS)
    assert_matches(arvak_counts(c, SHOTS), exact, "nc/arvak", SHOTS)
    # The firing case (c2=1, c0=0 -> key "1?0" with c1 = 1) is deterministic.
    assert exact.get("110", 0) == pytest.approx(0.25)
    assert exact.get("100", 0) == 0


# ---------------------------------------------------------------------------
# Seeded random dynamic circuits
# ---------------------------------------------------------------------------


def random_dynamic_circuit(rng: random.Random) -> QuantumCircuit:
    n = rng.randint(2, 4)
    q = QuantumRegister(n, "q")
    c = ClassicalRegister(n + 1, "c")
    regs = [q, c]
    d = None
    if rng.random() < 0.4:
        d = ClassicalRegister(2, "d")
        regs.append(d)
    qc = QuantumCircuit(*regs)
    clbits = list(qc.clbits)

    def rq():
        return rng.randrange(n)

    def op(depth):
        r = rng.random()
        if r < 0.15 and depth < 2:
            block(depth + 1)
        elif r < 0.30:
            qc.measure(rq(), rng.choice(clbits))
        elif r < 0.35:
            qc.reset(rq())
        elif r < 0.75:
            g = rng.choice(["h", "x", "y", "z", "s", "t", "sx", "rx", "ry", "rz"])
            if g in ("rx", "ry", "rz"):
                getattr(qc, g)(rng.uniform(-math.pi, math.pi), rq())
            else:
                getattr(qc, g)(rq())
        else:
            a, b = rng.sample(range(n), 2)
            g = rng.choice(["cx", "cz", "swap", "cry"])
            if g == "cry":
                qc.cry(rng.uniform(-math.pi, math.pi), a, b)
            else:
                getattr(qc, g)(a, b)

    def condition():
        r = rng.random()
        if r < 0.45:
            return (rng.choice(clbits), rng.randint(0, 1))
        if r < 0.6:
            return expr.logic_not(rng.choice(clbits))
        if d is not None and r < 0.8:
            return (d, rng.randrange(4))
        return (c, rng.randrange(2 ** (n + 1)))

    def block(depth):
        with qc.if_test(condition()) as else_:
            for _ in range(rng.randint(1, 3)):
                op(depth)
        if rng.random() < 0.5:
            with else_:
                for _ in range(rng.randint(1, 3)):
                    op(depth)

    qc.h(0)
    qc.measure(0, clbits[0])
    for _ in range(rng.randint(3, 8)):
        op(0)
    if not any(i.operation.name == "if_else" for i in qc.data):
        block(1)
    for i in range(n):
        qc.measure(i, clbits[i])
    return qc


RANDOM_SEEDS = range(200)


@pytest.mark.parametrize("seed", RANDOM_SEEDS)
def test_random_dynamic_circuit(seed):
    rng = random.Random(seed)
    qc = random_dynamic_circuit(rng)
    check_all_paths(qc, f"random{seed}", compiled="one", rng=rng)


# ---------------------------------------------------------------------------
# Builder API
# ---------------------------------------------------------------------------


def test_if_else_builder_forms():
    qc = Circuit("b", 2, 2)
    qc.add_creg("syn", 2)
    t = Circuit("t", 2, 4)
    t.x(1)
    for cond in [
        (0, 1),
        (arvak.ClbitId(0), True),
        ([0, 1], 2),
        ("syn", 3),
        Condition.bit(1, False),
        Condition.register([3, 2], 1),
    ]:
        qc.if_else(cond, t)
    blocks = qc.if_else_blocks()
    assert len(blocks) == 6
    assert blocks[0].condition == Condition.bit(0, True)
    assert blocks[2].condition == Condition.register([0, 1], 2)
    assert blocks[3].condition == Condition.register([2, 3], 3)  # syn = clbits 2, 3
    assert blocks[4].condition.kind == "bit" and blocks[4].condition.value == 0
    assert blocks[5].condition.clbits == [3, 2]
    assert [q.index for q in blocks[0].qubits] == [1]
    assert qc.has_control_flow()
    assert qc.size() == 6  # a block counts as one operation


def test_if_test_context_manager_and_else():
    qc = Circuit("ctx", 2, 2)
    qc.h(0).measure(0, 0)
    assert isinstance(qc.if_test((0, 1)), arvak.IfTest)
    with qc.if_test((0, 1)) as else_:
        assert isinstance(else_, arvak.ElseContext)
        qc.x(1)
        with qc.if_test((1, 0)):
            qc.z(1)
    with else_:
        qc.h(1)
    qc.measure(1, 1)
    (blk,) = qc.if_else_blocks()
    assert blk.true_body.size() == 2 and blk.false_body.size() == 1
    (inner,) = blk.true_body.if_else_blocks()
    assert inner.condition == Condition.bit(1, False)
    text = arvak.to_qasm(qc)
    assert "} else {" in text and "if (!c[1]) {" in text
    back = arvak.from_qasm(text)
    assert arvak.to_qasm(back) == text


def test_else_must_directly_follow():
    qc = Circuit("e", 2, 1)
    with qc.if_test((0, 1)) as else_:
        qc.x(0)
    qc.h(1)
    with pytest.raises(RuntimeError, match="directly follow"):
        with else_:
            qc.z(0)
    # The circuit is unchanged by the failed else_.
    assert qc.size() == 2


def _nested_else_reference(where: str) -> Circuit:
    """The circuits of the nested-else tests, built with explicit if_else()."""
    x1 = Circuit("x1", 2, 2)
    x1.x(1)
    z1 = Circuit("z1", 2, 2)
    z1.z(1)
    inner = Circuit("inner", 2, 2)
    inner.if_else((0, 0), x1, z1)
    ref = Circuit("ref", 2, 2)
    ref.h(0).measure(0, 0)
    if where == "true":
        body = Circuit("t", 2, 2)
        body.x(1)
        body.if_else((0, 0), x1, z1)
        ref.if_else((0, 1), body)
    else:
        ref.if_else((0, 1), x1, inner)
    ref.measure(1, 1)
    return ref


def test_else_of_if_test_nested_in_true_body():
    # Regression: else_ of an if_test inside another block's body used to
    # raise "else_ must directly follow its if_test block".
    qc = Circuit("r", 2, 2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.x(1)
        with qc.if_test((0, 0)) as inner_else:
            qc.h(1)
        with inner_else:
            qc.z(1)
    qc.measure(1, 1)
    (outer,) = qc.if_else_blocks()
    assert outer.false_body.size() == 0
    (inner,) = outer.true_body.if_else_blocks()
    assert inner.condition == Condition.bit(0, False)
    assert inner.true_body.size() == 1 and inner.false_body.size() == 1
    text = arvak.to_qasm(qc)
    assert "if (!c[0]) {\n        h q[1];\n    } else {\n        z q[1];" in text
    # Inside the true body c[0] == 1, so only z runs and q[1] stays |1>.
    counts = arvak_counts(qc, 400)
    assert set(counts) <= {"00", "11"} and sum(counts.values()) == 400
    assert len(counts) == 2
    assert arvak.to_qasm(arvak.from_qasm(text)) == text


def test_else_of_if_test_nested_in_else_body():
    qc = Circuit("r", 2, 2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)) as else_:
        qc.x(1)
    with else_:
        with qc.if_test((0, 0)) as inner_else:
            qc.x(1)
        with inner_else:
            qc.z(1)
    qc.measure(1, 1)
    assert arvak.to_qasm(qc) == arvak.to_qasm(_nested_else_reference("false"))
    (outer,) = qc.if_else_blocks()
    (inner,) = outer.false_body.if_else_blocks()
    assert inner.true_body.size() == 1 and inner.false_body.size() == 1
    # Both outer branches leave q[1] in |1>: c[1] is 1 on every shot.
    counts = arvak_counts(qc, 400)
    assert set(counts) <= {"10", "11"} and sum(counts.values()) == 400
    assert len(counts) == 2


def test_nested_else_matches_explicit_if_else():
    qc = Circuit("ref", 2, 2)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.x(1)
        with qc.if_test((0, 0)) as inner_else:
            qc.x(1)
        with inner_else:
            qc.z(1)
    qc.measure(1, 1)
    assert arvak.to_qasm(qc) == arvak.to_qasm(_nested_else_reference("true"))


def test_else_in_a_different_body_at_the_same_depth_is_rejected():
    qc = Circuit("s", 2, 1)
    with qc.if_test((0, 1)):
        with qc.if_test((0, 0)) as inner_else:
            qc.h(1)
    # A sibling body with an identical one-armed block at the same index:
    # entering inner_else here must not attach the else to this block.
    with qc.if_test((0, 0)):
        with qc.if_test((0, 0)):
            qc.h(1)
        with pytest.raises(RuntimeError, match="directly follow"):
            with inner_else:
                qc.z(1)
    first, second = qc.if_else_blocks()
    (a,) = first.true_body.if_else_blocks()
    (b,) = second.true_body.if_else_blocks()
    assert a.false_body.size() == 0 and b.false_body.size() == 0


def test_exception_inside_if_test_leaves_circuit_unchanged():
    qc = Circuit("x", 2, 1)
    qc.h(0)
    before = arvak.to_qasm(qc)
    with pytest.raises(ZeroDivisionError):
        with qc.if_test((0, 1)):
            qc.x(1)
            1 / 0  # noqa: B018
    assert arvak.to_qasm(qc) == before
    assert not qc.has_control_flow()
    # The circuit is usable afterwards.
    qc.x(1)
    assert qc.size() == 2


def test_width_changes_inside_blocks_are_rejected():
    qc = Circuit("w", 2, 1)
    for action in (
        lambda: qc.add_qubit(),
        lambda: qc.add_clbit(),
        lambda: qc.add_qreg("r", 1),
        lambda: qc.add_creg("s", 1),
        lambda: qc.measure_all(),
    ):
        with pytest.raises(RuntimeError, match="open if_test"):
            with qc.if_test((0, 1)):
                action()
    assert qc.num_qubits == 2 and qc.num_clbits == 1
    with pytest.raises(ValueError, match="same width"):
        qc.if_else((0, 1), Circuit("t", 3, 1))
    with pytest.raises(ValueError, match="same width"):
        qc.if_else((0, 1), Circuit("t", 2, 1), Circuit("f", 2, 2))


def test_malformed_conditions_are_rejected():
    qc = Circuit("m", 1, 2)
    body = Circuit("t", 1, 2)
    body.x(0)
    with pytest.raises(ValueError):
        qc.if_else(([0, 1], 4), body)  # does not fit 2 bits
    with pytest.raises(ValueError):
        qc.if_else((0, 2), body)  # a bit cannot equal 2
    with pytest.raises(ValueError):
        qc.if_else(("nope", 1), body)
    with pytest.raises(ValueError):
        Condition.register([0, 0], 1)
    with pytest.raises(TypeError):
        qc.if_else("c0", body)
    with pytest.raises(ValueError, match="not found"):
        qc.if_else((5, 1), body)  # clbit does not exist
    assert not qc.has_control_flow()


def test_feed_forward_gated_on_dynamic_circuits_capability():
    """The simulator advertises dynamic_circuits and runs blocks; a backend
    that does not (DDSIM) rejects them at validate and submit."""
    qc = Circuit("ff", 1, 1)
    qc.measure(0, 0)
    with qc.if_test((0, 0)):
        qc.x(0)
    text = arvak.to_qasm(qc)
    sim = arvak.backend_for("sim")
    assert "dynamic_circuits" in sim.capabilities().features
    assert sim.validate(text, 10).valid
    if "ddsim" in arvak.list_backends():
        ddsim = arvak.backend_for("ddsim")
        assert "dynamic_circuits" not in ddsim.capabilities().features
        v = ddsim.validate(text, 10)
        assert not v.valid
        assert any("dynamic circuits" in r for r in v.reasons), v.reasons
        with pytest.raises(Exception, match="dynamic circuits"):
            ddsim.submit(text, 10)


def test_qasm_feed_forward_from_spec():
    src = """OPENQASM 3.0;
include "stdgates.inc";
qubit[2] q;
bit[2] c;
h q[0];
c[0] = measure q[0];
if (c[0]) { x q[1]; } else { if (c[0] == false) { h q[1]; } }
c[1] = measure q[1];
"""
    qc = arvak.from_qasm(src)
    assert qc.has_control_flow()
    counts = arvak_counts(qc, SHOTS)
    exact = {"11": 0.5, "00": 0.25, "10": 0.25}
    assert_matches(counts, exact, "spec", SHOTS)
    with pytest.raises(RuntimeError, match="nsupported"):
        arvak.from_qasm(src.replace("if (c[0])", "while (c[0])"))
    with pytest.raises(RuntimeError, match="nsupported"):
        arvak.from_qasm(src.replace("if (c[0])", "if (c[0] && c[1])"))
