# Arvak Compilation Framework

## Overview

The Arvak compilation framework provides a pass-based transpilation system for transforming quantum circuits to target hardware. It follows the design patterns established by Qiskit while providing a Rust-native implementation.

## Compilation Pipeline

```
┌─────────────┐     ┌─────────────┐     ┌─────────────┐
│   Circuit   │────▶│ CircuitDag  │────▶│ PassManager │
│  (builder)  │     │    (IR)     │     │             │
└─────────────┘     └─────────────┘     └──────┬──────┘
                                               │
                    ┌──────────────────────────┘
                    │
                    ▼
┌─────────────────────────────────────────────────────────┐
│                    Compilation Stages                    │
│                                                         │
│  ┌─────────┐  ┌─────────┐  ┌─────────┐  ┌─────────┐    │
│  │ Layout  │─▶│ Routing │─▶│ Basis   │─▶│Optimize │    │
│  └─────────┘  └─────────┘  └─────────┘  └─────────┘    │
└─────────────────────────────────────────────────────────┘
                              │
                              ▼
                    ┌─────────────────┐
                    │ Compiled Circuit│
                    └─────────────────┘
```

## Pass Types

### Analysis Pass

Reads the circuit and writes analysis results to PropertySet. Does not modify the DAG.

```rust
pub trait AnalysisPass: Pass {
    fn analyze(&self, dag: &CircuitDag, properties: &mut PropertySet) -> CompileResult<()>;
}
```

### Transformation Pass

Modifies the CircuitDag to achieve a specific transformation goal.

```rust
pub trait TransformationPass: Pass {
    fn transform(&self, dag: &mut CircuitDag, properties: &PropertySet) -> CompileResult<()>;
}
```

### Pass Trait

Common interface for all passes.

```rust
pub trait Pass: Send + Sync {
    fn name(&self) -> &str;
    fn kind(&self) -> PassKind;
    fn run(&self, dag: &mut CircuitDag, properties: &mut PropertySet) -> CompileResult<()>;
    fn should_run(&self, dag: &CircuitDag, properties: &PropertySet) -> bool { true }
}

pub enum PassKind {
    Analysis,
    Transformation,
}
```

## PropertySet

Shared state for inter-pass communication.

```rust
pub struct PropertySet {
    pub layout: Option<Layout>,
    pub coupling_map: Option<CouplingMap>,
    pub basis_gates: Option<BasisGates>,
    // Custom properties via TypeId
}
```

### Layout

Mapping from logical qubits to physical qubits.

```rust
pub struct Layout {
    logical_to_physical: HashMap<QubitId, u32>,
    physical_to_logical: HashMap<u32, QubitId>,
}

impl Layout {
    fn add(&mut self, logical: QubitId, physical: u32);
    fn get_physical(&self, logical: QubitId) -> Option<u32>;
    fn get_logical(&self, physical: u32) -> Option<QubitId>;
    fn swap(&mut self, p1: u32, p2: u32);
}
```

### CouplingMap

Target device qubit connectivity.

```rust
pub struct CouplingMap {
    edges: Vec<(u32, u32)>,
    num_qubits: u32,
}

impl CouplingMap {
    fn linear(n: u32) -> Self;      // 0-1-2-3-...
    fn full(n: u32) -> Self;        // All-to-all
    fn star(n: u32) -> Self;        // 0 connected to all (IQM)
    fn is_connected(&self, q1: u32, q2: u32) -> bool;
}
```

### BasisGates

Target device native gate set.

```rust
pub struct BasisGates {
    gates: Vec<String>,
}

impl BasisGates {
    fn iqm() -> Self;   // ["prx", "cz", "measure", "barrier"]
    fn ibm() -> Self;   // ["id", "rz", "sx", "x", "cx", "measure", "barrier"]
    fn contains(&self, gate: &str) -> bool;
}
```

## PassManager

Orchestrates pass execution.

```rust
pub struct PassManager {
    passes: Vec<Box<dyn Pass>>,
}

impl PassManager {
    fn new() -> Self;
    fn add_pass(&mut self, pass: impl Pass + 'static);
    fn run(&self, dag: &mut CircuitDag, properties: &mut PropertySet) -> CompileResult<()>;
}
```

### PassManagerBuilder

Convenient construction with presets.

```rust
let properties = PropertySet::new()
    .with_target(
        CouplingMap::star(5),
        BasisGates::iqm(),
    );

let (pm, props) = PassManagerBuilder::new()
    .with_optimization_level(2)
    .with_properties(properties)
    .build();

let mut dag = circuit.into_dag();
pm.run(&mut dag, &mut props)?;
```

### Optimization Levels

| Level | Description |
|-------|-------------|
| 0 | No optimization, only required transformations |
| 1 | Light optimization (default) |
| 2 | Moderate optimization |
| 3 | Heavy optimization (potentially expensive) |

## Built-in Passes

### Layout Stage

#### TrivialLayout

Maps logical qubit i to physical qubit i.

```rust
pub struct TrivialLayout;

// Result: logical qubit 0 → physical qubit 0
//         logical qubit 1 → physical qubit 1
//         ...
```

#### DenseLayout

Selects a well-connected region of physical qubits based on circuit
interaction weights and device connectivity. Used by the default pipeline
at `optimization_level >= 2`; levels 0-1 use `TrivialLayout`.

```rust
pub struct DenseLayout;
```

### Routing Stage

#### BasicRouting

Greedy routing pass that inserts SWAP gates to satisfy connectivity constraints. Uses BFS to find shortest paths between non-adjacent qubits and inserts SWAPs along the path. Only used at `optimization_level = 0`; higher levels use `SabreRouting`.

```rust
pub struct BasicRouting;
```

#### NeutralAtomRouting

Routing pass for neutral-atom devices with zone-based qubit connectivity and shuttling.

```rust
pub struct NeutralAtomRouting;
```

#### SabreRouting

SWAP-based routing using the SABRE algorithm (Li et al., ASPLOS 2019).
This is the **default routing pass** at `optimization_level >= 1`.

- Maintains a front layer of executable gates
- Scores candidate SWAPs with a lookahead into upcoming gates
  ("extended set"), inserting far fewer SWAPs than `BasicRouting`
- Parameterized by extended-set size and weight

```rust
pub struct SabreRouting;
```

### Translation Stage

#### BasisTranslation

Decomposes gates to target basis gate set.

```rust
pub struct BasisTranslation;
```

**Decomposition Rules (IQM basis):**

| Source Gate | Decomposition |
|-------------|---------------|
| H | PRX(π/2, -π/2) · PRX(π, π/4) |
| X | PRX(π, 0) |
| Y | PRX(π, π/2) |
| Rx(θ) | PRX(θ, 0) |
| Ry(θ) | PRX(θ, π/2) |
| CX | H · CZ · H (on target) |

### Optimization Stage

#### Optimize1qGates

Merges consecutive single-qubit gates on the same qubit by computing the combined unitary matrix and decomposing back to a minimal gate sequence. Supports ZYZ, U3, and ZSX (IBM native) decomposition bases.

```rust
pub struct Optimize1qGates;

// Before: Rz(π/4) · Rz(π/4) · Rx(π/2)
// After:  Rz(π/2) · Rx(π/2)
```

#### CancelCX

Cancels adjacent CX gates on the same qubits.

```rust
pub struct CancelCX;

// Before: CX(a,b) · CX(a,b)
// After:  (identity, removed)
```

#### CommutativeCancellation

Uses gate commutation rules to merge adjacent same-type rotation gates (e.g., `Rz(a) + Rz(b) = Rz(a+b)`). Also detects diagonal gate commutation with CZ.

```rust
pub struct CommutativeCancellation;
```

#### ConsolidateBlocks

Consolidates runs of 2-qubit gates into single custom gates for KAK-based
resynthesis. Implemented, but not part of the default pipeline (see the
note in `manager.rs`).

## Classical feed-forward (if/else blocks)

Every pass treats an `IfElse` block as an opaque barrier at the outer level
(it is one DAG node on every qubit and clbit it touches, so nothing moves
into, out of or across it) and transforms the bodies by recursion through
one shared helper (`control_flow::map_blocks` / `run_on_blocks`). Passes
never create, delete, merge or reorder blocks; a body that optimizes away
leaves an empty block. A global phase produced inside a body is dropped.

**Routing rule.** Let `L` be the layout when control reaches a block. Each
body is routed from a copy of `L` and closed by a SWAP network on coupling
edges that restores `L` (the shorter of the reversed routing SWAPs and a
token-swapping network, `CouplingMap::permutation_swaps`). Both branches
therefore exit with the layout they entered with, and the outer layout is
unchanged by a block. SABRE routes the straight-line segments between
blocks and emits each block strictly between them, so a block is never
reordered against the measurement that feeds it. Only two-qubit *gates* are
routed (`is_gate() && len == 2`); barriers, multi-qubit measurements and
blocks are not.

**Verification.** `VerifyCompilation` checks branch projections: for every
assignment of branches (all `2^k` for `k ≤ 4` blocks, otherwise all-true,
all-false and 14 seeded random ones) the circuits with each block replaced
by its selected body must be equivalent, and the block structure and
conditions must be unchanged.

`NeutralAtomRouting` rejects circuits with blocks; `ConsolidateBlocks` treats
a block as a boundary and does not recurse.

## Custom Passes

### Implementing a Custom Pass

```rust
use arvak_compile::{Pass, PassKind, PropertySet, CompileResult};
use arvak_ir::dag::CircuitDag;

pub struct MyCustomPass {
    threshold: f64,
}

impl Pass for MyCustomPass {
    fn name(&self) -> &str {
        "MyCustomPass"
    }

    fn kind(&self) -> PassKind {
        PassKind::Transformation
    }

    fn run(&self, dag: &mut CircuitDag, properties: &mut PropertySet) -> CompileResult<()> {
        // Access target properties
        let basis = properties.basis_gates.as_ref();

        // Iterate over operations
        for (node, instr) in dag.topological_ops() {
            // Transform as needed
        }

        Ok(())
    }

    fn should_run(&self, dag: &CircuitDag, properties: &PropertySet) -> bool {
        // Conditionally skip this pass
        dag.num_ops() > 10
    }
}
```

### Adding Custom Pass to Manager

```rust
let mut pm = PassManager::new();
pm.add_pass(TrivialLayout);
pm.add_pass(BasicRouting);
pm.add_pass(MyCustomPass { threshold: 0.5 });
pm.add_pass(BasisTranslation);
```

## Target-Specific Compilation

### IQM Compilation

```rust
let iqm_properties = PropertySet::new()
    .with_target(
        CouplingMap::star(5),  // 5-qubit star topology
        BasisGates::iqm(),     // PRX, CZ
    );

let (pm, mut props) = PassManagerBuilder::new()
    .with_optimization_level(2)
    .with_properties(iqm_properties)
    .build();
```

### IBM Compilation

```rust
let ibm_properties = PropertySet::new()
    .with_target(
        CouplingMap::linear(5),  // Example linear topology
        BasisGates::ibm(),       // id, rz, sx, x, cx
    );

let (pm, mut props) = PassManagerBuilder::new()
    .with_optimization_level(2)
    .with_properties(ibm_properties)
    .build();
```

## Error Handling

```rust
pub enum CompileError {
    Ir(IrError),
    MissingCouplingMap,
    MissingLayout,
    MissingBasisGates,
    RoutingFailed { qubit1: u32, qubit2: u32 },
    GateNotInBasis(String),
    PassFailed { name: String, reason: String },
    InvalidConfiguration(String),
    CircuitTooLarge { required: usize, available: u32 },
    MeasurementViolation { gate_name: String, qubit: u32, detail: String },
}
```

### Handling Compilation Errors

```rust
match pm.run(&mut dag, &mut props) {
    Ok(()) => println!("Compilation successful"),
    Err(CompileError::RoutingFailed { qubit1, qubit2 }) => {
        eprintln!("Cannot route: qubits {} and {} not connected", qubit1, qubit2);
    }
    Err(CompileError::GateNotInBasis(gate)) => {
        eprintln!("Gate '{}' not supported by target", gate);
    }
    Err(e) => eprintln!("Compilation failed: {}", e),
}
```

## Performance Considerations

1. **Pass Ordering** — Order passes to minimize repeated work
2. **Conditional Execution** — Use `should_run()` to skip unnecessary passes
3. **DAG Operations** — Batch node modifications when possible
4. **Parallelization** — Some passes can run in parallel (future work)

## Future Passes

| Pass | Stage | Description |
|------|-------|-------------|
| SabreLayout | Layout | Error-aware qubit selection |
| GateDirection | Translation | Respect native gate directions |
| RemoveResetInZeroState | Optimization | Remove resets on |0⟩ |
| OptimizeSwapBeforeMeasure | Optimization | Eliminate SWAPs before measurement |
| ContractIdleWires | Optimization | Remove unused qubits |
| PulseSchedule | Scheduling | Pulse-level timing |
