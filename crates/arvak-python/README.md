# Arvak

Python API for Arvak, a Rust quantum compiler and hardware abstraction layer:
build or import circuits, compile them for a device, and run them on a local
simulator or on hardware from eleven platforms, with converters for Qiskit,
Cirq, Qrisp and PennyLane.

**3.0** is a correctness release: every framework integration is tested against
that framework's own simulator, and it adds classical feed-forward (dynamic
circuits), QECX import/export (Haiqu's QEC code format) and QDMI 1.4. Coming
from 2.x? Read the
[migration guide](https://github.com/hiq-lab/arvak/blob/main/docs/migration/3.0.0.md).

## Installation

```bash
pip install arvak
```

Extras:

```bash
pip install "arvak[qiskit]"     # Qiskit converter + BackendV2-style backend
pip install "arvak[cirq]"       # Cirq converter + cirq.Sampler
pip install "arvak[pennylane]"  # PennyLane converter + device
pip install "arvak[qrisp]"      # Qrisp backend client (qrisp >= 0.9)
pip install "arvak[qecx]"       # QECX import/export (Python >= 3.12)
pip install "arvak[optimize]"   # VQE, QAOA, PCE (numpy + scipy)
pip install "arvak[all]"        # everything
```

## Quick start

```python
import arvak

# Bell state
qc = arvak.Circuit("bell", num_qubits=2)
qc.h(0).cx(0, 1).measure_all()

# Run on the built-in statevector simulator
print(arvak.run_sim(qc, shots=1000))  # e.g. {'00': 503, '11': 497}

# Compile for IQM hardware (native prx/cz) on a linear coupling map
compiled = arvak.compile(
    qc,
    coupling_map=arvak.CouplingMap.linear(5),
    basis_gates=arvak.BasisGates.iqm(),
    optimization_level=2,
)
print(compiled.depth())

# OpenQASM 3 in and out
print(arvak.to_qasm(compiled))
qc2 = arvak.from_qasm("""
OPENQASM 3.0;
qubit[2] q;
bit[2] c;
h q[0];
cx q[0], q[1];
c = measure q;
""")
```

## Classical feed-forward

`if`/`else` on a measured bit or register works in the builder, in OpenQASM 3,
in the compiler (routing keeps the layout across both branches) and on the
simulator:

```python
import arvak

qc = arvak.Circuit("ff", num_qubits=2, num_clbits=2)
qc.h(0).measure(0, 0)
with qc.if_test((0, 1)) as else_:  # if c[0] == 1
    qc.x(1)
with else_:
    qc.z(1)
qc.measure(1, 1)

print(arvak.run_sim(qc, shots=1000))  # only '00' and '11'

qc3 = arvak.from_qasm("""
OPENQASM 3.0;
qubit[1] q;
bit[2] c;
x q[0];
c[0] = measure q[0];
if (c[0]) { x q[0]; }
c[1] = measure q[0];
""")
print(arvak.run_sim(qc3, shots=100))  # {'01': 100}
```

Backends without dynamic-circuit support reject such circuits instead of running
the branches unconditionally.

## Framework integrations

```python
import arvak
from qiskit import QuantumCircuit

qiskit_circuit = QuantumCircuit(2, 2)
qiskit_circuit.h(0)
qiskit_circuit.cx(0, 1)
qiskit_circuit.measure([0, 1], [0, 1])

# Qiskit -> Arvak -> Cirq
arvak_circuit = arvak.get_integration("qiskit").to_arvak(qiskit_circuit)
cirq_circuit = arvak.get_integration("cirq").from_arvak(arvak_circuit)
print(cirq_circuit)
```

```python
import pennylane as qml
from arvak.integrations.pennylane import ArvakDevice

dev = ArvakDevice(wires=2, backend="sim", shots=1000)

@qml.qnode(dev)
def circuit(x):
    qml.RX(x, wires=0)
    qml.CNOT(wires=[0, 1])
    return qml.expval(qml.PauliZ(0))

print(circuit(0.5))
```

Each integration converts both directions, including classical feed-forward
(Qiskit `if_test`, Cirq classical controls, PennyLane `qml.cond`, Qrisp `c_if`).

## QEC codes (QECX)

```python
import qecx
from arvak.integrations import qecx as aq

code = aq.load(qecx.examples.path("rotated_surface_d3.qecx"))
memory = aq.syndrome_circuit(code, rounds=3)
print(code)
```

`aq.embed` places a code circuit on a device's coupling map without SWAPs where
possible, and `aq.to_stim` exports to Stim with detectors for decoding.

## Hamiltonian simulation

```python
import arvak
from arvak.sim import HamiltonianTerm, Hamiltonian, TrotterEvolution

h = Hamiltonian.from_terms([
    HamiltonianTerm.zz(0, 1, -1.0),
    HamiltonianTerm.x(0, -0.5),
])
circuit = TrotterEvolution(h, t=1.0, n_steps=4).first_order()
print(arvak.run_sim(circuit, shots=1024))
```

## Variational algorithms

```python
from arvak.optimize import VQESolver, SparsePauliOp, QAOASolver, BinaryQubo

# VQE
h = SparsePauliOp([(-1.0, {0: "Z", 1: "Z"}), (-0.5, {0: "X", 1: "X"})])
result = VQESolver(h, n_qubits=2, n_layers=2, seed=0).solve()
print(result.energy)

# QAOA
qubo = BinaryQubo.from_dict(n=4, quadratic={(0, 1): -1, (1, 2): -1, (2, 3): -1, (0, 3): -1})
result = QAOASolver(qubo, p=2, seed=0).solve()
print(result.solution, result.cost)
```

## Links

- Documentation: https://arvak.io
- Source and issues: https://github.com/hiq-lab/arvak
- Changelog: https://github.com/hiq-lab/arvak/blob/main/CHANGELOG.md
- For a pip-installable compile step inside Qiskit, Cirq or PennyLane, see
  [arvak-lite](https://pypi.org/project/arvak-lite/).

## License

Apache-2.0
