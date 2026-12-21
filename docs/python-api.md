# Python API Reference

The `arvak` package is a thin PyO3 layer over the Rust core. This page
covers the stable, user-facing surface. Docstrings (`help(arvak.compile)`)
carry the full parameter details.

> Every Python snippet on this page is executed by CI
> (`crates/arvak-python/tests/test_doc_snippets.py`).

## Circuits

`Circuit(name, num_qubits=0)` builds circuits with a chainable gate API.
Gate methods take parameters first, qubit indices last.

```python
import arvak

qc = arvak.Circuit("demo", num_qubits=3)
qc.h(0).cx(0, 1)                 # single- and two-qubit gates chain
qc.rz(0.5, 2)                    # parameters first: rz(theta, qubit)
qc.u(0.1, 0.2, 0.3, 0)           # u(theta, phi, lam, qubit)
qc.prx(0.5, 0.25, 1)             # IQM native phased-RX: prx(theta, phi, qubit)
qc.ccx(0, 1, 2)
qc.measure_all()

assert qc.num_qubits == 3        # property
assert qc.depth() > 0            # method
```

Available gates: `x y z h s sdg t tdg sx p rx ry rz u prx` (single-qubit),
`cx cy cz ch cp crz swap iswap` (two-qubit), `ccx cswap` (three-qubit),
plus `barrier_all`, `reset`, `delay`, `measure(qubit, clbit)`,
`measure_all`. Classical bits are added implicitly by `measure_all` or
explicitly via `add_clbit()`.

Prebuilt circuits: `Circuit.bell()`, `Circuit.ghz(n)`, `Circuit.qft(n)`.

## Classical feed-forward (dynamic circuits)

A block `if (condition) { ... } else { ... }` runs a body depending on
mid-circuit measurement results. Conditions are on classical bit indices:
`(clbit, value)`, `(clbits, value)` for an integer formed from a list of
clbits (`clbits[0]` least significant), `(creg_name, value)` for a register
added with `add_creg`, or an `arvak.Condition`. Bodies nest.

```python
import arvak

# Qiskit-style context managers: the circuit's gate methods write into
# the open body.
qc = arvak.Circuit("teleport-x", num_qubits=2, num_clbits=2)
qc.h(0).measure(0, 0)
with qc.if_test((0, 1)) as else_:
    qc.x(1)
with else_:
    qc.h(1).h(1)
qc.measure(1, 1)
assert qc.has_control_flow()
assert set(arvak.run_sim(qc, shots=500)) == {"00", "11"}   # feed-forward per shot

# Explicit form with body circuits of the same width.
body = arvak.Circuit("body", num_qubits=2, num_clbits=2)
body.x(0)
qc.if_else(arvak.Condition.register([0, 1], 3), body)
blk = qc.if_else_blocks()[-1]
assert blk.condition.clbits == [0, 1] and blk.condition.value == 3

# OpenQASM 3 round trip and compilation keep the blocks.
assert "if (c[0]) {" in arvak.to_qasm(qc)
compiled = arvak.compile(qc, coupling_map=arvak.CouplingMap.linear(3),
                         basis_gates=arvak.BasisGates.iqm(), optimization_level=3)
assert compiled.has_control_flow()
```

`size()` and `depth()` count a block as one operation. Supported OpenQASM 3
subset: `if`/`else` (nested) with conditions `b`, `!b`, `b == 0|1|true|false`,
`b != ...`, `reg == int`, `reg != int` on registers, slices `c[a:b]`, sets
`c[{i, j}]` and `let` aliases. `while`, `for`, `switch`, `&&`/`||`, classical
variables and assignment raise a parse error. Only backends advertising the
`"dynamic_circuits"` feature (the simulator and IBM) accept blocks; every
other backend rejects them at `validate`/`submit`.

## Simulation

`run_sim(circuit, shots)` runs the built-in statevector simulator
(≤ 20 qubits, no network) and returns a `{bitstring: count}` dict:

```python
import arvak

counts = arvak.run_sim(arvak.Circuit.bell(), shots=1000)
assert set(counts) == {"00", "11"}
```

## Compilation

`compile(circuit, coupling_map=None, basis_gates=None, optimization_level=1)`
runs the full pipeline: layout, SWAP routing, basis translation, gate
optimization. Gates outside the target basis are decomposed automatically.

| Level | Layout | Routing |
|-------|--------------|---------------------------|
| 0 | trivial | greedy shortest-path SWAPs |
| 1 | trivial | SABRE (default) |
| 2–3 | dense region | SABRE + more optimization |

```python
import arvak

qc = arvak.Circuit("toffoli", num_qubits=3)
qc.ccx(0, 1, 2)

compiled = arvak.compile(
    qc,
    coupling_map=arvak.CouplingMap.linear(5),
    basis_gates=arvak.BasisGates.iqm(),
    optimization_level=2,
)
# After routing the circuit spans the whole device.
assert compiled.num_qubits == 5
```

**`CouplingMap`** — device connectivity. Constructors: `linear(n)`,
`star(n)`, `full(n)`, `from_edge_list(n, edges)`, or `CouplingMap(n)` plus
`add_edge(a, b)` calls.

**`BasisGates`** — target native gate sets: `ibm()` (rz/sx/x/cx),
`iqm()` (prx/cz), `heron()`, `universal()`, or any custom set via the
constructor. `gates()` and `contains(name)` inspect a set.

## Backends

One entry point for all eleven vendors — the HAL contract makes them
interchangeable:

```python
import arvak

print(arvak.list_backends())     # names + availability
```

```python
# doc-test: skip  (hardware backends need vendor credentials)
import arvak

backend = arvak.backend_for("iqm_garnet")
result = backend.run(qasm_string, shots=1024)
print(result.counts)
```

`backend.run()` takes an OpenQASM 3 string. Vendor adapters handle
authentication, submission, polling, and result decoding.

## QASM 3 I/O

`to_qasm(circuit)` emits standalone-valid OpenQASM 3 (includes
`stdgates.inc`, defines non-standard gates like `prx` inline, uses
`dt`-unit delays). `from_qasm(source)` parses it back — including
Qiskit's QASM 3 exports.

```python
import arvak

qasm = arvak.to_qasm(arvak.Circuit.bell())
assert 'include "stdgates.inc";' in qasm

roundtrip = arvak.from_qasm(qasm)
assert roundtrip.num_qubits == 2
```

## Framework integrations

Installed extras register automatically:

```python
import arvak

print(arvak.list_integrations())   # e.g. {'qiskit': True}
```

With `pip install arvak[qiskit]`, Arvak acts as a Qiskit provider, and
circuits convert in both directions:

```python
# doc-test: skip  (requires the qiskit extra)
from qiskit import QuantumCircuit
from arvak.integrations.qiskit import ArvakProvider

qc = QuantumCircuit(2, 2)
qc.h(0); qc.cx(0, 1); qc.measure_all()

backend = ArvakProvider().get_backend("sim")
print(backend.run(qc, shots=1000).result().get_counts())

# Direct conversion without the provider:
import arvak
arvak_qc = arvak.get_integration("qiskit").to_arvak(qc)
```

Qrisp, Cirq, and PennyLane integrations follow the same pattern; see
[INTEGRATION_GUIDE.md](INTEGRATION_GUIDE.md).

## Optional modules

- `arvak.nathan` — literature-grounded circuit analysis
  (`pip install arvak[nathan]`)
- `arvak.optimize` — VQE/QAOA workflows (see module docstrings)
