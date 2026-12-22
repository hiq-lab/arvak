"""Shared oracle helpers for the classical feed-forward integration tests.

Statistical comparisons use the sampling bound of ``tests/test_classical_if.py``:
``TVD <= max(0.02, 4 * 0.5 * sqrt(K / shots))`` for a sampled histogram
against an exact distribution with support ``K`` (``E[TVD] <= 0.5 *
sqrt(K / N)``; the factor 4 keeps false alarms out across the many
comparisons while real bugs land at 0.1+). Two sampled histograms are
compared with the sum of both bounds. Deterministic distributions must be
hit by every shot.
"""

from __future__ import annotations

import math


def normalize(counts: dict) -> dict[str, float]:
    total = sum(counts.values())
    return {str(k).replace(" ", ""): v / total for k, v in counts.items() if v}


def tvd(p: dict, q: dict) -> float:
    return 0.5 * sum(abs(p.get(k, 0.0) - q.get(k, 0.0)) for k in set(p) | set(q))


def bound(support: int, shots: int) -> float:
    return max(0.02, 4 * 0.5 * math.sqrt(max(support, 1) / shots))


def assert_matches_exact(counts: dict, exact: dict, label: str, shots: int) -> None:
    """Sampled ``counts`` agree with the exact distribution ``exact``."""
    counts = {str(k).replace(" ", ""): v for k, v in counts.items() if v}
    exact = {k: v for k, v in exact.items() if v > 1e-12}
    if len(exact) == 1:
        (key,) = exact
        assert counts == {key: shots}, f"{label}: deterministic {key} expected, got {counts}"
        return
    d = tvd(normalize(counts), exact)
    b = bound(len(set(counts) | set(exact)), shots)
    assert d <= b, f"{label}: tvd={d:.4f} > {b:.4f}\nexact={exact}\ngot={counts}"


def assert_samples_match(a: dict, b: dict, label: str, shots_a: int, shots_b: int) -> None:
    """Two sampled histograms of the same distribution agree."""
    a = {str(k).replace(" ", ""): v for k, v in a.items() if v}
    b = {str(k).replace(" ", ""): v for k, v in b.items() if v}
    if len(a) == 1 and len(b) == 1:
        assert set(a) == set(b), f"{label}: deterministic outcomes differ: {a} vs {b}"
        return
    support = len(set(a) | set(b))
    d = tvd(normalize(a), normalize(b))
    lim = bound(support, shots_a) + bound(support, shots_b)
    assert d <= lim, f"{label}: tvd={d:.4f} > {lim:.4f}\na={a}\nb={b}"


def arvak_counts_by_clbit(counts: dict, num_clbits: int) -> dict[tuple[int, ...], int]:
    """Arvak counts (clbit 0 rightmost) as ``{(c0, c1, ...): n}``."""
    out: dict[tuple[int, ...], int] = {}
    for key, n in counts.items():
        bits = key.replace(" ", "").zfill(num_clbits)[::-1][:num_clbits]
        t = tuple(int(b) for b in bits)
        out[t] = out.get(t, 0) + int(n)
    return out


def tuple_key(t: tuple[int, ...]) -> str:
    return "".join(str(b) for b in t)
