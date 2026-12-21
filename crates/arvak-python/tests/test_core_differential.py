"""Core differential tests: Arvak's parser, emitter, compiler and simulator
against Qiskit as an independent oracle.

Oracles
- Unitary circuits: ``qiskit.quantum_info.Operator`` (equivalence up to
  global phase) and ``Statevector`` on random superposition inputs. For
  compiled circuits the routed result is compared through Arvak's initial
  and final layout (``arvak.compile_with_layout``), and every ancilla must
  stay in |0>.
- Measured circuits (mid-circuit measure/reset): Qiskit Aer distributions,
  compared by total variation distance.

Circuits are generated from one seeded spec and built twice — directly as
a Qiskit ``QuantumCircuit`` and as hand-written OpenQASM 3 text for Arvak —
so neither framework's exporter sits between the two sides.

Scale: ``ARVAK_CORE_DIFF_SCALE`` (default 1) multiplies the seeded loops.
"""

from __future__ import annotations

import math
import os
import random

import numpy as np
import pytest

qiskit = pytest.importorskip("qiskit")

import arvak  # noqa: E402
import qiskit.qasm3  # noqa: E402
from qiskit import QuantumCircuit  # noqa: E402
from qiskit.quantum_info import Operator, Statevector  # noqa: E402

SCALE = max(1, int(os.environ.get("ARVAK_CORE_DIFF_SCALE", "1")))

# name -> (num_qubits, num_params)
GATES: dict[str, tuple[int, int]] = {
    "id": (1, 0), "x": (1, 0), "y": (1, 0), "z": (1, 0), "h": (1, 0),
    "s": (1, 0), "sdg": (1, 0), "t": (1, 0), "tdg": (1, 0), "sx": (1, 0),
    "sxdg": (1, 0), "rx": (1, 1), "ry": (1, 1), "rz": (1, 1), "p": (1, 1),
    "u": (1, 3), "prx": (1, 2),
    "cx": (2, 0), "cy": (2, 0), "cz": (2, 0), "ch": (2, 0), "swap": (2, 0),
    "iswap": (2, 0), "ecr": (2, 0), "crx": (2, 1), "cry": (2, 1),
    "crz": (2, 1), "cp": (2, 1), "rxx": (2, 1), "ryy": (2, 1), "rzz": (2, 1),
    "ccx": (3, 0), "cswap": (3, 0),
}
STDGATES_ONLY = [g for g in GATES if g not in {"sxdg", "iswap", "ecr", "prx", "rxx", "ryy", "rzz", "u"}]

SPECIAL_ANGLES = [0.0, math.pi, -math.pi, math.pi / 2, -math.pi / 2, math.pi / 4,
                  2 * math.pi, 1e-12, -7.25, 1e3]


def _angle(rng: random.Random) -> float:
    if rng.random() < 0.2:
        return rng.choice(SPECIAL_ANGLES)
    return rng.uniform(-2 * math.pi, 2 * math.pi)


def random_spec(rng, n, n_ops, gates=None, nc=0, measure_p=0.0, reset_p=0.0, barrier_p=0.05):
    gates = [g for g in (gates or list(GATES)) if GATES[g][0] <= n]
    ops = []
    for _ in range(n_ops):
        r = rng.random()
        if r < barrier_p:
            ops.append(("barrier", rng.sample(range(n), rng.randint(1, n)), [], None))
        elif nc and r < barrier_p + measure_p:
            ops.append(("measure", [rng.randrange(n)], [], rng.randrange(nc)))
        elif r < barrier_p + measure_p + reset_p:
            ops.append(("reset", [rng.randrange(n)], [], None))
        else:
            g = rng.choice(gates)
            k, p = GATES[g]
            ops.append((g, rng.sample(range(n), k), [_angle(rng) for _ in range(p)], None))
    return ops


def to_qiskit(spec, n, nc=0, phase=0.0) -> QuantumCircuit:
    qc = QuantumCircuit(n, nc) if nc else QuantumCircuit(n)
    qc.global_phase = phase
    for name, qs, ps, cb in spec:
        if name == "barrier":
            qc.barrier(*qs)
        elif name == "measure":
            qc.measure(qs[0], cb)
        elif name == "reset":
            qc.reset(qs[0])
        elif name == "prx":
            qc.r(ps[0], ps[1], qs[0])
        else:
            getattr(qc, name)(*ps, *qs)
    return qc


def to_arvak_qasm(spec, n, nc=0, phase=0.0) -> str:
    lines = ["OPENQASM 3.0;", 'include "stdgates.inc";']
    if n:
        lines.append(f"qubit[{n}] q;")
    if nc:
        lines.append(f"bit[{nc}] c;")
    if phase:
        lines.append(f"gphase({phase!r});")
    for name, qs, ps, cb in spec:
        args = ", ".join(f"q[{q}]" for q in qs)
        if name == "barrier":
            lines.append(f"barrier {args};")
        elif name == "measure":
            lines.append(f"c[{cb}] = measure q[{qs[0]}];")
        elif name == "reset":
            lines.append(f"reset q[{qs[0]}];")
        else:
            gname = "U" if name == "u" else name
            par = f"({', '.join(repr(p) for p in ps)})" if ps else ""
            lines.append(f"{gname}{par} {args};")
    return "\n".join(lines) + "\n"


def arvak_to_qiskit(circuit) -> QuantumCircuit:
    return qiskit.qasm3.loads(arvak.to_qasm(circuit))


# ---------------------------------------------------------------------------
# Topologies
# ---------------------------------------------------------------------------

HEAVY_HEX_27 = [(0, 1), (1, 2), (1, 4), (2, 3), (3, 5), (4, 7), (5, 8), (6, 7), (7, 10),
                (8, 9), (8, 11), (10, 12), (11, 14), (12, 13), (12, 15), (13, 14),
                (14, 16), (15, 18), (16, 19), (17, 18), (18, 21), (19, 20), (19, 22),
                (21, 23), (22, 25), (23, 24), (24, 25), (25, 26)]
GARNET_20 = [(a - 1, b - 1) for a, b in [
    (1, 2), (1, 4), (2, 5), (3, 4), (3, 8), (4, 5), (4, 9), (5, 6), (5, 10), (6, 7),
    (6, 11), (7, 12), (8, 9), (8, 13), (9, 10), (9, 14), (10, 11), (10, 15), (11, 12),
    (11, 16), (12, 17), (13, 14), (14, 15), (14, 18), (15, 16), (15, 19), (16, 17),
    (16, 20), (18, 19), (19, 20)]]


def _grid(r, c):
    e = []
    for i in range(r):
        for j in range(c):
            q = i * c + j
            if j + 1 < c:
                e.append((q, q + 1))
            if i + 1 < r:
                e.append((q, q + c))
    return e


TOPOLOGIES = {
    "linear6": (6, [(i, i + 1) for i in range(5)]),
    "ring6": (6, [(i, (i + 1) % 6) for i in range(6)]),
    "grid2x3": (6, _grid(2, 3)),
    "heavyhex27": (27, HEAVY_HEX_27),
    "garnet20": (20, GARNET_20),
}

BASES = {
    "ibm": arvak.BasisGates.ibm,
    "eagle": arvak.BasisGates.eagle,
    "heron": arvak.BasisGates.heron,
    "iqm": arvak.BasisGates.iqm,
    "neutral_atom": arvak.BasisGates.neutral_atom,
    "universal": arvak.BasisGates.universal,
}

NON_GATE = {"barrier", "measure", "reset", "delay"}


def _cmap(name):
    n, edges = TOPOLOGIES[name]
    return arvak.CouplingMap.from_edge_list(n, edges), {frozenset(e) for e in edges}


def _compact(qc: QuantumCircuit, extra: set[int]):
    """Drop idle device qubits: returns (compact circuit, physical->compact)."""
    used = set(extra)
    for inst in qc.data:
        if inst.operation.name != "barrier":
            used.update(qc.find_bit(q).index for q in inst.qubits)
    pos = {p: i for i, p in enumerate(sorted(used))}
    out = QuantumCircuit(len(pos), qc.num_clbits)
    out.global_phase = qc.global_phase
    for inst in qc.data:
        if inst.operation.name == "barrier":
            continue
        out.append(
            inst.operation,
            [pos[qc.find_bit(q).index] for q in inst.qubits],
            [qc.find_bit(c).index for c in inst.clbits],
        )
    return out, pos


def _check_structure(compiled_qk: QuantumCircuit, edges, basis, label):
    for inst in compiled_qk.data:
        name = inst.operation.name
        qs = [compiled_qk.find_bit(q).index for q in inst.qubits]
        if name in NON_GATE:
            continue
        assert basis.contains(name), f"{label}: non-basis gate {name!r}"
        assert len(qs) <= 2, f"{label}: {len(qs)}-qubit gate {name} after routing"
        if len(qs) == 2:
            assert frozenset(qs) in edges, f"{label}: {name} on uncoupled {qs}"


def _random_state(n, rng: np.random.Generator):
    v = rng.normal(size=2**n) + 1j * rng.normal(size=2**n)
    return v / np.linalg.norm(v)


def _assert_compiled_equivalent(ref_qc, compiled_qk, init, fin, n, nprng, label, trials=2):
    init_p = [init.get_physical(v) for v in range(n)]
    fin_p = [fin.get_physical(v) for v in range(n)]
    small, pos = _compact(compiled_qk, set(init_p) | set(fin_p))
    k = small.num_qubits
    for t in range(trials):
        psi = _random_state(n, nprng)
        want = Statevector(psi).evolve(ref_qc).data
        full = np.zeros(2**k, dtype=complex)
        idx_in = np.zeros(2**n, dtype=np.int64)
        idx_out = np.zeros(2**n, dtype=np.int64)
        for i in range(2**n):
            for v in range(n):
                if i >> v & 1:
                    idx_in[i] |= 1 << pos[init_p[v]]
                    idx_out[i] |= 1 << pos[fin_p[v]]
        full[idx_in] = psi
        out = Statevector(full).evolve(small).data
        got = out[idx_out]
        kept = float(np.vdot(got, got).real)
        assert abs(kept - 1) < 1e-7, f"{label}/t{t}: {1 - kept:.2e} of the norm leaked"
        fid = abs(np.vdot(want, got))
        assert fid > 1 - 1e-7, f"{label}/t{t}: fidelity {fid:.9f}"


# ---------------------------------------------------------------------------
# Parser / emitter vs Qiskit
# ---------------------------------------------------------------------------

def test_every_gate_matches_qiskit_operator():
    """Each gate with random angles: Arvak (parse -> emit) == Qiskit."""
    rng = random.Random(1)
    for name, (k, p) in GATES.items():
        for _ in range(4 * SCALE):
            spec = [(name, list(range(k)), [_angle(rng) for _ in range(p)], None)]
            ref = to_qiskit(spec, k)
            got = arvak_to_qiskit(arvak.from_qasm(to_arvak_qasm(spec, k)))
            assert Operator(got).equiv(Operator(ref)), f"{name} {spec}"


@pytest.mark.parametrize("seed", range(40))
def test_random_circuit_roundtrip_matches_qiskit_operator(seed):
    rng = random.Random(seed)
    for rep in range(SCALE):
        n = rng.randint(1, 5)
        spec = random_spec(rng, n, rng.randint(0, 30))
        ref = to_qiskit(spec, n)
        circ = arvak.from_qasm(to_arvak_qasm(spec, n))
        assert circ.num_qubits == n
        got = arvak_to_qiskit(circ)
        assert Operator(got).equiv(Operator(ref)), f"seed {seed}/{rep}"


@pytest.mark.parametrize("seed", range(20))
def test_global_phase_survives_exactly(seed):
    """stdgates-only circuits + gphase: Operator equal WITHOUT phase freedom."""
    rng = random.Random(1000 + seed)
    n = rng.randint(1, 4)
    phase = rng.uniform(-3, 3)
    spec = random_spec(rng, n, 20, gates=STDGATES_ONLY, barrier_p=0.0)
    ref = to_qiskit(spec, n, phase=phase)
    got = arvak_to_qiskit(arvak.from_qasm(to_arvak_qasm(spec, n, phase=phase)))
    assert np.allclose(Operator(got).data, Operator(ref).data, atol=1e-9)


@pytest.mark.parametrize("seed", range(20))
def test_qiskit_export_imports_into_arvak(seed):
    """qiskit -> qasm3.dumps -> arvak -> arvak.to_qasm -> qiskit."""
    rng = random.Random(2000 + seed)
    n = rng.randint(1, 5)
    ref = to_qiskit(random_spec(rng, n, 25), n)
    circ = arvak.from_qasm(qiskit.qasm3.dumps(ref))
    assert Operator(arvak_to_qiskit(circ)).equiv(Operator(ref))


def test_empty_and_trivial_circuits():
    for n in (1, 3):
        c = arvak.from_qasm(to_arvak_qasm([], n))
        assert c.num_qubits == n
        assert Operator(arvak_to_qiskit(c)).equiv(Operator(QuantumCircuit(n)))
    c = arvak.Circuit("empty", num_qubits=0)
    assert arvak.compile(c, arvak.CouplingMap.linear(3), arvak.BasisGates.ibm(), 3).num_qubits >= 0


# ---------------------------------------------------------------------------
# Compiler vs Qiskit
# ---------------------------------------------------------------------------

def _compile_cases():
    for topo in TOPOLOGIES:
        for level in range(4):
            for basis in BASES:
                yield topo, level, basis


@pytest.mark.parametrize("topo,level,basis", list(_compile_cases()))
def test_compile_preserves_semantics(topo, level, basis):
    cmap, edges = _cmap(topo)
    seed = hash((topo, level, basis)) & 0xFFFF
    rng = random.Random(seed)
    nprng = np.random.default_rng(seed)
    for rep in range(SCALE):
        n = rng.randint(2, 5)
        spec = random_spec(rng, n, 25)
        ref = to_qiskit(spec, n)
        label = f"{topo}/o{level}/{basis}/rep{rep}"
        compiled, init, fin = arvak.compile_with_layout(
            arvak.from_qasm(to_arvak_qasm(spec, n)), cmap, BASES[basis](), level
        )
        qk = arvak_to_qiskit(compiled)
        _check_structure(qk, edges, BASES[basis](), label)
        _assert_compiled_equivalent(ref, qk, init, fin, n, nprng, label)


def test_compile_without_coupling_map_has_no_layout():
    c = arvak.from_qasm(to_arvak_qasm([("h", [0], [], None), ("cx", [0, 1], [], None)], 2))
    compiled, init, fin = arvak.compile_with_layout(c, None, arvak.BasisGates.iqm(), 2)
    assert init is None and fin is None
    ref = to_qiskit([("h", [0], [], None), ("cx", [0, 1], [], None)], 2)
    assert Operator(arvak_to_qiskit(compiled)).equiv(Operator(ref))


def test_wide_circuit_compiles_on_full_device():
    for topo in ("garnet20", "heavyhex27"):
        cmap, edges = _cmap(topo)
        n = TOPOLOGIES[topo][0]
        spec = [("h", [0], [], None)] + [("cx", [i, i + 1], [], None) for i in range(n - 1)]
        for level in range(4):
            compiled, init, fin = arvak.compile_with_layout(
                arvak.from_qasm(to_arvak_qasm(spec, n)), cmap, arvak.BasisGates.iqm(), level
            )
            _check_structure(arvak_to_qiskit(compiled), edges, arvak.BasisGates.iqm(), f"{topo}/o{level}")
            assert sorted(init.get_physical(v) for v in range(n)) == list(range(n))


# ---------------------------------------------------------------------------
# Measured circuits: Aer as oracle
# ---------------------------------------------------------------------------

aer = pytest.importorskip("qiskit_aer")
_AER = aer.AerSimulator(method="statevector")
SHOTS = 4000


def _aer_counts(qc, seed=11) -> dict[str, float]:
    qc = qiskit.transpile(qc, _AER, optimization_level=0, seed_transpiler=1)
    counts = _AER.run(qc, shots=SHOTS, seed_simulator=seed).result().get_counts()
    return {k.replace(" ", ""): v / SHOTS for k, v in counts.items()}


def _tvd(p, q):
    return 0.5 * sum(abs(p.get(k, 0) - q.get(k, 0)) for k in set(p) | set(q))


def _tol(p, q):
    support = len(set(p) | set(q))
    return max(0.06, 2.0 * math.sqrt(support / (math.pi * SHOTS)))


@pytest.mark.parametrize("seed", range(16))
def test_measured_compile_matches_aer(seed):
    rng = random.Random(3000 + seed)
    topo = rng.choice(list(TOPOLOGIES))
    basis = rng.choice(["ibm", "iqm", "heron"])
    level = seed % 4
    cmap, edges = _cmap(topo)
    for rep in range(SCALE):
        n = rng.randint(2, 4)
        nc = n + 1
        spec = random_spec(rng, n, 20, nc=nc, measure_p=0.1, reset_p=0.05)
        spec += [("measure", [q], [], q) for q in range(n)]
        ref = _aer_counts(to_qiskit(spec, n, nc))
        compiled = arvak.compile(arvak.from_qasm(to_arvak_qasm(spec, n, nc)), cmap, BASES[basis](), level)
        qk = arvak_to_qiskit(compiled)
        _check_structure(qk, edges, BASES[basis](), f"{topo}/{basis}/o{level}")
        small, _ = _compact(qk, set())
        got = _aer_counts(small, seed=12)
        assert _tvd(ref, got) < _tol(ref, got), f"{topo}/{basis}/o{level}: {ref} vs {got}"


@pytest.mark.parametrize("seed", range(16))
def test_run_sim_matches_aer(seed):
    """Arvak's simulator backend (run_sim) vs Aer, incl. mid-circuit
    measurement and reset."""
    rng = random.Random(4000 + seed)
    n = rng.randint(1, 4)
    nc = rng.randint(1, n + 1)
    spec = random_spec(rng, n, 20, nc=nc, measure_p=0.12, reset_p=0.06)
    spec += [("measure", [rng.randrange(n)], [], rng.randrange(nc))]
    ref = _aer_counts(to_qiskit(spec, n, nc))
    counts = arvak.run_sim(arvak.from_qasm(to_arvak_qasm(spec, n, nc)), SHOTS)
    got = {k: v / SHOTS for k, v in counts.items()}
    assert _tvd(ref, got) < _tol(ref, got), f"seed {seed}: {ref} vs {got}"


@pytest.mark.parametrize("seed", range(10))
def test_bit_ordering_is_deterministic_and_matches_qiskit(seed):
    """X on a random subset, measured into a permuted clbit order: the one
    outcome key must be identical in Arvak and Qiskit (clbit 0 rightmost)."""
    rng = random.Random(5000 + seed)
    n = rng.randint(1, 6)
    perm = rng.sample(range(n), n)
    flips = [q for q in range(n) if rng.random() < 0.5]
    spec = [("x", [q], [], None) for q in flips]
    spec += [("measure", [q], [], perm[q]) for q in range(n)]
    ref = _aer_counts(to_qiskit(spec, n, n))
    assert len(ref) == 1
    got = arvak.run_sim(arvak.from_qasm(to_arvak_qasm(spec, n, n)), 50)
    assert set(got) == set(ref), (got, ref)
    # And through compilation onto a device.
    cmap, _ = _cmap("ring6")
    for level in range(4):
        compiled = arvak.compile(arvak.from_qasm(to_arvak_qasm(spec, n, n)), cmap, arvak.BasisGates.iqm(), level)
        assert set(arvak.run_sim(compiled, 50)) == set(ref), f"o{level}"


def test_multiple_classical_registers_keep_qiskit_key_order():
    qc = QuantumCircuit(3)
    a = qiskit.ClassicalRegister(2, "a")
    b = qiskit.ClassicalRegister(1, "b")
    qc.add_register(a)
    qc.add_register(b)
    qc.x(0)
    qc.x(2)
    qc.measure(0, a[1])
    qc.measure(1, a[0])
    qc.measure(2, b[0])
    ref = _aer_counts(qc)
    got = arvak.run_sim(arvak.from_qasm(qiskit.qasm3.dumps(qc)), 20)
    assert set(got) == set(ref), (got, ref)


# ---------------------------------------------------------------------------
# Property-based (hypothesis) variant
# ---------------------------------------------------------------------------

hyp = pytest.importorskip("hypothesis")
from hypothesis import given, settings, strategies as st  # noqa: E402


@settings(max_examples=60 * SCALE, deadline=None, derandomize=True)
@given(
    seed=st.integers(min_value=0, max_value=2**32 - 1),
    n=st.integers(min_value=1, max_value=4),
    n_ops=st.integers(min_value=0, max_value=25),
    level=st.integers(min_value=0, max_value=3),
    basis=st.sampled_from(sorted(BASES)),
    topo=st.sampled_from(["linear6", "ring6", "grid2x3"]),
)
def test_property_compile_equivalence(seed, n, n_ops, level, basis, topo):
    rng = random.Random(seed)
    spec = random_spec(rng, n, n_ops)
    cmap, edges = _cmap(topo)
    compiled, init, fin = arvak.compile_with_layout(
        arvak.from_qasm(to_arvak_qasm(spec, n)), cmap, BASES[basis](), level
    )
    qk = arvak_to_qiskit(compiled)
    _check_structure(qk, edges, BASES[basis](), "hyp")
    _assert_compiled_equivalent(to_qiskit(spec, n), qk, init, fin, n, np.random.default_rng(seed), "hyp")
