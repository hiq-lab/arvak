# Arvak IR Specification

## Overview

The Arvak Intermediate Representation (IR) is a DAG-based circuit representation optimized for compilation and transformation passes. It draws inspiration from Qiskit's DAGCircuit while providing a Rust-native implementation.

## Core Types

### QubitId and ClbitId

Unique identifiers for quantum and classical bits within a circuit.

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct QubitId(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ClbitId(pub u32);
```

### Qubit and Clbit

Quantum and classical bits with optional register membership.

```rust
pub struct Qubit {
    pub id: QubitId,
    pub register: Option<String>,
    pub index: Option<u32>,
}

pub struct Clbit {
    pub id: ClbitId,
    pub register: Option<String>,
    pub index: Option<u32>,
}
```

## Gate Representation

### StandardGate

Enumeration of standard gates with known semantics.

```rust
pub enum StandardGate {
    // Single-qubit Pauli gates
    I, X, Y, Z,

    // Single-qubit Clifford gates
    H, S, Sdg, T, Tdg, SX, SXdg,

    // Single-qubit rotation gates
    Rx(ParameterExpression),
    Ry(ParameterExpression),
    Rz(ParameterExpression),
    P(ParameterExpression),
    U(ParameterExpression, ParameterExpression, ParameterExpression),

    // Two-qubit gates
    CX, CY, CZ, CH, Swap, ISwap,
    CRx(ParameterExpression),
    CRy(ParameterExpression),
    CRz(ParameterExpression),
    CP(ParameterExpression),
    RXX(ParameterExpression),
    RYY(ParameterExpression),
    RZZ(ParameterExpression),

    // Three-qubit gates
    CCX, CSwap,

    // IQM native gates
    PRX(ParameterExpression, ParameterExpression),
}
```

### Gate Qubit Counts

| Gate | Qubits | Notes |
|------|--------|-------|
| I, X, Y, Z, H, S, T, etc. | 1 | Pauli and Clifford |
| Rx, Ry, Rz, P, U, PRX | 1 | Parameterized single-qubit |
| CX, CY, CZ, Swap, etc. | 2 | Two-qubit gates |
| CCX, CSwap | 3 | Three-qubit gates |

### CustomGate

User-defined or decomposed gates.

```rust
pub struct CustomGate {
    pub name: String,
    pub num_qubits: u32,
    pub params: Vec<ParameterExpression>,
    pub matrix: Option<Vec<Complex64>>,
}
```

### GateKind

Either standard or custom.

```rust
pub enum GateKind {
    Standard(StandardGate),
    Custom(CustomGate),
}
```

### Gate

A gate with associated metadata.

```rust
pub struct Gate {
    pub kind: GateKind,
    pub label: Option<String>,
}
```

Gates carry no classical condition (removed in 3.0; feed-forward is an
[`IfElse`](#classical-feed-forward-ifelse) block). Deserializing a gate that
still has the pre-3.0 `"condition"` key fails instead of dropping it.

## Parameter Expressions

Symbolic or concrete parameter values.

```rust
pub enum ParameterExpression {
    Constant(f64),
    Symbol(String),
    Pi,
    Neg(Box<ParameterExpression>),
    Add(Box<ParameterExpression>, Box<ParameterExpression>),
    Sub(Box<ParameterExpression>, Box<ParameterExpression>),
    Mul(Box<ParameterExpression>, Box<ParameterExpression>),
    Div(Box<ParameterExpression>, Box<ParameterExpression>),
}
```

### Parameter Operations

| Method | Description |
|--------|-------------|
| `is_symbolic()` | Check if contains symbolic parameters |
| `as_f64()` | Get concrete value if not symbolic |
| `symbols()` | Collect all symbolic parameter names |
| `bind(name, value)` | Substitute a parameter value |

### Examples

```rust
use arvak_ir::parameter::ParameterExpression;
use std::f64::consts::PI;

// Constant
let angle = ParameterExpression::constant(PI / 2.0);

// Symbolic
let theta = ParameterExpression::symbol("theta");

// Expression: theta * pi / 2
let expr = theta.clone() * ParameterExpression::pi() / ParameterExpression::constant(2.0);

// Bind value
let bound = expr.bind("theta", 0.5);
assert!(!bound.is_symbolic());
```

## Instructions

### InstructionKind

The kind of instruction in a circuit.

```rust
pub enum InstructionKind {
    Gate(Gate),
    Measure,
    Reset,
    Barrier,
    Delay { duration: u64 },
    Shuttle { from_zone: u32, to_zone: u32 },
    NoiseChannel { model: NoiseModel, role: NoiseRole },
    IfElse(Box<IfElse>),
}
```

### Classical feed-forward (IfElse)

```rust
pub enum Condition {
    /// clbit == value
    Bit { clbit: ClbitId, value: bool },
    /// (Σ clbits[i]·2^i) == value, clbits[0] least significant, 1..=64 distinct bits
    Register { clbits: Vec<ClbitId>, value: u64 },
}

pub struct IfElse {
    pub condition: Condition,
    pub true_body: Vec<Instruction>,   // program order
    pub false_body: Vec<Instruction>,  // empty: no else
}
```

* Conditions name clbit ids, never register names (register names do not
  survive `Circuit::from_dag` or QASM lowering).
* The outer instruction's `qubits` are the sorted union of every qubit used
  in either body (recursively); its `clbits` are the condition bits plus
  every clbit used in either body. `Instruction::if_else` computes this
  closure; `CircuitDag::apply` rejects a block whose stored operands
  disagree (`IrError::InvalidControlFlow`). The DAG then orders the block
  against everything it reads or writes with no special casing.
* The condition is read once, at block entry; unmeasured clbits read 0.
  A global phase inside a body is unobservable and dropped by the compiler.
* Bodies may hold gates, measure, reset, barrier, delay, noise channels and
  nested blocks (depth ≤ 64); `Shuttle` is rejected.
* Canonical form: a one-bit register condition becomes `Bit`; a `Bit`
  condition with only an else body is inverted.
* Builders: `Circuit::if_then(cond, |b| ...)`, `Circuit::if_else(cond, |t| ...,
  |f| ...)`, `Circuit::append_if_else(block)`; `CircuitDag::has_control_flow()`,
  `max_block_depth()`. `num_ops()`/`depth()` count a block as one op.

### Instruction

A complete instruction with operands.

```rust
pub struct Instruction {
    pub kind: InstructionKind,
    pub qubits: Vec<QubitId>,
    pub clbits: Vec<ClbitId>,
}
```

### Instruction Constructors

```rust
// Gate instruction
Instruction::gate(Gate::standard(StandardGate::H), [q0])

// Measurement
Instruction::measure(q0, c0)

// Multi-qubit measurement
Instruction::measure_all([q0, q1], [c0, c1])

// Reset
Instruction::reset(q0)

// Barrier
Instruction::barrier([q0, q1, q2])

// Delay
Instruction::delay(q0, 100)
```

## Circuit DAG

### DagNode

A node in the circuit DAG.

```rust
pub enum DagNode {
    In(WireId),   // Input node for a qubit or clbit
    Out(WireId),  // Output node for a qubit or clbit
    Op(Instruction), // An instruction
}

pub enum WireId {
    Qubit(QubitId),
    Clbit(ClbitId),
}
```

### CircuitDag

DAG-based circuit representation.

```rust
pub struct CircuitDag {
    graph: DiGraph<DagNode, DagEdge>,
    qubit_inputs: HashMap<QubitId, NodeIndex>,
    qubit_outputs: HashMap<QubitId, NodeIndex>,
    clbit_inputs: HashMap<ClbitId, NodeIndex>,
    clbit_outputs: HashMap<ClbitId, NodeIndex>,
    global_phase: f64,
}
```

### DAG Structure

```
     In(q0)          In(q1)          In(c0)          In(c1)
       │               │               │               │
       │               │               │               │
       ▼               │               │               │
    ┌─────┐            │               │               │
    │  H  │            │               │               │
    └──┬──┘            │               │               │
       │               │               │               │
       └───────┬───────┘               │               │
               │                       │               │
               ▼                       │               │
           ┌──────┐                    │               │
           │  CX  │                    │               │
           └──┬───┘                    │               │
              │                        │               │
       ┌──────┴──────┐                 │               │
       │             │                 │               │
       ▼             ▼                 │               │
   ┌───────┐     ┌───────┐            │               │
   │Measure│     │Measure│            │               │
   └───┬───┘     └───┬───┘            │               │
       │             │                 │               │
       │             │                 │               │
       ▼             ▼                 ▼               ▼
    Out(q0)       Out(q1)          Out(c0)         Out(c1)
```

### DAG Operations

| Method | Description |
|--------|-------------|
| `add_qubit(id)` | Add a qubit to the DAG |
| `add_clbit(id)` | Add a classical bit to the DAG |
| `apply(instruction)` | Apply an instruction to the DAG |
| `topological_ops()` | Get operations in topological order |
| `get_instruction(node)` | Get instruction at a node |
| `remove_op(node)` | Remove an operation node |
| `substitute_node(node, replacement)` | Replace a node with multiple instructions |
| `num_qubits()` | Number of qubits |
| `num_ops()` | Number of operations |
| `depth()` | Circuit depth |

## Circuit Builder

High-level circuit construction API.

```rust
pub struct Circuit {
    name: String,
    qubits: Vec<Qubit>,
    clbits: Vec<Clbit>,
    dag: CircuitDag,
}
```

### Construction

```rust
// Empty circuit
let circuit = Circuit::new("my_circuit");

// With size
let circuit = Circuit::with_size("my_circuit", 5, 5);

// Add registers
let mut circuit = Circuit::new("my_circuit");
let qreg = circuit.add_qreg("q", 3);  // Returns [QubitId(0), QubitId(1), QubitId(2)]
let creg = circuit.add_creg("c", 3);  // Returns [ClbitId(0), ClbitId(1), ClbitId(2)]
```

### Gate Application

```rust
let mut circuit = Circuit::with_size("test", 2, 2);
let q0 = QubitId(0);
let q1 = QubitId(1);
let c0 = ClbitId(0);
let c1 = ClbitId(1);

circuit
    .h(q0)?           // Hadamard
    .cx(q0, q1)?      // CNOT
    .rz(PI/4.0, q0)?  // Rz rotation
    .measure(q0, c0)? // Measurement
    .measure(q1, c1)?;
```

### Pre-built Circuits

```rust
// Bell state
let bell = Circuit::bell()?;

// GHZ state
let ghz = Circuit::ghz(5)?;

// Quantum Fourier Transform
let qft = Circuit::qft(4)?;
```

## Matrix Representation

### Matrix2x2

2x2 complex matrix for single-qubit gates.

```rust
pub struct Matrix2x2 {
    pub data: [[Complex64; 2]; 2],
}
```

### Methods

| Method | Description |
|--------|-------------|
| `new(a00, a01, a10, a11)` | Create from elements |
| `identity()` | Identity matrix |
| `multiply(&self, other)` | Matrix multiplication |
| `adjoint()` | Conjugate transpose |
| `is_unitary(tolerance)` | Check unitarity |

### Standard Gate Matrices

```rust
// Pauli X
let x = Matrix2x2::new(
    Complex64::new(0.0, 0.0), Complex64::new(1.0, 0.0),
    Complex64::new(1.0, 0.0), Complex64::new(0.0, 0.0),
);

// Hadamard
let sqrt2_inv = 1.0 / 2.0_f64.sqrt();
let h = Matrix2x2::new(
    Complex64::new(sqrt2_inv, 0.0), Complex64::new(sqrt2_inv, 0.0),
    Complex64::new(sqrt2_inv, 0.0), Complex64::new(-sqrt2_inv, 0.0),
);
```

## Serialization

Most IR types (gates, parameters, instructions, custom gates) implement `Serialize` and `Deserialize` via serde for persistence. However, the top-level `Circuit` struct does **not** currently derive `Serialize`/`Deserialize`. Circuit I/O is handled through OpenQASM 3 via the `arvak-qasm3` crate.

```rust
// Serialize individual IR types (gates, parameters, etc.)
use serde_json;

let gate = StandardGate::PRX(
    ParameterExpression::constant(std::f64::consts::PI),
    ParameterExpression::constant(0.0),
);
let json = serde_json::to_string(&gate)?;

// For full circuit serialization, use QASM3:
use arvak_qasm3::{emit, parse};

let circuit = Circuit::bell()?;
let qasm = emit(&circuit)?;        // Circuit -> QASM3 string
let loaded = parse(&qasm)?;        // QASM3 string -> Circuit
```

> **Note:** Full JSON serialization of `Circuit` is planned but not yet implemented. Use QASM3 for circuit interchange.

## Error Handling

```rust
pub enum IrError {
    QubitNotFound(QubitId),
    ClbitNotFound(ClbitId),
    InvalidDag,
    InvalidNode,
    QubitCountMismatch { expected: u32, got: u32 },
    UnboundParameter(String),
    ParameterizedCircuit,
}

pub type IrResult<T> = Result<T, IrError>;
```

## IQM Native Gates

Arvak includes IQM's native gate set for efficient compilation.

### PRX Gate

Phased rotation around X-axis: PRX(θ, φ)

```
PRX(θ, φ) = Rz(φ) · Rx(θ) · Rz(-φ)
```

| Standard Gate | PRX Decomposition |
|---------------|-------------------|
| X | PRX(π, 0) |
| Y | PRX(π, π/2) |
| Rx(θ) | PRX(θ, 0) |
| Ry(θ) | PRX(θ, π/2) |
| H | PRX(π/2, -π/2) · PRX(π, π/4) |

### CZ Gate

Native two-qubit gate for IQM devices. CNOT is decomposed as:

```
CX(control, target) = H(target) · CZ(control, target) · H(target)
```

## Performance Considerations

1. **SmallVec** — Used for qubit/clbit lists (typically ≤3 elements)
2. **FxHashMap** — Fast hashing for internal maps
3. **Arena Allocation** — Considered for DAG nodes (future)
4. **Lazy Evaluation** — Parameter expressions evaluated on demand
