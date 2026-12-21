"""SWAP-free placement (subgraph monomorphism) and the routing fallback.

Oracle for the placement search: networkx's VF2 ``GraphMatcher`` must find the
same number of subgraph monomorphisms on random graphs. Property tests
(hypothesis) build repetition codes of random length and qubit labelling and
check that they embed SWAP-free on a line and stay correct under Stim.
"""

from __future__ import annotations

import itertools
import random
import time

import pytest

import arvak
from arvak.integrations import qecx as aq
from arvak.integrations.qecx._qasm import Op, emit_qasm

from .test_qecx import FALCON_EDGES, GARNET_EDGES, example, grid_device, qecx  # noqa: F401

nx = pytest.importorskip("networkx")


def _pattern_circuit(nq, edges):
    return arvak.from_qasm(emit_qasm(nq, 0, [Op("cz", e) for e in edges]))


def _random_graph(rng, n, p):
    return [(a, b) for a, b in itertools.combinations(range(n), 2) if rng.random() < p]


def _nx_count(pattern_nodes, pattern_edges, dev_nodes, dev_edges):
    g = nx.Graph()
    g.add_nodes_from(range(dev_nodes))
    g.add_edges_from(dev_edges)
    h = nx.Graph()
    h.add_nodes_from(range(pattern_nodes))
    h.add_edges_from(pattern_edges)
    active = [v for v in h if h.degree(v) > 0]
    h = h.subgraph(active)
    return sum(1 for _ in nx.algorithms.isomorphism.GraphMatcher(g, h).subgraph_monomorphisms_iter())


def test_placements_match_networkx_on_random_graphs():
    rng = random.Random(1859)
    checked = 0
    for _ in range(80):
        dn = rng.randint(4, 9)
        dev = _random_graph(rng, dn, rng.uniform(0.3, 0.8))
        pn = rng.randint(2, min(dn, 5))
        pat = _random_graph(rng, pn, rng.uniform(0.3, 0.9))
        if not pat:
            continue
        # Make every pattern qubit active so counts are comparable one-to-one.
        used = sorted({q for e in pat for q in e})
        relabel = {q: i for i, q in enumerate(used)}
        pat = [(relabel[a], relabel[b]) for a, b in pat]
        pn = len(used)
        cmap = arvak.CouplingMap.from_edge_list(dn, dev)
        ours = list(aq.placements(_pattern_circuit(pn, pat), cmap))
        expected = _nx_count(pn, pat, dn, dev)
        assert len(ours) == expected
        assert len(set(ours)) == len(ours)
        dev_set = {frozenset(e) for e in dev}
        for pl in ours:
            assert len(set(pl)) == len(pl)
            assert all(frozenset((pl[a], pl[b])) in dev_set for a, b in pat)
        checked += 1
    assert checked > 50


def test_idle_qubits_are_placed_on_free_device_qubits():
    circuit = arvak.from_qasm(emit_qasm(4, 0, [Op("cx", (0, 1)), Op("h", (2,)), Op("h", (3,))]))
    pl = next(aq.placements(circuit, arvak.CouplingMap.linear(5)))
    assert len(set(pl)) == 4 and abs(pl[0] - pl[1]) == 1


def test_surface_code_has_exactly_four_garnet_placements():
    """The prototype found 4 mirror-symmetric placements of the d=3 code on Garnet."""
    mem = aq.syndrome_circuit(example("rotated_surface_d3.qecx"), rounds=1)
    found = list(aq.placements(mem, GARNET_EDGES))
    assert len(found) == 4
    used = {tuple(sorted(p)) for p in found}
    assert used == {(0, 1, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 18, 19)}
    res = aq.embed(mem, GARNET_EDGES)
    assert res.method == "embedding" and res.swap_free and res.swaps == 0
    assert res.count_ops() == mem.count_ops()
    edges = {frozenset(e) for e in GARNET_EDGES}
    assert all(frozenset(op.qubits) in edges for op in res.ops if len(op.qubits) == 2)
    assert res.memory.placement == res.placement
    assert res.memory.data_qubits == tuple(res.placement[q] for q in range(9))
    # The embedded circuit is an arvak.Circuit on the device's 20 qubits.
    assert res.circuit.num_qubits == 20


def test_surface_code_on_heavy_hex_needs_routing():
    mem = aq.syndrome_circuit(example("rotated_surface_d3.qecx"), rounds=1)
    assert list(aq.placements(mem, FALCON_EDGES)) == []  # degree-4 checks, degree-3 device
    with pytest.raises(aq.QecxEmbeddingError):
        aq.embed(mem, FALCON_EDGES, fallback="error")
    res = aq.embed(mem, FALCON_EDGES)
    assert res.method == "routing" and not res.swap_free and res.swaps > 0
    counts = res.count_ops()
    assert counts["measure"] == mem.count_ops()["measure"]
    assert counts["reset"] == mem.count_ops()["reset"]
    edges = {frozenset(e) for e in FALCON_EDGES}
    assert all(frozenset(op.qubits) in edges for op in res.ops if len(op.qubits) == 2)


def test_noise_aware_selection_minimises_cost():
    from .test_qecx_stim import garnet_calibration

    mem = aq.syndrome_circuit(example("rotated_surface_d3.qecx"), rounds=2)
    noise = aq.NoiseModel.from_calibration(garnet_calibration(seed=9))
    res = aq.embed(mem, GARNET_EDGES, noise=noise)
    assert res.candidates == 4
    costs = []
    for pl in aq.placements(mem, GARNET_EDGES):
        placed = mem.remap(pl, 20)
        costs.append(sum(noise.op_error(op.name, op.qubits) for op in placed.ops))
    assert res.cost == pytest.approx(min(costs))
    assert len(set(round(c, 12) for c in costs)) > 1  # the choice actually matters


def test_embed_plain_arvak_circuits():
    ghz = arvak.Circuit.ghz(5)
    res = aq.embed(ghz, arvak.CouplingMap.linear(7))
    assert res.method == "embedding" and res.memory is None
    star = arvak.from_qasm(emit_qasm(5, 0, [Op("cx", (0, q)) for q in range(1, 5)]))
    routed = aq.embed(star, arvak.CouplingMap.linear(5))
    assert routed.method == "routing" and routed.swaps > 0
    n, edges = grid_device(3, 3)
    assert aq.embed(star, edges).method == "embedding"  # centre of the grid has degree 4


def test_embed_errors():
    mem = aq.syndrome_circuit(example("rotated_surface_d3.qecx"))
    with pytest.raises(aq.QecxEmbeddingError, match="needs 17"):
        aq.embed(mem, arvak.CouplingMap.linear(10))
    with pytest.raises(aq.QecxError):
        aq.embed(mem, GARNET_EDGES, fallback="maybe")
    with pytest.raises(aq.QecxError):
        aq.coupling_edges([(0, 0)])
    with pytest.raises(aq.QecxError):
        mem.remap(tuple(range(16)), 20)


def test_search_budget_bounds_runtime():
    # Complete graph K6 into a 12x12 grid: impossible; the budget must stop the search.
    k6 = list(itertools.combinations(range(6), 2))
    n, grid = grid_device(12, 12)
    t = time.perf_counter()
    assert list(aq.placements(_pattern_circuit(6, k6), grid, max_steps=20_000)) == []
    assert time.perf_counter() - t < 5


def test_multi_qubit_gates_must_be_decomposed():
    ccx = arvak.from_qasm('OPENQASM 3.0;\nqubit[3] q;\nccx q[0], q[1], q[2];')
    with pytest.raises(aq.QecxError, match="decompose"):
        aq.embed(ccx, arvak.CouplingMap.linear(3))


# ── Property tests: repetition codes ─────────────────────────────────────────

hypothesis = pytest.importorskip("hypothesis")
st = hypothesis.strategies


def repetition_code(n, perm):
    """Bit-flip repetition code on data qubits relabelled by ``perm``."""
    stabs = []
    for i in range(n - 1):
        chars = ["I"] * n
        chars[perm[i]] = chars[perm[i + 1]] = "Z"
        stabs.append("".join(chars))
    lz = ["I"] * n
    lz[perm[0]] = "Z"
    return aq.QecxCode.from_stabilizers(stabs, ["X" * n], ["".join(lz)], name=f"rep{n}", d=n)


@hypothesis.settings(max_examples=40, deadline=None)
@hypothesis.given(n=st.integers(2, 12), rounds=st.integers(1, 4), seed=st.integers(0, 10_000))
def test_repetition_codes_embed_on_a_line_and_stay_correct(n, rounds, seed):
    stim = pytest.importorskip("stim")
    perm = list(range(n))
    random.Random(seed).shuffle(perm)
    code = repetition_code(n, perm)
    assert code.check_commutation() == []
    assert aq.load(aq.export(code, validate=False)) == code
    mem = aq.syndrome_circuit(code, rounds=rounds)
    nq = 2 * n - 1
    res = aq.embed(mem, arvak.CouplingMap.linear(nq))
    assert res.swap_free and res.method == "embedding"
    circuit = aq.to_stim(res)
    assert circuit.num_detectors == 2 * (n - 1) + (rounds - 1) * (n - 1)
    dets, obs = aq.detector_samples(res, shots=32, seed=seed)
    assert not dets.any() and not obs.any()
    assert isinstance(circuit, stim.Circuit)


@hypothesis.settings(max_examples=25, deadline=None)
@hypothesis.given(n=st.integers(3, 7), level=st.integers(0, 3), seed=st.integers(0, 10_000))
def test_repetition_codes_survive_routing_at_every_level(n, level, seed):
    pytest.importorskip("stim")
    perm = list(range(n))
    random.Random(seed).shuffle(perm)
    mem = aq.syndrome_circuit(repetition_code(n, perm), rounds=2, layout="shared-ancilla",
                              num_ancillas=1)
    # One shared ancilla on a line forces SWAPs between rounds.
    res = aq.embed(mem, arvak.CouplingMap.linear(n + 1), optimization_level=level)
    assert res.method == "routing" or res.swap_free
    dets, obs = aq.detector_samples(res, shots=32, seed=seed)
    assert not dets.any() and not obs.any()
