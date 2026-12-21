"""Shared OpenQASM 2.0 ↔ 3.0 structural conversion helpers.

Several framework integrations (Cirq, Qrisp) exchange circuits with Arvak
through OpenQASM but only speak QASM 2.0, while Arvak's parser and emitter
speak QASM 3.0. These helpers translate the declaration syntax between the
two versions; gate bodies pass through unchanged.
"""

from __future__ import annotations

import math
import re

_GPHASE_RE = re.compile(r'^\s*gphase\s*\(\s*([^;]*?)\s*\)\s*;\s*$')


def split_global_phase(qasm3: str) -> tuple[str, float]:
    """Remove top-level ``gphase(θ);`` statements and return their sum.

    Arvak's emitter writes a circuit's global phase as ``gphase(θ);``
    (OpenQASM 3). OpenQASM 2 has no global-phase statement, so callers that
    down-convert strip it here and re-apply the phase in the target
    framework's own representation.

    Only numeric literals (as Arvak's emitter writes them after constant
    folding, plus ``pi`` multiples) are accepted; anything else raises
    ``ValueError`` instead of being silently dropped.
    """
    phase = 0.0
    out = []
    for line in qasm3.splitlines():
        m = _GPHASE_RE.match(line)
        if m is None:
            out.append(line)
            continue
        phase += _eval_phase(m.group(1))
    return '\n'.join(out), phase


def _eval_phase(expr: str) -> float:
    text = expr.replace('π', 'pi').strip()
    try:
        return float(text)
    except ValueError:
        pass
    m = re.fullmatch(r'(-?)\s*(?:([0-9.eE+-]+)\s*\*\s*)?pi(?:\s*/\s*([0-9.eE+-]+))?', text)
    if m is None:
        raise ValueError(f'unsupported gphase expression: {expr!r}')
    value = math.pi * float(m.group(2) or 1.0) / float(m.group(3) or 1.0)
    return -value if m.group(1) else value


def qasm2_to_qasm3(qasm2: str) -> str:
    """Convert QASM 2.0 output to QASM 3.0 for Arvak's parser.

    Arvak's parser only accepts QASM 3.0 declaration syntax.

    Handles the structural differences:
    - ``OPENQASM 2.0;`` → ``OPENQASM 3.0;``
    - ``include "qelib1.inc";`` → removed
    - ``qreg name[N];`` → ``qubit[N] name;``
    - ``creg name[N];`` → ``bit[N] name;``
    - ``measure q[i] -> c[j];`` → ``c[j] = measure q[i];``
    - Comments (``//``) are passed through.
    """
    lines = qasm2.splitlines()
    out = []
    for line in lines:
        stripped = line.strip()

        if stripped.startswith('OPENQASM'):
            out.append('OPENQASM 3.0;')
            continue

        if stripped.startswith('include'):
            continue

        m = re.match(r'qreg\s+(\w+)\[(\d+)\];', stripped)
        if m:
            out.append(f'qubit[{m.group(2)}] {m.group(1)};')
            continue

        m = re.match(r'creg\s+(\w+)\[(\d+)\];', stripped)
        if m:
            out.append(f'bit[{m.group(2)}] {m.group(1)};')
            continue

        m = re.match(r'measure\s+(\w+)\[(\d+)\]\s*->\s*(\w+)\[(\d+)\];', stripped)
        if m:
            out.append(f'{m.group(3)}[{m.group(4)}] = measure {m.group(1)}[{m.group(2)}];')
            continue

        out.append(line)

    return '\n'.join(out)


def qasm3_to_qasm2(qasm3: str) -> str:
    """Convert Arvak's QASM 3.0 output to QASM 2.0 for frameworks that need it.

    Handles the structural differences:
    - ``OPENQASM 3.0;`` → ``OPENQASM 2.0;`` + ``include "qelib1.inc";``
    - ``qubit[N] q;`` → ``qreg q[N];``
    - ``bit[N] c;`` → ``creg c[N];``
    - ``c[i] = measure q[i];`` → ``measure q[i] -> c[i];``
    - ``gphase(θ);`` → removed (QASM 2.0 cannot express a global phase;
      use :func:`split_global_phase` first to recover it)
    """
    lines = split_global_phase(qasm3)[0].splitlines()
    out = []
    for line in lines:
        stripped = line.strip()

        if stripped.startswith('OPENQASM'):
            out.append('OPENQASM 2.0;')
            out.append('include "qelib1.inc";')
            continue

        if stripped.startswith('include'):
            continue

        m = re.match(r'qubit\[(\d+)\]\s+(\w+);', stripped)
        if m:
            out.append(f'qreg {m.group(2)}[{m.group(1)}];')
            continue

        m = re.match(r'bit\[(\d+)\]\s+(\w+);', stripped)
        if m:
            out.append(f'creg {m.group(2)}[{m.group(1)}];')
            continue

        m = re.match(r'(\w+)\[(\d+)\]\s*=\s*measure\s+(\w+)\[(\d+)\];', stripped)
        if m:
            out.append(f'measure {m.group(3)}[{m.group(4)}] -> {m.group(1)}[{m.group(2)}];')
            continue

        out.append(line)

    return '\n'.join(out)
