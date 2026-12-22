"""Qiskit integration: classical if/else feed-forward (dynamic circuits).

Oracle: Qiskit Aer (dynamic-circuit execution) plus an exact branching
simulator for Qiskit circuits with ``if_else`` that is itself checked
against Aer on every case. Covered paths:

* the Qiskit-facing ``ArvakBackend.run`` (``qiskit_to_qasm3`` -> HAL sim),
  including multi-register count formatting,
* ``qiskit_to_arvak`` -> ``arvak.run_sim``,
* the round trip ``arvak_to_qiskit(qiskit_to_arvak(qc))`` on Aer, with the
  structure (``IfElseOp``, nesting, standard gate classes in bodies),
* Arvak-built blocks -> ``arvak_to_qiskit`` -> Aer,
* ``qiskit.transpile`` against the backend ``Target`` (``if_else`` is
  advertised only by dynamic-circuit backends),
* the error contract for constructs outside the supported subset.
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
from qiskit import ClassicalRegister, QuantumCircuit, QuantumRegister, transpile  # noqa: E402
from qiskit.circuit import Clbit, IfElseOp  # noqa: E402
from qiskit.circuit import library as lib  # noqa: E402
from qiskit.circuit.classical import expr, types  # noqa: E402
from qiskit.quantum_info import Operator, Statevector  # noqa: E402
from qiskit.transpiler.exceptions import TranspilerError  # noqa: E402
from qiskit_aer import AerSimulator  # noqa: E402

from arvak.integrations.qiskit import ArvakProvider, arvak_to_qiskit, qiskit_to_arvak  # noqa: E402
from arvak.integrations.qiskit.backend import _build_target  # noqa: E402
from arvak.integrations.qiskit.converter import QiskitConversionError  # noqa: E402

from ._ff_util import assert_matches_exact  # noqa: E402

SHOTS = 20_000


# ---------------------------------------------------------------------------
# Oracles
# ---------------------------------------------------------------------------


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
    if isinstance(e, expr.Unary) and e.op in (expr.Unary.Op.LOGIC_NOT, expr.Unary.Op.BIT_NOT):
        return int(not _expr_value(e.operand, bits, cmap))
    if isinstance(e, expr.Binary):
        a = _expr_value(e.left, bits, cmap)
        b = _expr_value(e.right, bits, cmap)
        if e.op == expr.Binary.Op.EQUAL:
            return int(a == b)
        if e.op == expr.Binary.Op.NOT_EQUAL:
            return int(a != b)
    raise NotImplementedError(f"exact_dist: unsupported expression {e!r}")


def _cond_value(cond, bits, cmap) -> bool:
    if isinstance(cond, expr.Expr):
        return bool(_expr_value(cond, bits, cmap))
    target, value = cond
    if isinstance(target, ClassicalRegister):
        return sum(bits[cmap[b]] << i for i, b in enumerate(target)) == value
    return bits[cmap[target]] == int(value)


def exact_dist(qc: QuantumCircuit) -> dict[str, float]:
    """Exact clbit distribution (clbit 0 rightmost, no register spaces)."""

    def run(circ, qmap, cmap, branches):
        for inst in circ.data:
            op = inst.operation
            qs = [qmap[q] for q in inst.qubits]
            cs = [cmap[c] for c in inst.clbits]
            if op.name in ("barrier", "delay"):
                continue
            if op.name == "if_else":
                taken = [b for b in branches if _cond_value(op.condition, b[2], cmap)]
                other = [b for b in branches if not _cond_value(op.condition, b[2], cmap)]
                out = []
                for block, sub in ((op.blocks[0], taken),
                                   (op.blocks[1] if len(op.blocks) > 1 else None, other)):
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
                if op.name in ("measure", "reset"):
                    for outcome in (0, 1):
                        proj = np.zeros((2, 2))
                        proj[outcome, outcome] = 1.0
                        post = sv.evolve(Operator(proj), [qs[0]])
                        w = float(np.real(np.vdot(post.data, post.data)))
                        if w < 1e-14:
                            continue
                        post = Statevector(post.data / math.sqrt(w))
                        nb = bits
                        if op.name == "measure":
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

    top_q = {b: i for i, b in enumerate(qc.qubits)}
    top_c = {b: i for i, b in enumerate(qc.clbits)}
    start = [(1.0, Statevector.from_label("0" * max(qc.num_qubits, 1)), (0,) * qc.num_clbits)]
    out: dict[str, float] = {}
    for p, _, bits in run(qc, top_q, top_c, start):
        key = "".join(str(b) for b in reversed(bits))
        out[key] = out.get(key, 0.0) + p
    return {k: v for k, v in out.items() if v > 1e-12}


def aer_counts(qc: QuantumCircuit, shots: int = SHOTS, seed: int = 11) -> dict:
    sim = AerSimulator(method="statevector", max_parallel_threads=1)
    counts = sim.run(transpile(qc, sim, optimization_level=0), shots=shots,
                     seed_simulator=seed).result().get_counts()
    return {k.replace(" ", ""): v for k, v in counts.items()}


@pytest.fixture(scope="module")
def backend():
    return ArvakProvider().get_backend("sim")


def check_all(qc: QuantumCircuit, backend, label: str) -> dict:
    """Aer and the exact oracle agree; every Arvak path matches them."""
    exact = exact_dist(qc)
    assert_matches_exact(aer_counts(qc), exact, f"{label}/aer-vs-exact", SHOTS)
    counts = backend.run(qc, shots=SHOTS).result().get_counts()
    assert_matches_exact(counts, exact, f"{label}/ArvakBackend", SHOTS)
    a = qiskit_to_arvak(qc)
    assert a.has_control_flow() == any(i.operation.name == "if_else" for i in qc.data)
    assert_matches_exact(dict(arvak.run_sim(a, SHOTS)), exact, f"{label}/run_sim", SHOTS)
    back = arvak_to_qiskit(a)
    assert_matches_exact(aer_counts(back, seed=12), exact, f"{label}/roundtrip-aer", SHOTS)
    return exact


# ---------------------------------------------------------------------------
# Hand-written dynamic circuits
# ---------------------------------------------------------------------------


def c_bit():
    qc = QuantumCircuit(2, 2)
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        qc.x(1)
    qc.measure(1, 1)
    return qc


def c_bit_false():
    qc = QuantumCircuit(2, 2)
    qc.ry(1.1, 0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], False)):
        qc.ry(0.7, 1)
    qc.measure(1, 1)
    return qc


def c_register_else():
    cr = ClassicalRegister(2, "m")
    out = ClassicalRegister(1, "o")
    qc = QuantumCircuit(QuantumRegister(3), cr, out)
    qc.h([0, 1])
    qc.measure([0, 1], cr)
    with qc.if_test((cr, 2)) as else_:
        qc.x(2)
    with else_:
        qc.ry(0.4, 2)
    qc.measure(2, out[0])
    return qc


def c_second_register():
    a = ClassicalRegister(1, "a")
    b = ClassicalRegister(2, "b")
    qc = QuantumCircuit(QuantumRegister(3), a, b)
    qc.h([0, 1])
    qc.measure(0, b[1])
    qc.measure(1, b[0])
    with qc.if_test((b, 2)):
        qc.x(2)
    qc.measure(2, a[0])
    return qc


def c_logic_not():
    qc = QuantumCircuit(2, 2)
    qc.ry(0.9, 0)
    qc.measure(0, 0)
    with qc.if_test(expr.logic_not(qc.clbits[0])):
        qc.h(1)
    qc.measure(1, 1)
    return qc


def c_expr_equal_register():
    qc = QuantumCircuit(3, 3)
    qc.h([0, 1])
    qc.measure([0, 1], [0, 1])
    with qc.if_test(expr.equal(qc.cregs[0], 3)):
        qc.x(2)
    qc.measure(2, 2)
    return qc


def c_expr_not_equal_register():
    qc = QuantumCircuit(3, 3)
    qc.h([0, 1])
    qc.measure([0, 1], [0, 1])
    with qc.if_test(expr.not_equal(qc.cregs[0], 3)) as else_:
        qc.x(2)
    with else_:
        qc.h(2)
    qc.measure(2, 2)
    return qc


def c_expr_value_first():
    qc = QuantumCircuit(2, 2)
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test(expr.equal(expr.lift(True, types.Bool()), qc.clbits[0])):
        qc.x(1)
    qc.measure(1, 1)
    return qc


def c_nested_else():
    qc = QuantumCircuit(3, 3)
    qc.h([0, 1])
    qc.measure([0, 1], [0, 1])
    with qc.if_test((qc.clbits[0], 1)) as else_:
        with qc.if_test((qc.clbits[1], 0)) as inner_else:
            qc.x(2)
        with inner_else:
            qc.ry(1.0, 2)
    with else_:
        qc.h(2)
    qc.measure(2, 2)
    return qc


def c_measure_and_reset_in_body():
    qc = QuantumCircuit(3, 3)
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)) as else_:
        qc.h(1)
        qc.measure(1, 1)
        qc.reset(0)
    with else_:
        qc.x(2)
    qc.measure(0, 2)
    return qc


def c_condition_read_once():
    """The body overwrites its own condition bit: the condition is read once
    at block entry (OpenQASM 3 / Qiskit semantics)."""
    qc = QuantumCircuit(2, 2)
    qc.x(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        qc.reset(0)
        qc.measure(0, 0)  # now 0
        qc.x(1)
    with qc.if_test((qc.clbits[0], 1)):
        qc.x(1)  # not taken: c0 was overwritten with 0
    qc.measure(1, 1)
    return qc


def c_nonnative_body():
    qc = QuantumCircuit(3, 3)
    qc.h([0, 1, 2])
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)) as else_:
        qc.cs(1, 2)
        qc.rzz(0.37, 1, 2)
        qc.ecr(2, 1)
        qc.sxdg(1)
        qc.append(lib.RXXGate(0.2), [1, 2])
    with else_:
        qc.ccz(0, 1, 2)
        qc.append(lib.U2Gate(0.3, 0.1), [2])
    qc.h([1, 2])
    qc.measure([1, 2], [1, 2])
    return qc


def c_loose_clbits():
    qc = QuantumCircuit(QuantumRegister(2), [Clbit(), Clbit()])
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        qc.x(1)
    qc.measure(1, 1)
    return qc


def c_teleportation():
    qc = QuantumCircuit(3, 3)
    qc.ry(1.234, 0)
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
    qc.ry(-1.234, 2)  # undo the teleported rotation: q2 deterministically 0
    qc.measure(2, 2)
    return qc


def c_unmeasured_condition_bit():
    qc = QuantumCircuit(2, 2)
    with qc.if_test((qc.clbits[1], 0)):
        qc.x(0)  # c1 is never written: reads 0, block always taken
    qc.measure(0, 0)
    return qc



CASES = {
    f.__name__[2:]: f
    for f in (c_bit, c_bit_false, c_register_else, c_second_register, c_logic_not,
              c_expr_equal_register, c_expr_not_equal_register, c_expr_value_first,
              c_nested_else, c_measure_and_reset_in_body, c_condition_read_once,
              c_nonnative_body, c_loose_clbits, c_teleportation, c_unmeasured_condition_bit)
}


@pytest.mark.parametrize("name", sorted(CASES))
def test_dynamic_circuit_all_paths(name, backend):
    check_all(CASES[name](), backend, name)


@pytest.mark.parametrize("name,expected", [
    ("teleportation", None),
    ("condition_read_once", "10"),
    ("unmeasured_condition_bit", "01"),
])
def test_deterministic_feed_forward_is_exact(name, expected, backend):
    qc = CASES[name]()
    counts = backend.run(qc, shots=500).result().get_counts()
    if expected is None:
        # Teleportation: q2 always 0 (c2 = 0), c0/c1 uniform.
        assert all(k.replace(" ", "")[0] == "0" for k in counts), counts
        assert len(counts) == 4
    else:
        assert counts == {expected: 500}




def _register_truthiness_circuit(kind: str, prep, as_comparison: bool) -> QuantumCircuit:
    """``if (bool(m))`` / ``if (!m)`` with an else branch, or the same circuit
    written with ``m != 0`` / ``m == 0``.

    Qiskit defines ``cast(uint, Bool)`` as "non-zero" and ``logic_not(m)`` as
    its negation. Qiskit Aer 0.18.4 evaluates both inverted (``bool(m)`` as
    ``m == 0``) while it gets ``m != 0`` / ``m == 0`` right, so Aer is used
    as the oracle on the comparison form only; the exact branch-by-branch
    oracle evaluates the original expression.
    """
    m = ClassicalRegister(2, "m")
    out = ClassicalRegister(1, "o")
    qc = QuantumCircuit(QuantumRegister(3), m, out)
    prep(qc, m)
    if as_comparison:
        e = expr.not_equal(m, 0) if kind == "bool" else expr.equal(m, 0)
    else:
        e = expr.cast(m, types.Bool()) if kind == "bool" else expr.logic_not(m)
    with qc.if_test(e) as else_:
        qc.x(2)
    with else_:
        qc.ry(0.5, 2)
    qc.measure(2, out[0])
    return qc


def _prep_none(qc, m):
    pass


def _prep_bit(i):
    def prep(qc, m):
        qc.x(i)
        qc.measure(i, m[i])
    return prep


def _prep_random(qc, m):
    qc.ry(0.8, 0)
    qc.ry(1.9, 1)
    qc.measure([0, 1], m)


@pytest.mark.parametrize("kind", ["bool", "not"])
@pytest.mark.parametrize("prep", [_prep_none, _prep_bit(0), _prep_bit(1), _prep_random],
                         ids=["m=0", "m=1", "m=2", "random"])
def test_register_truthiness_conditions(kind, prep, backend):
    """``expr.cast(reg, Bool())`` and ``expr.logic_not(reg)`` convert and run."""
    qc = _register_truthiness_circuit(kind, prep, as_comparison=False)
    ref = _register_truthiness_circuit(kind, prep, as_comparison=True)
    exact = exact_dist(qc)
    assert exact_dist(ref) == exact
    assert_matches_exact(aer_counts(ref), exact, f"{kind}/aer(comparison)", SHOTS)
    counts = backend.run(qc, shots=SHOTS).result().get_counts()
    assert_matches_exact(counts, exact, f"{kind}/ArvakBackend", SHOTS)
    a = qiskit_to_arvak(qc)
    assert_matches_exact(dict(arvak.run_sim(a, SHOTS)), exact, f"{kind}/run_sim", SHOTS)
    assert_matches_exact(aer_counts(arvak_to_qiskit(a), seed=12), exact,
                         f"{kind}/roundtrip-aer", SHOTS)
    assert arvak.to_qasm(a) == arvak.to_qasm(qiskit_to_arvak(ref))


@pytest.mark.parametrize("kind,prep,expect_x", [
    ("bool", _prep_none, False), ("bool", _prep_bit(0), True), ("bool", _prep_bit(1), True),
    ("not", _prep_none, True), ("not", _prep_bit(0), False), ("not", _prep_bit(1), False),
], ids=["bool-m=0", "bool-m=1", "bool-m=2", "not-m=0", "not-m=1", "not-m=2"])
def test_register_truthiness_is_exact(kind, prep, expect_x, backend):
    m = ClassicalRegister(2, "m")
    out = ClassicalRegister(1, "o")
    qc = QuantumCircuit(QuantumRegister(3), m, out)
    prep(qc, m)
    e = expr.cast(m, types.Bool()) if kind == "bool" else expr.logic_not(m)
    with qc.if_test(e):
        qc.x(2)
    qc.measure(2, out[0])
    (key,) = exact_dist(qc)
    assert key[0] == str(int(expect_x))
    want = f"{key[0]} {key[1:]}"
    assert backend.run(qc, shots=200).result().get_counts() == {want: 200}

def test_multi_register_counts_format(backend):
    """Feed-forward circuits keep Qiskit's space-separated count keys."""
    qc = c_register_else()
    counts = backend.run(qc, shots=200).result().get_counts()
    assert all(len(k.split(" ")) == 2 for k in counts), counts


# ---------------------------------------------------------------------------
# Structure of the round trip
# ---------------------------------------------------------------------------


def _blocks(qc):
    return [i.operation for i in qc.data if isinstance(i.operation, IfElseOp)]


def test_roundtrip_structure_nested_else():
    back = arvak_to_qiskit(qiskit_to_arvak(c_nested_else()))
    (outer,) = _blocks(back)
    assert len(outer.blocks) == 2 and outer.blocks[1] is not None
    (inner,) = _blocks(outer.blocks[0])
    assert len(inner.blocks) == 2


def test_roundtrip_restores_standard_gates_inside_bodies():
    """_restore_standard_gates recurses into blocks: rzz/ecr/sxdg/rxx in a
    body come back as Qiskit's standard gate classes (not opaque gates)."""
    qc = QuantumCircuit(2, 1)
    qc.h(0)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)) as else_:
        qc.rzz(0.3, 0, 1)
        qc.ecr(0, 1)
        qc.sxdg(0)
    with else_:
        qc.append(lib.RXXGate(0.4), [0, 1])
    back = arvak_to_qiskit(qiskit_to_arvak(qc))
    (block,) = _blocks(back)
    true_ops = [type(i.operation).__name__ for i in block.blocks[0].data]
    false_ops = [type(i.operation).__name__ for i in block.blocks[1].data]
    assert true_ops[0] == "RZZGate"
    assert "ECRGate" in true_ops[1] and "SXdgGate" in true_ops[2]
    assert false_ops == ["RXXGate"]
    for b_new, b_old in zip(block.blocks, _blocks(qc)[0].blocks):
        assert Operator(b_new).equiv(Operator(b_old))


def test_roundtrip_register_condition_survives_as_clbit_condition():
    """A condition on Qiskit register ``b`` (clbits 1, 2 after flattening)
    becomes a slice condition ``c[1:2] == 2``; Qiskit imports the slice as a
    second, overlapping register. Converting that circuit back to Arvak
    (Qiskit's exporter cannot write overlapping registers) rewrites the
    condition as nested single-bit conditions, which is equivalent."""
    qc = c_second_register()
    a1 = qiskit_to_arvak(qc)
    (blk,) = a1.if_else_blocks()
    assert blk.condition.kind == "register"
    assert blk.condition.clbits == [1, 2] and blk.condition.value == 2
    back = arvak_to_qiskit(a1)
    assert len(_blocks(back)) == 1
    a2 = qiskit_to_arvak(back)
    (outer,) = a2.if_else_blocks()
    assert (outer.condition.kind, outer.condition.clbits, outer.condition.value) == ("bit", [1], 0)
    (inner,) = outer.true_body.if_else_blocks()
    assert (inner.condition.kind, inner.condition.clbits, inner.condition.value) == ("bit", [2], 1)
    exact = exact_dist(qc)
    assert_matches_exact(dict(arvak.run_sim(a2, SHOTS)), exact, "double roundtrip", SHOTS)


def test_overlapping_registers_with_else_and_not_equal():
    """Overlapping registers with ``!=`` and else bodies: the nested-bit
    rewrite repeats the else body on every mismatching path."""
    c = ClassicalRegister(3, "c")
    qc = QuantumCircuit(QuantumRegister(3), c)
    alias = ClassicalRegister(bits=[c[0], c[2]], name="alias")
    qc.add_register(alias)
    qc.h([0, 1])
    qc.measure(0, c[0])
    qc.measure(1, c[2])
    with qc.if_test(expr.not_equal(alias, 1)) as else_:
        qc.ry(0.8, 2)
    with else_:
        qc.x(2)
    qc.measure(2, c[1])
    exact = exact_dist(qc)
    assert_matches_exact(aer_counts(qc), exact, "alias/aer", SHOTS)
    a = qiskit_to_arvak(qc)
    assert_matches_exact(dict(arvak.run_sim(a, SHOTS)), exact, "alias/run_sim", SHOTS)


# ---------------------------------------------------------------------------
# Arvak-built blocks -> Qiskit
# ---------------------------------------------------------------------------


def test_arvak_built_blocks_to_qiskit_match_run_sim():
    qc = arvak.Circuit("ff", num_qubits=3, num_clbits=3)
    qc.h(0).measure(0, 0).h(1).measure(1, 2)
    with qc.if_test(([0, 2], 2)) as else_:
        qc.x(2)
        with qc.if_test((0, 0)):
            qc.rx(0.5, 1)
    with else_:
        qc.ry(0.4, 2)
    with qc.if_test((1, 0)):  # never measured -> always taken
        qc.h(0)
    qc.measure(0, 0).measure(1, 1).measure(2, 2)
    back = arvak_to_qiskit(qc)
    exact = exact_dist(back)
    assert_matches_exact(aer_counts(back), exact, "arvak->qiskit/aer", SHOTS)
    assert_matches_exact(dict(arvak.run_sim(qc, SHOTS)), exact, "arvak/run_sim", SHOTS)


# ---------------------------------------------------------------------------
# Target / transpile
# ---------------------------------------------------------------------------


def test_target_advertises_if_else_for_dynamic_backend(backend):
    assert "if_else" in backend.target.operation_names
    assert "if_else" in backend.operation_names


def test_target_without_dynamic_circuits_has_no_if_else():
    target = _build_target(2, ["h", "cx", "rz", "sx", "x"], [[0, 1]])
    assert "if_else" not in target.operation_names
    with pytest.raises(TranspilerError, match="if_else"):
        transpile(c_bit(), target=target)


@pytest.mark.parametrize("name", ["nested_else", "nonnative_body", "register_else"])
def test_transpile_against_backend_then_run(name, backend):
    qc = CASES[name]()
    t = transpile(qc, backend=backend, optimization_level=2, seed_transpiler=3)
    assert "if_else" in t.count_ops()
    exact = exact_dist(qc)
    counts = backend.run(t, shots=SHOTS).result().get_counts()
    assert_matches_exact(counts, exact, f"{name}/transpiled", SHOTS)


def test_validate_dynamic_circuit_on_sim(backend):
    assert bool(backend.validate(c_nested_else()))


# ---------------------------------------------------------------------------
# Unsupported constructs: QiskitConversionError naming the construct
# ---------------------------------------------------------------------------


def _with_box():
    qc = QuantumCircuit(1, 1)
    with qc.box():
        qc.x(0)
    return qc


def _with_var():
    qc = QuantumCircuit(1, 1)
    v = qc.add_var("flag", expr.lift(True))
    with qc.if_test(v):
        qc.x(0)
    return qc


def _with_cond(e_builder):
    qc = QuantumCircuit(2, 2)
    qc.measure(0, 0)
    with qc.if_test(e_builder(qc)):
        qc.x(1)
    return qc


@pytest.mark.parametrize("builder,match", [
    (_with_box, "box"),
    (_with_var, "classical variables"),
    (lambda: _with_cond(lambda qc: expr.logic_or(qc.clbits[0], qc.clbits[1])), r"\|\|"),
    (lambda: _with_cond(lambda qc: expr.less(qc.cregs[0], 2)), "<"),
    (lambda: _with_cond(lambda qc: expr.equal(expr.bit_and(qc.cregs[0], 1), 1)), "&"),
    (lambda: _with_cond(lambda qc: expr.bit_not(qc.clbits[0])), "~"),
], ids=["box", "var", "logic_or", "less", "bit_and", "bit_not"])
def test_unsupported_constructs_name_the_construct(builder, match):
    with pytest.raises(QiskitConversionError, match=match):
        qiskit_to_arvak(builder())


def test_unsupported_inside_if_body_is_detected():
    qc = QuantumCircuit(2, 2)
    qc.measure(0, 0)
    with qc.if_test((qc.clbits[0], 1)):
        with qc.for_loop(range(2)):
            qc.x(1)
    with pytest.raises(QiskitConversionError, match="for_loop"):
        qiskit_to_arvak(qc)


# ---------------------------------------------------------------------------
# Seeded random dynamic circuits through the Qiskit-facing backend
# ---------------------------------------------------------------------------

_GATES_1Q = ["h", "x", "sx", "s", "t"]
_ROT_1Q = ["rx", "ry", "rz"]


def random_dynamic_circuit(rng: random.Random) -> QuantumCircuit:
    n = rng.randint(2, 4)
    m = rng.randint(1, 3)
    qc = QuantumCircuit(QuantumRegister(n), ClassicalRegister(m, "c"))

    def op(depth):
        r = rng.random()
        q = rng.randrange(n)
        if r < 0.3:
            getattr(qc, rng.choice(_GATES_1Q))(q)
        elif r < 0.5:
            getattr(qc, rng.choice(_ROT_1Q))(rng.uniform(-3, 3), q)
        elif r < 0.65 and n > 1:
            a, b = rng.sample(range(n), 2)
            rng.choice([qc.cx, qc.cz, lambda x, y: qc.rzz(rng.uniform(-2, 2), x, y)])(a, b)
        elif r < 0.8:
            qc.measure(q, rng.randrange(m))
        elif r < 0.85 and depth == 0:
            qc.reset(q)
        elif depth < 2:
            block(depth)

    def condition():
        r = rng.random()
        if r < 0.4:
            return (qc.clbits[rng.randrange(m)], rng.randint(0, 1))
        if r < 0.6:
            return expr.logic_not(qc.clbits[rng.randrange(m)])
        if r < 0.8:
            return (qc.cregs[0], rng.randrange(2 ** m))
        return expr.not_equal(qc.cregs[0], rng.randrange(2 ** m))

    def block(depth):
        with qc.if_test(condition()) as else_:
            for _ in range(rng.randint(1, 3)):
                op(depth + 1)
        if rng.random() < 0.5:
            with else_:
                for _ in range(rng.randint(1, 3)):
                    op(depth + 1)

    for _ in range(rng.randint(4, 10)):
        op(0)
    block(0)
    for q in range(min(n, m)):
        qc.measure(q, q)
    return qc


@pytest.mark.parametrize("seed", range(40))
def test_random_dynamic_circuit(seed, backend):
    qc = random_dynamic_circuit(random.Random(9000 + seed))
    exact = exact_dist(qc)
    assert_matches_exact(aer_counts(qc, seed=seed), exact, f"seed{seed}/aer", SHOTS)
    counts = backend.run(qc, shots=SHOTS).result().get_counts()
    assert_matches_exact(counts, exact, f"seed{seed}/ArvakBackend", SHOTS)
    back = arvak_to_qiskit(qiskit_to_arvak(qc))
    assert_matches_exact(aer_counts(back, seed=seed + 1), exact, f"seed{seed}/roundtrip", SHOTS)
