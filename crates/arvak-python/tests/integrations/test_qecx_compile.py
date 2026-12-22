"""Compiling QECX operation circuits onto coupling maps (regression for issue #59).

hiq-lab/arvak#59: SabreRouting dropped barriers spanning 3+ qubits and every
1q op behind them at optimization_level >= 1, which silently deleted half the
syndrome measurements of the QECX surface-code circuit. Every operation
circuit shipped with python-qecx is compiled here onto linear, grid, IQM
Garnet and heavy-hex coupling maps at optimization levels 0-3 and checked for:

* unchanged measure / reset / barrier counts (level 0: every gate kept),
* every two-qubit gate on a coupler,
* unchanged semantics, judged by Stim (the QEC ecosystem's own simulator):
  unitary circuits as ``C; barrier; C^-1; measure`` must return all zeros,
  measured circuits must give the same per-clbit statistics as the source.
"""

from __future__ import annotations

import functools
from collections import Counter

import numpy as np
import pytest

import arvak
from arvak.integrations import qecx as aq
from arvak.integrations.qecx._qasm import Op, emit_qasm, parse_qasm

from .test_qecx import EXAMPLES, GARNET_EDGES, devices_for, example, qecx  # noqa: F401

stim = pytest.importorskip("stim")

LEVELS = (0, 1, 2, 3)
_INVERSE = {"s": "sdg", "sdg": "s", "sx": "sxdg", "sxdg": "sx", "t": "tdg", "tdg": "t"}


def _loadable():
    out = []
    for name in EXAMPLES:
        for info in example(name).operations():
            if info.feed_forward or not info.has_qasm:
                continue
            out.append((name, info))
    return out


LOADABLE = _loadable()


@functools.lru_cache(maxsize=None)
def _op_circuit(name, operation, key, variant, shape):
    return aq.operation_circuit(example(name), operation, key, variant, shape or 0)


def _compile(qasm, nq, edges, level, basis=None):
    cm = arvak.CouplingMap.from_edge_list(nq, edges)
    out = arvak.compile(arvak.from_qasm(qasm), coupling_map=cm,
                        basis_gates=basis or arvak.BasisGates.universal(), optimization_level=level)
    return parse_qasm(arvak.to_qasm(out))


def _assert_on_couplers(parsed, edges):
    edge_set = {frozenset(e) for e in edges}
    for op in parsed.ops:
        if len(op.qubits) == 2 and op.name != "barrier":
            assert frozenset(op.qubits) in edge_set, f"{op} not on a coupler"


def _is_unitary_after_initial_resets(ops):
    touched = set()
    for op in ops:
        if op.name == "measure":
            return False
        if op.name == "reset":
            if op.qubits[0] in touched:
                return False
            continue
        touched.update(op.qubits)
    return True


def _mirror(nq, ops):
    """C; barrier; C^-1; measure all (initial resets on |0> are identities)."""
    body = [op for op in ops if op.name not in ("reset", "barrier")]
    inv = [Op(_INVERSE.get(op.name, op.name), op.qubits, op.params) for op in reversed(body)]
    meas = [Op("measure", (q,), (), q) for q in range(nq)]
    return emit_qasm(nq, nq, body + [Op("barrier", tuple(range(nq)))] + inv + meas)


def _stim_samples(parsed, shots=1024, seed=7):
    c = aq.to_stim(emit_qasm(parsed.num_qubits, parsed.num_clbits, parsed.ops))
    meas = c.compile_sampler(seed=seed).sample(shots)
    # Re-order Stim's measurement record into clbit order.
    clbit_of = [op.clbit for op in parsed.ops if op.name == "measure"]
    out = np.zeros((shots, parsed.num_clbits), dtype=np.uint8)
    for i, cb in enumerate(clbit_of):
        out[:, cb] = meas[:, i]
    return out


def _cases():
    for name, info in LOADABLE:
        oc = _op_circuit(name, info.operation, info.key, info.variant, info.shape)
        for dev_name, nq, edges in devices_for(oc.num_qubits):
            yield pytest.param(name, info, dev_name, nq, edges,
                               id=f"{name}:{info.operation}/{info.key}/{info.variant}@{dev_name}")


@pytest.mark.parametrize("name,info,dev_name,nq,edges", list(_cases()))
def test_operation_circuit_compiles_without_losing_ops(name, info, dev_name, nq, edges):
    oc = _op_circuit(name, info.operation, info.key, info.variant, info.shape)
    src = Counter(op.name for op in oc.ops)
    unitary = _is_unitary_after_initial_resets(oc.ops)
    ref = None if unitary else _stim_samples(parse_qasm(oc.flat_qasm))
    for level in LEVELS:
        out = _compile(oc.flat_qasm, nq, edges, level)
        got = Counter(op.name for op in out.ops)
        for kind in ("measure", "reset"):
            assert got[kind] == src[kind], f"level {level}: {kind} {src[kind]} -> {got[kind]}"
        assert got["barrier"] == src["barrier"], f"level {level}: barrier dropped (issue #59)"
        if level == 0:
            for kind, cnt in src.items():
                if kind == "swap":  # routing may add SWAPs next to the circuit's own
                    assert got[kind] >= cnt
                else:
                    assert got[kind] == cnt, f"level 0 changed {kind}: {cnt} -> {got[kind]}"
        _assert_on_couplers(out, edges)
        assert out.num_clbits == oc.num_clbits
        if unitary:
            mirrored = _compile(_mirror(oc.num_qubits, oc.ops), nq, edges, level)
            _assert_on_couplers(mirrored, edges)
            samples = _stim_samples(mirrored, shots=256)
            assert not samples.any(), f"level {level}: C; C^-1 is not the identity after compile"
        else:
            got_samples = _stim_samples(out)
            ref_mean, got_mean = ref.mean(axis=0), got_samples.mean(axis=0)
            det = (ref_mean == 0) | (ref_mean == 1)
            assert np.array_equal(ref_mean[det], got_mean[det]), f"level {level}: deterministic bits differ"
            assert np.all(np.abs(ref_mean - got_mean) < 0.12), f"level {level}: clbit marginals differ"


def test_issue_59_surface_code_on_garnet_all_levels():
    """The exact scenario of the bug report, on the IQM basis as well."""
    oc = aq.operation_circuit(example("rotated_surface_d3.qecx"), "syndrome_measurement",
                              variant="sequential")
    for basis in (arvak.BasisGates.universal(), arvak.BasisGates.iqm()):
        for level in LEVELS:
            out = _compile(oc.flat_qasm, 20, GARNET_EDGES, level, basis)
            got = Counter(op.name for op in out.ops)
            assert got["measure"] == 8 and got["reset"] == 8 and got["barrier"] == 1, (basis, level, got)
            _assert_on_couplers(out, GARNET_EDGES)


@pytest.mark.parametrize("level", LEVELS)
@pytest.mark.parametrize("basis", ["universal", "iqm"])
@pytest.mark.parametrize("layout", aq.LAYOUTS)
def test_routed_memory_experiment_stays_correct(level, basis, layout):
    """Noiseless routed memory experiments must fire no detector (exact oracle)."""
    code = example("rotated_surface_d3.qecx")
    mem = aq.syndrome_circuit(code, rounds=2, layout=layout)
    bg = arvak.BasisGates.universal() if basis == "universal" else arvak.BasisGates.iqm()
    nq, edges = 20, GARNET_EDGES
    res = aq.embed(mem, [(a, b) for a, b in edges] if layout == "dedicated-ancilla" else edges,
                   fallback="route", optimization_level=level, basis_gates=bg)
    if layout == "dedicated-ancilla":
        assert res.method == "embedding" and res.swap_free
        # Force the routing path as well.
        routed = aq.embed(mem, arvak.CouplingMap.linear(nq), optimization_level=level, basis_gates=bg)
        assert routed.method == "routing"
        if basis == "universal":
            assert routed.swaps > 0
        else:  # SWAPs are decomposed into CZs in the IQM basis
            assert routed.count_ops().get("cz", 0) > mem.count_ops()["cx"]
        res = routed
    assert res.memory is not None and res.memory.routed
    dets, obs = aq.detector_samples(res, shots=256, seed=level)
    assert dets.shape[1] > 0
    assert not dets.any() and not obs.any()
