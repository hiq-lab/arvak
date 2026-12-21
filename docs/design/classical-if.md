# Design: classical `if`/`else` feed-forward (dynamic circuits) for Arvak 3.0

Status: **implemented** for 3.0.0 (all phases 1-7; landed from `feat/classical-if` into `release/3.0.0`, see §19). Originally proposed on base `release/3.0.0` @ `5fe23c6`.
Scope: Arvak core IR, DAG, compiler passes, OpenQASM 3 parser/emitter, statevector simulator,
HAL capability gating, Python bindings, framework integrations (Qiskit, Cirq, PennyLane, Qrisp, QECX/Stim).

---

## 0. Summary of decisions

| # | Decision |
|---|----------|
| D1 | New structured instruction `InstructionKind::IfElse(Box<IfElse>)` with a `Condition` and two bodies (`true_body`, `false_body`) that are `Vec<Instruction>` in program order. Bodies may contain gates, measure, reset, barrier, delay, noise channels and nested `IfElse`. |
| D2 | `Condition` is expressed on **clbit ids**, never on register names: `Bit { clbit, value: bool }` or `Register { clbits: Vec<ClbitId>, value: u64 }` (little-endian, `clbits[0]` = LSB, OpenQASM 3 / Qiskit convention). |
| D3 | The outer `Instruction` of an `IfElse` carries `qubits` = sorted union of every qubit touched in either body (recursively) and `clbits` = sorted union of condition clbits and every clbit written in either body. The DAG then wires it like any other node: a block is a single DAG node that orders against everything it reads or writes. |
| D4 | Passes treat an `IfElse` node as an **opaque barrier at the outer level** and **recurse into the bodies** with the same pass (via one shared helper). No pass moves an operation into, out of, or across a block. |
| D5 | Routing: each body is routed starting from the layout at block entry; each body is closed by a SWAP network that **restores the entry layout**, so both branches exit with the layout they entered with. The outer layout is unchanged by a block. Sabre routes straight-line segments between blocks; blocks are routing fences. |
| D6 | Simulator: any circuit with an `IfElse` runs as per-shot trajectories (the path that already exists for mid-circuit measurement, 62ca5c4); conditions are evaluated against the shot's classical register at block entry. |
| D7 | `Gate::condition`, `Gate::with_condition`, `ClassicalCondition` and `IrError::UnsupportedCondition` are **removed** (breaking, 3.0). A serialized gate that still carries a `"condition"` key fails to deserialize instead of being silently dropped. |
| D8 | Backends opt in with the existing HAL feature string `"dynamic_circuits"`. Every adapter's `validate()` (and therefore `submit()`) rejects a circuit containing `IfElse` unless its capabilities list that feature. Initially: `sim` and `ibm` advertise it; everything else rejects loudly. |
| D9 | OpenQASM 3 subset: `if (cond) { ... } [else { ... }]`, nested, with conditions `b`, `!b`, `b == true/false/0/1`, `b != ...`, `reg == int`, `reg != int`, `reg[a:b] == int`, alias via `let x = reg[a:b];` / `let x = reg[{i,j,...}];`. Out of scope: `while`, `for`, `switch`, `&&`/`||`, classical arithmetic and assignment, `break`/`continue`, `end`. |

---

## 1. Current state (surveyed on `release/3.0.0` @ 5fe23c6)

* **IR** (`crates/arvak-ir/src/instruction.rs`): `InstructionKind = Gate | Measure | Reset | Barrier | Delay | Shuttle | NoiseChannel`. `Gate` has an `Option<ClassicalCondition { register: String, value: u64 }>`; since 2b79220 `CircuitDag::validate_instruction` rejects any gate whose `condition` is `Some` with `IrError::UnsupportedCondition` because no DAG edge, pass, or emitter honored it.
* **DAG** (`dag.rs`): petgraph `DiGraph`; one wire per qubit and clbit; `apply()` threads an op onto every wire in `inst.qubits` and `inst.clbits` (`wire_front` index, O(1)). Classical wires are therefore already full ordering edges (read == write). `topological_ops()` is Kahn's algorithm with smallest-index-first, so it reproduces program order for DAGs built by `apply`.
* **Registers are not in the DAG**: `Circuit::from_dag` rebuilds `Clbit::new(id)` without register names, and the QASM3 lowering uses `Circuit::with_size` (unnamed clbits). The emitter always writes one flat `bit[n] c;`. Any condition that names a register would therefore be unresolvable after the first compile pass. That is why D2 uses clbit ids.
* **Passes** (`crates/arvak-compile/src/passes`): every pass iterates `dag.topological_ops()` and matches on `InstructionKind`. Translation, BasicRouting and Sabre **rebuild** the DAG. 1q-run collection and cancellation stop at any non-`Gate` op. Sabre (`sabre_routing.rs`) schedules non-routed ops around routed 2q gates using qubit **and clbit** dependencies, but it treats every `qubits.len() == 2 && !is_barrier()` instruction as a routable 2q gate, and it refuses `qubits.len() >= 3`. BasicRouting has the same 2-qubit test.
* **QASM3**: the lexer has `if`/`else`/`while`; `parse_if` builds `Statement::If`; lowering returns `"If statements not yet supported"`. `parse_primary_expr` has no postfix `[...]`, hence `arvak.from_qasm('... if (c[0]) { x q[0]; }')` fails with `expected ), found [`. `!` is parsed as arithmetic `Neg` (marked TODO). The emitter (`emit`, `emit_qasm2`) calls `check_unconditioned` on each gate.
* **Simulator** (`adapters/arvak-adapter-sim/src/simulator.rs`): terminal-only circuits run once and are sampled. Reset or any op after a measurement switches to per-shot trajectories that keep a `clbits: Vec<bool>` per shot. That is exactly the state a condition needs.
* **HAL**: `Capabilities.features: Vec<String>` already documents `"dynamic_circuits"`. IBM advertises it. Nobody checks it.
* **QDMI device** (`crates/arvak-qdmi-device`): accepts QASM3 programs and forwards them over gRPC → `arvak_qasm3::parse` → backend (sim). It inherits parser and simulator support with no device-specific code.
* **Python**: Qiskit ↔ Arvak goes through QASM3 both ways (`qasm3.dumps` → `arvak.from_qasm`; `arvak.to_qasm` → `qiskit_qasm3_import`). Cirq and Qrisp go through QASM2 text helpers in `integrations/_qasm.py` (Qrisp has its own QASM3 writer). PennyLane: `pennylane_to_arvak` defers `qml.cond` with `qml.defer_measurements`; `arvak_to_qfunc` rejects `if|for|while` ("Classical control flow is not supported"). QECX: `parse_qasm(strict=True)` raises `QecxUnsupportedError` on `if`, which makes every `feed_forward` variant (e.g. `knill_ec`, `reset_and_project`) unsupported.

Probes run against the installed toolchain (qiskit 2.6.3, qiskit-qasm3-import, cirq 1.8.0):

| Probe | Result |
|---|---|
| `qasm3.dumps` of `if_test((clbit,1))`/else, `if_test((creg,2))`, nested, `expr.logic_not` | `if (c[0]) {..} else {..}`, `if (d == 2) {..}`, nested `if (!c[1]) { if (c[0]) {..} }`, `if (!c[0]) {..}` |
| `qasm3.loads`: `if (c[0])`, `if (!c[0])`, `if (c == 3) .. else ..`, `if (c[1] == false)`, `if (c[1:2] == 2)`, `let d = c[1:2]; if (d == 2)`, `let d = c[{0,2}]; if (d == 2)`, measure/reset inside a body | all OK |
| `qasm3.loads`: `if (c[0] && !c[1])`, `let d = c[0] ++ c[2];`, `if (c[0] == 1)` | rejected ("unhandled binary operator '&&'", "type error", "bit == const int") |
| Aer: `if_test`/else on a measured bit; `c[0:1] == 2` after measuring `c[1]=1` | deterministic outcomes as expected, slice is LSB-first |
| Cirq `to_qasm` of `X.with_classical_controls('m')` (1-bit key) | QASM2 `if (m_m==1) x q[1];` |
| Cirq `to_qasm`, multi-bit key | raises `ValueError: QASM is defined only for single-bit classical conditions.` |
| Cirq `circuit_from_qasm`: `if(c==1) x q[1];` and `if(c[0]==1) x q[1];` | both import, as `conditions=[Eq(c_0,1), Eq(c_1,0)]` and `[Eq(c_0,1)]` |

---

## 2. Scope

### 2.1 In scope (3.0)

* One- and two-armed `if`, nested to arbitrary depth (bounded by a recursion limit of 64, the same as gate inlining).
* Conditions: a single bit against a constant, or an integer formed from a set of bits against a constant (equality / inequality).
* Bodies: anything a top-level circuit may contain (gates incl. custom matrices, measure, reset, barrier, delay, noise channels, nested `IfElse`). `Shuttle` inside bodies is rejected (neutral-atom zone semantics are out of scope).
* End-to-end support: parse, build (Rust and Python), compile (all default pipeline passes at levels 0 to 3 with and without coupling map and basis), simulate, emit, and round-trip through Qiskit, Cirq, PennyLane, Qrisp and QECX/Stim, plus loud rejection on backends that cannot execute feed-forward.

### 2.2 Out of scope (explicit errors, no silent fallback)

* `while`, `for`, `switch`, `break`, `continue`, `end`, `return`, subroutines (`def`), `extern`.
* Classical expressions beyond D9: `&&`, `||`, `^`, arithmetic, comparisons `<`/`>`, `int`/`uint`/`bool` variables, and classical assignment (`c[0] = 1;`, `c = c ^ 1`). Today `Statement::Assignment` is **silently skipped** by the lowering. This design changes that to a `ParseError` because an assignment between a measurement and an `if` would otherwise change the meaning of the program without notice (see §8.2).
* Qiskit `expr` conditions other than bit, register and `logic_not(bit)`. They export to `&&`/`||` and the parser rejects them with a clear message, which surfaces as `QiskitConversionError`.
* Neutral-atom routing (`NeutralAtomRouting`, `ZoneAssignment`) of circuits that contain blocks: `PassFailed` with an explicit reason.
* `ConsolidateBlocks` (not in the default pipeline) does not recurse; it treats a block as a boundary.
* Cirq `ArvakSampler` stays terminal-measurement-only (`test_classically_controlled_rejected` is unchanged).

---

## 3. IR representation

### 3.1 Types (`crates/arvak-ir/src/control_flow.rs`, new)

```rust
/// A classical condition evaluated once, when control reaches the block.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Condition {
    /// `clbit == value`.
    Bit { clbit: ClbitId, value: bool },
    /// `(Σ_i clbits[i] · 2^i) == value`; `clbits[0]` is the least significant bit.
    /// 1 ≤ clbits.len() ≤ 64, clbits distinct, value < 2^len.
    Register { clbits: Vec<ClbitId>, value: u64 },
}

impl Condition {
    pub fn bit(clbit: ClbitId, value: bool) -> Self;
    pub fn register(clbits: impl IntoIterator<Item = ClbitId>, value: u64) -> IrResult<Self>;
    pub fn clbits(&self) -> &[ClbitId];              // read set
    pub fn evaluate(&self, read: impl Fn(ClbitId) -> bool) -> bool;
    /// Canonical form: a 1-bit Register becomes Bit.
    pub fn normalized(self) -> Self;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IfElse {
    pub condition: Condition,
    pub true_body: Vec<Instruction>,
    pub false_body: Vec<Instruction>,   // empty == no else
}

// instruction.rs
pub enum InstructionKind { /* existing */, IfElse(Box<IfElse>) }

impl Instruction {
    /// Builds the outer instruction and computes the qubits/clbits closure (D3).
    pub fn if_else(condition: Condition, true_body: Vec<Instruction>,
                   false_body: Vec<Instruction>) -> IrResult<Self>;
    pub fn is_if_else(&self) -> bool;
    pub fn as_if_else(&self) -> Option<&IfElse>;
    /// Every clbit the block may write (measure targets in both bodies, recursively).
    pub fn written_clbits(&self) -> Vec<ClbitId>;
}
```

`Instruction::name()` returns `"if_else"`. The `Box` keeps `InstructionKind` small, since `Instruction` is cloned all over the passes.

### 3.2 Invariants (checked in `CircuitDag::validate_instruction`, recursively)

1. `inst.qubits == sorted_unique(qubits of every body instruction, recursively)` and `inst.clbits == sorted_unique(condition clbits ∪ written clbits)`. Builders compute this. A hand-built `Instruction` with an inconsistent closure is rejected (`IrError::InvalidControlFlow`), because routing and the DAG rely on the closure.
2. Every body instruction satisfies the existing per-instruction checks (gate arity, distinct qubits, qubits and clbits exist in the DAG).
3. The condition is well formed: `Register` has 1..=64 distinct clbits, `value < 2^len`. A value that cannot fit is rejected (loudly) rather than becoming a constant-false block.
4. No `Shuttle` inside a body. Nesting depth ≤ 64 (`IrError::ControlFlowTooDeep`).
5. A block with both bodies empty is legal (it is a no-op) but `Circuit::if_else` drops it instead of adding a node.

### 3.3 Semantics

* The condition is read **once**, at block entry. Measurements inside a body that write a condition clbit affect later blocks, not the running one (Qiskit and OpenQASM 3 semantics).
* Unmeasured clbits read 0.
* A global phase produced inside a body (e.g. by `Optimize1qGates` or basis translation in a body) is **discarded**. The branch is selected by a classical value, so the state is a classical mixture over branches and a phase on one branch is a global phase of that conditional state, which is unobservable. It must never be folded into the outer DAG's `global_phase`, which would be wrong because it would apply to both branches.

### 3.4 Alternatives considered

* **Keep `Gate::condition` (flat conditioned gates, Qiskit-legacy `c_if`).** This expresses neither else-branches, nor conditioned measure/reset, nor nesting, and it names registers that the DAG cannot resolve (§1). Every pass would still have to learn "this gate is not unconditional". Rejected.
* **Bodies as nested `CircuitDag`.** That makes `Instruction: PartialEq + Serialize` awkward because `CircuitDag` is neither, and it costs a full graph per body for the common case of one-gate bodies (QEC corrections). Passes that want DAG structure inside a body get it from the helper `IfElse::body_dag(branch, &outer_wires) -> CircuitDag` and convert back with `topological_ops()` (§5.1). Rejected as storage, kept as a pass-time view.
* **Flat jump-based IR (branch/label).** This breaks the DAG model and every pass. Rejected.

---

## 4. DAG

* `apply()` needs no structural change: an `IfElse` connects to every wire in `inst.qubits` and `inst.clbits` (D3). This gives the right dependencies:
  * read-after-write: a measure into `c0` precedes a block conditioned on `c0`,
  * write-after-read/write: a later measure into `c0` comes after a block that reads or writes `c0`,
  * all ops on any qubit of either body are ordered against the block.
  Two blocks that read the same clbit are serialized (conservative and correct, and it keeps program order stable for emit → parse round trips).
* `topological_ops()`, `depth()`, `num_ops()` count a block as one op. `Circuit::size()` and `depth()` in Python keep that meaning (documented).
* `verify_integrity()` additionally re-checks invariant 3.2.1 on every block node.
* New helpers: `CircuitDag::has_control_flow() -> bool` (O(ops), cached flag updated in `apply`/`remove_op`/`substitute_node`) and `CircuitDag::max_block_depth()`.
* `substitute_node` refuses to substitute a block by a non-block or the reverse unless the qubit and clbit closures are equal. No current caller does this.

---

## 5. Compiler passes

### 5.1 Shared machinery (`crates/arvak-compile/src/control_flow.rs`, new)

```rust
/// Rebuild `dag`, replacing every IfElse (recursively, innermost first) by one whose
/// bodies were transformed by `f`. Wires of a body DAG = the outer instruction's qubits/clbits.
pub(crate) fn map_blocks(
    dag: &mut CircuitDag,
    f: &mut dyn FnMut(&mut CircuitDag) -> CompileResult<()>,
) -> CompileResult<()>;

/// Convenience: run `pass` on every body with a *body-local* PropertySet clone
/// (layout/coupling are not meaningful here; routing has its own logic, §6).
pub(crate) fn run_on_blocks(pass: &dyn Pass, dag: &mut CircuitDag, props: &PropertySet)
    -> CompileResult<()>;
```

`map_blocks` builds the body DAG with `IfElse::body_dag`, runs `f`, reads it back through `topological_ops()` (program order), **drops the body DAG's global phase** (§3.3), and re-applies the outer instruction through `Instruction::if_else` so the closure is recomputed. Body transformation can change the closure: an optimization can remove the only gate on a qubit, or translation can add none. All passes use it, so there is exactly one recursion implementation.

### 5.2 Pass-by-pass behaviour

| Pass | Outer level | Inside bodies |
|---|---|---|
| `Unroll3q` | unchanged (a block is not a 3q gate) | **recurse**: ccx/cswap/wide measure in bodies are expanded, so routing never sees a wide op |
| `TrivialLayout` | unchanged | n/a |
| `DenseLayout` | a block is **not** counted as a 2q interaction even if `qubits.len()==2` (today it counts any 2-operand instruction) | **recurse** for the interaction count: 2q gates in either body count once |
| `BasicRouting`, `SabreRouting` | see §6 | see §6 |
| `NeutralAtomRouting`, `ZoneAssignment` | `PassFailed("control flow is not supported by neutral-atom routing")` if `has_control_flow()` | n/a |
| `BasisTranslation` | blocks are copied through `map_blocks` | **recurse** with the same basis; `is_in_basis` is applied per body gate; `translate_gate` errors propagate |
| `Optimize1qGates` | a block terminates the 1q run on every qubit in its closure (already true: it is not a `Gate`; a regression test pins it) | **recurse**: each body optimized independently; body phase discarded |
| `CancelCX`, `CommutativeCancellation` | immediate-successor check only fires for `Gate` successors, so nothing cancels across a block (regression test) | **recurse** |
| `ConsolidateBlocks` (not in default pipeline) | boundary | **no recursion** in 3.0 (documented) |
| `NoiseInjection` | unchanged for top-level ops | **recurse**, so gate/readout noise is injected for body gates; injected channels stay inside the body |
| `MeasurementBarrierVerification` | a block counts as a measurement-like boundary on all its qubits; the existing per-wire order check applies to the outer sequence | **recurse**, so the same check runs per body |
| `VerifyCompilation` | **branch-projection verification**, see §7 | (part of §7) |

The pass manager needs no change. Each listed pass calls `map_blocks`/`run_on_blocks` at the end (or the start, for `Unroll3q`) of its `run`.

---

## 6. Routing semantics

### 6.1 Rule

Let `L` be the layout when control reaches a block.

1. Route `true_body` starting from a clone `L_t := L`. SWAPs inserted for non-adjacent 2q gates update `L_t`. Measurements and every other body op are remapped through the current `L_t`.
2. Append to `true_body` a **restore network**: a SWAP sequence on coupling-map edges that maps `L_t` back to `L`.
3. Do the same for `false_body` from `L_f := L`, including the restore network. An empty `false_body` stays empty because there is nothing to restore.
4. The routed block is `IfElse{condition (clbits unchanged), routed bodies}`. Its closure is recomputed over **physical** qubits, so it includes ancilla positions that SWAPs crossed.
5. After the block, the outer layout is `L` again.

This rule is correct because both branches end in the same physical placement, which is the placement before the block. Everything after the block, including the final layout that `VerifyCompilation` and readout rely on, is therefore independent of which branch ran. It is the simplest rule with that property. It costs restore SWAPs only when a body needs routing SWAPs; QEC-style bodies (1q Pauli corrections) need none.

Considered and rejected: "route the true body, then force the false body to end in `L_t`". It saves SWAPs in one branch but makes the exit layout depend on routing decisions inside a body. It also needs a token-swap from `L` to `L_t` in the other branch anyway, so it is no cheaper in the worst case.

### 6.2 Restore network (`property.rs`: `CouplingMap::permutation_swaps(from: &Layout, to: &Layout) -> CompileResult<Vec<(u32,u32)>>`)

This is token swapping on a spanning tree. Take a BFS spanning tree of the connected component(s) touched by the permutation. Repeatedly pick a leaf `v` of the remaining tree, find the logical qubit whose target position is `v` (or none, for an unmapped position), bubble it from its current position to `v` along the unique tree path with SWAPs, then delete `v` from the tree. Already-placed leaves are never touched again, so the algorithm terminates with ≤ n·(n−1)/2 swaps and is exact. Positions with no logical qubit (ancillas) are free tokens. A disconnected path is reported as `RoutingFailed`. Unit tests cover the identity (0 swaps), a single transposition on adjacent and non-adjacent positions, random permutations on line, star, grid and heavy-hex maps, and check that the result reproduces `to` exactly.

### 6.3 BasicRouting

Refactor the body of `run` into `route_seq(ops: &[Instruction], layout: &mut Layout, cmap, out: &mut Vec<Instruction>)`. `IfElse` is handled by recursion as in §6.1. The 2q-gate test becomes `inst.is_gate() && inst.qubits.len() == 2`, so a block (or a 2-qubit barrier) is never "routed as a gate".

### 6.4 SabreRouting

Sabre reorders independent ops. That is fine inside a straight-line segment, but a block must stay a fence, and Sabre currently treats any 2-operand instruction as a routable gate. New structure:

```
segments = split ops at IfElse (program order): S0, B0, S1, B1, ..., Sk
layout = L0
for each item:
    S_i  -> sabre_pass(S_i, &layout)           // existing algorithm, unchanged
    B_i  -> route_block(B_i, &layout)          // §6.1; bodies routed with sabre_pass
                                               // (recursively segmented), + restore network
```

Because blocks are emitted strictly between the segment before and the segment after, every clbit and qubit dependency of a block holds by construction. Inside segments Sabre already respects clbit write-write order (`emit_ready_1q_ops`). The `>= 3`-qubit guard is applied to non-block ops only, and the 2q test becomes `is_gate() && len == 2`. `properties.initial_layout` stays `L0`. `properties.layout` is the layout after the last segment, which blocks do not change.

### 6.5 Interaction with `VerifyCompilation` and readout

A block leaves the layout unchanged, so the existing "embed via initial layout, read via final layout" scheme stays valid. A measurement inside a body is remapped through the body-local layout at that point, which is the physical position of that logical qubit at that moment and therefore correct.

---

## 7. Verification (`VerifyCompilation`)

Today the pass compares statevectors and treats measure and reset as identity. That has no meaning for a block, so it gets an extension. A circuit with `k` blocks (counted in program order at the top level, recursively flattened) has `2^k` branch assignments. For an assignment `a`, the **projection** `P_a(C)` replaces each block by the instructions of the selected body (recursively). Compilation preserves the block structure one-to-one: no pass creates, deletes, merges or reorders blocks, which `VerifyCompilation` asserts by comparing the block count and the condition sequence. Hence `P_a(before) ≅ P_a(after)` must hold for every `a`, with the same layouts as today. The pass checks all `2^k` assignments for `k ≤ 4` and otherwise all-true, all-false plus 14 seeded random assignments (each a full statevector comparison under the existing `TOLERANCE`, trials and qubit limit). Any condition-sequence mismatch or projected inequality returns `VerificationFailed`. This is falsification like the existing pass, not a proof. The exact semantic check is the refsim outcome-distribution oracle in the test plan (§13.1).

---

## 8. OpenQASM 3

### 8.1 Parser (`crates/arvak-qasm3/src/parser`, `ast.rs`, `lexer.rs`)

* `parse_primary_expr`: postfix indexing after an identifier: `name[expr]`, `name[a:b]` (inclusive end, per the spec) and `name[{i, j, ...}]` (set index). This yields `Expression::Index` / new `Expression::Slice{target,start,end}` / `Expression::IndexSet{target, indices}`.
* `!` becomes a new `Expression::Not(Box<Expression>)` (logical not) instead of `Neg`. `Neg` of a bit stays invalid. `~` is out of scope and gives an "unsupported operator" error.
* `let name = <bit-register expression>;` becomes `Statement::Alias { name, value }`. Lowering resolves it to a `Vec<ClbitId>` alias (qubit aliases out of scope: error). The lexer already has `Token::Let`; the statement parser does not use it yet.
* Lowering of `Statement::If` (`lowering.rs`): lower each branch into a scratch instruction list (gate calls, including inlined gate definitions, measure, reset, barrier, delay, nested `If`), then call `Circuit::if_else`. Condition lowering, from the expression AST:
  * `b` (indexed bit, or a 1-bit register) → `Bit{b, true}`; `!b` → `Bit{b,false}`;
  * `b == true|false|1|0`, `b != ...` (accepting ints 0/1 for bits, a superset of what Qiskit accepts) → `Bit`;
  * `R == n` / `R != n` where `R` is a register, slice, set-index or alias of width w ≤ 64 → `Register{bits, n}`. For `!=` the bodies are swapped (`if (R != n) A else B` ≡ `if (R == n) B else A`, with `B` empty when there is no else);
  * `n == R` (operands reversed) accepted;
  * `(cond)` parentheses accepted; anything else → `ParseError::Unsupported("condition ...: only bit, !bit, bit==const and register==const are supported")`.
  * A value that does not fit the width → `ParseError` (§3.2.3).
* `Statement::Assignment` changes from silently skipped to `ParseError::Unsupported("classical assignment")`. **Behaviour change**: grep shows no test relying on the skip. It is listed in breaking changes.
* `while`/`for`/`switch`: the existing `"... not yet supported"` errors are kept, with a message that names the supported subset.

### 8.2 Emitter (`emitter.rs`)

* `emit` (QASM3) writes a block as

  ```
  if (<cond>) {
    <true body, indented two spaces, recursively>
  } else {
    <false body>
  }
  ```

  It omits `else` when `false_body` is empty. Conditions are rendered as follows, choosing the first form that applies:
  1. `Bit{c,true}` → `c[i]`; `Bit{c,false}` → `!c[i]`;
  2. `Register` over all clbits `0..n` in order → `c == v`;
  3. `Register` over a contiguous ascending run → `c[a:b] == v`;
  4. otherwise → an alias hoisted after the `bit[n] c;` declaration, `let _cond{k} = c[{i, j, ...}];`, and `_cond{k} == v`.

  All four forms were verified to import into Qiskit (§1). `&&` is never emitted. A `gphase` inside a body is never emitted (§3.3).
* `emit_qasm2`: OpenQASM 2 can only express `if(creg==int) <single op>;` with no else. A block is emitted iff its condition is a `Register` over **all** clbits or a `Bit` in a 1-clbit circuit, its `false_body` is empty, and its body contains only gates and measures (each line `if(c==v) <op>;`, with nested blocks folded into the same condition only if trivially equal). Otherwise `ParseError::Unsupported("feed-forward not expressible in OpenQASM 2")`. Adapters using QASM2 (Quantinuum, DDSIM) do not advertise `dynamic_circuits`, so they reject earlier anyway (§11).
* `check_unconditioned` is deleted together with `Gate::condition` (D7).
* Round trip: `parse(emit(c))` must reproduce the same instruction tree (same condition after normalization, same bodies), and `emit(parse(emit(c))) == emit(c)` byte for byte. The second property is property-tested.

---

## 9. Simulator (`adapters/arvak-adapter-sim/src/simulator.rs`, `statevector.rs`)

* `needs_trajectories`: returns `true` if any `IfElse` exists.
* `compact_active_qubits`: collects active qubits recursively and remaps qubits inside bodies with the same index. Barriers and delays inside bodies are dropped like top-level ones.
* `clbit_readout`: scans bodies recursively for measurements. For trajectories the readout width is `circuit.num_clbits()`, so clbits that are only conditioned on, or measured only inside bodies, are reported.
* Trajectory loop: `fn exec(seq: &[Instruction], sv, clbits, rng)` handles `Measure` (collapse, write clbit), `IfElse` (evaluate `condition.evaluate(|c| clbits[c])`, recurse into the chosen body), and everything else via `sv.apply`. The shared unitary-prefix optimization still splits at the first measure, reset **or block**.
* `Statevector::apply` returns `Err("IfElse requires trajectory execution")` for a block. This guard makes it impossible to apply a block unconditionally by accident.
* Capabilities: the simulator adds `"dynamic_circuits"` and `"mid_circuit_measurement"` to `features`.
* Python `arvak.run_sim` keys are unchanged (HAL bit order, clbit 0 rightmost).

---

## 10. Python API (`crates/arvak-python`)

### 10.1 Rust IR builder (`crates/arvak-ir/src/circuit.rs`)

```rust
pub fn if_else(&mut self, condition: Condition,
               true_body: impl FnOnce(&mut Circuit) -> IrResult<()>,
               false_body: Option<impl FnOnce(&mut Circuit) -> IrResult<()>>)
    -> IrResult<&mut Self>;
pub fn if_then(&mut self, condition: Condition,
               body: impl FnOnce(&mut Circuit) -> IrResult<()>) -> IrResult<&mut Self>;
pub fn append_if_else(&mut self, block: IfElse) -> IrResult<&mut Self>;
```

The closures receive a scratch `Circuit::with_size(name, n_qubits, n_clbits)` with the same index space, and the scratch DAG's ops in program order become the body. The scratch circuit cannot add qubits or clbits: the builder rejects a body whose `num_qubits`/`num_clbits` grew.

### 10.2 Python (`src/circuit.rs`, `__init__.pyi`, `docs/python-api.md`)

```python
# explicit form (primitive)
qc.if_else(condition, true_body: Circuit, false_body: Circuit | None = None) -> Circuit
# Qiskit-style context managers
with qc.if_test((qc_clbit, 1)) as else_:
    qc.x(1)
with else_:
    qc.z(1)
```

* `condition` accepts: `(clbit, bool|0|1)` with `clbit` an `int` or `ClbitId`; `(list[ClbitId|int], int)` for a register value (LSB first); `(creg_name: str, int)`, resolved through the circuit's register table (`add_creg`), which exists in `arvak_ir::Circuit::clbits`; and `arvak.Condition` objects: `Condition.bit(c, True)`, `Condition.register([...], v)`.
* Body circuits for `if_else` must have the same `num_qubits` and `num_clbits` as `qc`; otherwise `ValueError`.
* `if_test` returns a context object. `__enter__` swaps `self.inner` with a scratch circuit of the same width (`std::mem::replace`), so every existing gate method transparently writes into the body. `__exit__` swaps back and appends the block. The `else_` object's `__enter__`/`__exit__` (allowed only if the block is still the **last** op, otherwise `RuntimeError("else_ must directly follow its if_test block")`) removes that node with `remove_op` and re-appends a combined block. If an exception occurs inside the `with`, `__exit__` restores the outer circuit and appends nothing. `add_qubit`/`add_clbit`/`add_qreg`/`add_creg`/`measure_all` inside an open block → `RuntimeError`.
* Introspection: `qc.has_control_flow() -> bool`. `qc.size()`/`depth()` count a block as one op (documented).
* `arvak.from_qasm`/`arvak.to_qasm` gain the §8 support automatically. `arvak.compile(...)` works on circuits with blocks at every optimization level.

---

## 11. Backends and the capability flag

* `arvak-hal/src/capability.rs`: `pub const FEATURE_DYNAMIC_CIRCUITS: &str = "dynamic_circuits";` plus `Capabilities::supports_dynamic_circuits()`.
* `arvak-hal/src/validation.rs` (new): `pub fn check_dynamic_circuits(circuit: &Circuit, caps: &Capabilities) -> Option<ValidationResult>` returns `Invalid { reasons: ["circuit contains classical feed-forward (if/else) but backend '<name>' does not support dynamic circuits"] }`.
* **Every** adapter's `validate()` calls it first. Since HAL v2 §3.3 rule 4 requires `submit()` to validate, submission is covered too. Adapters that build payloads by matching `InstructionKind` (AQT, IonQ, IQM, Quandela, dashboard DTO) get an explicit `InstructionKind::IfElse(_) => Err(HalError::InvalidCircuit(...))` arm as defence in depth. The enum is exhaustively matched everywhere today, so the compiler finds every site.
* Advertising `dynamic_circuits`: `sim` (new) and `ibm` (already advertised; IBM Sampler accepts OpenQASM 3 `if`/`else`). An IBM unit test asserts the emitted payload contains the `if` block. No live run. `braket`, `cudaq`, `scaleway`, `qdmi` (client), `quantinuum`, `ddsim`, `aqt`, `ionq`, `iqm`, `quandela` do **not** advertise it in 3.0 and therefore reject loudly. Enabling one of them later requires an executable oracle test.
* QDMI device library (`arvak-qdmi-device`) → gRPC → sim: it inherits support. The gRPC server's backend validation applies (sim advertises the feature).
* `arvak-auto` `inverse.rs`: the inverse of a circuit with a block is undefined, so it returns `Err` ("cannot invert a circuit with measurement-conditioned blocks"). `analysis.rs` recurses for gate counts. `arvak-eval` counts recursively. `arvak-dashboard` DTO renders `if_else` with condition text and nested op lists.

---

## 12. Framework integrations (`crates/arvak-python/python/arvak/integrations`)

### 12.1 Qiskit (QASM3 both ways)

* Qiskit → Arvak: `prepare_for_arvak` already recurses into control-flow blocks for unsupported ops and `transpile` lowers inside blocks. With the parser support, `if_test` on a clbit, on a register, with else, nested, and with `expr.logic_not(bit)` imports. `while_loop`/`for_loop`/`switch_case`/`box`, `expr` with `&&`/`||`/arithmetic → `QiskitConversionError` that names the construct. A pre-check walks `circuit.data` so the error does not come from deep inside the importer.
* Arvak → Qiskit: `qasm3.loads` imports all four emitted condition forms (§8.2). `_restore_standard_gates` must recurse into `IfElseOp.blocks`.
* Registers: Qiskit registers are flattened to `c` (already documented). Conditions on a Qiskit register survive as a slice condition on `c`. Round-trip equality is therefore checked semantically (Aer counts), not by register names.

### 12.2 Cirq (QASM2 text via `_qasm.py`)

* Cirq → Arvak: `qasm2_to_qasm3` learns `if (m_k==v) <op>;` → `if (m_k == v) { <op>; }` and `if (a==1 && b==0) <op>;` (what `ClassicallyControlledOperation._qasm_` emits for several 1-bit conditions) → nested `if (a == 1) { if (b == 0) { <op>; } }`. Multi-bit-key conditions already raise in Cirq; this surfaces as `ValueError` with Cirq's message. `SympyCondition` → Cirq raises.
* Arvak → Cirq: `qasm3_to_qasm2` lowers blocks whose condition is a `Bit` (`if(c[i]==v)`, accepted by `circuit_from_qasm`) or a whole-register `Register`. The true body is flattened into one `if(...) op;` line per statement. An else body with a `Bit` condition is emitted as `if(c[i]==!v) op;` lines; this is valid only because the bodies are checked to **not write** the condition bit, otherwise error. Nested blocks, measure/reset inside bodies, and non-whole-register conditions → `ValueError("... not expressible in Cirq's OpenQASM 2 importer")`. `test_classically_controlled_rejected` (Sampler path) is unchanged.

### 12.3 PennyLane

* PennyLane → Arvak (`_qasm3.tape_to_qasm3`): `qml.ops.Conditional` is exported natively instead of deferring. Let `mv = op.meas_val` over measurements `m_1..m_k` (their clbits are already assigned by `tape_to_qasm3`). If `k ≤ 4`, enumerate the `2^k` outcome tuples, keep those where `mv` is truthy, and emit one block per satisfying minterm: nested single-bit `if`s, i.e. a conjunction of bit equalities, around the converted `op.base`. Minterms are disjoint and the bodies write no clbits, so the sequence is exactly the original conditional. `k == 1` gives `if (c[i])` or `if (!c[i])`. If `k > 4`, or the base op contains measurements, keep the current `qml.defer_measurements` fallback (documented). `pennylane_to_arvak` drops the blanket `defer_measurements` call.
* Arvak → PennyLane (`converter._parse_qasm` / `_apply_qasm_to_pennylane`): the statement splitter becomes brace-aware. `if (...) { ... } else { ... }` becomes a `('if', condition, true_ops, false_ops)` op. When the qfunc is applied, the condition is built from the `MeasurementValue` most recently written to each clbit: `Bit` → `mv` or `~mv` (via `mv == v`); `Register` → `sum(mv_i * 2**i) == v`. Branches are applied as `qml.cond(cond, true_fn, false_fn)()`. A clbit that was never measured is constant 0, so the condition is folded statically. `for`/`while` still raise `"Classical control flow is not supported"` (message updated to name the construct).
* `ArvakDevice` keeps its current path. Switching it to native blocks is a follow-up.

### 12.4 Qrisp

* Qrisp → Arvak (`qrisp_to_qasm3`): `ClControlledOperation(base_op, num_control, ctrl_state)` on clbits `cl[:num_control]` → `Register{cl[:num_control], value(ctrl_state)}` (with `ctrl_state` decoded LSB-first as Qrisp does: `bin_rep(...)[::-1]`), with `base_op` (recursively, through its definition if needed) as the body. The writer emits the condition with the same four forms as §8.2, using an alias for non-contiguous clbits.
* Arvak → Qrisp: a block with a non-empty `false_body` cannot be expressed as one `c_if`. It is lowered to `c_if` with the complementary `ctrl_state` only for a `Bit` condition when the bodies do not write the condition bit, otherwise `NotImplementedError`. The true body becomes `op.c_if(num_control, ctrl_state)` per gate. Nested blocks become `c_if` on the concatenated control clbits (a conjunction, equivalent to nesting) when no inner body writes outer condition bits.

### 12.5 QECX (`integrations/qecx`)

* `_qasm.parse_qasm`: in addition to the flat `ops`, it parses `if (c[i]) { ... }` blocks into `Op("if_else", qubits, clbit=None, condition=(clbits, value), true_ops, false_ops)` using the same condition grammar. `strict=True` raises only for `while`/`for`/unsupported conditions. `emit_qasm` writes blocks back.
* `operation_circuit` stops raising for feed-forward variants. `knill_ec` and `reset_and_project` (and every `info.feed_forward` variant in the bundled examples) import as Arvak circuits with blocks.
* `_stim.py` (`to_stim`): a block with a `Bit` condition whose true body consists only of Pauli gates on data qubits and no else is exported as Stim feedback, `CX rec[-k] q` / `CY rec[-k] q` / `CZ rec[-k] q` (with `rec` offsets from the existing `record` map, and `value=false` realized by an extra unconditional Pauli plus feedback: `if(!b) P` ≡ `P; if(b) P`). It interacts with the Pauli-frame bookkeeping (`frames.flush`) exactly as an unconditional Pauli would. Any other block → `QecxUnsupportedError("feed-forward block not expressible in Stim: ...")`.
* `_embed.py`/`_noise.py`: noise insertion recurses into bodies.

---

## 13. Test plan

Oracle doctrine: deterministic feed-forward is compared **exactly** (single outcome, or exact distribution from the refsim branch-enumerator). Stochastic cases are compared against Qiskit Aer (or the framework's own simulator) with seeded TVD tolerances: `shots = 20_000`, `TVD < 0.02` unless the case derives a tighter bound.

### 13.1 Rust

* `arvak-ir`: `Condition` constructors, `normalized`, `evaluate` (LSB-first, against a table); `Instruction::if_else` closure computation incl. nested blocks and measure-in-body; DAG dependency tests (measure→block→measure order on clbits, two blocks reading the same clbit stay ordered, independent ops on other wires commute in `topological_ops`); invariant violations rejected (bad closure, out-of-range value, duplicate clbits, `Shuttle` in body, depth 65); `verify_integrity` on block DAGs; serde round trip of a nested block; **legacy `"condition"` JSON on a gate is rejected** (replaces `test_conditioned_gate_is_rejected`, same invariant: a condition is never silently dropped).
* `arvak-qasm3`: parser unit tests for every form in D9 (incl. `!=` swapping, reversed operands, alias forms, slice inclusive end, the out-of-range value, `&&` rejected with a named error, `while`/`for` still rejected, assignment now rejected); lowering tests (gate definitions inlined inside bodies; nested `if` inside a `gate` body is a parse error since gate bodies are unitary); emitter golden tests for the four condition forms; **round-trip fuzz**: extend `tests/roundtrip_fuzz.rs` so random circuits contain random blocks (depth ≤ 3, random conditions, measure/reset in bodies), asserting `parse(emit(c)) ≡ c` structurally and `emit` idempotence (replaces `conditioned_gates_never_reach_the_emitter` with a stronger property: blocks reach the emitter and survive exactly). `emit_qasm2` accept/reject matrix.
* `arvak-compile`:
  * `CouplingMap::permutation_swaps` exactness on line/star/grid/heavy-hex with random permutations (property test).
  * Routing: a body containing a CX between distance-3 qubits on `linear(5)` → body has routing SWAPs **and** the restore network; the exit layout equals the entry layout for both branches; the outer final layout equals the one without the block. Sabre: a block between two segments is never reordered against the measurement that feeds it, even when the block's qubits are disjoint from the measured qubit (the exact bug class of §6.4). A 2-qubit block is not treated as a routable gate.
  * Each pass in §5.2 has a "recurses into bodies" test plus a "never crosses a block" test (`Optimize1qGates`: `rz` before and after a block on the same qubit are not merged; `CancelCX`: `cx; if(..){..}; cx` not cancelled; translation: `h` inside a body is in-basis afterwards; `Unroll3q`: `ccx` in a body is expanded; `DenseLayout`: interaction counting through bodies).
  * `VerifyCompilation`: catches a deliberately broken pass that drops a gate from one body, swaps the bodies, or changes the condition.
  * **Exact semantic harness**: extend `tests/common/refsim.rs::branch` to `IfElse` (exact branch enumeration; delete the `Gate::condition`/`CondResolver` path) and `tests/common/mod.rs::random_circuit` with `if_pct` (random conditions over already-used clbits, bodies with 1q/2q gates on non-adjacent qubits, measure and reset in bodies, nesting ≤ 2). New test `pipeline_feed_forward_preserves_outcome_distribution`: topologies × levels 0..=3 × bases (the existing grid), TVD < 1e-6 against the uncompiled circuit, ≥ 300 cases checked; `assert_coupling`/`assert_basis`/count helpers recurse into bodies.
* `arvak-adapter-sim`: deterministic teleportation (exact: 100 % of shots match the input basis state for X/Z corrections), `if/else` on a deterministic bit, register condition with an asymmetric value (`c == 2` vs `c == 1`, pins LSB order), measure inside a body writing a later condition bit, nested blocks, block on an otherwise idle qubit (exercises `compact_active_qubits` remapping), `Statevector::apply` on a block errors.
* `arvak-hal` + adapters: `check_dynamic_circuits` unit test; per adapter a test that `validate()` on a block circuit returns `Invalid` (or `Valid` for sim/ibm); IBM payload contains `if (`.

### 13.2 Python (`crates/arvak-python/tests`)

* `test_circuit.py`: `if_else`/`if_test`/`else_` builders (happy path, else-not-adjacent error, exception inside `with` leaves `qc` unchanged, width mismatch, register-name condition, `has_control_flow`).
* `test_run_sim.py`: the Rust sim cases above, driven from Python.
* **New `test_dynamic_circuits_oracle.py` (Qiskit Aer as oracle)**: about 15 hand-written dynamic circuits (teleportation, entanglement swapping, repeat-until-success with one round, active reset `measure; if (c) x`, parity-conditioned correction on a register, else-branch, nested, measure-in-body, conditions on slices and non-contiguous bits) plus 200 seeded random dynamic circuits. Each one is built in Qiskit, run on Aer, converted with `qiskit_to_arvak`, and (a) run with `arvak.run_sim` uncompiled, (b) compiled with `arvak.compile` at levels 0..3 on `linear`, `star` and IQM-Garnet coupling maps with IQM, IBM-Heron and universal bases, then run. Deterministic cases assert exact equality of counts keys; stochastic ones assert TVD < 0.02 at 20k shots. (c) `arvak_to_qiskit(arvak_circuit)` back to Qiskit run on Aer must match too (round-trip oracle).
* `test_qiskit_extensive.py`:
  * `test_if_else_converts`: remove the strict `xfail`. The body is strengthened to assert Aer-equivalence of the converted circuit, not just "does not raise".
  * `test_if_else_error_is_conversion_error`: its premise (if/else is unsupported) no longer holds. It is **replaced by two tests**: `test_if_else_with_nonnative_body_converts` (the same circuit, with `cs` inside the block lowered by Qiskit, must now match Aer) and `test_unsupported_control_flow_is_conversion_error` (`while_loop`, `for_loop`, `switch_case`, and an `expr` with `&&` must each raise `QiskitConversionError`). Net coverage goes up, and the error contract is kept for what stays unsupported.
* `test_cirq_oracle.py`: Cirq→Arvak for `with_classical_controls` (1-bit key, two keys conjunction) checked against `cirq.Simulator` (seeded TVD) and against the existing `defer_measurements` oracle; Arvak→Cirq for `Bit` blocks; error cases (multi-bit key, nested block export). `test_classically_controlled_rejected` (Sampler) unchanged.
* `test_pennylane_oracle.py`:
  * `test_conditional_is_deferred` asserts the old deferral path. It is **replaced by** `test_conditional_is_native` (a block is present, there is no extra wire, and the distribution equals `default.qubit` with `qml.probs`) and `test_conditional_many_measurements_falls_back_to_deferral` (k = 5, the deferral path is still exercised and correct).
  * `test_parser_errors[if ...]` changes: the `if` row moves to a positive test (`arvak_to_qfunc` on a block equals the `default.qubit` reference); `while`/`for` rows keep the `"control flow"` error.
  * New tests for `~m`, `m0 & m1`, `m0 + 2*m1 == 2`, `qml.cond(..., true_fn, false_fn)`, each against `default.qubit` (`mcm_method="one-shot"`, seeded).
* `test_qrisp.py`/`test_qrisp_equivalence.py`: `c_if` round trips (contiguous and non-contiguous control clbits), checked against Qrisp's own simulator (`qc.run`).
* `test_qecx.py`/`test_qecx_stim.py`:
  * `test_operation_circuit_every_variant`: the `info.feed_forward` branch changes from "expects `QecxUnsupportedError`" to "imports, and on ≤ 20 qubits the Arvak sim distribution equals Aer on the variant's original QASM (seeded TVD), and its Stim export (if Pauli-only feedback) matches Stim's sampler on detector/observable statistics". Every previously-unsupported variant now carries a positive assertion, which is stronger than before.
  * `test_operation_circuit_errors`: the `reset_and_project` row becomes a positive test. The `QecxUnsupportedError` check is kept on a synthetic variant with `while` (still unsupported).
  * Stim feedback export tests: `if (c) { x q; }` → `CX rec[-k] q`, `!c` form, non-Pauli body rejected.
* `arvak-lite` (separate repo, read-only here): no change in this branch. Its `ConversionError` for control flow keeps its current, loud behaviour. A follow-up issue is filed.

### 13.3 Commands (all must be run and seen green before "done")

```
cargo test -p arvak-ir -p arvak-qasm3 -p arvak-compile -p arvak-adapter-sim -p arvak-hal
cargo test --workspace            # every adapter's validate tests
cargo clippy --workspace --all-targets -- -D warnings
(cd crates/arvak-python && maturin develop --release && pytest tests -n 8)
```

Baseline before any change (this worktree, see §16): 324 Rust tests passed and 2 ignored for `arvak-ir`+`arvak-qasm3`+`arvak-compile`; Python 3753 passed, 7 skipped, 3 xfailed.

---

## 14. Breaking changes (CHANGELOG `3.0.0`, `docs/migration/`)

1. **`Gate::condition`, `Gate::with_condition`, `ClassicalCondition`, `IrError::UnsupportedCondition` removed.** Migration: `circuit.if_then(Condition::bit(c, true), |b| { b.x(q)?; Ok(()) })` / `Instruction::if_else(...)`. JSON containing a gate `"condition"` key now fails to deserialize; since 2b79220 such gates could not enter a DAG anyway.
2. **`InstructionKind` gains `IfElse`.** Downstream exhaustive `match`es must add an arm. `InstructionKind` is **not** made `#[non_exhaustive]` in 3.0, so that the compiler keeps forcing every site in this workspace to decide.
3. **QASM3 lowering rejects classical assignment** (`c[0] = 1;`), which was silently ignored before.
4. **`!` in QASM3 expressions is logical not**, no longer arithmetic negation. A gate angle written `!x` now errors instead of evaluating `-x`.
5. **Backends without `"dynamic_circuits"` reject circuits with blocks** at `validate`/`submit`.
6. **PennyLane `pennylane_to_arvak` no longer defers `qml.cond`** (≤ 4 measurement dependencies). The resulting Arvak circuit has fewer qubits and contains blocks. Code that relied on extra deferral wires must call `qml.defer_measurements` itself.
7. **QECX `operation_circuit` returns circuits for feed-forward variants** instead of raising `QecxUnsupportedError`.
8. Python `Circuit.size()`/`depth()` count a block as one operation.

---

## 15. Implementation plan (file by file, in dependency order)

Each phase ends with its tests green, and is committed separately (conventional commits).

**Phase 1: IR** (`feat(ir)!: structured IfElse instruction`)
* `crates/arvak-ir/src/control_flow.rs` (new): `Condition`, `IfElse`, `body_dag`, closure helpers.
* `instruction.rs`: variant, `Instruction::if_else`, `is_if_else`, `as_if_else`, `written_clbits`, `name()`.
* `dag.rs`: recursive validation, `has_control_flow`, `verify_integrity` closure check, `substitute_node` guard; delete the conditioned-gate rejection.
* `gate.rs`: remove `condition`/`with_condition`/`ClassicalCondition`; add the serde legacy guard (`#[serde(default, rename = "condition", skip_serializing, deserialize_with = "reject_legacy_condition")] _legacy: ()`, or an equivalent custom `Deserialize`).
* `error.rs`: `InvalidControlFlow`, `ControlFlowTooDeep`; remove `UnsupportedCondition`.
* `circuit.rs`: `if_else`, `if_then`, `append_if_else`.
* `lib.rs`: re-exports. `docs/ir-specification.md`: new section.
* Fix compile fallout with explicit arms: `arvak-auto` (inverse → error, analysis → recurse), `arvak-eval`, `arvak-dashboard` DTO, `arvak-compile/tests/common/refsim.rs` (move to `IfElse`).

**Phase 2: QASM3** (`feat(qasm3): if/else feed-forward`)
* `ast.rs` (`Not`, `Slice`, `IndexSet`, `Alias`), `parser/expression.rs` (postfix indexing, `!`), `parser/statement.rs` (`let`), `parser/lowering.rs` (aliases, `If` lowering, condition lowering, assignment → error), `emitter.rs` (QASM3 blocks + condition forms + hoisted aliases; QASM2 rules; remove `check_unconditioned`), `tests/roundtrip_fuzz.rs`, new `tests/control_flow.rs`.

**Phase 3: simulator + HAL gating** (`feat(sim,hal): execute feed-forward, gate on dynamic_circuits`)
* `adapters/arvak-adapter-sim/src/simulator.rs`, `statevector.rs`; `crates/arvak-hal/src/capability.rs`, new `validation.rs`; every adapter's `validate()` + explicit `IfElse` arms (aqt, ionq, iqm, quandela) + tests; IBM payload test.

**Phase 4: compiler** (`feat(compile): control-flow aware passes and routing`)
* `crates/arvak-compile/src/control_flow.rs` (new: `map_blocks`, `run_on_blocks`, `route_block`).
* `property.rs`: `CouplingMap::permutation_swaps`.
* `passes/target/routing.rs` (`route_seq`), `sabre_routing.rs` (segmentation, 2q test), `dense_layout.rs`, `translation.rs`, `neutral_atom_routing.rs` (+ zone assignment: explicit rejection), `passes/agnostic/{unroll_3q,noise_injection,verification,verify_compilation}.rs`, `optimization/{optimize_1q,cancel}.rs`.
* `tests/common/{mod,refsim}.rs` (generator, recursive asserts), `tests/correctness_harness.rs` (feed-forward pipeline test), routing tests.
* `docs/compilation.md`: routing rule §6.

**Phase 5: Python core** (`feat(python): if_else / if_test builders`)
* `crates/arvak-python/src/circuit.rs` (`if_else`, `if_test` context + else context, `has_control_flow`, open-block guards), new `src/condition.rs` (`arvak.Condition`), `lib.rs` registration, `python/arvak/__init__.pyi`, `docs/python-api.md`, `tests/test_circuit.py`, `tests/test_run_sim.py`, new `tests/test_dynamic_circuits_oracle.py`.

**Phase 6: integrations** (`feat(integrations): feed-forward for qiskit, cirq, pennylane, qrisp, qecx`)
* `integrations/qiskit/converter.py` (pre-check of unsupported control flow, recursive `_restore_standard_gates`), `integrations/_qasm.py` (QASM2 `if` both directions), `integrations/cirq/converter.py`, `integrations/pennylane/{_qasm3.py,converter.py}`, `integrations/qrisp/{converter.py,backend.py}`, `integrations/qecx/{_qasm.py,_circuits.py,_stim.py,_embed.py,_noise.py}`.
* Tests per §13.2, with the replaced and strengthened tests listed there. `docs/qecx.md`, `docs/INTEGRATION_GUIDE.md`.

**Phase 7: release notes**: `CHANGELOG.md` (feature + §14), `docs/migration/` (3.0 migration entry), README feature list. No merge, tag or publish from this branch.

Suggested parallelization: Phase 1 first (everything depends on it). Phases 2, 3 and 4 can then proceed in parallel. Phase 5 needs 2+3. Phase 6 needs 2, 3 and 5. Phase 4's routing needs only Phase 1.

---

## 16. Setup status (this branch)

* Worktree: `/Users/danielhinderink/Projects/arvak-if`, branch `feat/classical-if`, created from `origin/release/3.0.0` @ `5fe23c6` (from the `arvak-release-3` worktree of the same repository; `Arvak-project`'s working tree was not touched). The upstream tracking was unset so that a plain `git push` cannot target `release/3.0.0`.
* `.hal-contract`: an untracked symlink `.hal-contract -> ../hal-contract`, identical to `arvak-release-3` (as documented in `Cargo.toml`).
* Venv: `.venv-if` (uv, CPython 3.12.13): `arvak 3.0.0` editable via `maturin develop --release` from `crates/arvak-python`, `arvak-lite 0.2.0` editable from `/Users/danielhinderink/Projects/arvak-lite-release`, qiskit 2.6.3, qiskit-aer, qiskit-qasm3-import, cirq 1.8.0, pennylane, qrisp, python-qecx, stim, pymatching, pytest, pytest-xdist, hypothesis; plus `ply` (needed by `cirq.contrib.qasm_import`, used by `arvak_to_cirq`) and `httpx`, both present in `.venv-release` and missing from the task list.
* Baseline Rust: `cargo test -p arvak-ir -p arvak-qasm3 -p arvak-compile`: 324 passed, 0 failed, 2 ignored.
* Baseline Python: `pytest tests -n 8` in `crates/arvak-python`: 3753 passed, 7 skipped (credentials/doc-tests), 3 xfailed (`test_register_names_survive_roundtrip`, `test_delay_in_seconds`, `test_if_else_converts`).

## 17. Risks and open points

* **Restore-network cost** on sparse maps for bodies that need routing. It is correct by construction and the cost is paid only by such bodies. A later optimization (choose the body route that minimizes restore SWAPs; or allow "exit layout = L_t" when the other branch is empty and cheaper) can come without changing semantics.
* **Verification coverage** for k > 4 blocks is sampled (§7). The exact refsim harness (§13.1) is the authority.
* **Qiskit register naming**: conditions survive, names do not. This is existing behaviour (`test_register_names_survive_roundtrip` xfail), unchanged here.
* **IBM live execution** of emitted `if` is not testable here without credentials. It is covered by a payload unit test only, and that should be said in the release notes.

## 18. Implementation notes and deviations (core implementation)

Phases 1-5 (IR, QASM3, simulator + HAL gating, compiler, Python core) are
implemented on this branch. Phase 6 (framework integrations other than the
Qiskit if/else tests named in §13.2) and Phase 7 (release notes) are not part
of the core change. Deviations from the text above, each with its reason:

1. **Passes keep emptied blocks.** `map_blocks`/`route_block` never drop a
   block, even when optimization empties both bodies (§5.1 said "re-applies
   the outer instruction"; §3.2.5's drop applies to the builders only).
   Reason: §7 relies on "no pass creates, deletes, merges or reorders blocks";
   dropping a no-op block would make `VerifyCompilation`'s one-to-one block
   comparison fail on correct compiles. The emitter writes an empty block as
   `if (c[i]) {` / `}`, which the parser drops again.
2. **Restore network = shorter of two exact networks.** Each body is closed
   by the reversed routing SWAPs of that body or by
   `CouplingMap::permutation_swaps` (token swapping, §6.2), whichever is
   shorter; both are checked to reproduce the entry layout. Reason: on a
   spanning tree, token swapping can need more SWAPs than simply undoing the
   body's own SWAPs (a coupling edge that is not a tree edge becomes a long
   tree path).
3. **`Circuit::if_else` takes two closures**, and `if_then` covers the
   one-armed case, instead of `Option<impl FnOnce>`. Reason: `None` for a
   generic closure needs a type annotation at every call site.
4. **`CircuitDag::has_control_flow` is an O(ops) scan**, not a cached flag.
   Reason: `get_instruction_mut` can turn any node into a block, so a cached
   flag could go stale; the scan is cheap relative to any pass.
5. **The simulator adds `dynamic_circuits` / `mid_circuit_measurement` in
   the sim adapter**, not in `Capabilities::simulator()`. Reason: DDSIM also
   uses `Capabilities::simulator()` and cannot execute feed-forward (its
   payload is OpenQASM 2); advertising the flag there made DDSIM accept
   blocks (caught by its new validate test).
6. **IR canonical form also inverts else-only bit conditions**
   (`if (b == v) {} else { F }` → `if (b == !v) { F }`), so
   `parse(emit(c))` is structurally identical to `c`.
7. **Emitter indentation is 4 spaces** (the existing emitter's unit), not 2.
8. **`for` loops and classical declarations** (`int`, `float`, `bool`,
   `const`, `input`, `output`, `def`, `return`) are rejected at parse time
   with `ParseError::Unsupported` naming the construct (previously `for`
   failed in lowering and the others with "expected statement").
9. **Python**: in addition to §10.2, `Circuit.if_else_blocks()` returns
   read-only `arvak.IfElseOp` views (condition, `true_body`/`false_body` as
   circuits of the same width, closure qubits/clbits). A condition on a
   non-existent clbit raises `ValueError` like the other malformed
   conditions. The builder, oracle and Qiskit-Aer differential tests live in
   `tests/test_classical_if.py` (instead of `test_dynamic_circuits_oracle.py`
   plus additions to `test_circuit.py`/`test_run_sim.py`).
10. **Python oracle bound.** Each case's exact distribution is computed by a
    branch-enumerating simulator for Qiskit circuits with `if_else`, which is
    itself checked against Aer on every case; Arvak (uncompiled, compiled,
    round trip) is compared sample-vs-exact with
    `TVD <= max(0.02, 4 * 0.5 * sqrt(K / shots))` (20k shots uncompiled,
    8k compiled), and deterministic outcomes must take every shot. Reason:
    a fixed 0.02 between two sampled histograms is not a sound bound for
    larger supports.
11. **Adapters.** Every adapter's `validate()` calls
    `check_dynamic_circuits` first. Only IQM's payload builder needed a new
    explicit `IfElse` arm; AQT, IonQ and Quandela already reject unknown
    instruction kinds in a catch-all arm.
12. **`VerifyCompilation` failures** are reported as
    `CompileError::PassFailed` with the branch assignment in the reason (no
    new error variant).
13. **Eval and dashboard.** `arvak-eval` (input metrics, pass snapshots,
    emitter coverage, hybrid orchestration DAG) counts the operations of
    both branches of every block (`ops::leaf_ops`, fixed while landing,
    §19). The dashboard DTO still renders a block as one operation labelled
    with its condition and body sizes (no nested operation lists).

## 19. Landing status (3.0.0)

* Phases 1-5 (core), phase 6 (Qiskit, Cirq, PennyLane, Qrisp, QECX/Stim,
  QDMI/DDSIM verification, arvak-lite pass-through) and phase 7 (CHANGELOG,
  `docs/migration/3.0.0.md`, `__init__.pyi`) are done.
* Fixed during landing review:
  * `arvak-eval` ignored operations inside blocks (§18.13).
  * Python builder: the `else_` of an `if_test` nested in another block's
    body raised "else_ must directly follow its if_test block". Each open
    body now has a scope id and `else_` checks it is entered in the body
    its `if_test` was appended to.
  * Qiskit (`arvak.integrations.qiskit` and arvak-lite): `expr.cast(reg,
    Bool())` and `expr.logic_not(reg)` conditions convert as `reg != 0` /
    `reg == 0` (they were rejected with an unclear parse error). Oracle:
    exact branch enumeration, and Aer on the equivalent comparison form,
    because qiskit-aer 0.18.4 evaluates the cast form inverted.
  * PennyLane `ArvakDevice`: `postselect` raises a `DeviceError` naming it.
* Out of scope for 3.0 (unchanged): loops, `switch`, `&&`/`||`, classical
  variables and arithmetic; Qrisp Jasp control flow; feed-forward through the
  HAL QDMI adapter; conditional noise in Stim export; IBM hardware runs (a
  payload unit test only).
