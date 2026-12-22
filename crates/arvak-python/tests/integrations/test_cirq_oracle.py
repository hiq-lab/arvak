"""Oracle-based tests for the Cirq integration.

Cirq's own simulator is the reference for everything here:

* unitary circuits: ``cirq.unitary`` / ``cirq.final_state_vector`` of the
  original vs. the round-tripped (cirq -> arvak -> cirq) circuit, equal up
  to global phase;
* measured circuits: exact outcome distributions computed by Cirq (via
  ``cirq.defer_measurements`` + state vector, so mid-circuit measurement
  and reset are handled exactly) vs. Arvak's sampled distribution
  (total-variation distance against a two-sample null bound) or exact
  row-by-row equality for deterministic circuits;
* compilation: ``arvak.compile`` onto linear / grid / IQM-Garnet-like /
  heavy-hex coupling maps at optimization levels 0-3, converted back to
  Cirq, must reproduce the reference distribution exactly.

Randomised cases are seeded (and hypothesis runs ``derandomize=True``), so
the suite is deterministic apart from Arvak's shot noise, which is
bounded by generous TVD thresholds.
"""

from __future__ import annotations

import asyncio
import itertools
import math
import re
import warnings

import numpy as np
import pytest

cirq = pytest.importorskip("cirq")
sympy = pytest.importorskip("sympy")
pytest.importorskip("ply")  # cirq's QASM importer (arvak[cirq] extra)

import arvak  # noqa: E402
from arvak.integrations.cirq import (  # noqa: E402
    ArvakEngine,
    ArvakSampler,
    arvak_to_cirq,
    cirq_to_arvak,
)

try:
    from hypothesis import HealthCheck, given, settings
    from hypothesis import strategies as st
    HYPOTHESIS = True
except ImportError:  # pragma: no cover
    HYPOTHESIS = False

needs_hypothesis = pytest.mark.skipif(not HYPOTHESIS, reason="hypothesis missing")

ATOL = 1e-8
SHOTS = 4000

pytestmark = pytest.mark.filterwarnings(
    "ignore:OpenQASM 2.0 does not support global phase"
)


# ---------------------------------------------------------------------------
# Oracle helpers
# ---------------------------------------------------------------------------

def assert_unitary_equiv(c1, c2, qubits, atol=ATOL):
    def _u(c):
        c = cirq.Circuit(c)
        if not c.all_qubits():
            return np.eye(2 ** len(qubits))
        return c.unitary(qubit_order=qubits)

    u1, u2 = _u(c1), _u(c2)
    assert u1.shape == u2.shape
    assert cirq.allclose_up_to_global_phase(u1, u2, atol=atol), \
        f"unitaries differ (max |du| = {np.max(np.abs(u1 - u2)):.2e})"


def assert_state_equiv(c1, c2, qubits, atol=ATOL):
    s1 = cirq.final_state_vector(c1, qubit_order=qubits, dtype=np.complex128)
    s2 = cirq.final_state_vector(c2, qubit_order=qubits, dtype=np.complex128)
    assert cirq.allclose_up_to_global_phase(s1, s2, atol=atol)


def roundtrip(circuit, qubits):
    return arvak_to_cirq(cirq_to_arvak(circuit, qubits=qubits), qubits=qubits)


def exact_distribution(circuit, keys):
    """Exact distribution over the concatenated bits of ``keys``.

    Uses deferred measurement, so mid-circuit measurements, classical
    control and resets are modelled exactly by Cirq.
    """
    circuit = cirq.Circuit(circuit)
    deferred = cirq.defer_measurements(circuit)
    meas = [op for op in deferred.all_operations() if cirq.is_measurement(op)]
    by_key = {}
    for op in meas:
        by_key[cirq.measurement_key_name(op)] = op
    unitary_part = cirq.Circuit(
        op for op in deferred.all_operations() if not cirq.is_measurement(op)
    )
    all_q = sorted(deferred.all_qubits())
    if not unitary_part.all_qubits():
        diag = np.zeros(2 ** len(all_q))
        diag[0] = 1
    elif cirq.has_unitary(unitary_part):
        psi = cirq.final_state_vector(
            unitary_part, qubit_order=all_q, dtype=np.complex128
        )
        diag = np.abs(psi) ** 2
    else:  # resets etc.
        rho = cirq.final_density_matrix(
            unitary_part, qubit_order=all_q, dtype=np.complex128
        )
        diag = np.real(np.diag(rho))
    probs = diag.reshape([2] * len(all_q))
    measured, flips = [], []
    for key in keys:
        op = by_key[key]
        measured.extend(op.qubits)
        flips.extend(op.gate.full_invert_mask())
    idx = [all_q.index(q) for q in measured]
    assert len(set(idx)) == len(idx)
    others = tuple(i for i in range(len(all_q)) if i not in idx)
    marg = probs.sum(axis=others) if others else probs
    order = sorted(idx)
    marg = np.transpose(marg, [order.index(i) for i in idx])
    for axis, f in enumerate(flips):
        if f:
            marg = np.flip(marg, axis=axis)
    out = {}
    for bits in itertools.product((0, 1), repeat=len(idx)):
        p = float(marg[bits])
        if p > 1e-12:
            out[''.join(map(str, bits))] = p
    return out


def empirical_distribution(result, keys):
    cols = np.concatenate([result.measurements[k] for k in keys], axis=1)
    out = {}
    for row in cols:
        s = ''.join(str(int(b)) for b in row)
        out[s] = out.get(s, 0) + 1
    n = len(cols)
    return {k: v / n for k, v in out.items()}


def tvd(p, q):
    return 0.5 * sum(abs(p.get(k, 0.0) - q.get(k, 0.0)) for k in set(p) | set(q))


def tvd_threshold(support, shots=SHOTS):
    # One-sample null E[TVD] <= sqrt(K / (2 pi N)); generous 3x + floor.
    return max(0.05, 3.0 * math.sqrt(max(support, 1) / (2 * math.pi * shots)))


def assert_dist_close(empirical, exact, shots=SHOTS):
    d = tvd(empirical, exact)
    thr = tvd_threshold(len(exact), shots)
    assert d < thr, f"TVD {d:.3f} >= {thr:.3f}\n emp={empirical}\n exact={exact}"


# ---------------------------------------------------------------------------
# Gate catalogue
# ---------------------------------------------------------------------------

def _rand_angle(rng):
    return float(rng.uniform(-2 * np.pi, 2 * np.pi))


def _rand_exp(rng):
    return float(rng.uniform(-2, 2))


ONE_Q_FIXED = [cirq.H, cirq.X, cirq.Y, cirq.Z, cirq.S, cirq.S ** -1,
               cirq.T, cirq.T ** -1, cirq.I, cirq.X ** 0.5, cirq.X ** -0.5,
               cirq.Y ** 0.5]
TWO_Q_FIXED = [cirq.CNOT, cirq.CZ, cirq.SWAP, cirq.ISWAP, cirq.ISWAP ** -1,
               cirq.SQRT_ISWAP, cirq.SQRT_ISWAP_INV, cirq.CX ** 0.5]
THREE_Q_FIXED = [cirq.CCX, cirq.CCZ, cirq.CSWAP]


def one_q_parametric(rng):
    return [
        cirq.rx(_rand_angle(rng)), cirq.ry(_rand_angle(rng)),
        cirq.rz(_rand_angle(rng)),
        cirq.XPowGate(exponent=_rand_exp(rng), global_shift=rng.uniform(-1, 1)),
        cirq.YPowGate(exponent=_rand_exp(rng), global_shift=rng.uniform(-1, 1)),
        cirq.ZPowGate(exponent=_rand_exp(rng), global_shift=rng.uniform(-1, 1)),
        cirq.HPowGate(exponent=_rand_exp(rng)),
        cirq.PhasedXPowGate(phase_exponent=_rand_exp(rng), exponent=_rand_exp(rng)),
        cirq.PhasedXZGate(x_exponent=_rand_exp(rng), z_exponent=_rand_exp(rng),
                          axis_phase_exponent=_rand_exp(rng)),
        cirq.MatrixGate(cirq.testing.random_unitary(2, random_state=rng)),
    ]


def two_q_parametric(rng):
    return [
        cirq.CZPowGate(exponent=_rand_exp(rng)),
        cirq.CXPowGate(exponent=_rand_exp(rng)),
        cirq.SwapPowGate(exponent=_rand_exp(rng)),
        cirq.ISwapPowGate(exponent=_rand_exp(rng)),
        cirq.XXPowGate(exponent=_rand_exp(rng)),
        cirq.YYPowGate(exponent=_rand_exp(rng)),
        cirq.ZZPowGate(exponent=_rand_exp(rng)),
        cirq.FSimGate(theta=_rand_angle(rng), phi=_rand_angle(rng)),
        cirq.PhasedISwapPowGate(phase_exponent=_rand_exp(rng), exponent=_rand_exp(rng)),
        cirq.PhasedFSimGate(*(rng.uniform(-np.pi, np.pi, size=5))),
        cirq.MatrixGate(cirq.testing.random_unitary(4, random_state=rng)),
        cirq.rz(_rand_angle(rng)).controlled(),
        cirq.H.controlled(),
        cirq.Y.controlled(),
    ]


def _check_gate(gate, n_extra=0, seed=0):
    rng = np.random.RandomState(seed)
    nq = cirq.num_qubits(gate) + n_extra
    qubits = cirq.LineQubit.range(nq)
    # Dress the gate in random 1q unitaries so we compare a generic unitary
    # (a bare diagonal gate would hide basis/ordering errors).
    pre = [cirq.MatrixGate(cirq.testing.random_unitary(2, random_state=rng))(q)
           for q in qubits]
    perm = list(rng.permutation(nq))[:cirq.num_qubits(gate)]
    c = cirq.Circuit(pre, gate.on(*[qubits[i] for i in perm]))
    assert_unitary_equiv(c, roundtrip(c, qubits), qubits)


# ---------------------------------------------------------------------------
# Gate-level unitary round trips
# ---------------------------------------------------------------------------

class TestGateRoundTrip:
    """cirq -> arvak -> cirq preserves every gate's unitary."""

    @pytest.mark.parametrize("gate", ONE_Q_FIXED + TWO_Q_FIXED + THREE_Q_FIXED,
                             ids=str)
    def test_fixed_gates(self, gate):
        _check_gate(gate, n_extra=1)

    @pytest.mark.parametrize("seed", range(8))
    @pytest.mark.parametrize("idx", range(10))
    def test_one_qubit_parametric(self, idx, seed):
        rng = np.random.RandomState(1000 * idx + seed)
        _check_gate(one_q_parametric(rng)[idx], n_extra=1, seed=seed)

    @pytest.mark.parametrize("seed", range(6))
    @pytest.mark.parametrize("idx", range(14))
    def test_two_qubit_parametric(self, idx, seed):
        rng = np.random.RandomState(2000 * idx + seed)
        _check_gate(two_q_parametric(rng)[idx], n_extra=1, seed=seed)

    @pytest.mark.parametrize("exponent", [0.0, 1.0, -1.0, 0.5, -0.5, 0.25,
                                          1 / 3, 1.5, 2.0, 3.7, -7.25, 1e-9])
    @pytest.mark.parametrize("base", [cirq.X, cirq.Y, cirq.Z, cirq.H, cirq.CNOT,
                                      cirq.CZ, cirq.SWAP, cirq.ISWAP, cirq.XX,
                                      cirq.YY, cirq.ZZ, cirq.CCX, cirq.CCZ],
                             ids=str)
    def test_pow_gates_edge_exponents(self, base, exponent):
        _check_gate(base ** exponent, n_extra=0)

    @pytest.mark.parametrize("n_controls", [1, 2, 3, 4])
    @pytest.mark.parametrize("seed", range(3))
    def test_multi_controlled(self, n_controls, seed):
        rng = np.random.RandomState(seed + 10 * n_controls)
        targets = [cirq.X, cirq.Z, cirq.H, cirq.rx(_rand_angle(rng)),
                   cirq.XPowGate(exponent=_rand_exp(rng)),
                   cirq.MatrixGate(cirq.testing.random_unitary(2, random_state=rng))]
        for t in targets:
            cv = tuple(int(b) for b in rng.randint(0, 2, size=n_controls))
            _check_gate(t.controlled(n_controls, control_values=cv), seed=seed)

    def test_controlled_by_mixed_control_values(self):
        q = cirq.LineQubit.range(4)
        op = cirq.Y(q[3]).controlled_by(q[0], q[2], q[1], control_values=[0, 1, 0])
        c = cirq.Circuit(cirq.H.on_each(*q), op)
        assert_unitary_equiv(c, roundtrip(c, q), q)

    def test_global_phase_operation_ignored_up_to_phase(self):
        q = cirq.LineQubit.range(1)
        c = cirq.Circuit(cirq.H(q[0]), cirq.global_phase_operation(1j))
        assert_unitary_equiv(c, roundtrip(c, q), q)

    def test_circuit_operation_is_flattened(self):
        q = cirq.LineQubit.range(2)
        sub = cirq.FrozenCircuit(cirq.H(q[0]), cirq.CNOT(q[0], q[1]),
                                 cirq.rz(0.3)(q[1]))
        c = cirq.Circuit(cirq.CircuitOperation(sub, repetitions=3))
        assert_unitary_equiv(c, roundtrip(c, q), q)

    def test_angle_precision_deep_circuit(self):
        """200 rotations must round-trip at 1e-10 (cirq.qasm's default
        10-digit precision would lose ~1e-8 here)."""
        rng = np.random.RandomState(7)
        q = cirq.LineQubit.range(2)
        ops = []
        for _ in range(100):
            ops.append(cirq.rx(rng.uniform(0, 7))(q[0]))
            ops.append(cirq.ZZPowGate(exponent=rng.uniform(-1, 1))(*q))
        c = cirq.Circuit(ops)
        assert_unitary_equiv(c, roundtrip(c, q), q, atol=1e-10)


# ---------------------------------------------------------------------------
# Random circuits
# ---------------------------------------------------------------------------

RANDOM_DOMAIN = {
    cirq.H: 1, cirq.X: 1, cirq.Y: 1, cirq.Z: 1, cirq.S: 1, cirq.T: 1,
    cirq.X ** 0.37: 1, cirq.Y ** -0.61: 1, cirq.rz(1.234): 1,
    cirq.CNOT: 2, cirq.CZ: 2, cirq.SWAP: 2, cirq.ISWAP: 2,
    cirq.CZ ** 0.41: 2, cirq.XX ** 0.3: 2, cirq.FSimGate(0.3, 1.1): 2,
    cirq.CCX: 3, cirq.CSWAP: 3,
}


class TestRandomCircuits:

    @pytest.mark.parametrize("seed", range(40))
    def test_random_unitary_roundtrip(self, seed):
        rng = np.random.RandomState(seed)
        n = int(rng.randint(1, 7))
        domain = {g: k for g, k in RANDOM_DOMAIN.items() if k <= n}
        c = cirq.testing.random_circuit(
            qubits=cirq.LineQubit.range(n), n_moments=int(rng.randint(1, 15)), op_density=0.8,
            gate_domain=domain, random_state=seed,
        )
        q = sorted(c.all_qubits()) or cirq.LineQubit.range(n)
        assert_unitary_equiv(c, roundtrip(c, q), q)

    @needs_hypothesis
    @settings(max_examples=80, deadline=None, derandomize=True,
              suppress_health_check=list(HealthCheck))
    @given(st.data())
    def test_hypothesis_roundtrip(self, data):
        n = data.draw(st.integers(1, 5))
        q = cirq.LineQubit.range(n)
        ops = []
        for _ in range(data.draw(st.integers(0, 12))):
            kind = data.draw(st.sampled_from(["1q", "2q", "3q"]))
            if kind == "3q" and n < 3 or kind == "2q" and n < 2:
                kind = "1q"
            exp = data.draw(st.floats(-4, 4, allow_nan=False))
            shift = data.draw(st.floats(-1, 1, allow_nan=False))
            if kind == "1q":
                g = data.draw(st.sampled_from([cirq.XPowGate, cirq.YPowGate,
                                               cirq.ZPowGate, cirq.HPowGate]))
                gate = g(exponent=exp) if g is cirq.HPowGate else \
                    g(exponent=exp, global_shift=shift)
            elif kind == "2q":
                g = data.draw(st.sampled_from([cirq.CXPowGate, cirq.CZPowGate,
                                               cirq.SwapPowGate, cirq.ISwapPowGate,
                                               cirq.XXPowGate, cirq.ZZPowGate]))
                gate = g(exponent=exp)
            else:
                gate = data.draw(st.sampled_from([cirq.CCX, cirq.CCZ, cirq.CSWAP]))
            idx = data.draw(st.permutations(range(n)))[:cirq.num_qubits(gate)]
            ops.append(gate.on(*[q[i] for i in idx]))
        c = cirq.Circuit(ops)
        assert_unitary_equiv(c, roundtrip(c, q), q)

    @pytest.mark.parametrize("n", [11, 14])
    def test_wide_circuit_state_roundtrip(self, n):
        """Wide circuits (>10 qubits: NamedQubit q_10 vs q_2 ordering)."""
        c = cirq.testing.random_circuit(
            qubits=cirq.LineQubit.range(n), n_moments=6, op_density=0.9,
            gate_domain={cirq.H: 1, cirq.T: 1, cirq.X ** 0.3: 1,
                         cirq.CNOT: 2, cirq.CZ ** 0.7: 2},
            random_state=n,
        )
        q = cirq.LineQubit.range(n)
        assert_state_equiv(c, roundtrip(c, q), q)

    def test_default_qubit_order_without_qubits_arg(self):
        """Without qubits=, sorted(all_qubits()) maps to q_0..q_{n-1}."""
        q = [cirq.GridQubit(2, 1), cirq.GridQubit(0, 3), cirq.GridQubit(1, 0)]
        c = cirq.Circuit(cirq.H(q[0]), cirq.CNOT(q[0], q[1]), cirq.ry(0.4)(q[2]),
                         cirq.CZ(q[2], q[0]))
        back = arvak_to_cirq(cirq_to_arvak(c))
        named = [cirq.NamedQubit(f"q_{i}") for i in range(3)]
        mapping = dict(zip(sorted(q), named))
        assert_unitary_equiv(c.transform_qubits(mapping), back, named)


# ---------------------------------------------------------------------------
# Converter API details
# ---------------------------------------------------------------------------

class TestConverterAPI:

    @pytest.mark.parametrize("qubits", [
        cirq.LineQubit.range(3),
        [cirq.GridQubit(0, 0), cirq.GridQubit(0, 1), cirq.GridQubit(1, 0)],
        [cirq.NamedQubit("alice"), cirq.NamedQubit("bob"), cirq.NamedQubit("carol")],
    ], ids=["line", "grid", "named"])
    def test_qubits_roundtrip_identity(self, qubits):
        c = cirq.Circuit(cirq.H(qubits[0]), cirq.CNOT(qubits[0], qubits[2]),
                         cirq.rx(0.2)(qubits[1]))
        back = roundtrip(c, qubits)
        assert back.all_qubits() == c.all_qubits()
        assert_unitary_equiv(c, back, qubits)

    def test_qubits_arg_keeps_idle_qubits(self):
        q = cirq.LineQubit.range(5)
        a = cirq_to_arvak(cirq.Circuit(cirq.X(q[3])), qubits=q)
        assert a.num_qubits == 5

    def test_qubits_arg_custom_order(self):
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.X(q[0]), cirq.measure(*q, key='m'))
        # q[1] is Arvak qubit 0
        a = cirq_to_arvak(c, qubits=[q[1], q[0]])
        assert arvak.run_sim(a, 10) == {"01": 10}  # c[0] <- q0 (=1)

    def test_qubits_arg_missing_qubit_rejected(self):
        q = cirq.LineQubit.range(3)
        with pytest.raises(ValueError, match="cover"):
            cirq_to_arvak(cirq.Circuit(cirq.CNOT(q[0], q[2])), qubits=q[:2])

    def test_qubits_arg_duplicate_rejected(self):
        q = cirq.LineQubit.range(2)
        with pytest.raises(ValueError, match="duplicate"):
            cirq_to_arvak(cirq.Circuit(cirq.X(q[0])), qubits=[q[0], q[0]])

    def test_arvak_to_cirq_too_few_qubits_rejected(self):
        with pytest.raises(ValueError, match="qubits"):
            arvak_to_cirq(arvak.Circuit.ghz(3), qubits=cirq.LineQubit.range(2))

    def test_unresolved_parameters_rejected(self):
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.rx(sympy.Symbol("theta"))(q))
        with pytest.raises(ValueError, match="theta"):
            cirq_to_arvak(c)

    def test_empty_circuit(self):
        assert cirq_to_arvak(cirq.Circuit()).num_qubits == 0
        assert cirq_to_arvak(cirq.Circuit(), qubits=cirq.LineQubit.range(2)).num_qubits == 2
        assert len(arvak_to_cirq(arvak.Circuit("e", 2))) == 0

    def test_single_qubit_circuit(self):
        q = cirq.LineQubit.range(1)
        c = cirq.Circuit(cirq.H(q[0]), cirq.T(q[0]), cirq.rx(0.123)(q[0]))
        assert_unitary_equiv(c, roundtrip(c, q), q)

    def test_noise_channel_rejected_clearly(self):
        q = cirq.LineQubit(0)
        with pytest.raises(ValueError, match="QASM"):
            cirq_to_arvak(cirq.Circuit(cirq.depolarize(0.1)(q)))

    def test_qutrit_rejected(self):
        with pytest.raises(ValueError):
            cirq_to_arvak(cirq.Circuit(cirq.measure(cirq.LineQid(0, dimension=3))))

    def test_measurement_round_trip_keys_per_clbit(self):
        q = cirq.LineQubit.range(3)
        c = cirq.Circuit(cirq.X(q[1]), cirq.measure(q[2], q[1], key='m'))
        back = arvak_to_cirq(cirq_to_arvak(c), qubits=q)
        # one key per classical bit, in creg order
        assert cirq.measurement_key_names(back) == {'c_0', 'c_1'}
        res = cirq.Simulator().run(back, repetitions=5)
        assert res.measurements['c_0'].ravel().tolist() == [0] * 5  # q2
        assert res.measurements['c_1'].ravel().tolist() == [1] * 5  # q1

    def test_mid_circuit_measure_and_reset_roundtrip(self):
        """Non-unitary structure survives the round trip (checked exactly
        with Cirq's deferred-measurement oracle)."""
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(
            cirq.H(q[0]), cirq.measure(q[0], key='a'),
            cirq.CNOT(q[0], q[1]), cirq.reset(q[0]), cirq.X(q[0]) ** 0.3,
            cirq.measure(q[0], key='b'), cirq.measure(q[1], key='c'),
        )
        back = arvak_to_cirq(cirq_to_arvak(c), qubits=q)
        # Arvak flattens cirq's per-key cregs into one register in cirq's
        # creg *declaration* order (which is not the key order).
        creg_order = re.findall(r'creg m_(\w+)\[', cirq.qasm(c))
        ref = exact_distribution(c, creg_order)
        got = exact_distribution(back, ['c_0', 'c_1', 'c_2'])
        assert ref.keys() == got.keys()
        for k in ref:
            assert abs(ref[k] - got[k]) < 1e-9


# ---------------------------------------------------------------------------
# Arvak-native circuits -> Cirq (Cirq gates as reference)
# ---------------------------------------------------------------------------

def _arvak_native_cases():
    a = 0.7311
    b = -1.234
    g = 2.468
    return {
        'h': (lambda c: c.h(0), lambda q: cirq.H(q[0])),
        'x': (lambda c: c.x(0), lambda q: cirq.X(q[0])),
        'y': (lambda c: c.y(0), lambda q: cirq.Y(q[0])),
        'z': (lambda c: c.z(0), lambda q: cirq.Z(q[0])),
        's': (lambda c: c.s(0), lambda q: cirq.S(q[0])),
        'sdg': (lambda c: c.sdg(0), lambda q: cirq.S(q[0]) ** -1),
        't': (lambda c: c.t(0), lambda q: cirq.T(q[0])),
        'tdg': (lambda c: c.tdg(0), lambda q: cirq.T(q[0]) ** -1),
        'sx': (lambda c: c.sx(0), lambda q: cirq.X(q[0]) ** 0.5),
        'rx': (lambda c: c.rx(a, 0), lambda q: cirq.rx(a)(q[0])),
        'ry': (lambda c: c.ry(a, 0), lambda q: cirq.ry(a)(q[0])),
        'rz': (lambda c: c.rz(a, 0), lambda q: cirq.rz(a)(q[0])),
        'p': (lambda c: c.p(a, 0), lambda q: cirq.ZPowGate(exponent=a / np.pi)(q[0])),
        'u': (lambda c: c.u(a, b, g, 0),
              lambda q: [cirq.rz(g)(q[0]), cirq.ry(a)(q[0]), cirq.rz(b)(q[0])]),
        'prx': (lambda c: c.prx(a, b, 0),
                lambda q: [cirq.rz(-b)(q[0]), cirq.rx(a)(q[0]), cirq.rz(b)(q[0])]),
        'cx': (lambda c: c.cx(0, 1), lambda q: cirq.CNOT(q[0], q[1])),
        'cx_rev': (lambda c: c.cx(1, 0), lambda q: cirq.CNOT(q[1], q[0])),
        'cy': (lambda c: c.cy(0, 1), lambda q: cirq.Y.controlled()(q[0], q[1])),
        'cz': (lambda c: c.cz(0, 1), lambda q: cirq.CZ(q[0], q[1])),
        'cp': (lambda c: c.cp(a, 0, 1),
               lambda q: cirq.CZPowGate(exponent=a / np.pi)(q[0], q[1])),
        'crz': (lambda c: c.crz(a, 0, 1), lambda q: cirq.rz(a).controlled()(q[0], q[1])),
        'swap': (lambda c: c.swap(0, 1), lambda q: cirq.SWAP(q[0], q[1])),
        'iswap': (lambda c: c.iswap(0, 1), lambda q: cirq.ISWAP(q[0], q[1])),
        'ccx': (lambda c: c.ccx(0, 1, 2), lambda q: cirq.CCX(q[0], q[1], q[2])),
        'ccx_perm': (lambda c: c.ccx(2, 0, 1), lambda q: cirq.CCX(q[2], q[0], q[1])),
        'cswap': (lambda c: c.cswap(0, 1, 2), lambda q: cirq.CSWAP(q[0], q[1], q[2])),
        'barrier': (lambda c: (c.h(0), c.barrier_all(), c.cx(0, 2)),
                    lambda q: [cirq.H(q[0]), cirq.CNOT(q[0], q[2])]),
        'delay': (lambda c: (c.delay(0, 100), c.x(0)), lambda q: cirq.X(q[0])),
    }


class TestArvakNativeToCirq:

    @pytest.mark.parametrize("name", list(_arvak_native_cases()))
    def test_native_gate_matches_cirq(self, name):
        build, ref = _arvak_native_cases()[name]
        a = arvak.Circuit("t", 3)
        # generic input state so diagonal gates are not trivially equal
        for i, (th, ph) in enumerate([(0.3, 0.1), (1.1, -0.4), (2.0, 0.9)]):
            a.ry(th, i)
            a.rz(ph, i)
        build(a)
        q = cirq.LineQubit.range(3)
        expected = cirq.Circuit(
            [[cirq.ry(th)(q[i]), cirq.rz(ph)(q[i])]
             for i, (th, ph) in enumerate([(0.3, 0.1), (1.1, -0.4), (2.0, 0.9)])],
            ref(q),
        )
        assert_unitary_equiv(expected, arvak_to_cirq(a, qubits=q), q)

    def test_ghz_builtin(self):
        q = cirq.LineQubit.range(4)
        back = arvak_to_cirq(arvak.Circuit.ghz(4), qubits=q)
        keys = sorted(cirq.measurement_key_names(back), key=lambda k: int(k[2:]))
        dist = exact_distribution(back, keys) if keys else None
        if dist is None:
            psi = cirq.final_state_vector(back, qubit_order=q)
            assert abs(abs(psi[0]) ** 2 - 0.5) < 1e-9
            assert abs(abs(psi[-1]) ** 2 - 0.5) < 1e-9
        else:
            assert set(dist) == {'0000', '1111'}

    def test_clbit_order_and_register(self):
        a = arvak.Circuit("t", num_qubits=3, num_clbits=3)
        a.x(0)
        a.x(2)
        a.measure(0, 2)
        a.measure(1, 0)
        a.measure(2, 1)
        back = arvak_to_cirq(a, qubits=cirq.LineQubit.range(3))
        res = cirq.Simulator().run(back, repetitions=3)
        assert res.measurements['c_0'].ravel().tolist() == [0, 0, 0]
        assert res.measurements['c_1'].ravel().tolist() == [1, 1, 1]
        assert res.measurements['c_2'].ravel().tolist() == [1, 1, 1]
        # Arvak's own sim: bitstring c2 c1 c0
        assert arvak.run_sim(a, 5) == {'110': 5}


# ---------------------------------------------------------------------------
# ArvakSampler vs cirq.Simulator
# ---------------------------------------------------------------------------

def _qubit_family(kind, n):
    if kind == "line":
        return cirq.LineQubit.range(n)
    if kind == "grid":
        return [cirq.GridQubit(i % 3, i // 3) for i in range(n)]
    # names chosen so lexical and natural order differ
    return [cirq.NamedQubit(f"n{i * 7 % 13}") for i in range(n)]


class TestSamplerBitOrder:
    """Deterministic basis-state circuits: every shot must equal Cirq's."""

    @pytest.mark.parametrize("kind", ["line", "grid", "named"])
    @pytest.mark.parametrize("seed", range(15))
    def test_random_key_partitions_exact(self, kind, seed):
        rng = np.random.RandomState(seed)
        n = int(rng.randint(1, 11))
        q = _qubit_family(kind, n)
        ones = [qq for qq in q if rng.rand() < 0.5]
        measured = list(rng.permutation(n))
        n_keys = int(rng.randint(1, len(measured) + 1))
        cuts = sorted(rng.choice(range(1, len(measured)), size=n_keys - 1,
                                 replace=False)) if n_keys > 1 else []
        groups = np.split(np.array(measured), cuts)
        ops = [cirq.X(qq) for qq in ones]
        meas = []
        for k, grp in enumerate(groups):
            inv = tuple(bool(b) for b in rng.randint(0, 2, size=len(grp)))
            meas.append(cirq.measure(*[q[i] for i in grp], key=f"k{k}",
                                     invert_mask=inv))
        c = cirq.Circuit(ops, cirq.Moment(meas))
        got = ArvakSampler(seed=seed).run(c, repetitions=7)
        ref = cirq.Simulator(seed=seed).run(c, repetitions=7)
        assert set(got.measurements) == set(ref.measurements)
        for key in ref.measurements:
            np.testing.assert_array_equal(got.measurements[key],
                                          ref.measurements[key], err_msg=key)

    def test_invert_mask(self):
        q = cirq.LineQubit.range(3)
        c = cirq.Circuit(cirq.X(q[1]),
                         cirq.measure(*q, key='m', invert_mask=(True, True)))
        got = ArvakSampler().run(c, repetitions=10)
        assert got.measurements['m'].tolist() == [[1, 0, 0]] * 10

    def test_invert_mask_on_superposition(self):
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.ry(0.8)(q[0]), cirq.CNOT(*q),
                         cirq.measure(*q, key='m', invert_mask=(False, True)))
        got = ArvakSampler(seed=1).run(c, repetitions=SHOTS)
        assert_dist_close(empirical_distribution(got, ['m']),
                          exact_distribution(c, ['m']))

    def test_reversed_qubit_order_in_key(self):
        q = cirq.LineQubit.range(3)
        c = cirq.Circuit(cirq.X(q[0]), cirq.measure(q[2], q[0], q[1], key='m'))
        got = ArvakSampler().run(c, repetitions=3)
        assert got.measurements['m'].tolist() == [[0, 1, 0]] * 3

    def test_unmeasured_qubits_ignored(self):
        q = cirq.LineQubit.range(4)
        c = cirq.Circuit(cirq.X.on_each(*q), cirq.measure(q[2], key='m'))
        assert ArvakSampler().run(c, repetitions=4).measurements['m'].tolist() == [[1]] * 4

    def test_many_keys_more_than_ten_cregs(self):
        q = cirq.LineQubit.range(12)
        c = cirq.Circuit([cirq.X(q[i]) for i in (0, 3, 4, 10)],
                         [cirq.measure(qq, key=f"b{i}") for i, qq in enumerate(q)])
        got = ArvakSampler().run(c, repetitions=2)
        for i in range(12):
            assert got.measurements[f"b{i}"].tolist() == [[int(i in (0, 3, 4, 10))]] * 2

    def test_key_names_needing_sanitisation(self):
        q = cirq.LineQubit.range(3)
        c = cirq.Circuit(cirq.X(q[0]), cirq.X(q[2]),
                         cirq.measure(q[0], key='a-b'),
                         cirq.measure(q[1], key='a_b'),
                         cirq.measure(q[2], key='résumé.1'))
        got = ArvakSampler().run(c, repetitions=2)
        ref = cirq.Simulator().run(c, repetitions=2)
        for key in ref.measurements:
            np.testing.assert_array_equal(got.measurements[key], ref.measurements[key])

    def test_wide_ghz_18_qubits(self):
        q = cirq.LineQubit.range(18)
        c = cirq.Circuit(cirq.H(q[0]), [cirq.CNOT(q[i], q[i + 1]) for i in range(17)],
                         cirq.measure(*q, key='m'))
        m = ArvakSampler().run(c, repetitions=200).measurements['m']
        assert set(map(tuple, m.tolist())) <= {(0,) * 18, (1,) * 18}
        assert 0 < m[:, 0].sum() < 200

    def test_reset_before_measurement(self):
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.X.on_each(*q), cirq.reset(q[0]), cirq.measure(*q, key='m'))
        assert ArvakSampler().run(c, repetitions=5).measurements['m'].tolist() == [[0, 1]] * 5

    def test_measurement_inside_circuit_operation(self):
        q = cirq.LineQubit.range(2)
        sub = cirq.FrozenCircuit(cirq.X(q[1]), cirq.measure(*q, key='inner'))
        c = cirq.Circuit(cirq.CircuitOperation(sub))
        got = ArvakSampler().run(c, repetitions=3)
        ref = cirq.Simulator().run(c, repetitions=3)
        assert set(got.measurements) == set(ref.measurements)
        for key in ref.measurements:
            np.testing.assert_array_equal(got.measurements[key], ref.measurements[key])


class TestSamplerDistributions:

    @pytest.mark.parametrize("seed", range(20))
    def test_random_circuit_distribution(self, seed):
        rng = np.random.RandomState(100 + seed)
        n = int(rng.randint(1, 6))
        domain = {g: k for g, k in RANDOM_DOMAIN.items() if k <= n}
        c = cirq.testing.random_circuit(
            qubits=cirq.LineQubit.range(n), n_moments=int(rng.randint(2, 12)), op_density=0.8,
            gate_domain=domain, random_state=seed,
        )
        q = cirq.LineQubit.range(n)
        c.append(cirq.measure(*q, key='m'))
        got = ArvakSampler(seed=seed).run(c, repetitions=SHOTS)
        assert got.measurements['m'].shape == (SHOTS, n)
        assert_dist_close(empirical_distribution(got, ['m']),
                          exact_distribution(c, ['m']))

    @pytest.mark.parametrize("seed", range(5))
    def test_two_keys_joint_distribution(self, seed):
        """Correlations across keys must be kept shot-by-shot."""
        rng = np.random.RandomState(seed)
        q = cirq.LineQubit.range(3)
        c = cirq.Circuit(cirq.ry(rng.uniform(0, np.pi))(q[0]),
                         cirq.CNOT(q[0], q[1]), cirq.ry(rng.uniform(0, np.pi))(q[2]),
                         cirq.CZ(q[1], q[2]), cirq.H(q[2]),
                         cirq.measure(q[2], q[0], key='x'), cirq.measure(q[1], key='y'))
        got = ArvakSampler(seed=seed).run(c, repetitions=SHOTS)
        assert_dist_close(empirical_distribution(got, ['x', 'y']),
                          exact_distribution(c, ['x', 'y']))


class TestSamplerAPI:

    def test_is_sampler_and_engine(self):
        assert isinstance(ArvakSampler(), cirq.Sampler)
        assert isinstance(ArvakEngine().get_sampler("any"), ArvakSampler)
        assert "sim" in repr(ArvakSampler())

    def test_result_dtype_and_shape_match_cirq(self):
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.measure(*q, key='m'))
        got = ArvakSampler().run(c, repetitions=3)
        ref = cirq.Simulator().run(c, repetitions=3)
        assert got.measurements['m'].dtype == ref.measurements['m'].dtype
        assert got.measurements['m'].shape == ref.measurements['m'].shape
        assert got.records['m'].shape == ref.records['m'].shape

    def test_zero_repetitions(self):
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.H(q[0]), cirq.measure(*q, key='m'))
        got = ArvakSampler().run(c, repetitions=0)
        ref = cirq.Simulator().run(c, repetitions=0)
        assert got.measurements['m'].shape == ref.measurements['m'].shape == (0, 2)
        assert got.repetitions == 0

    def test_negative_repetitions(self):
        c = cirq.Circuit(cirq.measure(cirq.LineQubit(0), key='m'))
        with pytest.raises(ValueError, match="repetitions"):
            ArvakSampler().run(c, repetitions=-1)

    def test_non_integer_repetitions(self):
        c = cirq.Circuit(cirq.measure(cirq.LineQubit(0), key='m'))
        with pytest.raises(TypeError, match="repetitions"):
            ArvakSampler().run(c, repetitions=2.5)

    def test_numpy_integer_repetitions(self):
        c = cirq.Circuit(cirq.measure(cirq.LineQubit(0), key='m'))
        assert ArvakSampler().run(c, repetitions=np.int64(4)).repetitions == 4

    def test_unresolved_parameter_message(self):
        c = cirq.Circuit(cirq.rx(sympy.Symbol('alpha'))(cirq.LineQubit(0)),
                         cirq.measure(cirq.LineQubit(0), key='m'))
        with pytest.raises(ValueError, match="alpha"):
            ArvakSampler().run(c, repetitions=2)

    def test_partially_resolved_parameter_message(self):
        a, b = sympy.symbols('a b')
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.rx(a)(q), cirq.rz(b)(q), cirq.measure(q, key='m'))
        with pytest.raises(ValueError, match="'b'"):
            ArvakSampler().run(c, {'a': 0.1}, repetitions=2)

    def test_shots_are_shuffled(self):
        """Counts are expanded in random order (not grouped by outcome)."""
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.H(q), cirq.measure(q, key='m'))
        rows = ArvakSampler(seed=3).run(c, repetitions=400).measurements['m'].ravel()
        assert 0 < rows.sum() < 400
        # a grouped expansion has exactly one 0/1 transition
        assert np.count_nonzero(np.diff(rows)) > 10

    @pytest.mark.parametrize("seed", [None, 5, np.random.RandomState(5),
                                      np.random.default_rng(5)],
                             ids=["none", "int", "RandomState", "Generator"])
    def test_seed_types(self, seed):
        s = ArvakSampler(seed=seed)
        c = cirq.Circuit(cirq.measure(cirq.LineQubit(0), key='m'))
        with warnings.catch_warnings():
            warnings.simplefilter("error", DeprecationWarning)
            assert s.run(c, repetitions=3).measurements['m'].tolist() == [[0]] * 3

    def test_run_sweep_linspace_pow_exponent(self):
        t = sympy.Symbol('t')
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.X(q) ** t, cirq.measure(q, key='m'))
        sweep = cirq.Linspace(t, 0, 1, 5)
        results = ArvakSampler(seed=0).run_sweep(c, sweep, repetitions=SHOTS)
        assert len(results) == 5
        for res, resolver in zip(results, cirq.to_resolvers(sweep)):
            assert res.params == resolver
            tv = resolver.value_of(t)
            p1 = math.sin(math.pi * tv / 2) ** 2
            assert abs(res.measurements['m'].mean() - p1) < 0.05

    def test_run_sweep_sympy_expression_and_product(self):
        a, b = sympy.symbols('a b')
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.rx(2 * a + b)(q[0]), cirq.ZZ(*q) ** (a * b),
                         cirq.Y(q[1]) ** (b / 2), cirq.measure(*q, key='m'))
        sweep = cirq.Product(cirq.Points('a', [0.0, 0.4]), cirq.Points('b', [0.3, 1.0]))
        results = ArvakSampler(seed=1).run_sweep(c, sweep, repetitions=SHOTS)
        assert len(results) == 4
        for res in results:
            resolved = cirq.resolve_parameters(c, res.params)
            assert_dist_close(empirical_distribution(res, ['m']),
                              exact_distribution(resolved, ['m']))

    def test_run_sweep_zip_and_dict_list(self):
        t = sympy.Symbol('t')
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.X(q) ** t, cirq.measure(q, key='m'))
        res = ArvakSampler().run_sweep(c, [{'t': 0}, {'t': 1}], repetitions=10)
        assert [r.measurements['m'].sum() for r in res] == [0, 10]
        res = ArvakSampler().run_sweep(
            c, cirq.Zip(cirq.Points('t', [1, 0, 1])), repetitions=4)
        assert [r.measurements['m'].sum() for r in res] == [4, 0, 4]

    def test_run_sweep_none_params(self):
        c = cirq.Circuit(cirq.X(cirq.LineQubit(0)), cirq.measure(cirq.LineQubit(0), key='m'))
        res = ArvakSampler().run_sweep(c, None, repetitions=3)
        assert len(res) == 1 and res[0].measurements['m'].tolist() == [[1]] * 3

    def test_run_batch(self):
        t = sympy.Symbol('t')
        q = cirq.LineQubit.range(2)
        c1 = cirq.Circuit(cirq.X(q[0]) ** t, cirq.measure(q[0], key='a'))
        c2 = cirq.Circuit(cirq.X(q[1]), cirq.measure(*q, key='b'))
        out = ArvakSampler().run_batch(
            [c1, c2], params_list=[cirq.Points('t', [0, 1]), None],
            repetitions=[5, 7])
        assert len(out) == 2 and len(out[0]) == 2 and len(out[1]) == 1
        assert out[0][0].measurements['a'].sum() == 0
        assert out[0][1].measurements['a'].tolist() == [[1]] * 5
        assert out[1][0].measurements['b'].tolist() == [[0, 1]] * 7

    def test_sample_dataframe(self):
        t = sympy.Symbol('t')
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.X(q[0]) ** t, cirq.measure(*q, key='m'))
        df = ArvakSampler().sample(c, repetitions=6, params=cirq.Points('t', [0, 1]))
        ref = cirq.Simulator().sample(c, repetitions=6, params=cirq.Points('t', [0, 1]))
        assert list(df.columns) == list(ref.columns)
        assert len(df) == len(ref) == 12
        assert df['m'].tolist() == ref['m'].tolist()  # big-endian ints: 0 or 2

    def test_run_async(self):
        c = cirq.Circuit(cirq.X(cirq.LineQubit(0)), cirq.measure(cirq.LineQubit(0), key='m'))
        res = asyncio.run(ArvakSampler().run_async(c, repetitions=3))
        assert res.measurements['m'].tolist() == [[1]] * 3

    def test_global_phase_operation(self):
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.X(q), cirq.global_phase_operation(-1j), cirq.measure(q, key='m'))
        with warnings.catch_warnings():
            warnings.simplefilter("ignore")
            assert ArvakSampler().run(c, repetitions=2).measurements['m'].tolist() == [[1], [1]]

    def test_noise_rejected(self):
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.bit_flip(0.1)(q), cirq.measure(q, key='m'))
        with pytest.raises(ValueError, match="QASM"):
            ArvakSampler().run(c, repetitions=2)

    def test_classically_controlled_rejected(self):
        """Rejected on a backend without dynamic circuits (ddsim)."""
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.measure(q[0], key='a'),
                         cirq.X(q[1]).with_classical_controls('a'),
                         cirq.measure(q[1], key='b'))
        with pytest.raises(ValueError, match="terminal"):
            ArvakSampler('ddsim').run(c, repetitions=2)

    def test_classically_controlled_on_sim(self):
        """Since 3.0 the sim backend runs feed-forward: b always equals a,
        and both are uniformly distributed (checked against Cirq)."""
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.H(q[0]), cirq.measure(q[0], key='a'),
                         cirq.X(q[1]).with_classical_controls('a'),
                         cirq.measure(q[1], key='b'))
        res = ArvakSampler(seed=1).run(c, repetitions=4000)
        assert (res.measurements['a'] == res.measurements['b']).all()
        assert 1700 < int(res.measurements['a'].sum()) < 2300

    def test_mid_circuit_inside_subcircuit_rejected(self):
        """Rejected on a backend without dynamic circuits (ddsim)."""
        q = cirq.LineQubit(0)
        sub = cirq.FrozenCircuit(cirq.measure(q, key='a'), cirq.X(q))
        c = cirq.Circuit(cirq.CircuitOperation(sub), cirq.measure(q, key='b'))
        with pytest.raises(ValueError, match="terminal"):
            ArvakSampler('ddsim').run(c, repetitions=2)

    def test_mid_circuit_inside_subcircuit_on_sim(self):
        """Since 3.0: a = 0 and b = 1 on every shot, as in Cirq."""
        q = cirq.LineQubit(0)
        sub = cirq.FrozenCircuit(cirq.measure(q, key='a'), cirq.X(q))
        c = cirq.Circuit(cirq.CircuitOperation(sub), cirq.measure(q, key='b'))
        res = ArvakSampler().run(c, repetitions=5)
        assert res.measurements['a'].ravel().tolist() == [0] * 5
        assert res.measurements['b'].ravel().tolist() == [1] * 5

    def test_duplicate_key_rejected(self):
        q = cirq.LineQubit.range(2)
        c = cirq.Circuit(cirq.measure(q[0], key='m'), cirq.measure(q[1], key='m'))
        with pytest.raises(ValueError):
            ArvakSampler().run(c, repetitions=2)


# ---------------------------------------------------------------------------
# Compilation onto coupling maps, Cirq as oracle
# ---------------------------------------------------------------------------

GARNET_EDGES = [  # IQM Garnet (20q square lattice), 0-indexed
    (0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9),
    (5, 6), (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10),
    (9, 14), (10, 11), (10, 15), (11, 16), (12, 13), (13, 14), (13, 17),
    (14, 15), (14, 18), (15, 16), (15, 19), (17, 18), (18, 19),
]
HEAVY_HEX_27 = [  # IBM Falcon r5 heavy-hex
    (0, 1), (1, 2), (1, 4), (2, 3), (3, 5), (4, 7), (5, 8), (6, 7), (7, 10),
    (8, 9), (8, 11), (10, 12), (11, 14), (12, 13), (12, 15), (13, 14),
    (14, 16), (15, 18), (16, 19), (17, 18), (18, 21), (19, 20), (19, 22),
    (21, 23), (22, 25), (23, 24), (24, 25), (25, 26),
]


def _grid_edges(r, c):
    e = []
    for i in range(r):
        for j in range(c):
            k = i * c + j
            if j + 1 < c:
                e.append((k, k + 1))
            if i + 1 < r:
                e.append((k, k + c))
    return e


COUPLINGS = {
    "linear6": lambda: arvak.CouplingMap.linear(6),
    "grid3x3": lambda: arvak.CouplingMap.from_edge_list(9, _grid_edges(3, 3)),
    "garnet20": lambda: arvak.CouplingMap.from_edge_list(20, GARNET_EDGES),
    "heavyhex27": lambda: arvak.CouplingMap.from_edge_list(27, HEAVY_HEX_27),
}
BASES = {"iqm": arvak.BasisGates.iqm, "ibm": arvak.BasisGates.ibm,
         "heron": arvak.BasisGates.heron}


def _compile_case(seed, n=None):
    rng = np.random.RandomState(seed)
    n = n or int(rng.randint(2, 6))
    domain = {g: k for g, k in RANDOM_DOMAIN.items() if k <= n}
    c = cirq.testing.random_circuit(qubits=cirq.LineQubit.range(n), n_moments=int(rng.randint(3, 10)),
                                    op_density=0.9, gate_domain=domain,
                                    random_state=seed)
    q = cirq.LineQubit.range(n)
    # Ensure every qubit takes part (idle qubits are allowed, but we want
    # routing to have work to do).
    c.insert(0, [cirq.H(qq) for qq in q])
    c.append(cirq.CNOT(q[0], q[-1]) if n > 1 else cirq.X(q[0]))
    c.append(cirq.measure(*q, key='m'))
    return c, q


def _compiled_distribution(c, q, coupling, basis, level):
    a = arvak.compile(cirq_to_arvak(c, qubits=q), coupling_map=coupling,
                      basis_gates=basis, optimization_level=level)
    back = arvak_to_cirq(a)
    keys = [f"c_{i}" for i in range(len(q))]
    assert cirq.measurement_key_names(back) == set(keys)
    return exact_distribution(back, keys), a


def _assert_exact_dist_equal(ref, got, atol=1e-6):
    keys = set(ref) | set(got)
    bad = {k: (ref.get(k, 0.0), got.get(k, 0.0)) for k in keys
           if abs(ref.get(k, 0.0) - got.get(k, 0.0)) > atol}
    assert not bad, f"distribution mismatch: {bad}"


class TestCompileOracle:

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    @pytest.mark.parametrize("basis", list(BASES))
    @pytest.mark.parametrize("cmap", list(COUPLINGS))
    @pytest.mark.parametrize("seed", range(3))
    def test_compile_preserves_distribution(self, cmap, basis, level, seed):
        c, q = _compile_case(seed * 31 + level)
        ref = exact_distribution(c, ['m'])
        got, compiled = _compiled_distribution(c, q, COUPLINGS[cmap](),
                                               BASES[basis](), level)
        _assert_exact_dist_equal(ref, got)

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_compile_respects_coupling_map(self, level):
        c, q = _compile_case(5, n=5)
        a = arvak.compile(cirq_to_arvak(c, qubits=q),
                          coupling_map=arvak.CouplingMap.linear(5),
                          basis_gates=arvak.BasisGates.iqm(),
                          optimization_level=level)
        back = arvak_to_cirq(a)
        for op in cirq.Circuit(cirq.decompose(back, keep=lambda o: len(o.qubits) <= 2)).all_operations():
            if len(op.qubits) == 2 and not cirq.is_measurement(op):
                i, j = sorted(int(qq.name[2:]) for qq in op.qubits)
                assert j - i == 1, f"{op} violates linear coupling"

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_compile_barrier_three_qubits_regression(self, level):
        """Issue #59 regression: barriers on >=3 qubits and the 1q ops
        behind them must survive routing (cirq oracle on the result)."""
        q = cirq.LineQubit.range(4)
        base = cirq.Circuit(cirq.H(q[0]), cirq.CNOT(q[0], q[3]), cirq.ry(0.7)(q[1]))
        a = cirq_to_arvak(base, qubits=q)
        a.barrier_all()
        a.x(2)
        a.rz(0.4, 3)
        a.h(3)
        a.cx(1, 3)
        a.cz(0, 2)
        a.add_creg("c", 4)
        for i in range(4):
            a.measure(i, i)
        ref_c = cirq.Circuit(base, cirq.X(q[2]), cirq.rz(0.4)(q[3]), cirq.H(q[3]),
                             cirq.CNOT(q[1], q[3]), cirq.CZ(q[0], q[2]))
        ref = exact_distribution(ref_c + cirq.Circuit(cirq.measure(*q, key='m')), ['m'])
        compiled = arvak.compile(a, coupling_map=arvak.CouplingMap.linear(4),
                                 basis_gates=arvak.BasisGates.iqm(),
                                 optimization_level=level)
        back = arvak_to_cirq(compiled)
        keys = [f"c_{i}" for i in range(4)]
        _assert_exact_dist_equal(ref, exact_distribution(back, keys))

    def test_compile_single_qubit_and_empty(self):
        q = cirq.LineQubit.range(1)
        c = cirq.Circuit(cirq.ry(1.0)(q[0]), cirq.measure(q[0], key='m'))
        for level in range(4):
            got, _ = _compiled_distribution(c, q, arvak.CouplingMap.linear(3),
                                            arvak.BasisGates.iqm(), level)
            _assert_exact_dist_equal(exact_distribution(c, ['m']), got)
        empty = arvak.compile(cirq_to_arvak(cirq.Circuit(), qubits=cirq.LineQubit.range(2)),
                              coupling_map=arvak.CouplingMap.linear(2),
                              basis_gates=arvak.BasisGates.iqm())
        assert len(list(arvak_to_cirq(empty).all_operations())) == 0


# ---------------------------------------------------------------------------
# Core regressions. These were strict xfails for core bugs that 3.0 fixed:
# measure_all routing (Unroll3q now splits multi-qubit measures), the
# stdgates/qelib1 prelude, and mid-circuit measurement in the simulator.
# Only CREG_COLLAPSE remains a known core limitation.
# ---------------------------------------------------------------------------


class TestCoreMeasureAllRouting:

    @pytest.mark.parametrize("level", [0, 1, 2, 3])
    def test_measure_all_routes(self, level):
        q = cirq.LineQubit.range(3)
        a = cirq_to_arvak(cirq.Circuit(cirq.H(q[0]), cirq.CNOT(q[0], q[2])), qubits=q)
        a.measure_all()
        compiled = arvak.compile(a, coupling_map=arvak.CouplingMap.linear(3),
                                 basis_gates=arvak.BasisGates.iqm(),
                                 optimization_level=level)
        back = arvak_to_cirq(compiled)
        dist = exact_distribution(back, [f"c_{i}" for i in range(3)])
        _assert_exact_dist_equal({'000': 0.5, '101': 0.5}, dist)


class TestCoreParserStdgates:

    @pytest.mark.parametrize("stmt", ["u1(0.1) q[0];", "u2(0.1, 0.2) q[0];",
                                      "cu1(0.1) q[0], q[1];",
                                      "cu3(0.1, 0.2, 0.3) q[0], q[1];",
                                      "cu(0.1, 0.2, 0.3, 0.4) q[0], q[1];"])
    def test_stdgates_parse(self, stmt):
        arvak.from_qasm('OPENQASM 3.0;\ninclude "stdgates.inc";\n'
                        'qubit[2] q;\n' + stmt)

    def test_cirq_u2_emission_is_converted(self):
        """The converter-side workaround: a gate cirq exports as u2."""
        q = cirq.LineQubit(0)
        for pe in (0.3, -0.71, 1.25):
            c = cirq.Circuit(cirq.H(q), cirq.PhasedXPowGate(phase_exponent=pe,
                                                            exponent=0.5)(q))
            assert "u2(" in cirq.qasm(c)
            assert_unitary_equiv(c, roundtrip(c, [q]), [q], atol=1e-10)


CREG_COLLAPSE = ("core: qasm3 emitter collapses all classical registers into "
                 "a single 'c' register (names lost on from_qasm -> to_qasm)")


class TestCoreClassicalRegisters:

    @pytest.mark.xfail(strict=True, reason=CREG_COLLAPSE)
    def test_register_names_survive_roundtrip(self):
        src = ('OPENQASM 3.0;\ninclude "stdgates.inc";\nqubit[2] q;\n'
               'bit[1] alpha;\nbit[1] beta;\n'
               'beta[0] = measure q[1];\nalpha[0] = measure q[0];\n')
        out = arvak.to_qasm(arvak.from_qasm(src))
        assert "alpha" in out and "beta" in out


class TestCoreSimMidCircuit:

    def test_gate_after_measure(self):
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.X(q), cirq.measure(q, key='a'), cirq.X(q),
                         cirq.measure(q, key='b'))
        # a=1, b=0 -> c[0]=1, c[1]=0 -> bitstring "01"
        assert arvak.run_sim(cirq_to_arvak(c), 50) == {"01": 50}

    def test_measure_reset_measure(self):
        q = cirq.LineQubit(0)
        c = cirq.Circuit(cirq.X(q), cirq.measure(q, key='a'), cirq.reset(q),
                         cirq.measure(q, key='b'))
        assert arvak.run_sim(cirq_to_arvak(c), 50) == {"01": 50}

    def test_compiled_level0_circuit_on_arvak_sim(self):
        """Routing at level 0 measures early and keeps SWAPping through the
        measured qubit; Cirq confirms the compiled circuit is correct, but
        Arvak's own sim samples it wrongly."""
        q = cirq.LineQubit.range(3)
        c = cirq.Circuit(cirq.H(q[0]), cirq.CNOT(q[0], q[2]), cirq.ry(0.3)(q[1]),
                         cirq.CZ(q[1], q[2]), cirq.measure(*q, key='m'))
        a = arvak.compile(cirq_to_arvak(c, qubits=q),
                          coupling_map=arvak.CouplingMap.linear(5),
                          basis_gates=arvak.BasisGates.iqm(), optimization_level=0)
        ref = exact_distribution(c, ['m'])
        # sanity: compiled circuit is correct according to cirq
        _assert_exact_dist_equal(ref, exact_distribution(
            arvak_to_cirq(a), ['c_0', 'c_1', 'c_2']))
        counts = arvak.run_sim(a, SHOTS)
        emp = {k[::-1]: v / SHOTS for k, v in counts.items()}  # c0c1c2 order
        assert_dist_close(emp, ref)
