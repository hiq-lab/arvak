"""Memory experiments, Stim export, noise models and logical error rates.

Oracles: Stim's own detector sampler (noiseless circuits must fire no detector,
deterministic injected faults must fire exactly the predicted detectors), Qiskit's
``Operator`` for the Clifford gate translation, Arvak's own statevector
simulator (``arvak.run_sim``) for backend execution, and the published numbers
of the reference prototype (experiments/qec-calibrated) for the error rates.
"""

from __future__ import annotations

import json
import math
import random
from dataclasses import replace

import numpy as np
import pytest

import arvak
from arvak.integrations import qecx as aq
from arvak.integrations.qecx._qasm import Op

from .test_qecx import EXAMPLES, GARNET_EDGES, example, qecx  # noqa: F401

stim = pytest.importorskip("stim")

# IQMFakeGarnet device medians used by the prototype (1q, CZ, readout).
GARNET_MEDIANS = (0.0010, 0.0058, 0.0253)


def garnet_calibration(seed=0):
    """Synthetic per-qubit calibration around the Garnet medians, prototype JSON shape."""
    rng = random.Random(seed)
    p1, p2, ro = GARNET_MEDIANS
    return {
        "p_1q": {str(q): p1 * rng.uniform(0.5, 2.0) for q in range(20)},
        "p_cz": {f"{a}-{b}": p2 * rng.uniform(0.5, 2.0) for a, b in GARNET_EDGES},
        "p_readout": {str(q): ro * rng.uniform(0.5, 2.0) for q in range(20)},
    }


def absolute_detectors(circuit, shots=16, seed=0):
    """Detector parities computed from raw measurements (not relative to Stim's reference).

    Stim's detector sampler reports flips against a noiseless reference sample,
    which would hide a wrong detector definition or a deterministic fault. Here
    every detector is evaluated as the plain parity of its measurement records.
    """
    raw = circuit.compile_sampler(seed=seed).sample(shots).astype(np.uint8)
    count, dets, obs = 0, [], {}
    for inst in circuit.flattened():
        if inst.name in ("M", "MR", "MX", "MY", "MZ"):
            count += len(inst.targets_copy())
        elif inst.name in ("DETECTOR", "OBSERVABLE_INCLUDE"):
            idx = [count + t.value for t in inst.targets_copy()]
            parity = raw[:, idx].sum(axis=1) % 2
            if inst.name == "DETECTOR":
                dets.append(parity)
            else:
                k = int(inst.gate_args_copy()[0])
                obs[k] = (obs.get(k, 0) + parity) % 2
    d = np.stack(dets, axis=1) if dets else np.zeros((shots, 0), dtype=np.uint8)
    o = np.stack([obs[k] for k in sorted(obs)], axis=1) if obs else np.zeros((shots, 0), dtype=np.uint8)
    return d, o


def noise_targets(circuit):
    """Number of qubits (1q channels) or pairs (2q channels) per (channel, probability)."""
    out = {}
    for inst in circuit.flattened():
        if inst.name in ("DEPOLARIZE1", "X_ERROR", "DEPOLARIZE2"):
            n = len(inst.targets_copy()) // (2 if inst.name == "DEPOLARIZE2" else 1)
            key = (inst.name, round(inst.gate_args_copy()[0], 12))
            out[key] = out.get(key, 0) + n
    return out


# ── Noiseless memory experiments ─────────────────────────────────────────────


def _expected_detectors(code, rounds, basis):
    det = sum(1 for s in code.stabilizers if all(p in ("I", basis) for p in s.pauli))
    return det + (rounds - 1) * len(code.stabilizers) + det


@pytest.mark.parametrize("rounds", [1, 3])
@pytest.mark.parametrize("basis", ["Z", "X"])
@pytest.mark.parametrize("layout", aq.LAYOUTS)
@pytest.mark.parametrize("name", EXAMPLES)
def test_noiseless_memory_fires_no_detector(name, layout, basis, rounds):
    code = example(name)
    mem = aq.syndrome_circuit(code, rounds=rounds, layout=layout, basis=basis)
    circuit = aq.to_stim(mem)
    assert circuit.num_detectors == _expected_detectors(code, rounds, basis)
    assert circuit.num_observables == code.k
    # Stim certifies that every detector and observable is deterministic.
    circuit.detector_error_model()
    dets, obs = aq.detector_samples(mem, shots=200, seed=rounds)
    assert not dets.any() and not obs.any()
    # Absolute parities are zero too (the |0_L>/|+_L> memory starts in the +1 eigenspace).
    dets, obs = absolute_detectors(circuit, shots=64, seed=rounds)
    assert not dets.any() and not obs.any()


def test_memory_circuit_structure():
    code = example("rotated_surface_d3.qecx")
    mem = aq.syndrome_circuit(code, rounds=3)
    assert mem.num_qubits == 17 and mem.num_clbits == 3 * 8 + 9
    assert mem.count_ops() == {"cx": 72, "h": 24, "measure": 33, "reset": 33}
    assert mem.syndrome_clbits[2] == tuple(range(16, 24))
    assert mem.data_clbits == tuple(range(24, 33))
    assert mem.circuit.num_qubits == 17 and mem.circuit.num_clbits == 33
    shared = aq.syndrome_circuit(code, rounds=3, layout="shared-ancilla")
    assert shared.num_qubits == 13 and set(shared.ancilla_qubits) == {9, 10, 11, 12}
    # File's hook-aware CNOT order is used: Z check 1 touches 1, 5, 2, 4 in that order.
    cx = [op.qubits[0] for op in mem.ops if op.name == "cx" and op.qubits[1] == 10][:4]
    assert cx == [1, 5, 2, 4]


def test_syndrome_circuit_rejects_bad_arguments():
    code = example("steane_7_1_3.qecx")
    for kwargs in ({"rounds": 0}, {"rounds": 1.5}, {"layout": "magic"}, {"basis": "Y"}):
        with pytest.raises(aq.QecxError):
            aq.syndrome_circuit(code, **kwargs)


def _inject(mem, after_clbit, op):
    """Insert ``op`` right after the measurement writing ``after_clbit``."""
    ops = list(mem.ops)
    idx = next(i for i, o in enumerate(ops) if o.name == "measure" and o.clbit == after_clbit)
    return replace(mem, ops=tuple(ops[: idx + 1] + [op] + ops[idx + 1:]))


@pytest.mark.parametrize("error", ["x", "z", "y"])
@pytest.mark.parametrize("qubit", range(9))
def test_injected_data_error_fires_predicted_detectors(error, qubit):
    code = example("rotated_surface_d3.qecx")
    mem = aq.syndrome_circuit(code, rounds=2)
    hit = _inject(mem, mem.syndrome_clbits[0][-1], Op(error, (qubit,)))
    dets, obs = absolute_detectors(aq.to_stim(hit), shots=8, seed=1)
    assert (dets == dets[0]).all(), "a single Pauli fault must give a deterministic syndrome"
    # Detector layout: 4 round-0 Z detectors, 8 round-1 comparisons, 4 final Z detectors.
    # A Pauli fault anticommutes with a check exactly where the check acts with a
    # different non-identity Pauli; only the round-1 comparisons see it.
    expected = {4 + s for s, stab in enumerate(code.stabilizers)
                if stab.pauli[qubit] not in ("I", error.upper())}
    assert set(np.flatnonzero(dets[0])) == expected
    flips = error in ("x", "y") and code.logical_z[0][qubit] == "Z"
    assert bool(obs[0, 0]) == flips


def test_injected_measurement_error_fires_time_pair():
    code = example("rotated_surface_d3.qecx")
    mem = aq.syndrome_circuit(code, rounds=3)
    anc = mem.ancilla_qubits[0]  # Z check 0, measured first
    ops = list(mem.ops)
    idx = next(i for i, o in enumerate(ops) if o.name == "measure" and o.clbit == mem.syndrome_clbits[1][0])
    flipped = replace(mem, ops=tuple(ops[:idx] + [Op("x", (anc,))] + ops[idx:]))
    dets, _ = absolute_detectors(aq.to_stim(flipped), shots=4, seed=0)
    # Round-1 and round-2 comparisons of check 0 fire (indices 4 + 0, 12 + 0).
    assert set(np.flatnonzero(dets[0])) == {4, 12}


# ── Backend execution: Arvak's own simulator ─────────────────────────────────


def _bits(key, num_clbits):
    """Arvak's run_sim keys put c[0] rightmost (checked by test_run_sim_bit_order)."""
    return [int(key[num_clbits - 1 - i]) for i in range(num_clbits)]


def test_run_sim_bit_order():
    c = arvak.from_qasm('OPENQASM 3.0;\nqubit[2] q;\nbit[2] c;\nx q[0];\nc[0] = measure q[0];\nc[1] = measure q[1];')
    assert arvak.run_sim(c, 16) == {"01": 16}


@pytest.mark.parametrize("name", ["rotated_surface_d3.qecx", "steane_7_1_3.qecx", "color_666_d3.qecx"])
def test_arvak_simulator_satisfies_every_detector(name):
    code = example(name)
    layout = "dedicated-ancilla" if code.num_qubits_dedicated <= 20 else "shared-ancilla"
    mem = aq.syndrome_circuit(code, rounds=2, layout=layout)
    assert mem.num_qubits <= 20
    counts = arvak.run_sim(mem.circuit, 300)
    assert sum(counts.values()) == 300
    syn = mem.syndrome_clbits
    for key in counts:
        b = _bits(key, mem.num_clbits)
        for s, stab in enumerate(code.stabilizers):
            assert b[syn[0][s]] == b[syn[1][s]], "syndrome changed between rounds"
            if stab.kind == "Z":
                assert b[syn[0][s]] == 0
                assert sum(b[mem.data_clbits[q]] for q in stab.support) % 2 == 0
        lz = [q for q, p in enumerate(code.logical_z[0]) if p == "Z"]
        assert sum(b[mem.data_clbits[q]] for q in lz) % 2 == 0
    # X-check outcomes are random in round 0: the simulator must actually sample them.
    if any(s.kind == "X" for s in code.stabilizers):
        assert len(counts) > 1


# ── Clifford translation ─────────────────────────────────────────────────────


def _random_clifford_qasm(rng, n, depth):
    lines = ["OPENQASM 3.0;", 'include "stdgates.inc";', f"qubit[{n}] q;"]
    one = ["h", "x", "y", "z", "s", "sdg", "sx"]
    for _ in range(depth):
        r = rng.random()
        q = rng.randrange(n)
        if r < 0.35:
            lines.append(f"{rng.choice(one)} q[{q}];")
        elif r < 0.6:
            g = rng.choice(["rx", "ry", "rz", "p"])
            lines.append(f"{g}({rng.randint(-4, 4)}*pi/2) q[{q}];")
        elif r < 0.7:
            a, b, c = (rng.randint(-3, 3) for _ in range(3))
            lines.append(f"U({a}*pi/2, {b}*pi/2, {c}*pi/2) q[{q}];")
        elif n > 1:
            q2 = rng.choice([x for x in range(n) if x != q])
            lines.append(f"{rng.choice(['cx', 'cy', 'cz', 'swap'])} q[{q}], q[{q2}];")
    return "\n".join(lines)


def _same_up_to_phase(u, v):
    idx = np.unravel_index(np.argmax(np.abs(v)), v.shape)
    phase = u[idx] / v[idx]
    return abs(abs(phase) - 1) < 1e-5 and np.allclose(u, phase * v, atol=1e-5)


def test_clifford_translation_matches_qiskit_operator():
    qiskit_qasm3 = pytest.importorskip("qiskit.qasm3")
    quantum_info = pytest.importorskip("qiskit.quantum_info")
    rng = random.Random(2026)
    for trial in range(150):
        n = rng.randint(1, 4)
        src = _random_clifford_qasm(rng, n, rng.randint(1, 20))
        ref = quantum_info.Operator(qiskit_qasm3.loads(src)).data
        circuit = arvak.from_qasm(src)
        for variant in (circuit, arvak.compile(circuit, basis_gates=arvak.BasisGates.iqm(),
                                                optimization_level=trial % 4)):
            tab = aq.to_stim(variant).to_tableau(ignore_measurement=True, ignore_reset=True)
            # Stim may drop idle trailing qubits; pad to n.
            u = stim.Tableau(n).to_unitary_matrix(endian="little")
            if len(tab) == n:
                u = tab.to_unitary_matrix(endian="little")
            else:
                u = (tab + stim.Tableau(n - len(tab))).to_unitary_matrix(endian="little")
            assert _same_up_to_phase(u, ref), f"trial {trial}: {src}"


@pytest.mark.parametrize("src", [
    'OPENQASM 3.0;\nqubit[1] q;\nt q[0];',
    'OPENQASM 3.0;\nqubit[1] q;\nrz(0.3) q[0];',
    'OPENQASM 3.0;\nqubit[3] q;\nccx q[0], q[1], q[2];',
])
def test_non_clifford_is_rejected(src):
    with pytest.raises(aq.QecxUnsupportedError):
        aq.to_stim(src)


def test_plain_circuit_export_keeps_measurement_order():
    bell = arvak.Circuit.bell()
    c = aq.to_stim(bell)
    assert c.num_measurements == 2 and c.num_detectors == 0
    samples = c.compile_sampler(seed=3).sample(500)
    assert (samples[:, 0] == samples[:, 1]).all()
    assert 0.3 < samples[:, 0].mean() < 0.7


# ── Noise models ─────────────────────────────────────────────────────────────


def test_noise_model_construction_and_lookup(tmp_path):
    cal = garnet_calibration()
    path = tmp_path / "cal.json"
    path.write_text(json.dumps(cal))
    from_file = aq.NoiseModel.from_calibration(path)
    assert from_file == aq.NoiseModel.from_calibration(cal) == aq.NoiseModel.from_calibration(json.dumps(cal))
    assert not from_file.is_uniform
    assert from_file.p_2q(1, 0) == from_file.p_2q(0, 1) == pytest.approx(cal["p_cz"]["0-1"])
    assert from_file.p_init(3) == from_file.p_measure(3)  # reset defaults to readout error
    med = from_file.median()
    assert med.is_uniform
    assert med.p_1q(5) == pytest.approx(float(np.median(list(cal["p_1q"].values()))))
    with pytest.raises(aq.QecxError, match="coupler"):
        from_file.p_2q(0, 19)
    with pytest.raises(aq.QecxError, match="qubit"):
        from_file.p_1q(20)
    hash(from_file)  # frozen and hashable


@pytest.mark.parametrize("kwargs", [
    {"p1": -0.1}, {"p1": 0.8}, {"p2": 1.0}, {"p_meas": 1.5}, {"p1": "x"}, {"p2": {"0-0": 0.1}},
])
def test_noise_model_rejects_invalid_probabilities(kwargs):
    with pytest.raises(aq.QecxError):
        aq.NoiseModel(**kwargs)


def test_calibration_requires_all_sections():
    cal = garnet_calibration()
    del cal["p_cz"]
    with pytest.raises(aq.QecxError, match="p_cz"):
        aq.NoiseModel.from_calibration(cal)


def test_calibrated_noise_needs_a_placed_circuit():
    code = example("rotated_surface_d3.qecx")
    mem = aq.syndrome_circuit(code, rounds=1)  # logical qubits 0..16, not Garnet couplers
    noise = aq.NoiseModel.from_calibration(garnet_calibration())
    with pytest.raises(aq.QecxError, match="coupler"):
        aq.to_stim(mem, noise)


def test_noise_channels_in_stim_circuit():
    code = example("steane_7_1_3.qecx")
    mem = aq.syndrome_circuit(code, rounds=1)
    noisy = noise_targets(aq.to_stim(mem, aq.NoiseModel.uniform(0.001, 0.01, 0.02, p_reset=0.003)))
    counts = mem.count_ops()
    # Each cx: one 2q error plus two 1q basis-change errors on the target; each h: one 1q error.
    assert noisy == {
        ("DEPOLARIZE2", 0.01): counts["cx"],
        ("DEPOLARIZE1", 0.001): 2 * counts["cx"] + counts["h"],
        ("X_ERROR", 0.003): counts["reset"],
        ("X_ERROR", 0.02): counts["measure"],
    }
    plain = noise_targets(aq.to_stim(mem, aq.NoiseModel.uniform(0.001, 0.01, 0.02, cx_as_cz=False)))
    assert plain[("DEPOLARIZE1", 0.001)] == counts["h"]


# ── Logical error rates ──────────────────────────────────────────────────────


def test_surface_code_on_garnet_reproduces_prototype():
    """Prototype (IQMFakeGarnet medians, 3 rounds): dedicated 5.8 %, shared+routed 38.8 %."""
    pytest.importorskip("pymatching")
    code = example("rotated_surface_d3.qecx")
    noise = aq.NoiseModel.uniform(*GARNET_MEDIANS)
    placed = aq.embed(aq.syndrome_circuit(code, rounds=3), GARNET_EDGES)
    assert placed.swap_free
    dedicated = aq.logical_error_rate(placed, noise, shots=40_000, seed=11)
    routed = aq.embed(aq.syndrome_circuit(code, rounds=3, layout="shared-ancilla"), GARNET_EDGES)
    assert routed.method == "routing" and routed.swaps > 50
    shared = aq.logical_error_rate(routed, noise, shots=40_000, seed=11)
    assert 0.045 < dedicated < 0.075
    assert 0.33 < shared < 0.45
    # Seeded runs are reproducible.
    assert aq.logical_error_rate(placed, noise, shots=40_000, seed=11) == dedicated


def test_per_qubit_noise_and_monotonicity():
    pytest.importorskip("pymatching")
    code = example("rotated_surface_d3.qecx")
    cal = aq.NoiseModel.from_calibration(garnet_calibration(seed=4))
    placed = aq.embed(aq.syndrome_circuit(code, rounds=3), GARNET_EDGES, noise=cal)
    assert placed.swap_free and placed.candidates == 4
    per_qubit = aq.logical_error_rate(placed, cal, shots=20_000, seed=5)
    assert 0.0 < per_qubit < 0.25
    low = aq.logical_error_rate(placed, aq.NoiseModel.uniform(0.0002, 0.001, 0.004), shots=20_000, seed=5)
    high = aq.logical_error_rate(placed, aq.NoiseModel.uniform(0.002, 0.012, 0.05), shots=20_000, seed=5)
    assert low < high
    zero = aq.logical_error_rate(placed, aq.NoiseModel.uniform(0, 0, 0), shots=2_000, seed=5)
    assert zero == 0.0


def test_logical_error_rate_needs_memory_experiment():
    pytest.importorskip("pymatching")
    with pytest.raises(aq.QecxError, match="memory"):
        aq.logical_error_rate(arvak.Circuit.bell(), aq.NoiseModel.uniform(0.01, 0.01, 0.01))
    with pytest.raises(aq.QecxError):
        aq.logical_error_rate(aq.syndrome_circuit(example("steane_7_1_3.qecx")),
                              aq.NoiseModel.uniform(0.01, 0.01, 0.01), shots=0)


@pytest.mark.parametrize("name", EXAMPLES)
def test_every_example_decodes(name):
    pytest.importorskip("pymatching")
    code = example(name)
    mem = aq.syndrome_circuit(code, rounds=2)
    rate = aq.logical_error_rate(mem, aq.NoiseModel.uniform(0.0005, 0.002, 0.005), shots=3000, seed=2)
    assert 0.0 <= rate < 0.2
    assert not math.isnan(rate)


# ── Feed-forward export (Stim measurement feedback) ─────────────────────────

_FF_HEAD = 'OPENQASM 3.0;\ninclude "stdgates.inc";\nqubit[3] q;\nbit[3] c;\n'


def test_feedback_bit_condition_is_cx_rec():
    c = aq.to_stim(_FF_HEAD + "h q[0];\nc[0] = measure q[0];\nif (c[0]) { x q[1]; }\nc[1] = measure q[1];")
    assert "CX rec[-1] 1" in str(c)
    # The correction copies the random outcome: c[1] == c[0] on every shot.
    s = c.compile_sampler(seed=1).sample(1000)
    assert (s[:, 0] == s[:, 1]).all() and 300 < s[:, 0].sum() < 700


def test_feedback_negated_condition_is_pauli_plus_feedback():
    c = aq.to_stim(_FF_HEAD + "h q[0];\nc[0] = measure q[0];\nif (!c[0]) { x q[1]; }\nc[1] = measure q[1];")
    text = str(c)
    assert "CX rec[-1] 1" in text and text.index("H 1") < text.index("CX rec[-1] 1")
    s = c.compile_sampler(seed=2).sample(1000)
    assert (s[:, 0] != s[:, 1]).all()


def test_feedback_y_z_and_rec_offsets():
    src = _FF_HEAD + (
        "h q[0];\nc[0] = measure q[0];\nh q[1];\nc[1] = measure q[1];\n"
        "if (c[0]) { z q[2]; }\nif (c[0]) { y q[2]; }\nc[2] = measure q[2];")
    text = str(aq.to_stim(src))
    assert "CZ rec[-2] 2" in text and "CY rec[-2] 2" in text


def test_feedback_on_unmeasured_bit_is_static():
    # c[2] was never written: it is 0, so `if (!c[2])` always runs and `if (c[2])` never does.
    c = aq.to_stim(_FF_HEAD + "if (!c[2]) { x q[0]; }\nif (c[2]) { x q[1]; }\nc[0] = measure q[0];\nc[1] = measure q[1];")
    assert "rec" not in str(c)
    s = c.compile_sampler(seed=0).sample(100)
    assert s[:, 0].all() and not s[:, 1].any()


def test_feedback_product_of_body_gates_is_a_pauli():
    # prx(pi, pi/2) then prx(pi, 0): Z up to phase (Arvak's IQM-basis output shape).
    c = aq.to_stim(_FF_HEAD + "h q[0];\nc[0] = measure q[0];\nif (c[0]) { h q[1]; x q[1]; h q[1]; }\nc[1] = measure q[1];")
    assert "CZ rec[-1] 1" in str(c)


@pytest.mark.parametrize("body,why", [
    ("if (c[0]) { h q[1]; }", "not a Pauli"),
    ("if (c[0]) { cx q[1], q[2]; }", "only Pauli"),
    ("if (c[0]) { x q[1]; } else { z q[1]; }", "else"),
    ("if (c[0:1] == 2) { x q[1]; }", "clbits"),
    ("if (c[0]) { c[1] = measure q[1]; }", "only Pauli"),
])
def test_feedback_not_expressible_is_rejected(body, why):
    with pytest.raises(aq.QecxUnsupportedError, match=why):
        aq.to_stim(_FF_HEAD + "h q[0];\nc[0] = measure q[0];\n" + body)


def test_feedback_x_after_non_clifford_frame_is_rejected():
    # A pending rz(0.3) does not commute with a conditional X.
    src = _FF_HEAD + "h q[0];\nc[0] = measure q[0];\nrz(0.3) q[1];\nif (c[0]) { x q[1]; }\nrz(-0.3) q[1];"
    with pytest.raises(aq.QecxUnsupportedError):
        aq.to_stim(src)
    # A conditional Z commutes with it, so the frame cancels later.
    ok = src.replace("{ x q[1]; }", "{ z q[1]; }")
    assert "CZ rec[-1] 1" in str(aq.to_stim(ok))


def test_feedback_matches_aer_on_teleportation():
    """Teleport |1> with X/Z feed-forward: Stim (our export) == Aer == Arvak sim: always 1."""
    aer = pytest.importorskip("qiskit_aer")
    qasm3 = pytest.importorskip("qiskit.qasm3")
    src = ('OPENQASM 3.0;\ninclude "stdgates.inc";\nqubit[3] q;\nbit[3] c;\n'
           "x q[0];\nh q[1];\ncx q[1], q[2];\ncx q[0], q[1];\nh q[0];\n"
           "c[0] = measure q[0];\nc[1] = measure q[1];\n"
           "if (c[1]) { x q[2]; }\nif (c[0]) { z q[2]; }\nc[2] = measure q[2];")
    s = aq.to_stim(src).compile_sampler(seed=4).sample(2000)
    assert s[:, 2].all()
    counts = aer.AerSimulator(method="stabilizer", seed_simulator=4).run(
        qasm3.loads(src), shots=2000).result().get_counts()
    assert all(k[0] == "1" for k in counts)
    assert all(k[0] == "1" for k in arvak.run_sim(arvak.from_qasm(src), 500))
