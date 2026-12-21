"""QECX documents as immutable Arvak-side code objects: load, inspect, export."""

from __future__ import annotations

import copy
import json
import os
from dataclasses import dataclass, field
from typing import Any, Iterable, Mapping, Optional, Sequence

from ._errors import QecxError, QecxValidationError, has_module, require
from ._qasm import parse_qasm

__all__ = [
    "Stabilizer",
    "OperationVariantInfo",
    "QecxCode",
    "load",
    "export",
    "pauli_commutes",
]

_PAULIS = frozenset("IXYZ")
_DEFAULT_QECX_VERSION = "0.1"


def pauli_commutes(a: str, b: str) -> bool:
    """Return True when two Pauli strings of equal length commute."""
    if len(a) != len(b):
        raise QecxError(f"Pauli strings of different length: {len(a)} vs {len(b)}")
    anti = sum(1 for x, y in zip(a, b) if x != "I" and y != "I" and x != y)
    return anti % 2 == 0


def _check_pauli(p: str, n: int, what: str) -> str:
    if not isinstance(p, str) or not p or set(p) - _PAULIS:
        raise QecxValidationError(f"{what}: not a Pauli string over IXYZ: {p!r}")
    if len(p) != n:
        raise QecxValidationError(f"{what}: length {len(p)} != n={n}: {p!r}")
    return p


@dataclass(frozen=True)
class Stabilizer:
    """One stabilizer generator as a Pauli string; character ``i`` acts on data qubit ``i``."""

    pauli: str

    @property
    def support(self) -> tuple:
        """Data qubits the generator acts on, ascending."""
        return tuple(i for i, p in enumerate(self.pauli) if p != "I")

    @property
    def weight(self) -> int:
        return len(self.support)

    @property
    def kind(self) -> str:
        """``"X"`` or ``"Z"`` for a CSS-type generator, ``"mixed"`` otherwise."""
        kinds = {p for p in self.pauli if p != "I"}
        if kinds == {"X"}:
            return "X"
        if kinds == {"Z"}:
            return "Z"
        return "mixed"

    def commutes_with(self, other) -> bool:
        other_pauli = other.pauli if isinstance(other, Stabilizer) else str(other)
        return pauli_commutes(self.pauli, other_pauli)


@dataclass(frozen=True)
class OperationVariantInfo:
    """One operation variant listed in a QECX file."""

    operation: str
    key: Optional[str]
    shape: Optional[int]
    variant: str
    is_default: bool
    fault_tolerant: Optional[bool]
    description: str
    has_qasm: bool
    feed_forward: bool


def _matrix_rows(mat: Any, n: int, what: str) -> list:
    """Return per-row column supports of a dense or sparse binary matrix."""
    if isinstance(mat, Mapping):
        if "$ref" in mat:
            raise QecxValidationError(f"{what}: unresolved $ref (load the file through python-qecx)")
        rows = [list(r) for r in mat.get("rows", [])]
        shape = mat.get("shape")
        if shape is not None and (len(shape) != 2 or shape[1] != n or shape[0] != len(rows)):
            raise QecxValidationError(f"{what}: shape {shape} does not match {len(rows)} rows x n={n}")
    elif isinstance(mat, Sequence):
        rows = []
        for r in mat:
            if len(r) != n or any(v not in (0, 1) for v in r):
                raise QecxValidationError(f"{what}: dense row is not a 0/1 row of length {n}")
            rows.append([i for i, v in enumerate(r) if v])
    else:
        raise QecxValidationError(f"{what}: not a binary matrix")
    for r in rows:
        if any((not isinstance(c, int)) or c < 0 or c >= n for c in r):
            raise QecxValidationError(f"{what}: column index out of range in row {r}")
    return rows


def _row_to_pauli(row: Iterable, n: int, p: str) -> str:
    chars = ["I"] * n
    for c in row:
        chars[c] = p
    return "".join(chars)


def _distance(d: Any) -> Optional[int]:
    if d is None:
        return None
    if isinstance(d, bool):
        raise QecxValidationError(f"invalid distance {d!r}")
    if isinstance(d, int):
        return d
    if isinstance(d, Mapping):
        vals = [v for v in d.values() if isinstance(v, int) and not isinstance(v, bool)]
        return min(vals) if vals else None
    raise QecxValidationError(f"invalid distance {d!r}")


def _iter_groups(operations: Mapping):
    """Yield ``(operation, key, shape, group)`` for every variant group."""
    for name, body in operations.items():
        if not isinstance(body, Mapping):
            continue
        if "variants" in body:
            yield name, None, None, body
            continue
        for key, sub in body.items():
            if isinstance(sub, Mapping) and "variants" in sub:
                yield name, key, None, sub
            elif isinstance(sub, list):
                for i, grp in enumerate(sub):
                    if isinstance(grp, Mapping) and "variants" in grp:
                        yield name, key, i, grp


def _has_feed_forward(qasm: str) -> bool:
    import re

    return re.search(r"(^|[;\s}])if\s*\(", qasm) is not None


@dataclass(frozen=True)
class QecxCode:
    """A QEC code read from (or written as) a QECX document.

    Instances are immutable and hashable. The original document is kept
    verbatim (as canonical JSON) so :func:`export` reproduces it exactly.

    Attributes:
        name: Code name from the file (may be empty).
        code_type: ``"css"``, ``"stabilizer"``, ``"subsystem_css"`` or
            ``"subsystem_stabilizer"``.
        n, k: Physical data qubits and logical qubits.
        d: Code distance (the smaller one for an asymmetric distance), or None.
        stabilizers: Generators in measurement order. For CSS codes the Z
            checks (rows of ``H_Z``) come first, then the X checks (``H_X``).
        logical_x, logical_z: Logical operator representatives (one per logical qubit).
        gauge_generators: Gauge generators of a subsystem code (else empty).
        syndrome_ancillas: Size of the ``syndrome`` ancilla register the file
            declares (shared between checks), or None.
        check_order: Per-stabilizer data-qubit order of the CNOTs, taken from the
            file's syndrome circuits when they define it (hook-error-aware
            schedules), otherwise the ascending support.
    """

    name: str
    code_type: str
    n: int
    k: int
    d: Optional[int]
    stabilizers: tuple
    logical_x: tuple
    logical_z: tuple
    gauge_generators: tuple
    syndrome_ancillas: Optional[int]
    check_order: tuple
    _document_json: str = field(repr=False, compare=False)
    _canonical_json: str = field(repr=False, default="")

    # ── Construction ────────────────────────────────────────────────────────

    @classmethod
    def from_dict(cls, doc: Mapping) -> "QecxCode":
        """Build a code from a resolved QECX document dict (no validation)."""
        if not isinstance(doc, Mapping):
            raise QecxValidationError("a QECX document must be a JSON object")
        code = doc.get("code")
        if not isinstance(code, Mapping):
            raise QecxValidationError("QECX document has no 'code' section")
        try:
            n, k = int(code["n"]), int(code["k"])
        except (KeyError, TypeError, ValueError) as exc:
            raise QecxValidationError("code section needs integer 'n' and 'k'") from exc
        if n < 1 or k < 1:
            raise QecxValidationError(f"invalid code size n={n}, k={k}")
        code_type = str(code.get("code_type", ""))

        stabs = []
        if "H_X" in code or "H_Z" in code:
            z_rows = _matrix_rows(code.get("H_Z", {"rows": [], "shape": [0, n]}), n, "H_Z")
            x_rows = _matrix_rows(code.get("H_X", {"rows": [], "shape": [0, n]}), n, "H_X")
            stabs += [Stabilizer(_row_to_pauli(r, n, "Z")) for r in z_rows]
            stabs += [Stabilizer(_row_to_pauli(r, n, "X")) for r in x_rows]
            n_z = len(z_rows)
        elif "stabilizer_generators" in code:
            gens = code["stabilizer_generators"]
            if isinstance(gens, Mapping):
                raise QecxValidationError("stabilizer_generators: unresolved $ref")
            stabs = [Stabilizer(_check_pauli(p, n, "stabilizer_generators")) for p in gens]
            n_z = None
        else:
            n_z = None
        gauge = code.get("gauge_generators") or []
        if isinstance(gauge, Mapping):
            raise QecxValidationError("gauge_generators: unresolved $ref")
        gauge = tuple(_check_pauli(p, n, "gauge_generators") for p in gauge)

        logical = code.get("logical_operators") or {}
        lx = tuple(_check_pauli(p, n, "logical X") for p in logical.get("X", []))
        lz = tuple(_check_pauli(p, n, "logical Z") for p in logical.get("Z", []))

        anc = None
        template = doc.get("register_template") or {}
        per_block = template.get("per_code_block") or {}
        for entry in (per_block.get("ancilla_qregs") or {}).values():
            if isinstance(entry, Mapping) and entry.get("purpose") == "syndrome":
                anc = int(entry.get("size", 0)) or None
                break

        stabs = tuple(stabs)
        order = _check_orders(doc, stabs, n, n_z)
        return cls(
            name=str(code.get("name", "")),
            code_type=code_type,
            n=n,
            k=k,
            d=_distance(code.get("d")),
            stabilizers=stabs,
            logical_x=lx,
            logical_z=lz,
            gauge_generators=gauge,
            syndrome_ancillas=anc,
            check_order=order,
            _document_json=json.dumps(doc, ensure_ascii=False),
            _canonical_json=json.dumps(doc, sort_keys=True, separators=(",", ":")),
        )

    @classmethod
    def from_stabilizers(
        cls,
        stabilizers: Sequence,
        logical_x: Sequence,
        logical_z: Sequence,
        *,
        name: str = "",
        d: Optional[int] = None,
        check_order: Optional[Sequence] = None,
    ) -> "QecxCode":
        """Author a new code from Pauli strings; :func:`export` writes it as QECX.

        The generated document contains the code section, a register template,
        a ``sequential`` syndrome-measurement variant with one ancilla per check
        (the same circuit :func:`syndrome_circuit` builds for one round) and a
        one-round error-correction cycle. CSS codes (every generator purely X or
        purely Z) are written with ``H_X``/``H_Z``, others as
        ``stabilizer_generators``.
        """
        gens = [s.pauli if isinstance(s, Stabilizer) else str(s) for s in stabilizers]
        if not gens:
            raise QecxError("at least one stabilizer generator is required")
        n = len(gens[0])
        for g in gens:
            _check_pauli(g, n, "stabilizer")
        lx = [_check_pauli(str(p), n, "logical X") for p in logical_x]
        lz = [_check_pauli(str(p), n, "logical Z") for p in logical_z]
        if len(lx) != len(lz) or not lx:
            raise QecxError("logical_x and logical_z need the same, non-zero number of operators")
        _check_commutation(gens, lx, lz)
        k = len(lx)
        css = all(Stabilizer(g).kind in ("X", "Z") for g in gens)
        if css:
            z_gens = [g for g in gens if Stabilizer(g).kind == "Z"]
            x_gens = [g for g in gens if Stabilizer(g).kind == "X"]
            ordered = z_gens + x_gens
        else:
            ordered = gens
        if check_order is not None:
            orders = {g: tuple(o) for g, o in zip(gens, check_order)}
            order_list = [orders[g] for g in ordered]
        else:
            order_list = [Stabilizer(g).support for g in ordered]
        code_section: dict = {"name": name or "custom code", "code_type": "css" if css else "stabilizer",
                              "n": n, "k": k, "d": d if d is not None else 1}
        if css:
            code_section["H_X"] = {"rows": [list(Stabilizer(g).support) for g in x_gens],
                                   "shape": [len(x_gens), n]}
            code_section["H_Z"] = {"rows": [list(Stabilizer(g).support) for g in z_gens],
                                   "shape": [len(z_gens), n]}
        else:
            code_section["stabilizer_generators"] = list(gens)
        code_section["logical_operators"] = {"X": lx, "Z": lz}
        doc = {
            "qec_version": _qecx_version(),
            "code": code_section,
            "register_template": {
                "per_code_block": {
                    "data_qreg": {"size": n, "purpose": "logical_data"},
                    "ancilla_qregs": {"syndrome": {"size": len(ordered), "purpose": "syndrome"}},
                }
            },
            "operations": _generated_operations(ordered, order_list, n, css, lx, lz),
            "error_correction_cycle": {
                "default": "single_sequential",
                "variants": {
                    "single_sequential": {
                        "description": "Sequential syndrome extraction, one round.",
                        "fault_tolerant": False,
                        "steps": [{"measurement": "sequential"}],
                    }
                },
            },
            "properties": {"creator": "arvak.integrations.qecx"},
        }
        return cls.from_dict(doc)

    # ── Views ───────────────────────────────────────────────────────────────

    def to_dict(self) -> dict:
        """Return a fresh copy of the QECX document."""
        return json.loads(self._document_json)

    @property
    def is_css(self) -> bool:
        return bool(self.stabilizers) and all(s.kind in ("X", "Z") for s in self.stabilizers)

    @property
    def x_checks(self) -> tuple:
        """Indices (into :attr:`stabilizers`) of pure-X generators."""
        return tuple(i for i, s in enumerate(self.stabilizers) if s.kind == "X")

    @property
    def z_checks(self) -> tuple:
        """Indices (into :attr:`stabilizers`) of pure-Z generators."""
        return tuple(i for i, s in enumerate(self.stabilizers) if s.kind == "Z")

    @property
    def num_stabilizers(self) -> int:
        return len(self.stabilizers)

    @property
    def num_qubits_dedicated(self) -> int:
        """Qubits of a syndrome circuit with one ancilla per check."""
        return self.n + len(self.stabilizers)

    @property
    def num_qubits_file(self) -> int:
        """Data plus the shared syndrome ancillas the file declares."""
        return self.n + (self.syndrome_ancillas or 0)

    @property
    def metadata(self) -> dict:
        """Provenance and auxiliary sections: properties, decoders, layout, version."""
        doc = self.to_dict()
        return {
            "qec_version": doc.get("qec_version"),
            "properties": doc.get("properties", {}),
            "decoder_config": doc.get("decoder_config", {}),
            "qubit_layout": doc.get("qubit_layout"),
            "error_correction_cycle": doc.get("error_correction_cycle", {}),
        }

    def check_commutation(self) -> list:
        """Return a list of problems (empty when stabilizers and logicals are consistent)."""
        return _commutation_problems([s.pauli for s in self.stabilizers],
                                     list(self.logical_x), list(self.logical_z))

    def operations(self) -> tuple:
        """List every operation variant in the file."""
        out = []
        for op, key, shape, grp in _iter_groups(self.to_dict().get("operations", {})):
            for vname, var in grp.get("variants", {}).items():
                qasm = var.get("qasm") if isinstance(var, Mapping) else None
                out.append(OperationVariantInfo(
                    operation=op, key=key, shape=shape, variant=vname,
                    is_default=grp.get("default") == vname,
                    fault_tolerant=var.get("fault_tolerant") if isinstance(var, Mapping) else None,
                    description=str(var.get("description", "")) if isinstance(var, Mapping) else "",
                    has_qasm=isinstance(qasm, str),
                    feed_forward=isinstance(qasm, str) and _has_feed_forward(qasm),
                ))
        return tuple(out)

    def variant(self, operation: str, key: Optional[str] = None, variant: Optional[str] = None,
                shape: int = 0) -> tuple:
        """Return ``(variant_name, variant_dict)`` for an operation (default variant if None)."""
        ops = self.to_dict().get("operations", {})
        for op, k, shp, grp in _iter_groups(ops):
            if op != operation or k != key or (shp is not None and shp != shape):
                continue
            name = variant or grp.get("default")
            variants = grp.get("variants", {})
            if name not in variants:
                raise QecxError(f"{operation}{'/' + key if key else ''}: no variant {name!r}; "
                                f"available: {', '.join(variants)}")
            return name, copy.deepcopy(variants[name])
        keys = sorted({f"{op}{'/' + k if k else ''}" for op, k, _, _ in _iter_groups(ops)})
        raise QecxError(f"no operation {operation!r} with key {key!r}; available: {', '.join(keys)}")

    def __repr__(self) -> str:
        return (f"QecxCode(name={self.name!r}, type={self.code_type}, n={self.n}, k={self.k}, "
                f"d={self.d}, stabilizers={len(self.stabilizers)})")


def _qecx_version() -> str:
    if has_module("qecx"):
        try:
            return str(require("qecx").CURRENT_QECX_VERSION)
        except AttributeError:  # pragma: no cover
            pass
    return _DEFAULT_QECX_VERSION


def _commutation_problems(gens: list, lx: list, lz: list) -> list:
    problems = []
    for i, a in enumerate(gens):
        for j in range(i + 1, len(gens)):
            if not pauli_commutes(a, gens[j]):
                problems.append(f"stabilizers {i} and {j} anticommute")
        for name, ops in (("X", lx), ("Z", lz)):
            for li, op in enumerate(ops):
                if not pauli_commutes(a, op):
                    problems.append(f"stabilizer {i} anticommutes with logical {name}{li}")
    for i, x in enumerate(lx):
        for j, z in enumerate(lz):
            should = i != j
            if pauli_commutes(x, z) != should:
                problems.append(f"logical X{i} and Z{j} should {'commute' if should else 'anticommute'}")
    return problems


def _check_commutation(gens: list, lx: list, lz: list) -> None:
    problems = _commutation_problems(gens, lx, lz)
    if problems:
        raise QecxError("inconsistent code: " + "; ".join(problems[:5]))


_DATA_QREG = {"q_data": {"scope": "block", "ref": "data_qreg"}}


def _generated_operations(ordered: list, orders: list, n: int, css: bool, lx: list, lz: list) -> dict:
    """Operations section for an authored code: the sections QECX requires."""
    header = ['OPENQASM 3.0;', 'include "stdgates.inc";', f"qubit[{n}] q_data;"]
    synd = _sequential_variant(ordered, orders, n, css, prepare=False)
    prep = _sequential_variant(ordered, orders, n, css, prepare=True)
    prep["description"] = ("Preparation of |0_L> up to a Pauli frame: every data qubit is reset and "
                           "every check is measured once through its own ancilla; the frame follows "
                           "from the syndrome. Not fault-tolerant: the syndrome is measured once.")
    z_idx = [i for i, g in enumerate(ordered) if Stabilizer(g).kind == "Z"]
    if css:
        readout = {"name": "c_data_meas", "source": "H_Z"}
    else:
        readout = {"name": "c_data_meas", "source": "stabilizer_generators", "indices": z_idx}
    measure = {
        "description": "Z-basis measurement of every data qubit.",
        "fault_tolerant": True,
        "qregs": dict(_DATA_QREG),
        "cregs": {"c_data_meas": {"scope": "output", "size": n, "purpose": "logical_data"}},
        "result_creg": "c_data_meas",
        "qasm": "\n".join(header + [f"bit[{n}] c_data_meas;", "measure q_data -> c_data_meas;"]),
    }
    if z_idx or css:
        measure["transversal_readout_cregs"] = [readout]
    gates: dict = {}
    if len(lx) == 1:
        for gate, op in (("x", lx[0]), ("z", lz[0])):
            body = [f"{p.lower()} q_data[{q}];" for q, p in enumerate(op) if p != "I"]
            gates[gate] = [{
                "operands": [{"block": 0, "logical_qubit": None}],
                "default": "transversal",
                "variants": {"transversal": {
                    "description": f"Logical {gate.upper()}: the Pauli product of the logical "
                                   f"{gate.upper()} representative.",
                    "fault_tolerant": True,
                    "qregs": {"q_data": {"scope": "block", "block_index": 0, "ref": "data_qreg"}},
                    "qasm": "\n".join(header + body),
                }},
            }]
    return {
        "state_preparation": {"0": {"default": "reset_and_measure",
                                    "variants": {"reset_and_measure": prep}}},
        "data_measurement": {"Z": {"default": "direct", "variants": {"direct": measure}}},
        "logical_gates": gates,
        "syndrome_measurement": {"default": "sequential", "variants": {"sequential": synd}},
    }


def _sequential_variant(ordered: list, orders: list, n: int, css: bool, *, prepare: bool) -> dict:
    """QECX syndrome-measurement variant with one ancilla per check, one round."""
    m = len(ordered)
    lines = ['OPENQASM 3.0;', 'include "stdgates.inc";', f"qubit[{n}] q_data;",
             f"qubit[{m}] a_syndrome;"]
    if css:
        n_z = sum(1 for g in ordered if Stabilizer(g).kind == "Z")
        cregs = [("c_z_syndrome", n_z, "H_Z", None), ("c_x_syndrome", m - n_z, "H_X", None)]
        bit_of = []
        for s in range(len(ordered)):
            bit_of.append(("c_z_syndrome", s) if s < n_z else ("c_x_syndrome", s - n_z))
    else:
        cregs = [("c_syndrome", m, "stabilizer_generators", list(range(m)))]
        bit_of = [("c_syndrome", s) for s in range(m)]
    cregs = [c for c in cregs if c[1] > 0]
    for cname, size, _, _ in cregs:
        lines.append(f"bit[{size}] {cname};")
    if prepare:
        lines += [f"reset q_data[{q}];" for q in range(n)]
    for s, (g, order) in enumerate(zip(ordered, orders)):
        a = f"a_syndrome[{s}]"
        lines.append(f"reset {a};")
        kind = Stabilizer(g).kind
        if kind == "Z":
            lines += [f"cx q_data[{q}], {a};" for q in order]
        else:
            lines.append(f"h {a};")
            gate = {"X": "cx", "Y": "cy", "Z": "cz"}
            lines += [f"{gate[g[q]]} {a}, q_data[{q}];" for q in order]
            lines.append(f"h {a};")
        cname, bit = bit_of[s]
        lines.append(f"{cname}[{bit}] = measure {a};")
    syndrome_cregs = []
    for cname, _, source, idx in cregs:
        entry = {"name": cname, "source": source}
        if idx is not None:
            entry["indices"] = idx
        syndrome_cregs.append(entry)
    return {
        "description": "Sequential syndrome extraction with one ancilla per check "
                       "(generated by arvak.integrations.qecx).",
        "fault_tolerant": False,
        "syndrome_cregs": syndrome_cregs,
        "qregs": {"q_data": {"scope": "block", "ref": "data_qreg"},
                  "a_syndrome": {"scope": "block", "ref": "syndrome"}},
        "cregs": {c[0]: {"scope": "output", "size": c[1], "purpose": "syndrome"} for c in cregs},
        "qasm": "\n".join(lines),
    }


def _check_orders(doc: Mapping, stabs: tuple, n: int, n_z: Optional[int]) -> tuple:
    """Derive per-check CNOT order from the file's syndrome circuits, if it has any."""
    default = tuple(s.support for s in stabs)
    sm = (doc.get("operations") or {}).get("syndrome_measurement")
    if not isinstance(sm, Mapping) or not stabs:
        return default
    variants = sm.get("variants") or {}
    names = sorted(variants, key=lambda v: v != sm.get("default"))
    partial: dict = {}
    for vname in names:
        found = _orders_from_variant(variants[vname], stabs, n, n_z)
        if found is None:
            continue
        if len(found) == len(stabs):
            return tuple(found[i] for i in range(len(stabs)))
        for i, o in found.items():
            partial.setdefault(i, o)
    return tuple(partial.get(i, default[i]) for i in range(len(stabs)))


def _orders_from_variant(var: Any, stabs: tuple, n: int, n_z: Optional[int]) -> Optional[dict]:
    if not isinstance(var, Mapping) or not isinstance(var.get("qasm"), str):
        return None
    sources = {}
    for entry in var.get("syndrome_cregs") or []:
        if isinstance(entry, Mapping) and "name" in entry:
            sources[entry["name"]] = (entry.get("source"), entry.get("indices"))
    if not sources:
        return None
    data_reg = next((name for name, q in (var.get("qregs") or {}).items()
                     if isinstance(q, Mapping) and q.get("ref") == "data_qreg"), None)
    try:
        parsed = parse_qasm(var["qasm"], strict=False)
    except QecxError:
        return None
    qregs = {name: (off, size) for name, off, size in parsed.qregs}
    cregs = {off + i: (name, i) for name, off, size in parsed.cregs for i in range(size)}
    if data_reg not in qregs or qregs[data_reg][1] != n:
        return None
    d_off = qregs[data_reg][0]
    data = set(range(d_off, d_off + n))
    touched: dict = {}
    found: dict = {}
    for op in parsed.ops:
        if op.name == "reset":
            touched[op.qubits[0]] = []
        elif op.name in ("cx", "cy", "cz") and len(op.qubits) == 2:
            a, b = op.qubits
            if a in data and b not in data:
                touched.setdefault(b, []).append(a - d_off)
            elif b in data and a not in data:
                touched.setdefault(a, []).append(b - d_off)
        elif op.name == "measure" and op.qubits[0] not in data:
            cname, bit = cregs.get(op.clbit, (None, None))
            if cname not in sources:
                continue
            source, indices = sources[cname]
            idx = _stab_index(source, indices, bit, n_z, len(stabs))
            order = tuple(touched.get(op.qubits[0], []))
            touched[op.qubits[0]] = []
            if idx is not None and sorted(order) == list(stabs[idx].support):
                found.setdefault(idx, order)
    return found


def _stab_index(source: Any, indices: Any, bit: int, n_z: Optional[int], m: int) -> Optional[int]:
    if source == "H_Z" and n_z is not None:
        idx = bit
    elif source == "H_X" and n_z is not None:
        idx = n_z + bit
    elif source == "stabilizer_generators":
        idx = indices[bit] if isinstance(indices, list) and bit < len(indices) else bit
    else:
        return None
    return idx if 0 <= idx < m else None


# ── load / export ────────────────────────────────────────────────────────────


def _read_document(source: Any, validate: Optional[bool]) -> dict:
    qecx_ok = has_module("qecx")
    if hasattr(source, "to_dict") and not isinstance(source, Mapping) and not isinstance(source, QecxCode):
        # python-qecx QECXFile / QECXDocument
        doc = source.to_dict()
        if validate:
            _validate_dict(doc)
        return doc
    if isinstance(source, Mapping):
        doc = copy.deepcopy(dict(source))
        if validate or (validate is None and qecx_ok):
            _validate_dict(doc)
        return doc
    if isinstance(source, (str, os.PathLike)):
        path = os.fspath(source)
        if not os.path.exists(path):
            raise FileNotFoundError(f"QECX file not found: {path}")
        if qecx_ok:
            qecx = require("qecx")
            try:
                qf = qecx.load_qecx(path, validate=validate is not False)
            except qecx.QECXError as exc:
                raise QecxValidationError(str(exc)) from exc
            return qf.to_dict()
        if validate:
            require("qecx")
        with open(path, "rb") as fh:
            raw = fh.read()
        if raw[:4] == b"PK\x03\x04":
            require("qecx")  # ZIP archives with $ref members need python-qecx
        try:
            doc = json.loads(raw.decode("utf-8-sig"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise QecxValidationError(f"{path}: not a QECX JSON document: {exc}") from exc
        if "$ref" in json.dumps(doc):
            require("qecx")
        return doc
    raise TypeError(f"load() expects a path, a dict or a python-qecx document, got {type(source).__name__}")


def _validate_dict(doc: dict) -> None:
    qecx = require("qecx")
    findings = qecx.validate_qecx(copy.deepcopy(doc))
    errors = [f for f in findings if getattr(f, "severity", "error") == "error"]
    if errors:
        msg = "; ".join(f"{f.path}: {f.message} ({f.rule_id})" for f in errors[:10])
        raise QecxValidationError(f"QECX validation failed: {msg}")


def load(source: Any, *, validate: Optional[bool] = None) -> QecxCode:
    """Load a QECX code from a file path, a document dict or a python-qecx object.

    Paths are read through ``qecx.load_qecx`` when python-qecx is installed
    (inline JSON and ZIP archives, ``$ref`` resolution, validation). Without
    python-qecx, plain JSON files and dicts still load, unvalidated.

    Args:
        source: Path (``str``/``PathLike``), document ``dict``, or a python-qecx
            ``QECXFile``/``QECXDocument``.
        validate: ``True`` requires python-qecx validation, ``False`` skips it,
            ``None`` (default) validates when python-qecx is installed.

    Raises:
        FileNotFoundError: The path does not exist.
        QecxValidationError: The document is malformed or fails validation.
        ImportError: python-qecx is needed (ZIP/``$ref`` input, ``validate=True``).
    """
    return QecxCode.from_dict(_read_document(source, validate))


def export(code: QecxCode, path: Any = None, *, validate: Optional[bool] = None) -> dict:
    """Return the code as a QECX document dict and optionally write it as JSON.

    ``load(export(code)) == code`` holds for every code, and a file written
    here loads back to an equal code.

    Args:
        code: The code to export.
        path: Optional destination file; written as inline JSON (UTF-8).
        validate: As in :func:`load`; ``None`` validates when python-qecx is present.
    """
    if not isinstance(code, QecxCode):
        raise TypeError(f"export() expects a QecxCode, got {type(code).__name__}")
    doc = code.to_dict()
    if validate or (validate is None and has_module("qecx")):
        _validate_dict(doc)
    if path is not None:
        with open(os.fspath(path), "w", encoding="utf-8") as fh:
            json.dump(doc, fh, indent=2, ensure_ascii=False)
            fh.write("\n")
    return doc
