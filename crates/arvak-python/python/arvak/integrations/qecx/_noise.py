"""Circuit-level Pauli noise models: uniform or calibrated per qubit and per coupler."""

from __future__ import annotations

import json
import os
from dataclasses import dataclass, field
from types import MappingProxyType
from typing import Any, Mapping, Optional

from ._errors import QecxError

__all__ = ["NoiseModel"]

_TWO_QUBIT_CX_LIKE = frozenset({"cx", "cy"})
_TWO_QUBIT = frozenset({"cx", "cy", "cz", "swap", "iswap"})
_NO_NOISE = frozenset({"barrier", "id", "delay"})


def _prob(v: Any, what: str, upper: float) -> float:
    try:
        p = float(v)
    except (TypeError, ValueError) as exc:
        raise QecxError(f"{what}: not a number: {v!r}") from exc
    if not (0.0 <= p <= upper):
        raise QecxError(f"{what}: probability {p} outside [0, {upper}]")
    return p


def _edge(key: Any) -> frozenset:
    if isinstance(key, str):
        parts = key.replace(",", "-").split("-")
        if len(parts) != 2:
            raise QecxError(f"coupler key {key!r} is not of the form 'a-b'")
        key = parts
    a, b = (int(x) for x in key)
    if a == b:
        raise QecxError(f"coupler {key!r} joins a qubit to itself")
    return frozenset((a, b))


def _freeze_qubits(v: Any, what: str, upper: float):
    if isinstance(v, Mapping):
        return MappingProxyType({int(q): _prob(p, f"{what}[{q}]", upper) for q, p in v.items()})
    return _prob(v, what, upper)


def _freeze_edges(v: Any, what: str, upper: float):
    if isinstance(v, Mapping):
        return MappingProxyType({_edge(e): _prob(p, f"{what}[{e}]", upper) for e, p in v.items()})
    return _prob(v, what, upper)


@dataclass(frozen=True)
class NoiseModel:
    """Pauli noise for Stim, uniform or per qubit / per coupler.

    Each field is either one probability (uniform) or a mapping. Per-qubit
    mappings are keyed by physical qubit index; per-coupler mappings by a pair
    ``(a, b)``, a ``frozenset`` or a string ``"a-b"``. A gate on a qubit or
    coupler missing from a mapping raises an error: a calibrated model is only
    applied to circuits that are actually placed on calibrated hardware.

    Error channels (same as the reference prototype):

    * 1q gate on ``q``: ``DEPOLARIZE1(p1[q])`` after the gate.
    * ``cz``/``iswap`` on ``a, b``: ``DEPOLARIZE2(p2[a,b])``.
    * ``cx``/``cy`` on ``a, b``: ``DEPOLARIZE2(p2[a,b])``, plus, with
      ``cx_as_cz=True``, two ``DEPOLARIZE1(p1[b])`` for the basis change of a
      CZ-native device.
    * ``swap``: three CNOT costs.
    * ``reset q``: ``X_ERROR(p_reset[q])`` after the reset (default: ``p_meas``).
    * ``measure q``: ``X_ERROR(p_meas[q])`` before the measurement.

    Idle (T1/T2) decoherence is not modelled.
    """

    p1: Any = 0.0
    p2: Any = 0.0
    p_meas: Any = 0.0
    p_reset: Any = None
    cx_as_cz: bool = True
    name: str = field(default="custom", compare=False)

    def __post_init__(self):
        object.__setattr__(self, "p1", _freeze_qubits(self.p1, "p1", 0.75))
        object.__setattr__(self, "p2", _freeze_edges(self.p2, "p2", 15 / 16))
        object.__setattr__(self, "p_meas", _freeze_qubits(self.p_meas, "p_meas", 1.0))
        if self.p_reset is not None:
            object.__setattr__(self, "p_reset", _freeze_qubits(self.p_reset, "p_reset", 1.0))

    def __hash__(self) -> int:
        def key(v):
            return tuple(sorted(v.items(), key=repr)) if isinstance(v, Mapping) else v
        return hash((key(self.p1), key(self.p2), key(self.p_meas), key(self.p_reset), self.cx_as_cz))

    # ── Constructors ────────────────────────────────────────────────────────

    @classmethod
    def uniform(cls, p1: float, p2: float, p_meas: float, p_reset: Optional[float] = None,
                *, cx_as_cz: bool = True) -> "NoiseModel":
        """One error rate per channel for every qubit and coupler."""
        return cls(p1, p2, p_meas, p_reset, cx_as_cz, name="uniform")

    @classmethod
    def from_calibration(cls, source: Any, *, cx_as_cz: bool = True) -> "NoiseModel":
        """Read a calibration in the prototype's JSON shape.

        ``{"p_1q": {"0": 0.001, ...}, "p_cz": {"0-1": 0.006, ...},
        "p_readout": {"0": 0.02, ...}, "p_reset": {...}}`` (``p_reset``
        optional; ``p_2q`` is accepted for ``p_cz``). ``source`` is a dict, a
        path to a JSON file, or a JSON string.
        """
        if isinstance(source, Mapping):
            cal = dict(source)
        elif isinstance(source, (str, os.PathLike)) and os.path.exists(os.fspath(source)):
            with open(os.fspath(source), encoding="utf-8") as fh:
                cal = json.load(fh)
        elif isinstance(source, str):
            try:
                cal = json.loads(source)
            except json.JSONDecodeError as exc:
                raise QecxError("calibration is neither an existing file nor JSON text") from exc
        else:
            raise TypeError("calibration must be a dict, a JSON file path or JSON text")
        missing = [k for k in ("p_1q", "p_readout") if k not in cal]
        two = cal.get("p_cz", cal.get("p_2q"))
        if missing or two is None:
            raise QecxError(f"calibration lacks {missing + ([] if two is not None else ['p_cz'])}")
        return cls(cal["p_1q"], two, cal["p_readout"], cal.get("p_reset"), cx_as_cz,
                   name="calibrated")

    def median(self) -> "NoiseModel":
        """Uniform model with this model's medians (one value per gate type)."""
        import statistics

        def med(v):
            return statistics.median(v.values()) if isinstance(v, Mapping) else v
        reset = None if self.p_reset is None else med(self.p_reset)
        return NoiseModel(med(self.p1), med(self.p2), med(self.p_meas), reset, self.cx_as_cz,
                          name="median")

    # ── Lookups ─────────────────────────────────────────────────────────────

    @property
    def is_uniform(self) -> bool:
        return not any(isinstance(v, Mapping) for v in (self.p1, self.p2, self.p_meas, self.p_reset))

    @staticmethod
    def _q(v, q: int, what: str) -> float:
        if isinstance(v, Mapping):
            if q not in v:
                raise QecxError(f"noise model has no {what} for qubit {q}")
            return v[q]
        return v

    def p_1q(self, q: int) -> float:
        return self._q(self.p1, q, "1q error")

    def p_2q(self, a: int, b: int) -> float:
        if isinstance(self.p2, Mapping):
            key = frozenset((a, b))
            if key not in self.p2:
                raise QecxError(f"noise model has no 2q error for coupler ({a}, {b}); "
                                "is the circuit placed on the calibrated device?")
            return self.p2[key]
        return self.p2

    def p_measure(self, q: int) -> float:
        return self._q(self.p_meas, q, "readout error")

    def p_init(self, q: int) -> float:
        if self.p_reset is None:
            return self.p_measure(q)
        return self._q(self.p_reset, q, "reset error")

    def op_error(self, name: str, qubits: tuple) -> float:
        """Approximate total error probability of one operation (for placement scoring)."""
        if name in _NO_NOISE:
            return 0.0
        if name == "measure":
            return self.p_measure(qubits[0])
        if name == "reset":
            return self.p_init(qubits[0])
        if len(qubits) == 1:
            return self.p_1q(qubits[0])
        if len(qubits) == 2:
            a, b = qubits
            if name == "swap":
                # cx(a,b) cx(b,a) cx(a,b): targets b, a, b
                extra = (4 * self.p_1q(b) + 2 * self.p_1q(a)) if self.cx_as_cz else 0.0
                return 3 * self.p_2q(a, b) + extra
            extra = 2 * self.p_1q(b) if (self.cx_as_cz and name in _TWO_QUBIT_CX_LIKE) else 0.0
            return self.p_2q(a, b) + extra
        raise QecxError(f"no noise rule for {len(qubits)}-qubit operation {name!r}")
