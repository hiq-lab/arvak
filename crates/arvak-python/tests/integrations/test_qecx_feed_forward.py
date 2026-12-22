"""QECX feed-forward variants (knill_ec, reset_and_project, teleported, encoded_helper).

Every operation variant of the bundled python-qecx examples that uses classical
control (``if (c[i]) { ... }``) is imported, composed into a logical experiment
(prepare a logical state, run the variant, read the data block out), and run
noiselessly on three independent engines:

* the Arvak simulator, on the circuit built from our parse (``run_sim``, at most
  20 qubits),
* Stim, on our :func:`to_stim` export (feed-forward as ``CX/CZ rec[-k] q``),
* Qiskit Aer (stabilizer method), on the variant's **original** QASM text,
  read by Qiskit's own OpenQASM 3 importer and composed in Qiskit.

The checks are deterministic logical outcomes, asserted on every shot: the
stabilizers of the read-out basis are +1, and the logical observable has the
value the operation must produce. Negative controls strip the ``if`` blocks
and show that the same checks then fail, so the feed-forward is what makes
them pass. A structural oracle compares our op tree with Qiskit's parse of the
same text, instruction by instruction, including the conditions.
"""

from __future__ import annotations

import functools
from dataclasses import dataclass

import arvak
import numpy as np
import pytest
from arvak.integrations import qecx as aq
from arvak.integrations.qecx._qasm import Op, emit_qasm, map_op, parse_qasm, walk_ops

qecx = pytest.importorskip("qecx")

MAX_SIM_QUBITS = 20  # arvak.run_sim limit
SIM_SHOTS = 96
STIM_SHOTS = 2000
AER_SHOTS = 512


@functools.lru_cache(maxsize=None)
def example(name):
    return aq.load(qecx.examples.path(name))


def _ff_variants():
    out = []
    for name in qecx.examples.names():
        for info in example(name).operations():
            if info.feed_forward:
                out.append((name, info))
    return out


FF_VARIANTS = _ff_variants()
FF_IDS = [f"{n}:{i.operation}/{i.key}/{i.variant}" for n, i in FF_VARIANTS]


def test_bundled_examples_have_feed_forward_variants():
    """The examples this module covers exist (guards against a silent empty parametrization)."""
    kinds = {(i.operation, i.variant) for _, i in FF_VARIANTS}
    assert ("syndrome_measurement", "knill_ec") in kinds
    assert ("state_preparation", "reset_and_project") in kinds
    assert ("reset", "reset_and_project") in kinds
    assert ("logical_gates", "teleported") in kinds
    assert ("logical_measurement", "encoded_helper") in kinds
    assert len(FF_VARIANTS) == 22


# ── Experiment composition ───────────────────────────────────────────────────


@dataclass(frozen=True)
class Stage:
    """One step of an experiment: a QECX variant, or plain gates on data qubits."""

    oc: object = None  # OperationCircuit
    gates: tuple = ()  # ((name, data_qubit), ...)
    strip_blocks: bool = False


@dataclass(frozen=True)
class Experiment:
    num_qubits: int
    num_clbits: int
    ops: tuple  # our ops (from our parser)
    stage_clbits: tuple  # per stage: {creg_name: (offset, size)} in the global clbit space
    readout: tuple  # clbits of the final data readout, data qubit i -> readout[i]
    stages: tuple
    qubit_maps: tuple
    basis: str


def _qubit_map(oc, n):
    """Variant qubit -> experiment qubit: data register on 0..n-1, scratch after it."""
    off, size = oc.qregs["q_data"]
    assert size == n
    qmap = [None] * oc.num_qubits
    for i in range(n):
        qmap[off + i] = i
    nxt = n
    for name, (o, s) in sorted(oc.qregs.items(), key=lambda kv: kv[1][0]):
        if name == "q_data":
            continue
        for i in range(s):
            qmap[o + i] = nxt
            nxt += 1
    return qmap


def _strip(ops):
    return tuple(op for op in ops if not op.is_block)


def build(code, stages, basis):
    n = code.n
    ops, clbit, nq = [], 0, n
    stage_clbits, qmaps = [], []
    for st in stages:
        if st.oc is None:
            ops += [Op(g, (q,)) for g, q in st.gates]
            stage_clbits.append({})
            qmaps.append(None)
            continue
        qmap = _qubit_map(st.oc, n)
        nq = max(nq, max(qmap) + 1)
        cmap = [clbit + c for c in range(st.oc.num_clbits)]
        body = _strip(st.oc.ops) if st.strip_blocks else st.oc.ops
        ops += [map_op(op, qmap, cmap) for op in body]
        stage_clbits.append({k: (clbit + o, s) for k, (o, s) in st.oc.cregs.items()})
        qmaps.append(qmap)
        clbit += st.oc.num_clbits
    if basis == "X":
        ops += [Op("h", (q,)) for q in range(n)]
    readout = tuple(range(clbit, clbit + n))
    ops += [Op("measure", (q,), (), clbit + q) for q in range(n)]
    return Experiment(nq, clbit + n, tuple(ops), tuple(stage_clbits), readout,
                      tuple(stages), tuple(qmaps), basis)


# ── Engines: every one returns an (shots, num_clbits) uint8 array ───────────


def run_arvak(exp, shots=SIM_SHOTS):
    circ = arvak.from_qasm(emit_qasm(exp.num_qubits, exp.num_clbits, exp.ops))
    assert circ.has_control_flow() == any(op.is_block for op in exp.ops)
    counts = arvak.run_sim(circ, shots)
    return _expand(counts, exp.num_clbits)


def run_stim(exp, shots=STIM_SHOTS, seed=7):
    circuit = aq.to_stim(emit_qasm(exp.num_qubits, exp.num_clbits, exp.ops))
    order = [op.clbit for op in exp.ops if op.name == "measure"]
    assert not any(op.name == "measure" for blk in exp.ops if blk.is_block
                   for op in walk_ops(blk.true_ops + blk.false_ops))
    samples = circuit.compile_sampler(seed=seed).sample(shots).astype(np.uint8)
    out = np.zeros((shots, exp.num_clbits), dtype=np.uint8)
    for i, c in enumerate(order):  # the last measurement into a clbit wins
        out[:, c] = samples[:, i]
    return out


def qiskit_circuit(exp):
    """The experiment composed in Qiskit from each variant's original QASM text."""
    qiskit = pytest.importorskip("qiskit")
    qasm3 = pytest.importorskip("qiskit.qasm3")
    qc = qiskit.QuantumCircuit(exp.num_qubits, exp.num_clbits)
    clbit = 0
    for st, qmap in zip(exp.stages, exp.qubit_maps):
        if st.oc is None:
            for g, q in st.gates:
                getattr(qc, g)(q)
            continue
        sub = qasm3.loads(st.oc.qasm)
        if st.strip_blocks:
            stripped = sub.copy_empty_like()
            for inst in sub.data:
                if inst.operation.name != "if_else":
                    stripped.append(inst)
            sub = stripped
        qc.compose(sub, qubits=qmap, clbits=list(range(clbit, clbit + sub.num_clbits)), inplace=True)
        clbit += sub.num_clbits
    if exp.basis == "X":
        for q in range(len(exp.readout)):
            qc.h(q)
    for q, c in enumerate(exp.readout):
        qc.measure(q, c)
    return qc


def run_aer(exp, shots=AER_SHOTS, seed=11):
    aer = pytest.importorskip("qiskit_aer")
    sim = aer.AerSimulator(method="stabilizer", seed_simulator=seed)
    counts = sim.run(qiskit_circuit(exp), shots=shots).result().get_counts()
    return _expand({k.replace(" ", ""): v for k, v in counts.items()}, exp.num_clbits)


def _expand(counts, nc):
    rows = []
    for key, v in counts.items():
        bits = [int(ch) for ch in reversed(key.zfill(nc))]  # clbit 0 is the rightmost character
        rows += [bits] * v
    return np.array(rows, dtype=np.uint8)


ENGINES = {"arvak": run_arvak, "stim": run_stim, "aer": run_aer}


def engines_for(exp):
    names = ["stim", "aer"]
    if exp.num_qubits <= MAX_SIM_QUBITS:
        names.insert(0, "arvak")
    return names


# ── Logical checks ──────────────────────────────────────────────────────────


def _parity(samples, clbits):
    return np.bitwise_xor.reduce(samples[:, list(clbits)], axis=1) if clbits else np.zeros(len(samples), np.uint8)


def stabilizer_parities(code, exp, samples):
    """Parities of the stabilizers that the readout basis measures (each must be 0)."""
    out = {}
    for s, stab in enumerate(code.stabilizers):
        if all(p in ("I", exp.basis) for p in stab.pauli):
            out[s] = _parity(samples, [exp.readout[q] for q in stab.support])
    assert out, "no stabilizer is readable in this basis"
    return out


def logical_value(code, exp, samples):
    lop = (code.logical_z if exp.basis == "Z" else code.logical_x)[0]
    assert all(p in ("I", exp.basis) for p in lop)
    return _parity(samples, [exp.readout[q] for q, p in enumerate(lop) if p != "I"])


def assert_codeword(code, exp, samples, expected_logical, engine):
    for s, par in stabilizer_parities(code, exp, samples).items():
        assert not par.any(), f"{engine}: stabilizer {s} is -1 in {int(par.sum())}/{len(par)} shots"
    lv = logical_value(code, exp, samples)
    assert (lv == expected_logical).all(), (
        f"{engine}: logical {exp.basis} = {expected_logical} expected, "
        f"got {np.bincount(lv, minlength=2).tolist()} (counts of 0/1)")


def codeword_ok(code, exp, samples, expected_logical):
    try:
        assert_codeword(code, exp, samples, expected_logical, "")
    except AssertionError:
        return False
    return True


# ── Stage builders ──────────────────────────────────────────────────────────


def variant(code, info):
    return aq.operation_circuit(code, info.operation, info.key, info.variant, info.shape or 0)


def prep(code, state):
    """|0_L>, |1_L>, |+_L> or |-_L> from the file's (feed-forward free) encoders."""
    if state in ("0", "1"):
        oc = aq.operation_circuit(code, "state_preparation", "0", "css_encoder")
    else:
        oc = aq.operation_circuit(code, "state_preparation", "+", "css_encoder_conjugate")
    assert not any(op.is_block for op in oc.ops)
    stages = [Stage(oc=oc)]
    if state == "1":
        stages.append(Stage(gates=tuple(("x", q) for q, p in enumerate(code.logical_x[0]) if p != "I")))
    if state == "-":
        stages.append(Stage(gates=tuple(("z", q) for q, p in enumerate(code.logical_z[0]) if p != "I")))
    return stages


def scramble(code):
    """A non-codeword data state, so a reset has something to undo."""
    return [Stage(gates=tuple(("h", q) for q in range(code.n)) + (("x", 0), ("s", 1)))]


def scenarios(code, info):
    """(label, stages, basis, expected logical value, extra check, load_bearing) per variant.

    ``load_bearing`` marks scenarios whose outcome depends on the feed-forward
    (a Z correction is invisible in a Z readout, so those are not).
    """
    oc = variant(code, info)
    v = info.variant
    if v == "reset_and_project":
        pre = scramble(code) if info.operation == "reset" else []
        return [
            ("Z-readout", pre + [Stage(oc=oc)], "Z", 0, None, False),
            ("X-stabilizers", pre + [Stage(oc=oc)], "X", None, None, True),
        ]
    if v == "knill_ec":
        return [(f"|{s}_L>", prep(code, s) + [Stage(oc=oc)], "Z" if s in "01" else "X",
                 int(s in "1-"), None, True) for s in ("0", "1", "+", "-")]
    if v == "teleported":  # logical S: S|0> = |0>, S S |+> = Z|+> = |->
        return [
            ("S|0_L>", prep(code, "0") + [Stage(oc=oc)], "Z", 0, None, False),
            ("S S|+_L>", prep(code, "+") + [Stage(oc=oc), Stage(oc=oc)], "X", 1, None, True),
            ("S S|-_L>", prep(code, "-") + [Stage(oc=oc), Stage(oc=oc)], "X", 0, None, True),
        ]
    if v == "encoded_helper":
        return [
            ("M_Z|0_L>", prep(code, "0") + [Stage(oc=oc)], "Z", 0, ("result", 0), False),
            ("M_Z|1_L>", prep(code, "1") + [Stage(oc=oc)], "Z", 1, ("result", 1), True),
            ("M_Z|+_L>", prep(code, "+") + [Stage(oc=oc)], "Z", None, ("result", "agrees"), True),
        ]
    raise AssertionError(f"no scenario for feed-forward variant {v!r}")


def result_bit(exp, stage_index=-1):
    for regs in reversed(exp.stage_clbits):
        if "c_result" in regs:
            off, size = regs["c_result"]
            assert size == 1
            return off
    raise AssertionError("no c_result register")


def check(code, exp, samples, expected, extra, engine):
    if expected is None:
        for s, par in stabilizer_parities(code, exp, samples).items():
            assert not par.any(), f"{engine}: stabilizer {s} is -1 in {int(par.sum())}/{len(par)} shots"
    else:
        assert_codeword(code, exp, samples, expected, engine)
    if extra is not None:
        rb = samples[:, result_bit(exp)]
        if extra[1] == "agrees":
            # |+_L>: the outcome is random, the data collapses onto it.
            lv = logical_value(code, exp, samples)
            assert (rb == lv).all(), f"{engine}: c_result disagrees with the data readout"
            for s, par in stabilizer_parities(code, exp, samples).items():
                assert not par.any(), f"{engine}: stabilizer {s} is -1"
        else:
            assert (rb == extra[1]).all(), f"{engine}: c_result != {extra[1]}"


def _cases():
    for (name, info), vid in zip(FF_VARIANTS, FF_IDS):
        code = example(name)
        for label, *_ in scenarios(code, info):
            yield pytest.param(name, info, label, id=f"{vid}:{label}")


CASES = list(_cases())


def _load_bearing_cases():
    for p in CASES:
        name, info, label = p.values
        if _scenario(name, info, label)[-1]:
            yield p


@pytest.mark.parametrize("name,info", FF_VARIANTS, ids=FF_IDS)
def test_every_variant_has_a_load_bearing_scenario(name, info):
    assert any(sc[-1] for sc in scenarios(example(name), info))


def _scenario(name, info, label):
    code = example(name)
    for lab, stages, basis, expected, extra, load_bearing in scenarios(code, info):
        if lab == label:
            return code, build(code, stages, basis), stages, basis, expected, extra, load_bearing
    raise AssertionError(label)


@pytest.mark.parametrize("name,info,label", CASES)
def test_feed_forward_logical_outcome(name, info, label):
    """Noiseless, every shot: stabilizers +1 and the logical value the operation must give."""
    code, exp, _, _, expected, extra, _ = _scenario(name, info, label)
    assert any(op.is_block for op in exp.ops)
    ran = []
    for engine in engines_for(exp):
        samples = ENGINES[engine](exp)
        check(code, exp, samples, expected, extra, engine)
        ran.append(engine)
    assert "stim" in ran and "aer" in ran
    if exp.num_qubits <= MAX_SIM_QUBITS:
        assert "arvak" in ran


@pytest.mark.parametrize("name,info,label", list(_load_bearing_cases()))
def test_feed_forward_is_load_bearing(name, info, label):
    """Negative control: without the if blocks the same checks fail (on Aer, Stim, Arvak)."""
    code, _, stages, basis, expected, extra, _ = _scenario(name, info, label)
    stripped = [Stage(oc=s.oc, gates=s.gates, strip_blocks=s.oc is not None) for s in stages]
    exp = build(code, stripped, basis)
    assert not any(op.is_block for op in walk_ops(exp.ops))
    for engine in engines_for(exp):
        samples = ENGINES[engine](exp)
        with pytest.raises(AssertionError):
            check(code, exp, samples, expected, extra, engine)


# ── Structural oracle: our parse == Qiskit's parse of the original text ─────


def _qiskit_tree(qc):
    """Instruction tree of a Qiskit circuit on flat indices, comparable with our ops."""
    out = []
    for inst in qc.data:
        op = inst.operation
        qs = tuple(qc.find_bit(q).index for q in inst.qubits)
        if op.name == "if_else":
            target, value = op.condition
            if hasattr(target, "__len__"):
                clbits = tuple(qc.find_bit(c).index for c in target)
            else:
                clbits = (qc.find_bit(target).index,)
            true_body, false_body = op.params
            out.append(("if_else", clbits, int(value), _remap_body(qc, inst, true_body),
                        _remap_body(qc, inst, false_body) if false_body is not None else ()))
        elif op.name == "measure":
            out.append(("measure", qs, qc.find_bit(inst.clbits[0]).index))
        elif op.name == "barrier":
            out.append(("barrier", qs))
        else:
            out.append((op.name, qs, tuple(round(float(p), 9) for p in op.params)))
    return tuple(out)


def _remap_body(outer, inst, body):
    qmap = {bq: outer.find_bit(oq).index for bq, oq in zip(body.qubits, inst.qubits)}
    tree = []
    for binst in body.data:
        qs = tuple(qmap[q] for q in binst.qubits)
        tree.append((binst.operation.name, qs, tuple(round(float(p), 9) for p in binst.operation.params)))
    return tuple(tree)


def _our_tree(ops):
    out = []
    for op in ops:
        if op.is_block:
            clbits, value = op.condition
            out.append(("if_else", clbits, value, _our_tree(op.true_ops), _our_tree(op.false_ops)))
        elif op.name == "measure":
            out.append(("measure", op.qubits, op.clbit))
        elif op.name == "barrier":
            out.append(("barrier", op.qubits))
        else:
            out.append((op.name, op.qubits, tuple(round(float(p), 9) for p in op.params)))
    return tuple(out)


@pytest.mark.parametrize("name,info", FF_VARIANTS, ids=FF_IDS)
def test_parse_matches_qiskit_importer(name, info):
    qasm3 = pytest.importorskip("qiskit.qasm3")
    oc = variant(example(name), info)
    ref = _qiskit_tree(qasm3.loads(oc.qasm))
    assert _our_tree(oc.ops) == ref
    # And Arvak's own reading of our emitted text gives the same tree back.
    assert _our_tree(parse_qasm(arvak.to_qasm(oc.circuit)).ops) == _our_tree(oc.ops)


@pytest.mark.parametrize("name,info", FF_VARIANTS, ids=FF_IDS)
def test_stim_export_uses_measurement_feedback(name, info):
    oc = variant(example(name), info)
    text = str(aq.to_stim(oc))
    blocks = [op for op in oc.ops if op.is_block]
    feedback = sum(line.count("rec[") for line in text.splitlines()
                   if line.split()[0] in ("CX", "CY", "CZ"))
    # Every block of these variants is one Pauli on one qubit -> one rec target.
    assert feedback == sum(len(_paulis(b)) for b in blocks) == len(blocks)


def _paulis(block):
    from arvak.integrations.qecx._stim import _feedback_paulis

    return _feedback_paulis(block)


# ── Compiled feed-forward variants still satisfy the logical checks ─────────


GARNET_EDGES = [
    (0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9), (5, 6),
    (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10), (9, 14), (10, 11),
    (10, 15), (11, 16), (12, 13), (13, 14), (13, 17), (14, 15), (14, 18), (15, 16),
    (15, 19), (17, 18), (18, 19),
]


def _small_cases():
    for p in CASES:
        name, info, label = p.values
        _, exp, *_ = _scenario(name, info, label)
        if exp.num_qubits <= MAX_SIM_QUBITS:
            yield p


def _stim_samples_of(circuit, shots=STIM_SHOTS, seed=5):
    """Stim samples of an ``arvak.Circuit`` (via :func:`to_stim`), per clbit."""
    ops = parse_qasm(arvak.to_qasm(circuit)).ops
    order = [op.clbit for op in ops if op.name == "measure"]
    samples = aq.to_stim(circuit).compile_sampler(seed=seed).sample(shots).astype(np.uint8)
    out = np.zeros((shots, circuit.num_clbits), dtype=np.uint8)
    for i, c in enumerate(order):
        out[:, c] = samples[:, i]
    return out


@pytest.mark.parametrize("level", [0, 3])
@pytest.mark.parametrize("name,info,label", list(_small_cases()))
def test_compiled_feed_forward_on_garnet(name, info, label, level):
    """Routed onto IQM Garnet in the IQM basis: same deterministic outcome.

    The compiled circuit (``prx``/``cz``, feed-forward bodies in ``prx`` form,
    routing SWAPs) runs on the Arvak simulator and, through :func:`to_stim`, on
    Stim. A 20-qubit trajectory simulation costs about a second per shot, so
    circuits above 15 qubits get fewer Arvak shots; Stim covers 2000 shots of
    the same compiled circuit.
    """
    code, exp, _, _, expected, extra, _ = _scenario(name, info, label)
    circ = arvak.from_qasm(emit_qasm(exp.num_qubits, exp.num_clbits, exp.ops))
    compiled = arvak.compile(circ, coupling_map=arvak.CouplingMap.from_edge_list(20, GARNET_EDGES),
                             basis_gates=arvak.BasisGates.iqm(), optimization_level=level)
    assert compiled.has_control_flow()
    assert compiled.num_clbits == exp.num_clbits
    shots = SIM_SHOTS if exp.num_qubits <= 15 else 8
    samples = _expand(arvak.run_sim(compiled, shots), compiled.num_clbits)
    assert len(samples) == shots
    check(code, exp, samples, expected, extra, f"arvak-compiled-L{level}")
    check(code, exp, _stim_samples_of(compiled), expected, extra, f"stim-compiled-L{level}")


@pytest.mark.parametrize("name,info,label", [p for p in _load_bearing_cases()
                                             if p in list(_small_cases())])
def test_embedded_feed_forward_on_garnet(name, info, label):
    """aq.embed (SWAP-free placement or checked routing) keeps the blocks and their effect."""
    code, exp, _, _, expected, extra, _ = _scenario(name, info, label)
    circ = arvak.from_qasm(emit_qasm(exp.num_qubits, exp.num_clbits, exp.ops))
    placed = aq.embed(circ, GARNET_EDGES)
    blocks = sum(1 for op in exp.ops if op.is_block)
    assert aq.count_ops(placed).get("if_else") == blocks
    if placed.method == "embedding":  # qubits renamed inside the bodies too
        moved = [op for op in placed.ops if op.is_block]
        orig = [op for op in exp.ops if op.is_block]
        assert [m.qubits for m in moved] == [tuple(sorted(placed.placement[q] for q in o.qubits))
                                              for o in orig]
    check(code, exp, _stim_samples_of(placed.circuit), expected, extra, f"stim-{placed.method}")
    if placed.num_qubits <= MAX_SIM_QUBITS and exp.num_qubits <= 15:
        samples = _expand(arvak.run_sim(placed.circuit, 32), placed.num_clbits)
        check(code, exp, samples, expected, extra, f"arvak-{placed.method}")
