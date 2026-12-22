"""A small OpenQASM 3 reader/writer for the gate-level subset used by QEC circuits.

Arvak's Python ``Circuit`` has no instruction iterator, so the QECX integration
reads circuits back through ``arvak.to_qasm``. This module parses that output
(and the QASM bodies inside QECX files) into a flat, immutable op list, and
emits such a list as OpenQASM 3 on one ``q``/``c`` register pair.

Supported statements: register declarations (``qubit[N] name;``, ``bit[N] name;``,
also ``qreg``/``creg``), gate calls with optional parameters, ``reset``,
``barrier`` (with whole-register operands), ``c[i] = measure q[j];`` and
``measure q[j] -> c[i];``, and classical feed-forward blocks
``if (cond) { ... } [else { ... }]`` (nested). ``gate`` definitions are skipped.

Conditions follow the OpenQASM 3 subset Arvak itself accepts: ``b``, ``!b``,
``b == true/false/0/1``, ``b != ...``, ``reg == int``, ``reg != int``,
``reg[a:b] == int`` (inclusive end) and aliases ``let x = reg[a:b];`` /
``let x = reg[{i, j, ...}];``, with the operands in either order. ``while``,
``for``, ``switch``, ``&&``/``||`` and classical assignment are rejected with
:class:`QecxUnsupportedError` (or skipped with ``strict=False``).
"""

from __future__ import annotations

import ast
import math
import operator
import re
from dataclasses import dataclass, replace
from typing import Optional

from ._errors import QecxError, QecxUnsupportedError

__all__ = [
    "Op",
    "ParsedCircuit",
    "parse_qasm",
    "emit_qasm",
    "eval_angle",
    "if_else",
    "map_op",
    "walk_ops",
]

IF_ELSE = "if_else"


@dataclass(frozen=True)
class Op:
    """One instruction on flat qubit/clbit indices.

    ``name`` is lower-case (``"h"``, ``"cx"``, ``"measure"``, ``"reset"``,
    ``"barrier"``, ``"if_else"``, ...). ``clbit`` is set for ``measure`` only.

    A feed-forward block has ``name == "if_else"``, ``condition = (clbits,
    value)`` with ``clbits`` LSB-first (a single clbit with value 0 or 1 is a
    bit condition), and the branch bodies ``true_ops`` / ``false_ops`` (op
    tuples, which may nest further blocks). Its ``qubits`` are the sorted
    union of the qubits used in either body. Build one with :func:`if_else`.
    """

    name: str
    qubits: tuple
    params: tuple = ()
    clbit: Optional[int] = None
    condition: Optional[tuple] = None
    true_ops: tuple = ()
    false_ops: tuple = ()

    @property
    def is_block(self) -> bool:
        return self.name == IF_ELSE


def _body_qubits(ops) -> tuple:
    return tuple(sorted({q for op in ops for q in op.qubits}))


def if_else(condition, true_ops, false_ops=()) -> Op:
    """Return a feed-forward block ``if (condition) { true_ops } else { false_ops }``.

    ``condition`` is ``(clbit, value)`` for one bit (value 0/1 or bool) or
    ``(clbits, value)`` for a register read LSB-first.
    """
    clbits, value = condition
    if isinstance(clbits, int) and not isinstance(clbits, bool):
        clbits = (clbits,)
    clbits = tuple(int(c) for c in clbits)
    value = int(value)
    if not clbits or len(set(clbits)) != len(clbits) or min(clbits) < 0:
        raise QecxError(f"invalid condition clbits {clbits!r}")
    if not 0 <= value < (1 << len(clbits)):
        raise QecxError(f"condition value {value} does not fit {len(clbits)} clbit(s)")
    true_ops, false_ops = tuple(true_ops), tuple(false_ops)
    return Op(IF_ELSE, _body_qubits(true_ops + false_ops), (), None, (clbits, value),
              true_ops, false_ops)


def map_op(op: Op, qubit_map=None, clbit_map=None) -> Op:
    """Return ``op`` with qubits (and clbits) renamed, recursing into blocks.

    ``qubit_map`` / ``clbit_map`` are indexable (``map[i]``); None keeps the index.
    """
    qm = (lambda q: q) if qubit_map is None else (lambda q: qubit_map[q])
    cm = (lambda c: c) if clbit_map is None else (lambda c: clbit_map[c])
    if op.is_block:
        clbits, value = op.condition
        return if_else((tuple(cm(c) for c in clbits), value),
                       tuple(map_op(o, qubit_map, clbit_map) for o in op.true_ops),
                       tuple(map_op(o, qubit_map, clbit_map) for o in op.false_ops))
    return replace(op, qubits=tuple(qm(q) for q in op.qubits),
                   clbit=None if op.clbit is None else cm(op.clbit))


def walk_ops(ops):
    """Yield every op, descending into block bodies (the block itself first)."""
    for op in ops:
        yield op
        if op.is_block:
            yield from walk_ops(op.true_ops)
            yield from walk_ops(op.false_ops)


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
    """Yield top-level statements; brace blocks are yielded whole.

    Braces inside ``[...]`` (alias index sets such as ``c[{0, 2}]``) do not
    open a block.
    """
    buf, depth, bracket = [], 0, 0
    for ch in _strip_comments(text):
        buf.append(ch)
        if ch == "[":
            bracket += 1
        elif ch == "]":
            bracket -= 1
        elif ch == "{" and bracket == 0:
            depth += 1
        elif ch == "}" and bracket == 0:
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


_UNSUPPORTED_FLOW = ("while", "for", "switch", "def", "break", "continue", "end", "return")
_LITERAL_RE = re.compile(r"^(true|false|\d+|0b[01_]+|0x[0-9a-fA-F_]+)$")
_SLICE_RE = re.compile(r"^(\w+)\s*\[\s*(\d+)\s*:\s*(\d+)\s*\]$")
_SET_RE = re.compile(r"^(\w+)\s*\[\s*\{([\d\s,]*)\}\s*\]$")
_LET_RE = re.compile(r"^let\s+(\w+)\s*=\s*(.+);$")
_ASSIGN_RE = re.compile(r"^[\w\[\]: ]+\s*(=|\+=|-=|\^=|\|=|&=)\s*(?!measure\b)")


def _keyword(s: str) -> str:
    m = re.match(r"^([A-Za-z_]\w*)", s)
    return m.group(1) if m else ""


def _literal(tok: str) -> int:
    tok = tok.strip()
    if tok == "true":
        return 1
    if tok == "false":
        return 0
    return int(tok.replace("_", ""), 0)


def _match_paren(s: str, start: int) -> int:
    """Index of the ``)`` matching the ``(`` at ``start``."""
    depth = 0
    for i in range(start, len(s)):
        if s[i] == "(":
            depth += 1
        elif s[i] == ")":
            depth -= 1
            if depth == 0:
                return i
    raise QecxError(f"unbalanced parentheses in {s[:80]!r}")


def _split_branch(text: str) -> str:
    """Return the statements of a branch: the inside of ``{...}`` or one statement."""
    text = text.strip()
    if text.startswith("{"):
        if not text.endswith("}"):
            raise QecxError(f"unterminated block: {text[:80]!r}")
        return text[1:-1]
    return text


def _split_if(stmt: str) -> tuple:
    """Split ``if (cond) body`` into ``(cond, body_text)``."""
    rest = stmt[2:].lstrip()
    if not rest.startswith("("):
        raise QecxError(f"malformed if statement: {stmt[:80]!r}")
    start = len(stmt) - len(rest)
    end = _match_paren(stmt, start)
    return stmt[start + 1:end].strip(), _split_branch(stmt[end + 1:])


def parse_qasm(text: str, *, strict: bool = True) -> ParsedCircuit:
    """Parse OpenQASM 3 (or the QASM 2 declaration forms) into an op list.

    Registers are flattened in declaration order, the same convention
    ``arvak.from_qasm`` uses. Feed-forward ``if``/``else`` blocks become
    ``Op("if_else", ...)`` entries (see :class:`Op`). With ``strict=False``
    unknown statements and unsupported control flow are skipped instead of
    raising.
    """
    qregs, cregs, aliases = {}, {}, {}
    qorder, corder = [], []
    counts = {"q": 0, "c": 0}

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
        tok = tok.strip()
        if tok in aliases:
            return list(aliases[tok])
        m = _SLICE_RE.match(tok)
        if m and m.group(1) in cregs:
            off, size = cregs[m.group(1)]
            lo, hi = int(m.group(2)), int(m.group(3))
            if lo > hi or hi >= size:
                raise QecxError(f"clbit slice out of range: {tok!r}")
            return list(range(off + lo, off + hi + 1))
        m = _SET_RE.match(tok)
        if m and m.group(1) in cregs:
            off, size = cregs[m.group(1)]
            idx = [int(x) for x in m.group(2).split(",") if x.strip()]
            if not idx or any(i >= size for i in idx) or len(set(idx)) != len(idx):
                raise QecxError(f"invalid clbit index set: {tok!r}")
            return [off + i for i in idx]
        m = _OPERAND_RE.match(tok)
        if not m or m.group(1) not in cregs:
            raise QecxError(f"unknown classical operand {tok!r}")
        off, size = cregs[m.group(1)]
        if m.group(2) is None:
            return list(range(off, off + size))
        if int(m.group(2)) >= size:
            raise QecxError(f"clbit index out of range: {tok!r}")
        return [off + int(m.group(2))]

    def condition(text: str) -> tuple:
        """Return ``(clbits, value, swap_branches)`` for a condition expression."""
        c = text.strip()
        while c.startswith("(") and _match_paren(c, 0) == len(c) - 1:
            c = c[1:-1].strip()
        if re.search(r"&&|\|\||<|>|\^|\+|-|\*|/|%|~", c):
            raise QecxUnsupportedError(
                f"condition {text!r} is outside the supported subset "
                "(b, !b, b == v, b != v, reg == v, reg != v)")
        op = "==" if "==" in c else "!=" if "!=" in c else None
        if op is None:
            negate = c.startswith("!")
            bits = clbits(c[1:] if negate else c)
            if len(bits) != 1:
                raise QecxUnsupportedError(
                    f"condition {text!r}: a multi-bit register needs an explicit '== value'")
            return tuple(bits), 0 if negate else 1, False
        lhs, rhs = (x.strip() for x in c.split(op, 1))
        if _LITERAL_RE.match(lhs) and not _LITERAL_RE.match(rhs):
            lhs, rhs = rhs, lhs
        if not _LITERAL_RE.match(rhs):
            raise QecxUnsupportedError(f"condition {text!r}: one side must be a literal")
        bits, value = tuple(clbits(lhs)), _literal(rhs)
        if not 0 <= value < (1 << len(bits)):
            raise QecxError(f"condition {text!r}: value {value} does not fit {len(bits)} clbit(s)")
        if op == "!=":
            if len(bits) == 1:
                return bits, 1 - value, False
            return bits, value, True
        return bits, value, False

    def unsupported(msg: str) -> None:
        if strict:
            raise QecxUnsupportedError(msg)

    def block(text: str, top: bool) -> list:
        ops: list = []
        stmts = list(_statements(text))
        i = 0
        while i < len(stmts):
            s = " ".join(stmts[i].split())
            i += 1
            if not s:
                continue
            kw = _keyword(s)
            if kw == "if":
                else_text = None
                if i < len(stmts) and _keyword(" ".join(stmts[i].split())) == "else":
                    else_text = stmts[i].strip()[4:]
                    i += 1
                    # ``else if (...) {...} else {...}``: the trailing else
                    # belongs to the nested if, so hand the whole chain down.
                    while (_keyword(else_text.strip()) == "if" and i < len(stmts)
                           and _keyword(" ".join(stmts[i].split())) == "else"):
                        else_text += " " + stmts[i]
                        i += 1
                try:
                    ops.extend(if_block(s, else_text))
                except QecxUnsupportedError:
                    if strict:
                        raise
                continue
            if kw == "else":
                raise QecxError(f"'else' without a preceding 'if': {s[:60]}")
            if kw in _UNSUPPORTED_FLOW:
                unsupported(f"classical control flow ({kw}) is not supported: {s[:60]}")
                continue
            statement(s, ops, top)
        return ops

    def if_block(s: str, else_text) -> list:
        cond_text, body = _split_if(s)
        bits, value, swap = condition(cond_text)
        true_ops = block(body, False)
        false_ops = block(_split_branch(else_text), False) if else_text is not None else []
        if swap:
            true_ops, false_ops = false_ops, true_ops
        return [if_else((bits, value), true_ops, false_ops)]

    def declare(kind: str, name: str, size: int, top: bool) -> None:
        if not top:
            raise QecxError(f"declaration of {name!r} inside an if block")
        if kind == "qubit":
            qregs[name] = (counts["q"], size)
            qorder.append((name, counts["q"], size))
            counts["q"] += size
        else:
            cregs[name] = (counts["c"], size)
            corder.append((name, counts["c"], size))
            counts["c"] += size

    def measure(ops: list, qtok: str, ctok: str) -> None:
        qs, cs = qubit(qtok), clbits(ctok)
        if len(qs) != len(cs):
            raise QecxError(f"measure width mismatch: {qtok} -> {ctok}")
        ops.extend(Op("measure", (q,), (), c) for q, c in zip(qs, cs))

    def statement(s: str, ops: list, top: bool) -> None:
        if s.startswith(("OPENQASM", "include", "gate ", "opaque ", "defcalgrammar")):
            return
        m = _LET_RE.match(s)
        if m:
            aliases[m.group(1)] = tuple(clbits(m.group(2)))
            return
        m = _DECL_RE.match(s)
        m2 = _DECL2_RE.match(s)
        m3 = _SINGLE_DECL_RE.match(s)
        if m:
            declare(m.group(1), m.group(3), int(m.group(2)), top)
            return
        if m2:
            declare("qubit" if m2.group(1) == "qreg" else "bit", m2.group(2), int(m2.group(3)), top)
            return
        if m3:
            declare(m3.group(1), m3.group(2), 1, top)
            return
        m = _MEAS3_RE.match(s)
        if m:
            measure(ops, m.group(2), m.group(1))
            return
        m = _MEAS2_RE.match(s)
        if m:
            measure(ops, m.group(1), m.group(2))
            return
        if _ASSIGN_RE.match(s) or _keyword(s) in ("int", "uint", "float", "bool", "angle", "input",
                                                   "output", "const"):
            unsupported(f"classical assignment/declaration is not supported: {s[:60]}")
            return
        if s in ("barrier;", "barrier ;"):
            ops.append(Op("barrier", tuple(range(counts["q"]))))
            return
        m = _GATE_RE.match(s)
        if m:
            gate(ops, s, m)
            return
        if strict:
            raise QecxError(f"unsupported QASM statement: {s[:80]}")

    def gate(ops: list, s: str, m) -> None:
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
            return
        if any(len(g) != 1 for g in operands):
            # Broadcast over whole registers (QASM register-level gate call).
            width = max(len(g) for g in operands)
            if any(len(g) not in (1, width) for g in operands):
                raise QecxError(f"register size mismatch in {s!r}")
            for i in range(width):
                ops.append(Op(name, tuple(g[0] if len(g) == 1 else g[i] for g in operands), params))
            return
        ops.append(Op(name, tuple(g[0] for g in operands), params))

    ops = block(text, True)
    return ParsedCircuit(counts["q"], counts["c"], tuple(ops), tuple(qorder), tuple(corder))


def _fmt(x: float) -> str:
    return repr(float(x))


def _condition_text(clbits: tuple, value: int, num_clbits: int, aliases: dict) -> str:
    if len(clbits) == 1:
        return f"c[{clbits[0]}]" if value else f"!c[{clbits[0]}]"
    if clbits == tuple(range(num_clbits)):
        return f"c == {value}"
    if clbits == tuple(range(clbits[0], clbits[0] + len(clbits))):
        return f"c[{clbits[0]}:{clbits[-1]}] == {value}"
    return f"{aliases[clbits]} == {value}"


def _emit_ops(ops, lines: list, num_clbits: int, aliases: dict, indent: str) -> None:
    for op in ops:
        if op.is_block:
            clbits, value = op.condition
            lines.append(f"{indent}if ({_condition_text(clbits, value, num_clbits, aliases)}) {{")
            _emit_ops(op.true_ops, lines, num_clbits, aliases, indent + "  ")
            if op.false_ops:
                lines.append(f"{indent}}} else {{")
                _emit_ops(op.false_ops, lines, num_clbits, aliases, indent + "  ")
            lines.append(f"{indent}}}")
            continue
        if op.name == "measure":
            lines.append(f"{indent}c[{op.clbit}] = measure q[{op.qubits[0]}];")
            continue
        args = ", ".join(f"q[{q}]" for q in op.qubits)
        if op.params:
            lines.append(f"{indent}{op.name}({', '.join(_fmt(p) for p in op.params)}) {args};")
        else:
            lines.append(f"{indent}{op.name} {args};")


def emit_qasm(num_qubits: int, num_clbits: int, ops) -> str:
    """Emit an op list as OpenQASM 3 on one ``q`` and one ``c`` register.

    Feed-forward blocks are written as ``if (...) { ... } else { ... }``; a
    register condition over non-contiguous clbits gets a ``let`` alias.
    """
    lines = ["OPENQASM 3.0;", 'include "stdgates.inc";', f"qubit[{num_qubits}] q;"]
    if num_clbits:
        lines.append(f"bit[{num_clbits}] c;")
    aliases: dict = {}
    for op in walk_ops(ops):
        if not op.is_block:
            continue
        clbits = op.condition[0]
        contiguous = clbits == tuple(range(clbits[0], clbits[0] + len(clbits)))
        if len(clbits) > 1 and not contiguous and clbits not in aliases:
            aliases[clbits] = f"_cond{len(aliases)}"
            lines.append(f"let {aliases[clbits]} = c[{{{', '.join(map(str, clbits))}}}];")
    _emit_ops(ops, lines, num_clbits, aliases, "")
    return "\n".join(lines) + "\n"
