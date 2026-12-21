"""QECX integration: loading, inspection, round trips and authoring.

Oracles: python-qecx itself (its loader, validator and the shipped example
files), an independent symplectic commutation check in numpy, and Qiskit's
OpenQASM 3 importer for gate counts of the operation circuits.
"""

from __future__ import annotations

import functools
import json
import math
import random
import zipfile

import numpy as np
import pytest

import arvak
from arvak.integrations import qecx as aq
from arvak.integrations.qecx._qasm import eval_angle, parse_qasm

qecx = pytest.importorskip("qecx")

EXAMPLES = qecx.examples.names()

# ── Shared device helpers (imported by the other test_qecx_* modules) ────────

GARNET_EDGES = [
    (0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9), (5, 6),
    (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10), (9, 14), (10, 11),
    (10, 15), (11, 16), (12, 13), (13, 14), (13, 17), (14, 15), (14, 18), (15, 16),
    (15, 19), (17, 18), (18, 19),
]  # IQM Garnet (20 qubits, 30 couplers), as in IQMFakeGarnet, 0-based

FALCON_EDGES = [
    (0, 1), (1, 2), (1, 4), (2, 3), (3, 5), (4, 7), (5, 8), (6, 7), (7, 10), (8, 9),
    (8, 11), (10, 12), (11, 14), (12, 13), (12, 15), (13, 14), (14, 16), (15, 18),
    (16, 19), (17, 18), (18, 21), (19, 20), (19, 22), (21, 23), (22, 25), (23, 24),
    (24, 25), (25, 26),
]  # 27-qubit heavy-hex (IBM Falcon layout)


def linear_device(n):
    return n, [(i, i + 1) for i in range(n - 1)]


def grid_device(rows, cols):
    edges = []
    for r in range(rows):
        for c in range(cols):
            v = r * cols + c
            if c + 1 < cols:
                edges.append((v, v + 1))
            if r + 1 < rows:
                edges.append((v, v + cols))
    return rows * cols, edges


def heavy_hex_device(min_qubits):
    if min_qubits <= 27:
        return 27, list(FALCON_EDGES)
    qiskit_transpiler = pytest.importorskip("qiskit.transpiler")
    d = 3
    while True:
        cm = qiskit_transpiler.CouplingMap.from_heavy_hex(d)
        if cm.size() >= min_qubits:
            return cm.size(), sorted({tuple(sorted(e)) for e in cm.get_edges()})
        d += 2


def devices_for(num_qubits):
    """(name, num_qubits, edges) for linear, grid, Garnet and heavy-hex that fit."""
    out = [("linear",) + linear_device(max(num_qubits, 2))]
    side = math.isqrt(num_qubits - 1) + 1
    out.append(("grid",) + grid_device(side, side))
    if num_qubits <= 20:
        out.append(("garnet", 20, list(GARNET_EDGES)))
    out.append(("heavy-hex",) + heavy_hex_device(num_qubits))
    return out


@functools.lru_cache(maxsize=None)
def example(name):
    return aq.load(qecx.examples.path(name))


def symplectic(p):
    x = np.array([c in "XY" for c in p], dtype=np.uint8)
    z = np.array([c in "ZY" for c in p], dtype=np.uint8)
    return x, z


def commute_np(a, b):
    xa, za = symplectic(a)
    xb, zb = symplectic(b)
    return int((xa @ zb + za @ xb) % 2) == 0


# ── Device helper sanity ─────────────────────────────────────────────────────


def test_device_helpers_are_what_they_claim():
    deg = {}
    for a, b in FALCON_EDGES:
        deg[a] = deg.get(a, 0) + 1
        deg[b] = deg.get(b, 0) + 1
    assert len(deg) == 27 and max(deg.values()) == 3
    cm = arvak.CouplingMap.from_edge_list(27, FALCON_EDGES)
    assert all(cm.distance(0, q) is not None for q in range(27))
    gdeg = {}
    for a, b in GARNET_EDGES:
        gdeg[a] = gdeg.get(a, 0) + 1
        gdeg[b] = gdeg.get(b, 0) + 1
    assert len(GARNET_EDGES) == 30 and len(gdeg) == 20 and max(gdeg.values()) == 4


# ── Loading ──────────────────────────────────────────────────────────────────


@pytest.mark.parametrize("name", EXAMPLES)
def test_load_matches_python_qecx(name):
    code = example(name)
    qf = qecx.load_qecx(qecx.examples.path(name))
    raw = qf.to_dict()["code"]
    assert code.n == raw["n"] and code.k == raw["k"] and code.d == raw["d"]
    assert code.name == raw["name"]
    assert code.code_type == raw["code_type"]
    assert list(code.logical_x) == raw["logical_operators"]["X"]
    assert list(code.logical_z) == raw["logical_operators"]["Z"]
    # Stabilizers: same set as python-qecx's own algebraic view of the file
    # (big-endian Pauli strings: character i acts on data qubit i).
    data = qecx.QECXDocument.load(qecx.examples.path(name)).code_data
    expected = [p.big_endian for p in data.stabilizer_generators]
    assert sorted(s.pauli for s in code.stabilizers) == sorted(expected)
    assert list(code.logical_x) == [p.big_endian for p in data.logical_operators_X]
    assert list(code.logical_z) == [p.big_endian for p in data.logical_operators_Z]
    assert len(code.stabilizers) == len(data.stabilizer_generators)
    assert code.syndrome_ancillas == qf.to_dict()["register_template"]["per_code_block"][
        "ancilla_qregs"]["syndrome"]["size"]
    assert code.num_qubits_dedicated == code.n + len(code.stabilizers)
    assert code.metadata["qec_version"] == qf.to_dict()["qec_version"]
    assert "author" in code.metadata["properties"] or code.metadata["properties"]


@pytest.mark.parametrize("name", EXAMPLES)
def test_stabilizers_and_logicals_commute(name):
    code = example(name)
    assert code.check_commutation() == []
    gens = [s.pauli for s in code.stabilizers]
    for i, a in enumerate(gens):
        for b in gens[i + 1:]:
            assert commute_np(a, b)
        for lop in code.logical_x + code.logical_z:
            assert commute_np(a, lop)
            assert aq.pauli_commutes(a, lop) == commute_np(a, lop)
    for i, x in enumerate(code.logical_x):
        for j, z in enumerate(code.logical_z):
            assert commute_np(x, z) == (i != j)
    # The stabilizers are independent: GF(2) rank equals their number.
    mat = np.array([np.concatenate(symplectic(p)) for p in gens], dtype=np.uint8)
    assert _gf2_rank(mat) == len(gens)


def _gf2_rank(mat):
    m = mat.copy() % 2
    rank = 0
    rows, cols = m.shape
    for c in range(cols):
        piv = next((r for r in range(rank, rows) if m[r, c]), None)
        if piv is None:
            continue
        m[[rank, piv]] = m[[piv, rank]]
        for r in range(rows):
            if r != rank and m[r, c]:
                m[r] ^= m[rank]
        rank += 1
    return rank


def test_check_order_comes_from_the_file():
    code = example("rotated_surface_d3.qecx")
    # Diagonal-first (hook-aware) orders, as written in the sequential variant.
    assert code.check_order[1] == (1, 5, 2, 4)
    assert code.check_order[5] == (0, 4, 1, 3)
    for stab, order in zip(code.stabilizers, code.check_order):
        assert sorted(order) == list(stab.support)


@pytest.mark.parametrize("name", EXAMPLES)
def test_round_trip_dict(name):
    code = example(name)
    doc = aq.export(code)
    again = aq.load(doc)
    assert again == code
    assert hash(again) == hash(code)
    assert aq.export(again) == doc


@pytest.mark.parametrize("name", EXAMPLES)
def test_round_trip_file(name, tmp_path):
    code = example(name)
    out = tmp_path / "out.qecx"
    aq.export(code, out)
    again = aq.load(out)
    assert again == code
    # python-qecx reads (and validates) what Arvak wrote.
    qf = qecx.load_qecx(out)
    assert qf.to_dict()["code"] == code.to_dict()["code"]
    # Key order of the original document is preserved on export.
    assert list(json.loads(out.read_text())) == list(qecx.load_qecx(qecx.examples.path(name)).to_dict())


def test_zip_archive_example_loads():
    path = qecx.examples.path("color_488_d7.qecx")
    assert zipfile.is_zipfile(path)
    code = aq.load(path)
    assert code.n == 31 and len(code.stabilizers) == 30


def test_load_python_qecx_objects():
    path = qecx.examples.path("steane_7_1_3.qecx")
    assert aq.load(qecx.load_qecx(path)) == aq.load(path)
    assert aq.load(qecx.QECXDocument.load(path)).stabilizers == aq.load(path).stabilizers


def test_load_errors(tmp_path):
    with pytest.raises(FileNotFoundError):
        aq.load(tmp_path / "missing.qecx")
    with pytest.raises(aq.QecxValidationError):
        aq.load({"code": {"n": 3}})
    bad = example("steane_7_1_3.qecx").to_dict()
    bad["code"]["logical_operators"]["X"] = ["XXQ"]
    with pytest.raises(aq.QecxValidationError):
        aq.load(bad)
    with pytest.raises(aq.QecxValidationError):
        aq.load(bad, validate=False)  # our own structural check still applies
    broken = tmp_path / "broken.qecx"
    broken.write_text("{not json")
    with pytest.raises(aq.QecxValidationError):
        aq.load(broken)
    with pytest.raises(TypeError):
        aq.load(42)
    with pytest.raises(TypeError):
        aq.export({"code": {}})


def test_validation_failure_is_reported():
    doc = example("steane_7_1_3.qecx").to_dict()
    doc["code"]["d"] = "three"
    with pytest.raises(aq.QecxValidationError):
        aq.load(doc)


def test_code_is_immutable():
    code = example("steane_7_1_3.qecx")
    import dataclasses

    with pytest.raises(dataclasses.FrozenInstanceError):
        code.n = 5
    doc = code.to_dict()
    doc["code"]["n"] = 99
    assert code.n == 7 and code.to_dict()["code"]["n"] == 7


# ── Operation circuits ───────────────────────────────────────────────────────


def _variants():
    for name in EXAMPLES:
        for info in example(name).operations():
            yield pytest.param(name, info, id=f"{name}:{info.operation}/{info.key}/{info.shape}/{info.variant}")


@pytest.mark.parametrize("name,info", list(_variants()))
def test_operation_circuit_every_variant(name, info):
    code = example(name)
    if info.feed_forward:
        with pytest.raises(aq.QecxUnsupportedError, match="if"):
            aq.operation_circuit(code, info.operation, info.key, info.variant, info.shape or 0)
        return
    oc = aq.operation_circuit(code, info.operation, info.key, info.variant, info.shape or 0)
    circ = oc.circuit
    assert circ.num_qubits == oc.num_qubits
    assert circ.num_clbits == oc.num_clbits
    # Gate counts: Arvak's parse == our reader == Qiskit's OpenQASM 3 importer.
    ours = aq.count_ops(oc)
    assert aq.count_ops(circ) == ours
    qiskit_qasm3 = pytest.importorskip("qiskit.qasm3")
    try:
        qc = qiskit_qasm3.loads(oc.qasm)
    except Exception as exc:  # pragma: no cover - importer limitation, not ours
        pytest.skip(f"qiskit qasm3 importer cannot read this variant: {exc}")
    ref = {k: v for k, v in qc.count_ops().items()}
    assert ref == ours


def test_operation_circuit_registers_follow_declaration_order():
    code = example("rotated_surface_d3.qecx")
    oc = aq.operation_circuit(code, "syndrome_measurement", variant="sequential")
    assert oc.qregs == {"q_data": (0, 9), "a_syndrome": (9, 4)}
    assert oc.cregs == {"c_z_syndrome": (0, 4), "c_x_syndrome": (4, 4)}
    # c_z_syndrome[0] = measure a_syndrome[0] -> clbit 0 from qubit 9
    first = next(op for op in oc.ops if op.name == "measure")
    assert first.qubits == (9,) and first.clbit == 0


def test_operation_circuit_errors():
    code = example("rotated_surface_d3.qecx")
    with pytest.raises(aq.QecxError, match="available"):
        aq.operation_circuit(code, "syndrome_measurement", variant="nope")
    with pytest.raises(aq.QecxError, match="available"):
        aq.operation_circuit(code, "teleport")
    with pytest.raises(aq.QecxUnsupportedError):
        aq.operation_circuit(code, "state_preparation", "0", "reset_and_project")


def test_default_variant_is_used():
    code = example("rotated_surface_d3.qecx")
    assert aq.operation_circuit(code).variant == "sequential"
    assert aq.operation_circuit(code, "state_preparation", "0").variant == "css_encoder"


# ── Authoring ────────────────────────────────────────────────────────────────

FIVE_QUBIT = (["XZZXI", "IXZZX", "XIXZZ", "ZXIXZ"], ["XXXXX"], ["ZZZZZ"])


def test_author_non_css_code_validates_and_round_trips(tmp_path):
    code = aq.QecxCode.from_stabilizers(*FIVE_QUBIT, name="[[5,1,3]]", d=3)
    assert code.code_type == "stabilizer" and not code.is_css
    doc = aq.export(code, tmp_path / "five.qecx", validate=True)
    assert qecx.validate_qecx(doc) == [] or all(f.severity != "error" for f in qecx.validate_qecx(doc))
    assert aq.load(tmp_path / "five.qecx") == code
    # The generated syndrome variant is a valid Arvak circuit.
    oc = aq.operation_circuit(code)
    assert aq.count_ops(oc) == {"cx": 8, "cz": 8, "h": 8, "measure": 4, "reset": 4}


def test_author_css_code_matches_file_code():
    ref = example("rotated_surface_d3.qecx")
    code = aq.QecxCode.from_stabilizers(
        [s.pauli for s in ref.stabilizers], ref.logical_x, ref.logical_z,
        name="surface", d=3, check_order=ref.check_order)
    aq.export(code, validate=True)
    assert code.is_css and code.stabilizers == ref.stabilizers
    assert code.check_order == ref.check_order
    assert aq.load(aq.export(code)) == code


def test_author_rejects_inconsistent_codes():
    with pytest.raises(aq.QecxError, match="anticommute"):
        aq.QecxCode.from_stabilizers(["XX", "ZI"], ["XX"], ["ZZ"])
    with pytest.raises(aq.QecxError):
        aq.QecxCode.from_stabilizers([], ["X"], ["Z"])
    with pytest.raises(aq.QecxError):
        aq.QecxCode.from_stabilizers(["ZZ"], ["XX"], [])


# ── QASM reader ──────────────────────────────────────────────────────────────


@pytest.mark.parametrize("expr,value", [
    ("pi", math.pi), ("-pi/2", -math.pi / 2), ("(pi / 2.0)", math.pi / 2), ("0.0", 0.0),
    ("3*pi/4", 3 * math.pi / 4), ("π", math.pi), ("2**3", 8.0), ("-(pi)", -math.pi),
])
def test_eval_angle(expr, value):
    assert eval_angle(expr) == pytest.approx(value)


@pytest.mark.parametrize("expr", ["__import__('os')", "pi.real", "lambda: 1", "[1]"])
def test_eval_angle_rejects_code(expr):
    with pytest.raises(aq.QecxError):
        eval_angle(expr)


def test_qasm_reader_matches_arvak_on_random_circuits():
    """Seeded random circuits: our reader of arvak.to_qasm == the circuit we built."""
    rng = random.Random(59)
    one = ["h", "x", "y", "z", "s", "sdg", "t", "tdg", "sx"]
    rot = ["rx", "ry", "rz", "p"]
    two = ["cx", "cy", "cz", "swap"]
    for _ in range(40):
        n = rng.randint(1, 6)
        c = arvak.Circuit("r", num_qubits=n, num_clbits=n)
        expected = []
        for _ in range(rng.randint(0, 25)):
            kind = rng.random()
            q = rng.randrange(n)
            if kind < 0.35:
                g = rng.choice(one)
                getattr(c, g)(q)
                expected.append(g)
            elif kind < 0.55:
                g = rng.choice(rot)
                getattr(c, g)(rng.uniform(-math.pi, math.pi), q)
                expected.append(g)
            elif kind < 0.8 and n > 1:
                g = rng.choice(two)
                q2 = rng.choice([x for x in range(n) if x != q])
                getattr(c, g)(q, q2)
                expected.append(g)
            elif kind < 0.9:
                c.reset(q)
                expected.append("reset")
            else:
                c.measure(q, rng.randrange(n))
                expected.append("measure")
        parsed = parse_qasm(arvak.to_qasm(c))
        assert sorted(op.name for op in parsed.ops) == sorted(expected)
        assert parsed.num_qubits == n and parsed.num_clbits == n
