"""A small OpenQASM 3 reader/writer for the gate-level subset used by QEC circuits.

Arvak's Python ``Circuit`` has no instruction iterator, so the QECX integration
reads circuits back through ``arvak.to_qasm``. This module parses that output
(and the QASM bodies inside QECX files) into a flat, immutable op list, and
emits such a list as OpenQASM 3 on one ``q``/``c`` register pair.

Supported statements: register declarations (``qubit[N] name;``, ``bit[N] name;``,
also ``qreg``/``creg``), gate calls with optional parameters, ``reset``,
``barrier`` (with whole-register operands), ``c[i] = measure q[j];`` and
``measure q[j] -> c[i];``. ``gate`` definitions are skipped; ``if`` blocks are
rejected (or skipped with ``strict=False``).
"""

from __future__ import annotations

import ast
import math
import operator
import re
from dataclasses import dataclass
from typing import Optional

from ._errors import QecxError, QecxUnsupportedError

__all__ = ["Op", "ParsedCircuit", "parse_qasm", "emit_qasm", "eval_angle"]


@dataclass(frozen=True)
class Op:
    """One instruction on flat qubit/clbit indices.

    ``name`` is lower-case (``"h"``, ``"cx"``, ``"measure"``, ``"reset"``,
    ``"barrier"``, ...). ``clbit`` is set for ``measure`` only.
    """

    name: str
    qubits: tuple
    params: tuple = ()
    clbit: Optional[int] = None


@dataclass(frozen=True)
class ParsedCircuit:
    """Result of :func:`parse_qasm`."""

    num_qubits: int
    num_clbits: int
    ops: tuple
    qregs: tuple  # ((name, offset, size), ...) in declaration order
    cregs: tuple


_BINOPS = {
    ast.Add: operator.add,
    ast.Sub: operator.sub,
    ast.Mult: operator.mul,
    ast.Div: operator.truediv,
    ast.Pow: operator.pow,
}
_CONSTS = {"pi": math.pi, "π": math.pi, "tau": 2 * math.pi, "τ": 2 * math.pi, "euler": math.e}


def eval_angle(expr: str) -> float:
    """Evaluate a QASM parameter expression (numbers, ``pi``, + - * / **, parentheses)."""
    text = expr.strip().replace("π", "pi").replace("τ", "tau")
    try:
        tree = ast.parse(text, mode="eval")
    except SyntaxError as exc:
        raise QecxError(f"cannot parse angle expression {expr!r}") from exc

    def ev(node):
        if isinstance(node, ast.Expression):
            return ev(node.body)
        if isinstance(node, ast.Constant) and isinstance(node.value, (int, float)):
            return float(node.value)
        if isinstance(node, ast.Name) and node.id in _CONSTS:
            return _CONSTS[node.id]
        if isinstance(node, ast.UnaryOp) and isinstance(node.op, (ast.USub, ast.UAdd)):
            val = ev(node.operand)
            return -val if isinstance(node.op, ast.USub) else val
        if isinstance(node, ast.BinOp) and type(node.op) in _BINOPS:
            return _BINOPS[type(node.op)](ev(node.left), ev(node.right))
        raise QecxError(f"unsupported angle expression {expr!r}")

    return ev(tree)


_DECL_RE = re.compile(r"^(qubit|bit)\s*\[\s*(\d+)\s*\]\s*(\w+)\s*;$")
_DECL2_RE = re.compile(r"^(qreg|creg)\s+(\w+)\s*\[\s*(\d+)\s*\]\s*;$")
_SINGLE_DECL_RE = re.compile(r"^(qubit|bit)\s+(\w+)\s*;$")
_MEAS3_RE = re.compile(r"^([\w\[\] ]+?)\s*=\s*measure\s+([\w\[\] ]+?)\s*;$")
_MEAS2_RE = re.compile(r"^measure\s+([\w\[\] ]+?)\s*->\s*([\w\[\] ]+?)\s*;$")
_GATE_RE = re.compile(r"^([A-Za-z_]\w*)\s*(?:\((.*)\))?\s+(.+);$")
_OPERAND_RE = re.compile(r"^(\w+)\s*(?:\[\s*(\d+)\s*\])?$")


def _split_params(text: str) -> list:
    """Split a parameter list on top-level commas."""
    parts, depth, cur = [], 0, []
    for ch in text:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        if ch == "," and depth == 0:
            parts.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    if "".join(cur).strip():
        parts.append("".join(cur))
    return parts


def _strip_comments(text: str) -> str:
    text = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return "\n".join(line.split("//", 1)[0] for line in text.splitlines())


def _statements(text: str):
    """Yield top-level statements; brace blocks are yielded whole."""
    buf, depth = [], 0
    for ch in _strip_comments(text):
        buf.append(ch)
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                yield "".join(buf).strip()
                buf = []
        elif ch == ";" and depth == 0:
            yield "".join(buf).strip()
            buf = []
    rest = "".join(buf).strip()
    if rest:
        yield rest


def parse_qasm(text: str, *, strict: bool = True) -> ParsedCircuit:
    """Parse OpenQASM 3 (or the QASM 2 declaration forms) into a flat op list.

    Registers are flattened in declaration order, the same convention
    ``arvak.from_qasm`` uses. With ``strict=False`` unknown statements and
    ``if`` blocks are skipped instead of raising.
    """
    qregs, cregs = {}, {}
    qorder, corder = [], []
    nq = nc = 0
    ops = []

    def qubit(tok: str) -> list:
        m = _OPERAND_RE.match(tok.strip())
        if not m or m.group(1) not in qregs:
            raise QecxError(f"unknown qubit operand {tok!r}")
        off, size = qregs[m.group(1)]
        if m.group(2) is None:
            return list(range(off, off + size))
        idx = int(m.group(2))
        if idx >= size:
            raise QecxError(f"qubit index out of range: {tok!r}")
        return [off + idx]

    def clbits(tok: str) -> list:
        m = _OPERAND_RE.match(tok.strip())
        if not m or m.group(1) not in cregs:
            raise QecxError(f"unknown classical operand {tok!r}")
        off, size = cregs[m.group(1)]
        if m.group(2) is None:
            return list(range(off, off + size))
        if int(m.group(2)) >= size:
            raise QecxError(f"clbit index out of range: {tok!r}")
        return [off + int(m.group(2))]

    def measure(qtok: str, ctok: str) -> None:
        qs, cs = qubit(qtok), clbits(ctok)
        if len(qs) != len(cs):
            raise QecxError(f"measure width mismatch: {qtok} -> {ctok}")
        ops.extend(Op("measure", (q,), (), c) for q, c in zip(qs, cs))

    for stmt in _statements(text):
        s = " ".join(stmt.split())
        if not s or s.startswith(("OPENQASM", "include", "gate ", "opaque ", "defcalgrammar")):
            continue
        if s.startswith("if") or s.startswith("while") or s.startswith("for "):
            if strict:
                raise QecxUnsupportedError(
                    "classical control flow (if/while/for) is not supported: " + s[:60]
                )
            continue
        m = _DECL_RE.match(s)
        if m:
            kind, size, name = m.group(1), int(m.group(2)), m.group(3)
        else:
            m2 = _DECL2_RE.match(s)
            m3 = _SINGLE_DECL_RE.match(s)
            if m2:
                kind = "qubit" if m2.group(1) == "qreg" else "bit"
                name, size = m2.group(2), int(m2.group(3))
            elif m3:
                kind, name, size = m3.group(1), m3.group(2), 1
            else:
                kind = None
        if kind == "qubit":
            qregs[name] = (nq, size)
            qorder.append((name, nq, size))
            nq += size
            continue
        if kind == "bit":
            cregs[name] = (nc, size)
            corder.append((name, nc, size))
            nc += size
            continue
        m = _MEAS3_RE.match(s)
        if m:
            measure(m.group(2), m.group(1))
            continue
        m = _MEAS2_RE.match(s)
        if m:
            measure(m.group(1), m.group(2))
            continue
        if s in ("barrier;", "barrier ;"):
            ops.append(Op("barrier", tuple(range(nq))))
            continue
        m = _GATE_RE.match(s)
        if m:
            name = m.group(1).lower()
            if name == "measure":
                raise QecxError(f"measurement without a classical target: {s!r}")
            params = tuple(eval_angle(p) for p in _split_params(m.group(2))) if m.group(2) else ()
            operands = [qubit(t) for t in m.group(3).split(",")]
            if name in ("barrier", "reset"):
                flat = tuple(q for group in operands for q in group)
                if name == "barrier":
                    ops.append(Op("barrier", flat))
                else:
                    ops.extend(Op("reset", (q,)) for q in flat)
                continue
            if any(len(g) != 1 for g in operands):
                # Broadcast over whole registers (QASM register-level gate call).
                width = max(len(g) for g in operands)
                if any(len(g) not in (1, width) for g in operands):
                    raise QecxError(f"register size mismatch in {s!r}")
                for i in range(width):
                    ops.append(Op(name, tuple(g[0] if len(g) == 1 else g[i] for g in operands), params))
                continue
            ops.append(Op(name, tuple(g[0] for g in operands), params))
            continue
        if strict:
            raise QecxError(f"unsupported QASM statement: {s[:80]}")
    return ParsedCircuit(nq, nc, tuple(ops), tuple(qorder), tuple(corder))


def _fmt(x: float) -> str:
    return repr(float(x))


def emit_qasm(num_qubits: int, num_clbits: int, ops) -> str:
    """Emit an op list as OpenQASM 3 on one ``q`` and one ``c`` register."""
    lines = ["OPENQASM 3.0;", 'include "stdgates.inc";', f"qubit[{num_qubits}] q;"]
    if num_clbits:
        lines.append(f"bit[{num_clbits}] c;")
    for op in ops:
        if op.name == "measure":
            lines.append(f"c[{op.clbit}] = measure q[{op.qubits[0]}];")
            continue
        args = ", ".join(f"q[{q}]" for q in op.qubits)
        if op.params:
            lines.append(f"{op.name}({', '.join(_fmt(p) for p in op.params)}) {args};")
        else:
            lines.append(f"{op.name} {args};")
    return "\n".join(lines) + "\n"
