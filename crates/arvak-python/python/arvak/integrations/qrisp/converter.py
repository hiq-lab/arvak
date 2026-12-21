"""Qrisp circuit conversion utilities.

Qrisp -> Arvak
    The Qrisp circuit is flattened with ``qrisp.transpile`` (composite gates
    such as QFT blocks, ``mcx`` or arithmetic become elementary gates) and
    then emitted *directly* as OpenQASM 3.0 from Qrisp's instruction list.

    Earlier versions went through ``QuantumCircuit.qasm()`` (QASM 2.0, built
    by Qrisp's Qiskit converter) and a regex up-conversion. That path had
    three defects which the direct emitter fixes:

    * Qrisp's ``r(theta, phi)`` gate is simulated by Qrisp as
      ``U3(-theta, phi, -phi)`` but exported to Qiskit/QASM as Qiskit's
      ``RGate(theta, phi)``, a *different* unitary. Non-standard single-qubit
      gates are now emitted from the operation's own ``U3`` parameters, so
      Arvak runs exactly what Qrisp's simulator runs.
    * Circuits with several distinct global phases were exported with gate
      definitions named ``gphase_<id>`` that Arvak's parser rejects.
    * Every qubit/clbit became its own one-element register; the emitter
      now declares a single ``qubit[n] q`` and ``bit[m] c`` whose indices
      equal the positions in ``qc.qubits`` / ``qc.clbits``.

Arvak -> Qrisp
    Arvak's QASM 3.0 output is down-converted to QASM 2.0 and loaded with
    ``QuantumCircuit.from_qasm_str``. Qubit ``q[i]`` becomes ``qc.qubits[i]``
    and clbit ``c[j]`` becomes ``qc.clbits[j]``.
"""

from __future__ import annotations

import math
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from qrisp import QuantumCircuit

    import arvak

_INSTALL_HINT = (
    "Qrisp is required for this operation. "
    "Install with: pip install 'arvak[qrisp]'"
)

# Qrisp single-qubit gate names whose Qrisp unitary equals the OpenQASM 3
# ``stdgates.inc`` gate of the mapped name (up to global phase).
_NAMED_1Q = {
    'h': 'h', 'x': 'x', 'y': 'y', 'z': 'z',
    's': 's', 's_dg': 'sdg', 't': 't', 't_dg': 'tdg',
    'sx': 'sx', 'sx_dg': 'sxdg',
}
_PARAM_1Q = {'rx': 'rx', 'ry': 'ry', 'rz': 'rz', 'p': 'p'}

# Controlled Paulis that Qrisp keeps as ``ControlledOperation`` after
# transpilation (single control).
_CONTROLLED_PAULI = {'x': 'cx', 'y': 'cy', 'z': 'cz'}

# Bookkeeping operations without physical effect.
_SKIP = frozenset({'id', 'qb_alloc', 'qb_dealloc'})


def _require_qrisp() -> None:
    try:
        import qrisp  # noqa: F401
    except ImportError as exc:  # pragma: no cover - exercised without qrisp
        raise ImportError(_INSTALL_HINT) from exc


def _fmt(value: Any) -> str:
    """Format a gate parameter as an OpenQASM 3 expression."""
    try:
        number = float(value)
    except TypeError:
        # Symbolic (sympy) parameter: Arvak accepts free identifiers.
        return f'({value})'
    if not math.isfinite(number):
        raise ValueError(f'Non-finite gate parameter: {value!r}')
    return repr(number)


def _normalize_input(circuit) -> QuantumCircuit:
    """Accept a QuantumCircuit, QuantumSession or QuantumVariable."""
    from qrisp import QuantumCircuit, QuantumSession, QuantumVariable

    if isinstance(circuit, QuantumVariable):
        circuit = circuit.qs
    if isinstance(circuit, QuantumSession):
        circuit = circuit.compile()
    if not isinstance(circuit, QuantumCircuit):
        raise TypeError(
            'Expected a qrisp QuantumCircuit, QuantumSession or '
            f'QuantumVariable, got {type(circuit).__name__}'
        )
    return circuit


class _Emitter:
    """Emit a transpiled Qrisp circuit as OpenQASM 3.0 for Arvak."""

    def __init__(self, qc: QuantumCircuit):
        self.qc = qc
        self.qindex = {qb: i for i, qb in enumerate(qc.qubits)}
        self.cindex = {cb: i for i, cb in enumerate(qc.clbits)}
        self.lines: list[str] = []
        self.num_clbits = len(qc.clbits)
        self.has_measure = False

    def q(self, qubit) -> str:
        return f'q[{self.qindex[qubit]}]'

    def c(self, clbit) -> str:
        return f'c[{self.cindex[clbit]}]'

    def emit(self) -> str:
        for instr in self.qc.data:
            self._instruction(instr.op, list(instr.qubits), list(instr.clbits))
        header = ['OPENQASM 3.0;', 'include "stdgates.inc";']
        if self.qc.qubits:
            header.append(f'qubit[{len(self.qc.qubits)}] q;')
        if self.qc.clbits:
            header.append(f'bit[{len(self.qc.clbits)}] c;')
        return '\n'.join(header + self.lines) + '\n'

    # -- dispatch ---------------------------------------------------------

    def _instruction(self, op, qubits, clbits) -> None:
        from qrisp.circuit import ControlledOperation, U3Gate

        name = op.name
        if name in _SKIP:
            return
        if name == 'measure':
            self.has_measure = True
            self.lines.append(f'{self.c(clbits[0])} = measure {self.q(qubits[0])};')
        elif name == 'reset':
            self.lines.append(f'reset {self.q(qubits[0])};')
        elif name == 'barrier':
            if qubits:
                self.lines.append('barrier ' + ', '.join(self.q(x) for x in qubits) + ';')
        elif isinstance(op, U3Gate):
            self._u3(op, qubits[0])
        elif isinstance(op, ControlledOperation):
            self._controlled(op, qubits)
        elif type(op).__name__ == 'ClControlledOperation':
            raise NotImplementedError(
                f'Classically controlled operation {name!r} cannot be '
                'converted: Arvak does not support classical feed-forward '
                '(OpenQASM `if`) yet.'
            )
        elif getattr(op, 'definition', None) is not None:
            self._definition(op, qubits, clbits)
        else:
            raise NotImplementedError(
                f'Cannot convert Qrisp operation {name!r} '
                f'({type(op).__name__}) on {op.num_qubits} qubit(s) to Arvak.'
            )

    def _u3(self, op, qubit) -> None:
        name = op.name
        target = self.q(qubit)
        if name == 'gphase':
            if op.global_phase != 0:
                self.lines.append(f'gphase({_fmt(op.global_phase)});')
            return
        if name in _NAMED_1Q:
            self.lines.append(f'{_NAMED_1Q[name]} {target};')
            return
        if name in _PARAM_1Q:
            self.lines.append(f'{_PARAM_1Q[name]}({_fmt(op.params[0])}) {target};')
            return
        # Any other single-qubit gate (u3, r, prx, *_dg variants, gates built
        # from unitaries, ...): emit Qrisp's own U3 parameters. Qrisp's U3
        # matrix convention equals OpenQASM's U(theta, phi, lambda).
        self.lines.append(
            f'U({_fmt(op.theta)}, {_fmt(op.phi)}, {_fmt(op.lam)}) {target};'
        )

    def _controlled(self, op, qubits) -> None:
        base = op.base_operation
        num_ctrl = len(qubits) - base.num_qubits
        ctrl_state = getattr(op, 'ctrl_state', '1' * num_ctrl)
        if num_ctrl == 1 and base.name in _CONTROLLED_PAULI:
            ctrl, target = qubits
            flip = ctrl_state[0] == '0'
            if flip:
                self.lines.append(f'x {self.q(ctrl)};')
            self.lines.append(
                f'{_CONTROLLED_PAULI[base.name]} {self.q(ctrl)}, {self.q(target)};'
            )
            if flip:
                self.lines.append(f'x {self.q(ctrl)};')
            return
        if getattr(op, 'definition', None) is not None:
            self._definition(op, qubits, [])
            return
        raise NotImplementedError(
            f'Cannot convert controlled Qrisp operation {op.name!r} '
            f'({num_ctrl} control(s), base {base.name!r}) to Arvak.'
        )

    def _definition(self, op, qubits, clbits) -> None:
        """Inline an operation's definition circuit (recursively)."""
        definition = op.definition
        qmap = dict(zip(definition.qubits, qubits))
        cmap = dict(zip(definition.clbits, clbits))
        for instr in definition.data:
            self._instruction(
                instr.op,
                [qmap[x] for x in instr.qubits],
                [cmap[x] for x in instr.clbits],
            )


def qrisp_to_qasm3(circuit) -> str:
    """Emit a Qrisp circuit as OpenQASM 3.0 understood by Arvak's parser.

    Args:
        circuit: Qrisp ``QuantumCircuit``, ``QuantumSession`` or
            ``QuantumVariable`` (whose session is compiled).

    Returns:
        OpenQASM 3.0 source with one ``qubit[n] q`` register (``q[i]`` is
        ``qc.qubits[i]``) and one ``bit[m] c`` register (``c[j]`` is
        ``qc.clbits[j]``).
    """
    return _emit(circuit)[0]


def _emit(circuit) -> tuple[str, _Emitter]:
    """Transpile and emit; also return the emitter (clbit/measure info)."""
    _require_qrisp()
    from qrisp import transpile

    qc = _normalize_input(circuit)
    # Flatten composite gates (QFT blocks, mcx, arithmetic) into elementary
    # gates; Arvak's QASM parser does not expand user-defined gate bodies.
    flat = transpile(qc)
    emitter = _Emitter(flat)
    return emitter.emit(), emitter


def qrisp_to_arvak(circuit) -> arvak.Circuit:
    """Convert a Qrisp QuantumCircuit or QuantumSession to an Arvak Circuit.

    Args:
        circuit: Qrisp ``QuantumCircuit``, ``QuantumSession`` or
            ``QuantumVariable``.

    Returns:
        Arvak Circuit. Qubit ``i`` is ``qc.qubits[i]``, clbit ``j`` is
        ``qc.clbits[j]``.

    Raises:
        ImportError: If qrisp is not installed.
        NotImplementedError: For operations Arvak cannot represent
            (e.g. classically controlled gates).

    Example:
        >>> from qrisp import QuantumCircuit
        >>> qc = QuantumCircuit(2)
        >>> qc.h(0)
        >>> qc.cx(0, 1)
        >>> arvak_circuit = qrisp_to_arvak(qc)
    """
    import arvak

    return arvak.from_qasm(qrisp_to_qasm3(circuit))


def arvak_to_qrisp(circuit: arvak.Circuit) -> QuantumCircuit:
    """Convert an Arvak Circuit to a Qrisp QuantumCircuit.

    Uses OpenQASM as interchange: Arvak emits QASM 3.0, which is
    down-converted to QASM 2.0 for Qrisp's importer.

    Args:
        circuit: Arvak Circuit instance.

    Returns:
        Qrisp QuantumCircuit.

    Raises:
        ImportError: If qrisp is not installed.

    Example:
        >>> import arvak
        >>> qrisp_circuit = arvak_to_qrisp(arvak.Circuit.bell())
    """
    _require_qrisp()
    from qrisp import QuantumCircuit

    import arvak

    from .._qasm import qasm3_to_qasm2, split_global_phase

    qasm3_str, phase = split_global_phase(arvak.to_qasm(circuit))
    qc = QuantumCircuit.from_qasm_str(qasm3_to_qasm2(qasm3_str))
    if phase and qc.qubits:
        # QASM 2.0 has no global phase; re-apply it as Qrisp's gphase gate.
        qc.gphase(phase, qc.qubits[0])
    return qc
