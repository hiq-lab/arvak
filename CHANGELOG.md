# Changelog

All notable changes to Arvak will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- IBM: `validate()` now checks the gates inside if/else bodies, nested blocks
  included. An unsupported gate or an `rzz` outside IBM's native range there
  used to pass and could only fail after submission.

### Tests

- `arvak-conformance`: 11 of the 12 adapters run the HAL Contract conformance
  suite, offline, in CI and as a release gate (Braket needs AWS access to
  construct). Known gaps, listed in `tests/hal_contract.rs`: the simulator,
  DDSIM and CUDA-Q adapters accept gates outside their gate set in
  `validate()`, and the simulator's `cancel()` overwrites `Completed`.

## [3.0.0] - 2026-12-21

A correctness release. Every framework integration is now tested against the
framework's own simulator, the core gained an independent differential and
regression harness, QDMI support was brought in line with the QDMI 1.3/1.4
specification, and the IR gained classical if/else feed-forward (dynamic
circuits). Upgrading from 2.x: see
[docs/migration/3.0.0.md](docs/migration/3.0.0.md).

### Added

- **Classical if/else feed-forward (dynamic circuits)** across the core and
  every framework integration. A block `if (cond) { ... } else { ... }` runs
  a body depending on mid-circuit measurement results; bodies may hold gates,
  measure, reset, barrier, delay and nested blocks.
  - IR: `InstructionKind::IfElse(Box<IfElse>)` with a `Condition`
    (`Bit { clbit, value }` or `Register { clbits, value }`, `clbits[0]` least
    significant) and true/false bodies; builders `Circuit::if_else`,
    `if_then`, `append_if_else`, `Instruction::if_else`; queries
    `has_control_flow()`, `max_block_depth()`. A block is one DAG node over
    the qubits and clbits its bodies use.
  - OpenQASM 3 subset (parser and emitter): `if`/`else`, `else if`, nesting;
    conditions `b`, `!b`, `b == 0|1|true|false`, `b != ...`, `reg == int`,
    `reg != int`, on a register, a slice `r[a:b]`, a set `r[{i,j}]` or a
    `let` alias. OpenQASM 2 `if (c == n)` parses.
  - Compiler: every pass handles blocks (no pass moves an operation into,
    out of or across a block). Routing gives each body the layout at block
    entry and closes it with a SWAP network that restores that layout
    (`CouplingMap::permutation_swaps`), so coupling holds inside bodies and
    the outer layout is unchanged. `VerifyCompilation` compares blocks
    branch by branch.
  - Simulator: blocks run per shot, the condition is read at block entry.
  - HAL: feature `"dynamic_circuits"` (`FEATURE_DYNAMIC_CIRCUITS`) and
    `arvak_hal::check_dynamic_circuits`. The simulator and IBM advertise it;
    every other adapter rejects blocks in `validate()` and `submit()`.
  - Python: `Circuit.if_else(cond, true_body, false_body=None)`, Qiskit-style
    `with qc.if_test(cond) as else_:` / `with else_:` (nests),
    `arvak.Condition`, `qc.has_control_flow()`, `qc.if_else_blocks()`
    (`IfElseOp` views); conditions as `Condition`, `(clbit, bool|0|1)`,
    `([clbits], int)` or `(creg_name, int)`. `from_qasm`, `to_qasm`,
    `compile` and `run_sim` handle blocks.
  - Qiskit: `if_test`/`IfElseOp` in both directions (bit and register
    conditions, `expr.equal`/`not_equal`, `logic_not`, `bool(reg)` and
    `!reg`, else, nesting, measure/reset in bodies); `ArvakBackend` lists
    `if_else` in its `Target` when the backend has dynamic circuits, so
    `transpile(qc, backend=...)` keeps blocks.
  - Cirq: classically controlled operations (`KeyCondition`, multi-key and
    sympy conditions) to Arvak blocks and back (`with_classical_controls`);
    `ArvakSampler` runs mid-circuit measurements and classical controls on
    `sim`.
  - PennyLane: `qml.measure` + `qml.cond` become Arvak blocks without extra
    wires (deferral only for conditions on more than 6 measurements);
    `arvak_to_qfunc` emits `qml.cond`; `ArvakDevice` runs them natively on
    backends with dynamic circuits.
  - Qrisp: `c_if` to and from Arvak blocks (else branches expand into one
    `c_if` per other value, up to 4 condition bits).
  - QECX: the feed-forward variants (`knill_ec`, `reset_and_project`,
    teleported `s`, `encoded_helper`) import with `operation_circuit` and
    export to Stim with measurement feedback (`CX/CY/CZ rec[-k] q`).
  - QDMI: feed-forward verified on MQT DDSIM (QDMI 1.4 and 1.3) and through
    `arvak-qdmi-device`; the HAL QDMI adapter does not advertise dynamic
    circuits and rejects blocks before submission.
  - Not supported (each raises an error naming the construct): `while`,
    `for`, `switch`, `&&`/`||`, comparisons other than `==`/`!=`, classical
    assignment and arithmetic, `int`/`float`/`input`/`def` declarations.
- **QECX import/export: interoperability with Haiqu's QEC Exchange format**
  (`arvak.integrations.qecx`, extra `arvak[qecx]`, python-qecx >= 0.1.1,
  Python >= 3.12). Load QECX files (JSON, ZIP, `$ref`) into an immutable
  `QecxCode`, export them back losslessly, author new codes with
  `QecxCode.from_stabilizers`, build any operation variant as an
  `arvak.Circuit` (`operation_circuit`), build memory experiments with
  detector bookkeeping (`syndrome_circuit`), find SWAP-free placements on a
  coupling map (`embed`, `placements`; the d=3 surface code fits IQM Garnet in
  exactly 4 placements), calibrated `NoiseModel`s, and Stim export with
  detectors plus PyMatching decoding (`to_stim`, `logical_error_rate`). This is
  file-format interoperability; there is no runtime connection to Haiqu's
  platform. Guide: [docs/qecx.md](docs/qecx.md).
- **QDMI 1.4 throughout**: the `system-qdmi` client in `arvak-adapter-qdmi`
  now speaks the QDMI 1.4 client ABI (`set_programs`, indexed
  `get_results`), with `qdmi-client-v1-3` for 1.3 drivers. Verified against
  MQT Core's real QDMI drivers v3.12.0 (QDMI 1.4) and v3.7.0 (QDMI 1.3) with
  DDSIM, alongside the `arvak-qdmi` loader (1.4 with 1.2/1.3 fallback) and the
  exported `arvak-qdmi-device`.
- `arvak-qdmi`: typed `histogram()`, `program_histogram()`,
  `program_shots()`, `site_indices()`, `coupling_edges()`,
  `operation_names()`, `query_device_property_into`, `DeviceJob::wait_for(Duration)`,
  `CHILDDEVICE` and the enum `*_MAX` bounds.
- `arvak.compile_with_layout(...)` returns `(circuit, initial_layout,
  final_layout)`; `BasisGates.eagle()` and `BasisGates.neutral_atom()`.
- `arvak.__version__` is set from the package metadata.
- QASM3 importer: user `gate` definitions are inlined (parameters, nesting,
  recursion guard); exact definitions for `u1`, `u2`, `cu`, `cu1`, `cu3`,
  `cs`, `csdg`, `csx`, `ccz`, `rzx`, `dcx`; OpenQASM 2 `qreg`/`creg`;
  multi-qubit gates broadcast over registers (`cx a, b;`); constant
  `sin`/`cos`/`sqrt`/... and `**` are evaluated.
- Simulator: kernels for CRx, CRy, RXX, RYY, RZZ, ECR and custom gates that
  carry a matrix.
- Qiskit: `ArvakBackend` exposes `target`, `operation_names`, `operations`,
  `instructions`, `instruction_durations`, `dt`, `dtm` and `meas_map`, so
  `qiskit.transpile(qc, backend=arvak_backend)` and
  `generate_preset_pass_manager` work.
- Qrisp: `ArvakBackendClient` implements the Qrisp 0.9 `Backend` API
  (`run`/`run_async`, batches, per-circuit shots, Jasp `backend_sampler`);
  new `qrisp_to_qasm3`.
- PennyLane: shot vectors, parameter broadcasting, mid-circuit measurements
  (`qml.measure`, `qml.cond`, `reset=True`), natively on backends with
  dynamic circuits and via deferred measurement otherwise;
  `arvak_to_qfunc`; `wire_labels=` on `pennylane_to_arvak`.
- Cirq: `ArvakSampler(seed=...)`; optional `qubits=` mapping on
  `cirq_to_arvak`/`arvak_to_cirq`.

### Fixed

- **Simulator measured every clbit from the final state**: mid-circuit
  measurement, measure-reset-measure and measure-then-gate gave wrong counts,
  and so did routed circuits in which the router placed SWAPs after a
  measurement. The simulator now runs per-shot trajectories when a
  measurement is not terminal or a reset is present, and only simulates the
  qubits a circuit uses (wide routed circuits run in seconds).
- **SABRE routing** reordered measurements writing the same clbit and let 2q
  gates overtake earlier measurements on their qubits; `measure_all` on 3+
  qubits failed to route at optimization level >= 1. Barriers on 3+ qubits and
  the 1q ops behind them are kept (#59, regression-tested).
- **Classically conditioned gates** were silently executed unconditionally
  (no clbit edges in the DAG, condition dropped by basis translation, written
  unconditionally by both emitters). `Gate::with_condition` is removed;
  feed-forward is expressed with if/else blocks (see Added and Breaking).
- `CircuitDag::substitute_node` appended the replacement at the end of the
  circuit instead of in place.
- QASM3 emitter dropped the global phase; it now emits `gphase(θ)`, so
  `emit(parse(emit(c)))` is a fixed point together with program-order
  `topological_ops`.
- `VerifyCompilation` accepted any diagonal error (computational-basis inputs
  with independent phases); it now uses dense random inputs with one shared
  phase and checks that ancillas return to |0>.
- Single-qubit resynthesis left `ry(4.2e-8)` behind for identity products.
- A Rust panic aborted the Python interpreter (release profile used
  `panic = "abort"`); invalid `CouplingMap.from_edge_list` edges aborted the
  process.
- **QDMI loader**: dropping one handle finalized the device under other live
  handles (now exactly-once initialize/finalize per device image);
  `DURATIONUNIT` was ignored, so durations and T1/T2 from `ns` devices were
  off by 1e9; job-wait timeouts are seconds, as in the spec; two-phase
  property reads are bounded and retried.
- **arvak-qdmi-device**: null out-pointers segfaulted; operation arities were
  wrong for `cy`/`ch`/`crx`/`cry`/`crz`/`cp`/`ryy`/`rxx`/`rzz`/`prx`;
  re-initialize after finalize stayed in BADSTATE; result formats, error codes
  and the session state machine now follow the QDMI 1.3/1.4 headers.
- **arvak-adapter-qdmi** `system-qdmi` did not compile and declared the QDMI
  1.2 client ABI.
- Qiskit: conversion failed on every gate outside Arvak's builtin set (`cs`,
  `cu`, `mcx`, `UnitaryGate`, `initialize`, `PauliEvolutionGate`, custom
  gates, ...); these are now lowered with Qiskit's basis translator. Lowering
  `mcx` no longer borrows dirty qubits as clean ancillas. A user gate that
  shares the name of a native gate (`iswap`, `rzz`, `ecr`, ...) is converted
  through its own definition instead of silently becoming the standard gate.
  The global phase is carried. Arvak's emitted gate definitions map back to
  Qiskit's standard gate classes. Counts for several classical registers use
  Qiskit's space-separated format. `shots` accepts numpy integers.
  `get_backend(backend.name)` round-trips for the simulator.
- Qrisp: the `r` gate converted to a different unitary than Qrisp
  simulates; several distinct global phases failed to parse; `backend.name`
  was overwritten; `shots` accepts numpy integers.
- PennyLane: circuits with `PhaseShift` (QFT, `MultiControlledX`,
  `QubitUnitary`, ...) were rejected; Hermitian and other non-Pauli
  expectation values were silently wrong (upstream PennyLane issue, worked
  around); `qml.probs()`/`qml.counts()` without wires failed;
  `arvak_to_pennylane` could not parse Arvak's own emitter output and dropped
  mid-circuit measurements; the `eval()`-based parameter parser is replaced by
  an AST evaluator.
- Cirq: `invert_mask` was ignored; `repetitions=0` raised; unresolved
  parameters and classically controlled ops gave confusing errors; shots came
  back grouped by outcome; QASM angles lost ~1e-10 per rotation;
  `PhasedXPowGate` (`u2`), barriers, delays and IQM `prx` failed to convert.

### Changed

- Release profile builds with `panic = "unwind"`.
- `ArvakBackend.backend_version` comes from the package version.
- The `qrisp` extra requires `qrisp>=0.9`; the Cirq integration declares
  `cirq-core` and `ply` (needed by Cirq's QASM importer) instead of the full
  `cirq` metapackage.
- CI: the Python job runs on Python 3.12 with every framework oracle
  installed and fails if one is missing instead of skipping; it now also runs
  the core differential and 3.0 regression suites. The nightly DDSIM job also
  runs `ddsim_e2e`, `loader_lifecycle` and `loader_robustness`.

### Deprecated

- `arvak.integrations.cirq.ArvakEngine` (ignores `processor_id`, only wraps
  `ArvakSampler`); use `ArvakSampler(backend_name)`. Removal in 4.0.

### Removed

- Unused pre-2.0 leftovers in `arvak.integrations.qiskit.backend`:
  `HalValidationResult`, `HalAvailability` and the private `_AQT_*`,
  `_IONQ_*`, `_QUANTINUUM_*`, `_IBM_*` URL, `_SCALEWAY_*` and `_USER_AGENT`
  constants.

### Breaking

Rust:

- `Gate::condition`, `Gate::with_condition` and `ClassicalCondition` are
  removed (they were never executed). Use `Circuit::if_then` /
  `Circuit::if_else` / `Instruction::if_else`. Serialized gates with a
  `"condition"` key fail to deserialize instead of losing the condition.
- `InstructionKind` has a new variant `IfElse`; exhaustive `match`es need an
  arm. `IrError` gains `InvalidControlFlow` and `ControlFlowTooDeep`.
- Backends without the `"dynamic_circuits"` feature reject circuits with
  if/else blocks in `validate()` and `submit()`.
- QASM3 parser: classical assignment (`c[0] = 1;`) is an error (it was
  silently skipped); `!` is logical not (it was arithmetic negation);
  `for`, `while`, `switch`, `&&`/`||` and `int`/`float`/`input`/`def`
  declarations raise `ParseError::Unsupported` naming the construct.
- `topological_ops` returns program order (lowest-index Kahn sort) instead of
  petgraph DFS order; independent ops may come out in a different, valid
  order, and emitted QASM follows source order.
- QASM3 parser: mismatched `c = measure q` sizes, symbolic `gphase` and
  duplicate register declarations are errors (they were silently
  mis-lowered).
- QASM3 emitter writes `gphase(θ);` for a non-zero global phase and folds
  constant expressions to literals.
- `arvak-qdmi`: `DeviceCapabilities` gains the public field
  `duration_unit: Option<String>` (struct literals break); durations from
  `ns` devices change by 1e-9 (now correct); `DeviceJob::wait(timeout)` is in
  seconds.
- `arvak-qdmi-device` C ABI: `session_free`/`job_free` return `void`;
  `job_wait` timeout in seconds; `HISTKEYS` comma-separated; `SHOTS` returns
  NOTSUPPORTED; a too-small buffer and out-of-range enums return
  INVALIDARGUMENT; queries and job creation before `session_init` and
  `get_results` before DONE return BADSTATE; `VERSION` reports the crate
  version.
- `arvak-adapter-qdmi` `system-qdmi` targets the QDMI 1.4 client ABI
  (`qdmi-client-v1-3` for older drivers); the driver is linked via
  `QDMI_LIB_NAME`/`QDMI_LIB_DIR` in `build.rs` instead of
  `#[link(name = "qdmi")]`.

Python:

- `Circuit.size()` and `depth()` count an if/else block as one operation.
- PennyLane: `pennylane_to_arvak` keeps `qml.cond` as Arvak blocks instead of
  deferring onto extra wires (up to 6 measurements per condition);
  `ArvakDevice` runs `qml.measure`/`qml.cond` natively on `sim`.
  `qml.measure(..., postselect=...)` raises `DeviceError`.
- Cirq: `ArvakSampler` accepts mid-circuit measurements and classically
  controlled operations on backends with dynamic circuits (it rejected them).
- Qrisp: `c_if` converts instead of raising.
- QECX: `operation_circuit` returns circuits for feed-forward variants
  instead of raising `QecxUnsupportedError`.
- `arvak.compile`/`compile_with_layout` raise `ValueError` for
  `optimization_level > 3` (it was clamped to 3).
- `CouplingMap.from_edge_list` raises `ValueError` for out-of-range edges.
- `pulser_to_arvak` raises `NotImplementedError` instead of returning an empty
  circuit.
- Simulator results change for circuits with mid-circuit measurement or reset
  (they were wrong); more than 26 active qubits raise an error.
- Qiskit: `ArvakResult.get_counts(i)` raises `IndexError` for an
  out-of-range index (it returned circuit 0) and `KeyError` for an unknown
  name; invalid `shots` raise `ValueError`; counts for several classical
  registers are space-separated (`'01 0'`); conversion errors are
  `QiskitConversionError` (a `ValueError` and `RuntimeError`).
- Qrisp: requires `qrisp>=0.9`; a circuit without measurements returns
  all-zero clbits (or `''`) instead of the full qubit register.
- PennyLane: device `shots` of 0, negative, float, bool or str raise
  `ValueError` (0 silently became 1024); `arvak_to_pennylane` turns a
  measurement followed by more gates into `qml.measure`.
- Cirq: measurement arrays are `int8` (were `uint8`); shot order is shuffled
  instead of grouped by outcome; `arvak_to_cirq` drops barriers and delays.

### Tests

- About 2,600 new tests. Framework suites, each using the framework's own
  simulator as oracle: Qiskit (Aer/`Operator`, 600 tests), Qrisp (402),
  PennyLane (496), Cirq (737), each covering every
  standard gate with random angles, multi-controlled gates, barriers,
  mid-circuit measurement/reset, register bit order, round trips, and
  compiles on linear, grid, IQM Garnet-like and heavy-hex maps at levels 0-3.
- Core: correctness harness, Qiskit differential tests
  (`test_core_differential.py`), `test_core_regressions_3_0.py`, SABRE
  clbit-order regression tests, proptest and QASM round-trip fuzzing.
- QECX: 636 tests (Stim as the semantic oracle, networkx for placement
  counts, executed documentation).
- QDMI: 244 tests against the real MQT DDSIM device for QDMI 1.4 and 1.3
  (loader, exported device against a live gRPC server, both adapter ABIs
  against MQT Core's real drivers).
- Classical if/else feed-forward, each checked against the framework's own
  simulator with dynamic circuits (exact outcomes for deterministic
  feed-forward, a statistical bound otherwise): core builders, uncompiled
  and compiled (levels 0-3, linear/star/Garnet, IQM/Heron/universal bases)
  against Qiskit Aer (`test_classical_if.py`, 229 tests: 14 hand-written and
  200 seeded random circuits); Qiskit (91), Cirq (76), PennyLane (58), Qrisp
  (51) and QECX/Stim (242) integration suites; Rust parser/emitter (14),
  compiler pipeline and routing property tests (16: 300 full-pipeline cases
  with exact distributions, 240 routing cases), MQT DDSIM via QDMI (3) and
  the exported QDMI device (1).

## [2.2.1] - 2026-07-12

### Fixed

- **Cirq sampler returned wrong measurement outcomes**: bits were read
  in reversed qubit order (X on q0 gave histogram key 1 instead of 2 —
  hidden by the symmetric Bell/GHZ test states), and every measurement
  key received the bits of *all* qubits instead of its own. Both fixed
  and regression-tested against `cirq.Simulator`.
- **PennyLane device produced wrong expectation values**: measurement
  bits were read in reversed wire order (X on wire 0 returned
  `<Z0> = +1` instead of `-1`), and every observable was measured in
  the Z basis without diagonalizing gates (`expval(PauliX)` was
  wrong for any non-Z eigenstate). Both fixed; regression-tested.
- **PennyLane QNodes could not attach to `ArvakDevice`** — the class
  did not implement PennyLane's device interface and every
  `@qml.qnode(dev)` failed with "Invalid device".

### Changed

- **Cirq integration rebuilt on the native HAL path** (completes the
  RFC-0001 series for all four framework integrations): `ArvakSampler`
  now subclasses `cirq.Sampler` (works everywhere Cirq expects one —
  `sample`, `run_batch`, pandas `result.data`) and returns standard
  `cirq.ResultDict` objects; the custom `ArvakResult` class is gone.
  Execution routes through `arvak.backend_for(name)`, so all registry
  backends are selectable. Mid-circuit measurement and circuits
  without measurements now raise clear errors.
- **PennyLane integration rebuilt on the native HAL path** (completes
  the RFC-0001 series: Qiskit 2.0, Qrisp 2.2, now PennyLane):
  `ArvakDevice` subclasses the modern `qml.devices.Device`, serializes
  tapes with `qml.to_openqasm` (rotations included), executes via
  `arvak.backend_for(name)`, and derives all statistics from counts
  through PennyLane's `measurements_from_counts`. Non-commuting
  observables (molecular Hamiltonians) split automatically;
  parameter-shift gradients work, so VQE optimization runs entirely
  on Arvak backends. All registry backends are selectable via
  `backend=`.
- `ArvakDevice` registers as the PennyLane device plugin
  ``'arvak.qpu'`` — `qml.device('arvak.qpu', wires=2)` now works.
- PennyLane→Arvak conversion uses `qml.to_openqasm` (handles
  composite-gate decomposition); Arvak→PennyLane parses the full
  QASM3 emitter gate set and raises on unknown gates instead of
  silently dropping them (QFT's `cp`/`swap` were previously lost).
- Notebooks 05 (H₂ VQE) and 06 (LiH/H₂O chemistry) updated and fully
  re-executed: both now measure the optimized molecular energy
  shot-based on the Arvak simulator through the `arvak.qpu` device.

## [2.2.0] - 2026-07-12

### Fixed

- **Qrisp `get_measurement` crashed** with `TypeError` on every call:
  Qrisp's high-level API passes `shots=None` (meaning "backend
  default"), which the backend client forwarded unchanged into PyO3.
  `None` now falls back to 1024 shots.
- **Qrisp composite gates failed to parse**: circuits from
  `QuantumFloat` arithmetic (QFT blocks etc.) are now flattened with
  `qrisp.transpile` before QASM export — Arvak's parser does not
  accept user-defined gate blocks.

### Changed

- **Qrisp integration rebuilt on the native HAL path** (mirrors the
  Qiskit 2.0 unification): `ArvakBackendClient` now subclasses Qrisp's
  `VirtualBackend` and submits QASM3 to `arvak.backend_for(name)` —
  the per-vendor Python compile/submit code (hand-rolled IQM/Scaleway
  coupling maps, including a wrong linear approximation of the crystal
  topology) is gone. All registry backends (IBM, Quantinuum, AQT,
  IonQ, Braket, …) are now reachable from Qrisp, not just
  sim/IQM/Scaleway. Legacy alias names `'iqm'` and `'scaleway'`
  (with `IQM_COMPUTER` / `SCALEWAY_PLATFORM` env vars) keep working.
- QASM 2.0 ↔ 3.0 helpers moved from `integrations/cirq/converter.py`
  to shared `integrations/_qasm.py` (old import path re-exported).

## [2.1.3] - 2026-07-09

Fixes found by the new property-based pipeline fuzzer within minutes of
its first run.

### Fixed

- **Three-qubit gates bypassed routing**: `BasicRouting` left `ccx`/
  `cswap` operands on non-adjacent physical qubits, and `SabreRouting`
  did not track gates wider than two qubits at all — they would be
  silently dropped from the output. A new `Unroll3q` pass (following
  Qiskit's `Unroll3qOrMore` design) expands wide standard gates into
  one- and two-qubit gates before layout/routing; `SabreRouting` now
  rejects >2-qubit input loudly instead of losing it.
- **`sx`/`sxdg` failed to translate** to bases without sx (neutral
  atom): added `SX == Rx(pi/2)` / `SXdg == Rx(-pi/2)` fallbacks.
- **`prx` failed to translate** to any non-IQM basis: added
  `PRX(theta, phi) == Rz(phi).Rx(theta).Rz(-phi)` (exact).

### Testing

- Property-based pipeline fuzzer (`tests/proptest_pipeline.rs`):
  random circuits x random connected coupling maps x all bases x all
  optimization levels against the six pipeline invariants. 32 cases in
  PR CI, 512 in the nightly release job; failing seeds are persisted
  as regression files.

## [2.1.2] - 2026-07-08

Compiler-correctness fixes found by Qrisp-driven stress testing
(`benchmarks/qrisp_stress.py`), plus parser error-location fixes.

### Fixed

- **SABRE routing could spin forever**: `compile()` at optimization
  level >= 1 never terminated on Qrisp ripple-carry adders (10-13
  qubits, linear coupling) — deterministic min-score SWAP selection
  oscillated (best SWAP of one iteration undone by the next). Fixed
  with a decay penalty on recently swapped qubits plus a stagnation
  escape that greedily routes the first front-layer gate after
  2*num_qubits SWAPs without progress, making termination provable.
- **`sxdg` leaked into IBM-basis output**: the `Ry -> SX.Rz.SXdg`
  translation rule emitted a gate outside `BasisGates::ibm()`; now
  expanded as `X.SX` (exact, `SX^3 = X.SX`).
- **`ry`/`rz` leaked into IQM-basis output at level >= 1**:
  `Optimize1qGates` resynthesizes in its ZYZ/ZSX working basis after
  `BasisTranslation`; the pipeline now re-translates after the
  optimizer (no-op when the bases match).
- **Parse errors report the offending token's line** instead of
  always "line 1" (line numbers are derived from lexer token spans).

### Testing

- New pipeline-invariant sweep (`tests/pipeline_invariants.rs`):
  seven frozen Qrisp-generated fixtures x 5 bases x 4 optimization
  levels x 4 coupling-map shapes, asserting termination, QASM3
  re-parseability, basis conformance, coupling adjacency, register
  consistency, and (for small circuits) layout-aware statevector
  equivalence.
- SABRE termination regression fixtures (the exact circuits that hung).
- `VerifyCompilation` tolerance raised 1e-8 -> 1e-6: Euler-angle
  extraction carries O(sqrt(f64::EPSILON)) ~ 1.5e-8 legitimate noise
  per resynthesized run.

## [2.1.1] - 2026-07-07

### Fixed

- **`CouplingMap::shortest_path()` falls back to BFS** when the predecessor
  matrix has not been precomputed. Coupling maps built via `CouplingMap(n)`
  + `add_edge()` (the natural construction path in the Python API) caused
  `BasicRouting` (optimization level 0) to fail with
  "Routing failed: qubits X and Y not connected" on connected devices.
  Levels >= 1 (SABRE) were unaffected. Reported by IQM (reviewer bug #4).

### Documentation

- `docs/compilation.md` no longer describes `SabreRouting`, `DenseLayout`,
  and `ConsolidateBlocks` as "Planned — Not Yet Implemented"; SABRE has
  been the default routing pass at optimization level >= 1 since March,
  and DenseLayout is used at level >= 2.

## [2.1.0] - 2026-07-07

Fixes for the QASM3 emitter, parser, and compiler prompted by external
reviewer feedback (IQM). `to_qasm()` output is now standalone-valid
OpenQASM 3 accepted by `qiskit.qasm3.loads`, and `compile()` no longer
requires pre-transpilation for gates outside the target basis.

### Fixed

- **QASM3 emitter produces valid standalone QASM3**: emits
  `include "stdgates.inc";`, inline `gate` definitions for non-standard
  gates (`prx`, `ecr`, `iswap`, `sxdg`, `rxx`, `ryy`, `rzz`), the `U`
  builtin instead of undefined lowercase `u`, and `dt`-unit delay
  durations. Previously even a Bell circuit failed strict importers with
  "gate 'h' is not defined". The emitted `prx` definition uses `p0`/`p1`
  parameter names to work around Qiskit's QASM3 importer (<= 2.4) binding
  definition parameters alphabetically instead of positionally.
- **Parser accepts Qiskit's QASM3 output**: `U`/`CX` builtin statements,
  `gate` definitions (skipped as opaque declarations), `delay[...]`
  statements (now lowered to IR delays), `r` gate calls (Qiskit/IQM name
  for PRX), and `ecr` calls. Integer literals larger than `i64::MAX` are
  rejected instead of silently wrapping.
- **Routed circuits span the whole device**: with `DenseLayout`
  (optimization level >= 2) the compiled circuit could reference physical
  qubits beyond its declared register (`qubit[2] q;` with `cx q[1], q[2];`),
  producing unparseable QASM. Routing output now covers all device qubits,
  matching Qiskit's post-transpile convention.

### Added

- **Generic gate decomposition in `BasisTranslation`**: gates without a
  target-specific rule (`U`, `P`, `CCX`, `CP`, `CY`, `CH`, `CRx`/`CRy`/`CRz`,
  `RXX`/`RYY`/`RZZ`, `iSWAP`, `ECR`, `CSwap`, `SXdg`) are decomposed into
  simpler standard gates and translated recursively on all five target
  bases (ibm, eagle, heron, iqm, neutral_atom). Every decomposition is
  statevector-verified in `tests/unitary_equivalence.rs`.
- `Circuit::ecr()` in `arvak-ir`.

### CI

- The release workflow now checks out the `hal-contract` workspace path
  dependency; the v1.10.0 and v2.0.0 tags never reached PyPI because
  every build job failed on the missing manifest.

## [2.0.0] - 2026-06-26

Phase 7 of RFC-0001 (Native Backend Unification): the deprecated
per-vendor backend classes that have emitted `DeprecationWarning` since
1.9.x are removed. All hardware routing goes through the unified
`ArvakBackend` (HAL-backed via PyO3) and the canonical
`arvak.backend_for(name)` / `ArvakProvider().get_backend(name)` entry
points.

### Removed (breaking)

- `arvak.integrations.qiskit.backend.ArvakSimulatorBackend`
- `arvak.integrations.qiskit.backend.ArvakIBMBackend` + `ArvakIBMJob`
- `arvak.integrations.qiskit.backend.ArvakScalewayBackend` + `ArvakScalewayJob`
- `arvak.integrations.qiskit.backend.ArvakIQMResonanceBackend` + `ArvakIQMResonanceJob`
- `arvak.integrations.qiskit.backend.ArvakQuantinuumBackend` + `ArvakQuantinuumJob`
- `arvak.integrations.qiskit.backend.ArvakAQTBackend` + `ArvakAQTJob` + `ArvakAQTResult`
- `arvak.integrations.qiskit.backend.ArvakIonQBackend` + `ArvakIonQJob` + `ArvakIonQResult`
- `arvak.optimize.HalBackend.ibm()` / `.iqm()` / `.aqt()` / `.quantinuum()`
  factory methods (replaced by the single `HalBackend.from_name(name)`).

### Migration

Replace:

    from arvak.integrations.qiskit.backend import ArvakIBMBackend
    backend = ArvakIBMBackend(provider, target="ibm_marrakesh")

with:

    import arvak
    backend = arvak.backend_for("ibm_marrakesh")

or, for the Qiskit-shaped path:

    from arvak.integrations.qiskit.backend import ArvakProvider
    backend = ArvakProvider().get_backend("ibm_marrakesh")

`ArvakProvider().get_backend(name)` already routed every recognised
vendor prefix to the new `ArvakBackend` in 1.x, so callers that were
on the provider path keep working unchanged.

For `arvak.optimize.HalBackend`:

    HalBackend.ibm("ibm_marrakesh")     →  HalBackend.from_name("ibm_marrakesh")
    HalBackend.iqm("Garnet")            →  HalBackend.from_name("iqm_garnet")
    HalBackend.aqt("offline_simulator…") →  HalBackend.from_name("aqt_offline_sim")
    HalBackend.quantinuum("H2-1LE")     →  HalBackend.from_name("quantinuum_h2")

### Changed

- The qiskit integration module (`arvak.integrations.qiskit.backend`)
  shrank from ~3,600 lines to ~680. All removed code was deprecated
  shims that ran in parallel with the native HAL path.
- `demos/aqt_test.py` and `demos/quantinuum_test.py` updated to use
  `ArvakProvider().get_backend(...)` instead of the deleted classes.
- `docs/INTEGRATION_GUIDE.md` example class renamed from
  `ArvakSimulatorBackend` to a generic template name to avoid suggesting
  the removed class is still importable.

## [1.10.0] - 2026-06-25

Closes the additive part of RFC-0001 (Native Backend Unification) and
brings the IQM adapter onto the current Resonance v1 API. Live shot
verification on real hardware: IBM Marrakesh (156q Heron), IQM Garnet
(20q Resonance), Quandela `sim:ascella`. Five PRs merged.

### Added

- **AWS Braket, NVIDIA CUDA-Q, MQT DDSIM in the Python registry** (#30).
  13 new backend names: `braket_sv1/tn1/dm1/rigetti_ankaa/ionq_aria_{1,2}/
  ionq_forte_1/iqm_garnet`, `cudaq_mqpu/custatevec/tensornet/density_matrix`,
  `ddsim`. Each routes through `make_backend()` with feature gating
  (`adapter-braket`, `adapter-cudaq`, `adapter-ddsim`), env-var
  pre-validation, and the same constructor pattern as Phase 6/6.5.
  After this PR every adapter in tree except QDMI is in the native
  registry.

### Changed

- **IQM Resonance v1 API migration** (#33). The
  `cocos.resonance.meetiqm.com/api/v1` endpoint was retired by IQM.
  Full rewrite of `arvak-adapter-iqm` against `resonance.iqm.tech/api/v1`:
  - New URL structure (`POST /jobs/{qc}/{job_type}`; `GET /jobs/{id}`
    replaces separate status/result endpoints; counts live under
    `/artifacts/measurement_counts`).
  - New JSON wire format (IR-style `{circuits: [{name, instructions:
    [{name, locus, args, implementation}]}], shots}` with QB1/QB2/...
    locus labels).
  - New status enum `{waiting, processing, completed, failed,
    cancelled}`, mapped to HAL `JobStatus`.
  - HAL-thin layering: adapter advertises native gate set `{prx, cz}`,
    `validate()` rejects non-native circuits with an actionable
    `arvak.compile()` message — transpilation lives in arvak-compile,
    not in the adapter (matches the IBM Heron / AQT / Quantinuum /
    Quandela pattern).
  - Always sends `User-Agent: arvak-adapter-iqm/1.0` (the new endpoint
    is fronted by Cloudflare and 1010-blocks bare HTTP clients).
  - Live-verified end-to-end: `PRX(π/2, 0)` + measure on Garnet,
    real-shot round trip.

- **IBM backend list pruned of retired devices** (#32).
  Six 127q Eagle systems IBM retired during 2025 — Kyoto, Osaka,
  Brisbane, Sherbrooke, Nazca, Torino — removed from
  `arvak.list_backends()`. Remaining IBM names: `fez`, `marrakesh`
  (US-East Heron r3), `brussels`, `strasbourg`, `aachen` (EU
  Frankfurt, require `IBM_SERVICE_CRN_EU`). `make_backend()`'s
  `ibm_*` prefix branch still accepts any name and surfaces the IBM
  Cloud error for unrecognised ones — `list_backends()` is the
  *advertised* surface, not the gate.

### Fixed

- **Quandela `quandela_altair` registry mapping** (#31).
  `make_backend()` mapped it to the literal string `"quandela_altair"`;
  the real Perceval Cloud platform name is `qpu:altair`. Result: 404
  on every construction. Now routes correctly. (Free-tier tokens still
  get 403 because Altair access is gated upstream — that's a vendor
  auth concern.)

- **Quandela job-status parser** (#31).
  Quandela's server returns `"completed"` for success, not
  `"success"`. The bridge compared against `"SUCCESS"` (after
  `.upper()`) and every successful job got mapped to the bridge's
  `"unknown"` sentinel, surfaced to the caller as `Failed("unknown
  status: unknown")` — jobs that **completed successfully upstream
  were being reported as failed**. Fix: route the raw status through
  Perceval's own `RunningStatus.from_server_response()` (which knows
  the `"completed"` special case) and map all eight enum values
  explicitly. `SUSPENDED` and `CANCEL_REQUESTED` now map to
  `"running"` (transient, non-terminal).

- **Quandela shot accounting on photonic backends** (#34).
  The bridge was calling
  `Sampler(rp, max_shots_per_call=shots).sample_count.execute_async(shots)`
  with the same value in both places. In Perceval those mean different
  things: `max_shots_per_call` is the total laser-pulse budget; the
  argument to `execute_async` is the target post-selected sample
  count. With heralded gates (postprocessed CNOT: ~1/9 success) and
  dual-rail decoding, the actual yield is ~10–15% — at `shots=500`
  the user got 2 samples back. Fix: `max_shots = max(shots * 100,
  10_000)`, multiplier overridable via `PCVL_SHOT_BUDGET_MULTIPLIER`.
  Before: Bell-state fraction 50% on `sim:ascella`. After: 92.8%.

- **Quandela `_decode_results` dropping garbage dual-rail events** (#34).
  Events where a qubit's dual-rail couldn't be cleanly decoded (photon
  collision or partial detection) used to append `"?"` and accumulate
  into the count dict as separate buckets (e.g. `"1?"`). Those leaked
  into the Bell-fraction calculation. Now dropped entirely — a
  partially-decoded photonic event is *undetected*, not a distinct
  outcome.

## [1.9.2] - 2026-03-05

### Added

- **MQT DDSIM Backend** (`arvak-adapter-ddsim`): New backend adapter that runs circuits through the [MQT DDSIM](https://github.com/cda-tum/mqt-ddsim) decision-diagram simulator via Python subprocess. Serializes circuits to OpenQASM 2.0, supports up to 128 qubits for structured circuits. CLI: `arvak run --backend ddsim` (feature-gated). 7 unit + 3 integration tests.

- **SABRE Routing** (`arvak-compile`): Bidirectional heuristic SWAP insertion with front-layer and extended-set lookahead. Produces fewer SWAPs than BasicRouting. Wired into `PassManagerBuilder` at optimization level >= 1.

- **Dense Layout** (`arvak-compile`): Interaction-graph-based qubit placement scoring physical positions by connectivity. Wired in at optimization level >= 2.

- **Verify Compilation** (`arvak-compile`): Sampling-based falsification pass comparing pre/post-compilation circuits on random inputs with global-phase tolerance. Handles layout permutations.

- **ConsolidateBlocks** (`arvak-compile`): Two-qubit block consolidation via analytical KAK decomposition (Makhlin invariants for optimal CNOT count). Wired in at optimization level >= 3.

- **ML-Based Device Selection** (`arvak.predictor`): Circuit feature extraction (depth, critical depth, entanglement ratio, parallelism, gate mix) and heuristic device ranking across 6 known devices. MQT Predictor wrapper with graceful fallback. Integrated into Nathan's `analyze(predict_device=True)`.

- **Nathan QCEC Verification** (P0 #1): Verify that LLM-suggested circuit rewrites preserve semantics using MQT QCEC equivalence checking. `verify_equivalence()` + `verify_suggestions()` with graceful fallback.

- **Nathan QMAP Clifford Synthesis** (P0 #2): Detect Clifford-heavy regions and optimize via MQT QMAP SAT-based synthesis for provably optimal decompositions. `Suggestion.source` field distinguishes `"nathan_llm"`, `"qmap_sat"`, `"qmap_heuristic"`.

- **Nathan MQT Bench References** (P1 #3): Static table of ~200 benchmark circuits across 15 algorithms. `find_references(problem_type, num_qubits)` with alias resolution.

- **Nathan DDSIM Noise-Aware Fidelity** (P1 #4): `estimate_fidelity()` via MQT DDSIM (TVD-based) with heuristic fallback. 15 backend noise profiles (IBM, IQM, Quantinuum, AQT, Quandela).

- **Nathan QECC Suggestions** (P1 #5): Auto-triggered when suitability < 0.4. Surface/color/repetition code selection by error rate. Distance estimation via threshold formula. MQT QECC integration.

- **Nathan Session Class** (P2 #6): Fluent multi-turn workflow: `session.apply(0).apply(1)`. History tracking, diffs, compare, reset.

- **HAL Contract DEBT-24/DEBT-25**: `GET /hal/backends/{name}` detail endpoint with noise profiles (DEBT-24). Parameter binding in `Backend::submit()` across all 11 adapters (DEBT-25).

- **Quandela DEBT-Q4/Q5**: Photonic dual-rail encoding pass and cloud submission via `perceval_bridge.py` subprocess.

### Fixed

- 6 bugs in SABRE routing, BasisTranslation, and ConsolidateBlocks passes.
- Missing `parameters` field in SQLite `StoredJob` initializers (nightly CI fix).
- Unresolved `[Backend]` rustdoc link in `arvak-adapter-ddsim`.

## [1.9.0] - 2026-02-27

### Added

- **`arvak.sim` — PyO3 Hamiltonian simulation bindings**: Full Python access to the Rust `arvak-sim` crate.
  - `PauliOp` (I, X, Y, Z), `PauliString`, `HamiltonianTerm`, `Hamiltonian` — construct arbitrary Pauli-sum Hamiltonians
  - `TrotterEvolution.first_order()` / `.second_order()` — Trotter-Suzuki product formula circuits
  - `QDriftEvolution.circuit(seed=None)` — randomised QDrift product formula circuits
  - All methods return `arvak.Circuit` ready for `run_sim` or any HAL backend

- **`arvak.optimize._vqe` — Variational Quantum Eigensolver**:
  - `SparsePauliOp`: lightweight sum-of-Paulis as `list[tuple[float, dict[int, str]]]`
  - `VQESolver`: hardware-efficient ansatz (RY layers + CNOT ring), basis-rotation expectation values, COBYLA optimizer
  - `VqeResult`: `energy`, `params`, `n_iters`, `converged`, `energy_history`

- **`arvak.optimize._qaoa` — QAOA solver**:
  - `QAOASolver`: depth-`p` QAOA for arbitrary `BinaryQubo` problems; CX+Rz+CX gadget for quadratic terms, Rx mixer, CVaR(top 10%) cost
  - `QaoaResult`: `solution`, `cost`, `gamma`, `beta`, `n_iters`, `converged`, `top_solutions`

- **`arvak.optimize._backend.NoisyBackend`**: wraps any backend with a noise model, forwarding it as `noise_model=` kwarg on every circuit evaluation (graceful fallback for backends that don't support it).

- **`HalBackend.simulator(noise_model=None)`**: classmethod now accepts and applies a Qiskit `NoiseModel` via Aer.

### Fixed

- **XSS in dashboard** (`crates/arvak-dashboard/static/app.js`): `err.detail` was interpolated into `innerHTML` without sanitisation — now wrapped in `escapeHtml()`.
- **IBM `shots_cache` unbounded** (`arvak-adapter-ibm`): added `MAX_SHOTS_CACHE = 10_000` constant with FIFO eviction to prevent unbounded memory growth.
- **Quantinuum job cache incomplete eviction** (`arvak-adapter-quantinuum`): added fallback hard eviction after `retain()` to guarantee the cache never exceeds `MAX_CACHED_JOBS`.
- **Rate-counter integer overflow** (`arvak-grpc/resource_manager.rs`): `count += 1` replaced with `count.saturating_add(1)` to prevent silent wrap-around.
- **`cleanup_rate_limits` never called** (`arvak-grpc/resource_manager.rs`): background tokio task now spawned in `ResourceManager::new()` (runtime-guarded with `Handle::try_current()`).
- **Silent gate passthrough in compiler** (`arvak-compile/passes/target/translation.rs`): unrecognised gates now return `GateNotInBasis` error instead of silently passing through unchanged.
- **Division by zero in `pauli_correlations`** (`arvak.optimize._encoding`): zero-guard added for both `DenseEncoding` and `PolyEncoding` when the weight sum is zero.
- **Empty costs array in CVaR** (`arvak.optimize._pce`): `_cvar_cost` returns `0.0` instead of panicking on empty sample batches.
- **Short assignment in `BinaryQubo.evaluate`** (`arvak.optimize._qubo`): raises `ValueError` with a clear message when the assignment is shorter than `n`.
- **Division by zero in k-means++** (`arvak.optimize._partition`): unguarded `dists / dists.sum()` replaced with a zero-sum check that falls back to uniform sampling.

## [1.8.1] - 2026-02-20

### Added

- **`arvak.demo()` and `arvak-demo` CLI launcher**: Interactive demo entry point for quick exploration of Arvak capabilities without manual setup.

### Changed

- **IQM Resonance integration via Scaleway QaaS** (`arvak-adapter-scaleway`): Promoted to first-class documented backend with explicit QPU platform labels:
  - `QPU-SIRIUS-24PQ` — IQM Sirius 16-qubit, star topology
  - `QPU-GARNET-20PQ` — IQM Garnet 20-qubit, crystal topology
  - `QPU-EMERALD-54PQ` — IQM Emerald 54-qubit, crystal topology
  - Submission flow: QASM3 → zlib compress → base64 → POST /models → POST /jobs → poll GET /jobs/{id}
  - Native gate set: IQM basis (PRX + CZ)
  - CLI: `arvak run bell.qasm --backend scaleway --shots 1000`
  - Required env vars: `SCALEWAY_SECRET_KEY`, `SCALEWAY_PROJECT_ID`, `SCALEWAY_SESSION_ID`
- **BQuant integration moved to Garm Platform**: `arvak-bquant` crate removed from this repository; BQuant REST gateway functionality is now owned by Garm.

### Fixed

- **RUSTSEC-2026-0013**: Upgraded `pyo3` to 0.28.2 to resolve use-after-free vulnerability in PyO3 Python bindings.

### Cleared (HAL Contract Debt)

- DEBT-01 through DEBT-18: All 12 tracked HAL contract technical debt items resolved, including API surface cleanup, error propagation consistency, and backend contract conformance.



## [1.6.0] - 2026-02-13

### Security

- **Shell injection prevention**: All user-controllable values in SLURM and PBS batch script templates are now sanitized against shell metacharacters
- **CI security audit gate**: Removed `continue-on-error` from security audit step so vulnerabilities block the pipeline

### Fixed

#### Critical (37 fixes)
- **DAG swap-remove correctness**: `remove_op` now handles petgraph's swap-remove semantics by remapping all internal index maps when the last node is swapped into a removed slot
- **Optimization pass invalidation**: CX cancellation and 1Q optimization now process one merge per iteration and sort removals by descending index to prevent stale `NodeIndex` references
- **Division-by-zero guards**: Parameter evaluation (`as_f64`, `simplify`) and QASM3 AST evaluation now return `None` when dividing by zero instead of producing `Inf`/`NaN`
- **Statevector reset normalization**: Split into two passes (collapse then renormalize) to fix bug where norm was computed while amplitudes were being modified
- **Overflow protection**: `heavy_output_probability` and `qv_result` use `checked_shl` instead of `1u64 << width`
- **NaN/Inf infinite loop**: `normalize_angle` returns 0.0 for non-finite inputs

#### High (62 fixes)
- **Mutex/RwLock poison recovery**: Replaced `.expect("lock poisoned")` with `.unwrap_or_else(|e| e.into_inner())` or error propagation across arvak-hal (6 sites) and arvak-grpc (8 sites)
- **Thread safety**: Python `MemoryCache` now wraps all methods with `threading.Lock`
- **Adapter error mapping**: IQM `MissingToken`/`AuthFailed` now map to `HalError::AuthenticationFailed` instead of generic `Backend`
- **IBM hex padding**: `hex_to_binary` zero-pads output; quasi-probability clamped with `.max(0.0)` before cast
- **Noise model validation**: 6 new validated constructors that enforce `0.0 <= p <= 1.0`

#### Medium (93 fixes)
- **NaN-safe comparisons**: `partial_cmp().unwrap()` replaced with `.unwrap_or(Ordering::Equal)` across optimizers
- **Symbolic parameter warnings**: All parameterized gates in statevector simulator log `tracing::warn!` when symbolic params can't resolve
- **Qubit limit assertion**: Statevector simulator asserts `num_qubits <= 26` to prevent OOM
- **Renamed misleading function**: `sha256_hex` → `content_fingerprint` (was not actually SHA-256)
- **Version synchronization**: grpc-client setup.py and __init__.py aligned

#### Low (71 fixes)
- **Doc comment accuracy**: Updated quantum_int method docs explaining XOR-only limitation
- **Debug assertions**: Added bounds checks to `max_value()`/`min_value()` for quantum integer types
- **Dockerfile**: Pinned toolchain to `nightly-2026-02-09`
- **Unhandled gate warning**: Statevector catch-all now logs unknown gates instead of silently ignoring

### Changed

- Template generation functions (`generate_batch_script`, `generate_batch_script_multi`) now return `SchedResult<String>` instead of `String`
- `hashlib.md5` replaced with `hashlib.sha256` in DiskCache for FIPS compliance

## [1.5.2] - 2026-02-12

### Changed

#### Code Structure Improvements (Phase 4)
- **QASM3 parser modularization**: Split `parser.rs` (1285 LOC) into focused modules:
  - `parser/mod.rs` - Public API and core utilities (262 LOC)
  - `parser/expression.rs` - Expression parsing with precedence climbing (162 LOC)
  - `parser/statement.rs` - Statement parsing for all QASM3 constructs (349 LOC)
  - `parser/lowering.rs` - AST-to-Circuit transformation (539 LOC)
- **Optimization pass modularization**: Split `optimization.rs` (914 LOC) into focused modules:
  - `optimization/mod.rs` - Module exports and shared constants (13 LOC)
  - `optimization/optimize_1q.rs` - Single-qubit gate optimization (380 LOC)
  - `optimization/cancel.rs` - CX and commutative cancellation (388 LOC)
  - `optimization/tests.rs` - All optimization tests (168 LOC)
- **gRPC service modularization**: Split `service.rs` into focused modules:
  - `service/mod.rs` - Service orchestration
  - `service/backend_service.rs` - Backend management
  - `service/job_service.rs` - Job execution
  - `service/job_execution.rs` - Job processing
  - `service/circuit_utils.rs` - Circuit utilities
- **Hot-path clone reduction**: Optimized compilation performance by removing unnecessary clones:
  - `optimize_1q.rs`: Removed 2 clones using `zip()` with `into_iter()`
  - `translation.rs`: Reduced from 18 to 10 clones using `extend_from_slice()` (remaining 10 are cheap Arc-based `ParameterExpression` clones)

#### Python Bindings
- **PyO3 upgrade**: Updated from 0.23 to 0.28 for improved compatibility:
  - Better arm64 macOS support
  - Python 3.13 compatibility improvements
  - Updated API: `allow_threads` → `detach` for GIL management
  - Fixed deprecation warnings with `from_py_object` on all `#[pyclass]` types

### Fixed
- Python bindings compatibility with PyO3 0.28 API changes
- CI/nightly build for Python bindings on arm64 macOS

---

## [1.5.1] - 2026-02-11

### Added
- **Computational chemistry notebook**: LiH and H₂O VQE with potential energy surface curves
- **`Circuit.size()` Python binding**

### Changed

#### Compiler Performance Optimizations
- **DAG traversal**: Algorithmic improvements in `CircuitDag` for faster topological iteration and node lookup
- **Routing passes**: Optimized swap insertion and neutral-atom routing with reduced overhead
- **Optimization pass**: Improved gate cancellation and commutation analysis
- **PropertySet**: Faster typed property lookups with reduced allocation
- **Verification pass**: Streamlined measurement barrier verification
- **Build tooling**: Added `.cargo/config.toml` (codegen/linker settings) and `Makefile` for common workflows
- **CLI**: mimalloc global allocator for improved memory performance

#### CI/CD
- Nightly pipeline streamlined from 12 → 10 jobs (merged 3 dependency jobs, trimmed macOS/Python matrices, folded adapter-compat)
- Docker build validation job with buildx and GHA layer cache
- VPS smoke test: full-stack end-to-end test on arvak.io (Docker build, all framework integrations, cargo tests, dashboard health, audit)
- Configurable smoke test ports via `ARVAK_DASHBOARD_PORT` / `ARVAK_GRPC_HTTP_PORT` env vars
- **Makefile**: Added `docker-validate` target

### Fixed
- Python notebook bugs and missing pip dependencies
- Qrisp `from_arvak` converter: known-skip for Qrisp 0.6.x / Qiskit 2.x `_bits` incompatibility

---

## [1.5.0] - 2026-02-10

### Added

#### Compilation Speed Demos
- **demo-speed-vqe**: VQE compilation throughput benchmark — 5,000 circuits (500 optimizer iterations x 10 Hamiltonian terms) compiled at O0 and O2, reports per-circuit time and speedup vs 100ms baseline
- **demo-speed-qml**: QML training loop benchmark — 20,000+ circuits (parameter-shift gradient, 1000 steps) with parameterized quantum classifier circuits
- **demo-speed-qaoa**: QAOA sensor network benchmark — 6,000+ circuits across three tactical scenarios (drone patrol, radar deconfliction, surveillance grid) with QAOA depth sweep and angle grid search
- **QML circuit generator** (`demos/src/circuits/qml.rs`): Parameterized quantum classifier with data encoding (Rx) and variational (Ry+CZ) layers
- **Sensor assignment problems** (`demos/src/problems/sensor_assignment.rs`): Predefined weighted graphs for QAOA sensor network scenarios

#### Noise as Infrastructure
- **NoiseModel**: First-class noise model in `arvak-ir` with per-gate and per-qubit noise channels
- **NoiseChannel**: Depolarizing, amplitude damping, phase damping, bit-flip, phase-flip, and custom Kraus channels
- Noise model propagated across the stack: QASM3 emitter, scheduler matcher, dashboard, adapters

#### QI-Nutshell Demo
- **demo-qi-nutshell**: Quantum communication protocol emulation from "Quantum Internet in a Nutshell" (Hilder et al.)
- BB84, BBM92, PCCM protocols with QBER analysis and QEC error correction
- Compile-time metrics showing Arvak's overhead for protocol circuits

#### QDMI v1.2.1 Device Interface
- **Complete QDMI rewrite** to match QDMI v1.2.1 device interface specification
- Prefix-aware dlsym for multi-device shared libraries
- Native C FFI session lifecycle (alloc, device query, job submit/wait)
- Mock device integration tests with thread-safe atomic refcounting

#### Python & Integration Improvements
- **Real simulator backends**: All 4 Python framework backends (Qiskit, Qrisp, Cirq, PennyLane) now use Arvak's Rust statevector simulator via PyO3 instead of mock data
- **`arvak.run_sim()`**: New PyO3 binding exposing `SimulatorBackend::run_simulation()` with GIL release
- **PennyLane v0.44 support**: Updated converter and device for latest PennyLane QASM3 interface
- **End-to-end smoke test**: `scripts/smoke-test.sh` validates the entire stack

#### Dashboard
- **Compile-time metrics**: Dashboard compilation tab now shows per-pass timing breakdown

### Changed
- **QDMI adapter**: Rewritten from scratch for v1.2.1 spec compliance (1,937 lines changed)
- **Evaluator**: Removed QDMI contract checker module (superseded by native device interface validation)
- **Notebook naming**: All notebooks renamed from `hiq` to `arvak` prefix

### Fixed
- PennyLane integration compatibility with v0.44 (QASM3 circuit conversion)
- Thread safety in QDMI mock device (atomic refcount on macOS)
- DDSIM shim compatibility with mqt-core v3.4.1

## [1.4.0] - 2026-02-10

### Added
- **Real simulator backends**: All 4 Python framework backends (Qiskit, Qrisp, Cirq, PennyLane) now use Arvak's built-in Rust statevector simulator via PyO3 instead of returning mock data
- **`arvak.run_sim()` function**: New PyO3 binding exposing `SimulatorBackend::run_simulation()` directly to Python, with GIL release for concurrent execution
- **PennyLane VQE demo notebook**: Notebook 05 rewritten as a full VQE workflow demonstrating Arvak's compilation speed advantage for molecular simulations
- **PennyLane integration tests**: Complete test suite for PennyLane converter, ArvakDevice, and round-trip conversion
- **Simulator validation tests**: Added quantum-correctness tests (Bell/GHZ state outcomes) across all 4 framework backend test suites
- **`test_run_sim.py`**: Dedicated test suite for the core `run_sim` PyO3 binding (Bell state, GHZ, single-qubit, QASM circuits)
- **End-to-end smoke test**: `scripts/smoke-test.sh` validates the entire stack (Python SDK, simulator, converters, gRPC, dashboard)

### Changed
- **Notebook naming**: All notebooks renamed from `hiq` to `arvak` prefix, all code/markdown cells updated
- **Notebook template**: Fixed remaining `hiq`/`HIQ` references in framework template
- **`generate_notebook.py`**: Fixed stale `python/hiq/` path reference

### Removed
- **Mock backends**: Removed all `_mock_results()` methods and `RuntimeWarning` mock notices from Python backends
- **gRPC auth/rate-limit stubs**: Removed placeholder `AuthInterceptor` and `RateLimiter` (deploy behind nginx/Envoy with mTLS for production)

## [1.3.0] - 2026-02-07

### Added

#### Phase A: Compiler Correctness
- **MeasurementBarrierVerification pass**: Safety-net analysis pass that detects when optimization passes incorrectly move gates across measurement boundaries
- **DAG integrity checker**: `dag.verify_integrity()` method validates in/out nodes, acyclicity, reachability, and wire consistency
- **10 measurement safety integration tests**: Comprehensive test suite covering mid-circuit measurement, reset sequences, and multi-qubit measurement edge cases

#### Phase B: Benchmarks & Pass Organization
- **Quantum Volume (QV)**: Random SU(4) circuit generation with heavy output probability calculation
- **CLOPS benchmark**: End-to-end compilation throughput measurement (circuits/second)
- **Randomized Benchmarking**: Single- and two-qubit Clifford RB with exponential decay fitting for gate fidelity estimation
- **Pass categorization**: Reorganized passes into `agnostic/` (hardware-independent) and `target/` (hardware-specific) directories
- **Two-level IR markers**: `CircuitLevel::Logical` and `CircuitLevel::Physical` for tracking compilation stage

#### Phase C: Ecosystem Extension
- **NVIDIA CUDA-Q adapter** (`arvak-adapter-cudaq`): REST API client with QASM3 interchange, supporting `nvidia-mqpu`, `custatevec`, `tensornet`, and `dm` targets
- **Neutral-atom target**: `TopologyKind::NeutralAtom` with zoned topology, `InstructionKind::Shuttle` for qubit shuttling, and `NeutralAtomRouting` zone-aware compilation pass
- **Dynamic backend plugin system**: `BackendPlugin` trait with `libloading` for runtime `.so/.dylib` loading, `BackendRegistry` for unified backend discovery (feature-gated: `--features dynamic-backends`)
- **Message broker**: `MessageBroker` trait with NATS-style wildcard subject matching, `InMemoryBroker` implementation for testing and single-node deployments
- **Job router**: `JobRouter` with automatic routing by qubit count (local/cloud/HPC), configurable thresholds, and preferred backend support
- **QDMI system-integration**: Implemented all FFI stubs for the `system-qdmi` feature (session alloc, device query, job lifecycle via C FFI)

### Changed
- **Workspace version**: 1.2.0 → 1.3.0
- **Pass manager**: Verification pass automatically runs after all optimizations at opt level >= 1
- **InstructionKind**: Added `Shuttle { from_zone, to_zone }` variant, propagated across all exhaustive matches (emitter, simulator, dashboard, auto-uncompute)
- **BasisGates**: Added `neutral_atom()` preset (rz, rx, ry, cz, measure, barrier, shuttle)
- **CouplingMap**: Added `zoned()` constructor for neutral-atom zone topology

## [1.2.0] - 2026-02-07

### Added
- **Docker deployment**: Production-ready Dockerfile with multi-stage build for dashboard, CLI, gRPC server, and demo binaries
- **Docker Compose**: Orchestration for dashboard and gRPC services with configurable environment variables
- **gRPC reflection**: Added tonic-reflection support for tools like grpcurl
- **Live demo**: Deployed at [arvak.io](https://arvak.io) with SSL/HTTPS via Let's Encrypt

### Fixed
- **Dashboard ARVAK_BIND**: Dashboard now respects the `ARVAK_BIND` environment variable for configurable bind address
- **Dashboard asset paths**: Changed absolute paths to relative for correct loading behind reverse proxy
- **Jobs endpoint**: Return empty list instead of 500 error when no job store is configured
- **Jobs API client**: Added proper error handling for non-OK responses in the dashboard frontend

### Changed
- **Docker user**: Renamed container user from `hiq` to `arvak`
- **Environment variables**: Unified to `ARVAK_*` namespace across all services

## [arvak_grpc 1.6.0] - 2025-02-06

### Added - Phase 3: Data Export and Advanced Analysis

#### Week 1: Apache Arrow & Parquet Support
- **ResultExporter**: Export quantum measurement results to multiple formats
  - Apache Arrow columnar format for efficient in-memory processing
  - Parquet compressed storage (snappy, gzip, lz4, zstd codecs)
  - CSV export with customizable columns
  - JSON export with metadata preservation
  - `to_parquet()`, `from_parquet()`, `to_arrow_table()` methods
- **BatchExporter**: Incremental batch result export
  - Add results one-by-one or in batches
  - Export accumulated results to any format
  - Efficient memory usage for large datasets
- **Parquet metadata inspection**: `get_parquet_metadata()` function
- **Example**: `export_example.py` with 5 comprehensive demonstrations

#### Week 2: Pandas & Polars Integration
- **DataFrameConverter**: Convert JobResult to DataFrame formats
  - `to_pandas()`: Convert to pandas DataFrame with probabilities
  - `to_polars()`: Convert to polars DataFrame for faster operations
  - `batch_to_pandas()`, `batch_to_polars()`: Batch conversions
  - Optional metadata columns (job_id, shots, execution_time_ms)
- **StatisticalAnalyzer**: Comprehensive quantum statistics
  - Shannon entropy calculation (H = -Σ p log₂ p)
  - Purity computation (P = Σ p²)
  - Fidelity estimation (Bhattacharyya coefficient)
  - Total variation distance between distributions
  - Summary statistics with automatic analysis
- **Visualizer**: Matplotlib-based visualization tools
  - `plot_distribution()`: Bar charts of measurement results
  - `plot_comparison()`: Compare multiple distributions side-by-side
  - `plot_statistics_table()`: Display summary statistics
  - Automatic figure sizing and formatting
- **Example**: `dataframe_example.py` with 6 examples
- **Tests**: 23 tests (10 passing, 13 skipped for optional dependencies)

#### Week 3: Result Caching & Storage
- **MemoryCache**: In-memory LRU cache with TTL
  - Configurable max size and time-to-live
  - LRU eviction policy for memory efficiency
  - Access statistics (hits, misses, hit rate)
  - Automatic TTL-based expiration
- **DiskCache**: Persistent cache with multiple formats
  - JSON format for human readability
  - Parquet format for compression and speed
  - TTL support with automatic eviction
  - Hash-based subdirectory distribution
  - Metadata tracking for all cached results
- **TwoLevelCache**: L1 (memory) + L2 (disk) hierarchy
  - Automatic promotion from L2 to L1 on access
  - Configurable TTL per level
  - Unified API for both cache levels
  - Combined statistics reporting
- **CachedClient**: Transparent caching wrapper
  - Drop-in replacement for ArvakClient
  - Automatic result caching on retrieval
  - Configurable auto-cache behavior
  - Cache statistics API
- **Example**: `caching_example.py` with 6 examples
- **Tests**: 24 tests (23 passing, 1 skipped)

#### Week 4: Result Aggregation & Analysis
- **ResultAggregator**: Combine and filter results
  - `combine()`: Sum counts from multiple runs
  - `average()`: Compute averaged probability distributions
  - `filter_by_threshold()`: Remove low-probability states
  - `top_k_states()`: Keep only most common states
- **ResultComparator**: Advanced distribution comparison
  - Total Variation Distance (TVD)
  - Kullback-Leibler Divergence (KL)
  - Jensen-Shannon Divergence (JS)
  - Hellinger Distance
  - Probability Overlap (Bhattacharyya coefficient)
  - Pearson Correlation of counts
  - `compare()`: Comprehensive comparison with all metrics
- **ConvergenceAnalyzer**: Shot convergence analysis
  - `analyze_convergence()`: Track metrics vs shot count
  - Entropy, purity, fidelity tracking
  - Convergence detection with configurable threshold
  - `estimate_required_shots()`: Statistical shot estimation
- **ResultTransformer**: Result manipulation tools
  - `normalize()`: Fix rounding errors in counts
  - `downsample()`: Reduce shot count proportionally
  - `apply_noise()`: Simulate bit-flip errors
  - Reproducible noise with seed support
- **Batch operations**: Multi-result analysis
  - `batch_compare()`: Pairwise comparison matrix
  - `group_by_similarity()`: Cluster similar results
- **Example**: `analysis_example.py` with 7 advanced examples
- **Tests**: 23 tests (all passing)

### Changed
- **Package version**: 1.3.0 → 1.6.0
- **Dependencies**: Added optional extras for `export`, `polars`, `viz`
- **__init__.py**: Exported 40+ new classes and functions

### Documentation
- **README**: Expanded gRPC section from 44 to 276 lines
- **Examples**: 4 comprehensive example files (950+ lines)
- **Tests**: 70 total tests (56 passing, 14 skipped for optional deps)

### Performance
- **Caching**: Up to 100x speedup for repeated result access
- **Parquet**: Efficient compression (typically 5-10x smaller than JSON)
- **Arrow**: Zero-copy DataFrame conversions where possible

## [arvak_grpc 1.2.0] - 2025-02-06

### Added - Phase 2: Advanced Client Features

#### Async/Await Support
- **AsyncArvakClient**: Full async/await API with asyncio
  - Connection pooling for efficient resource usage
  - Concurrent job submission with `asyncio.gather()`
  - Non-blocking wait operations
  - Graceful connection management
  - Example: Submit 100 jobs concurrently

#### JobFuture Interface
- **JobFuture**: Promise-like interface for jobs
  - `result()`: Blocking result retrieval
  - `wait()`: Non-blocking wait with timeout
  - `cancel()`: Cancel running jobs
  - `add_done_callback()`: Register completion callbacks
  - `as_concurrent_future()`: Integration with concurrent.futures
- **Coordination functions**: `as_completed()`, `wait()` for multiple futures
- Background polling thread for non-blocking operation

#### Retry & Resilience
- **RetryPolicy**: Configurable retry with backoff strategies
  - Exponential backoff (default)
  - Linear backoff
  - Constant delay
  - Configurable max attempts and backoff multiplier
  - Retry on transient failures
- **CircuitBreaker**: Prevent cascading failures
  - Three states: CLOSED, OPEN, HALF_OPEN
  - Automatic recovery after timeout
  - Failure threshold configuration
  - State transition tracking
- **ResilientClient**: Combined retry + circuit breaker
  - Automatic transient error handling
  - Graceful degradation
  - Decorator functions: `@with_retry`, `@with_circuit_breaker`

#### Batch Operations
- **BatchJobManager**: Concurrent batch execution
  - ThreadPoolExecutor for parallel submission
  - Configurable worker pool size
  - Progress tracking with callbacks
  - Fail-fast or continue-on-error modes
  - Comprehensive statistics (success/failure rates, timing)
  - `execute_batch()`: High-level batch execution
  - 8.1x performance improvement over sequential (16.1 vs 2.0 jobs/s)

### Changed
- **Package version**: 1.0.0 → 1.2.0
- **Dependencies**: Added `grpcio.aio` for async support

### Documentation
- **Migration guide**: Backward-compatible upgrade path
- **Examples**: 5 new example files demonstrating async, futures, retry, batching
- **Tests**: 45 new tests (all passing)

## [arvak_grpc 1.0.0] - 2025-02-06

### Added - Phase 1: Core gRPC Service

#### Rust gRPC Server
- **arvak-grpc**: Complete gRPC service implementation
  - 10 RPCs: SubmitJob, SubmitBatch, GetJobStatus, GetJobResult, CancelJob, ListBackends, GetBackendInfo, WatchJob, StreamResults, SubmitBatchStream
  - Protobuf schema (arvak.proto) with 25 messages
  - Thread-safe in-memory job storage with `Arc<RwLock<FxHashMap>>`
  - Non-blocking job execution with tokio::spawn
  - Backend registry with feature-gated backends
  - Automatic timestamp management
  - Circuit format support: OpenQASM 3.0 (Arvak IR JSON format defined in proto but not yet implemented)

#### Python Client Library
- **ArvakClient**: Synchronous blocking client
  - `submit_qasm()`, `submit_circuit_json()`: Job submission
  - `submit_batch()`: Batch job submission
  - `get_job_status()`, `get_job_result()`: Result retrieval
  - `wait_for_job()`: Polling helper with configurable interval
  - `list_backends()`, `get_backend_info()`: Backend discovery
  - `cancel_job()`: Job cancellation
  - Connection management with context manager support

#### Type System
- **Job**: Job metadata with state tracking
- **JobResult**: Measurement results with counts
- **JobState**: Enum for job lifecycle (QUEUED, RUNNING, COMPLETED, FAILED, CANCELED)
- **BackendInfo**: Backend capabilities and metadata

#### Error Handling
- Custom exceptions: `ArvakError`, `ArvakJobNotFoundError`, `ArvakBackendNotFoundError`, `ArvakInvalidCircuitError`, `ArvakJobNotCompletedError`
- Proper gRPC status code mapping

### Documentation
- **README**: Complete gRPC section with examples
- **Examples**: Basic usage examples in Rust and Python
- **Tests**: 27 tests (5 unit + 9 integration + 13 Python)

### Performance
- Server: Handles 100+ jobs/sec submission rate
- Non-blocking: RPCs return immediately, jobs execute in background

## [1.1.1] - 2025-02-06

### Fixed
- **Python module initialization**: Fixed PyInit_arvak symbol export in Rust bindings
  - Changed #[pymodule] function name from `hiq` to `arvak` to match module name
  - Resolves warning: "Couldn't find the symbol `PyInit_arvak` in the native library"
  - Ensures proper module loading when importing arvak in Python

### Changed
- **Repository location**: Migrated from `hiq-lab/HIQ` to `hiq-lab/arvak`
  - Updated all repository URLs throughout documentation and configuration files
  - Maintained git history and tags during migration

## [1.1.0] - 2025-02-06

### Added

#### Multi-Framework Integration System
- **Extensible plugin architecture** with auto-discovery and registration
  - `FrameworkIntegration` abstract base class for consistent integration pattern
  - `IntegrationRegistry` with automatic module scanning
  - Zero-dependency core with optional framework extras
  - Public API: `list_integrations()`, `integration_status()`, `get_integration()`

#### Framework Integrations (4 Complete)
- **Qiskit Integration** (IBM Quantum ecosystem)
  - `QiskitIntegration` class with BackendV2 provider implementation
  - `ArvakProvider` and `ArvakBackend` for using Arvak as Qiskit backend
  - Circuit conversion via OpenQASM 3.0 interchange format
  - ~15 comprehensive tests with graceful dependency skipping
  - Full documentation and interactive notebook

- **Qrisp Integration** (High-level quantum programming)
  - `QrispIntegration` supporting QuantumVariable and QuantumSession
  - Support for Qrisp's automatic uncomputation features
  - `ArvakBackendClient` implementing Qrisp's backend interface
  - 22 comprehensive tests covering all conversion scenarios
  - Examples demonstrating high-level quantum types

- **Cirq Integration** (Google Quantum AI)
  - `CirqIntegration` with LineQubit and GridQubit support
  - `ArvakSampler` and `ArvakEngine` implementing Cirq's execution interfaces
  - Support for Cirq's Moments and parametrized circuits
  - 25+ comprehensive tests for all gate types and topologies
  - NISQ algorithm examples and hardware-native circuits

- **PennyLane Integration** (Quantum machine learning)
  - `PennyLaneIntegration` for QNode and quantum tape conversion
  - `ArvakDevice` implementing PennyLane's Device interface
  - Support for automatic differentiation workflows
  - Ready for quantum machine learning applications
  - QML examples with gradient computation

#### Developer Tools
- **Template system** for adding new frameworks
  - `framework_template.ipynb` with standard structure
  - `generate_notebook.py` script for automated notebook creation
  - Consistent patterns across all integrations (~30 min to add framework)

- **Comprehensive testing suite** (60+ tests)
  - Registry tests: 14 tests (100% passing)
  - Framework-specific integration tests
  - Graceful skipping when optional dependencies not installed
  - `verify_integration_system.py` for full system validation

- **Documentation and examples**
  - `INTEGRATION_GUIDE.md`: Complete contributor guide (18KB)
  - `QUICKSTART_INTEGRATIONS.md`: 5-minute user quickstart
  - 5 interactive Jupyter notebooks with examples
  - `FINAL_STATUS.md`: Achievement summary (133% of target)
  - Framework-specific implementation documentation

#### PyPI Package
- Published as `arvak` on PyPI
- Optional dependencies for framework integrations:
  - `pip install arvak[qiskit]` - IBM Quantum
  - `pip install arvak[qrisp]` - High-level programming
  - `pip install arvak[cirq]` - Google Quantum AI
  - `pip install arvak[pennylane]` - Quantum ML
  - `pip install arvak[all]` - All frameworks

### Changed
- **Python bindings** now include framework integration infrastructure
- **README** updated with comprehensive framework integration examples
- **Documentation** expanded to cover all four framework integrations

### Technical Details
- 38 files created/modified
- 8,468+ lines of code added
- Zero-dependency core maintains backward compatibility
- All integrations use OpenQASM 3.0 as universal interchange format
- Auto-discovery system requires no manual configuration

## [1.0.0] - 2025-02-05

### Added

#### Core Infrastructure
- **arvak-ir**: Complete circuit intermediate representation with DAG-based architecture
  - Qubit and classical bit management
  - 30+ standard gates (H, X, Y, Z, S, T, CX, CZ, CCX, etc.)
  - Parameterized gates with symbolic expressions
  - High-level Circuit builder API

- **arvak-qasm3**: Full OpenQASM 3.0 parser and emitter
  - Parse QASM files into Arvak circuits
  - Emit circuits back to valid QASM
  - Round-trip support for circuit serialization

- **arvak-compile**: Modular compilation framework
  - Pass manager for orchestrating compilation
  - PropertySet for inter-pass communication
  - Layout passes (Trivial, Dense)
  - Routing passes (Basic, SABRE-style)
  - Basis translation for IQM (PRX+CZ) and IBM (SX+RZ+CX)
  - Advanced optimization passes:
    - `Optimize1qGates`: Merge consecutive 1-qubit gates via ZYZ decomposition
    - `CancelCX`: Cancel adjacent CX·CX pairs
    - `CommutativeCancellation`: Merge same-type rotation gates

- **arvak-hal**: Hardware abstraction layer
  - Unified Backend trait for all quantum systems
  - Capabilities API for hardware description
  - Job lifecycle management
  - OIDC authentication for HPC sites (LUMI, LRZ)

- **arvak-cli**: Command-line interface
  - `arvak compile`: Compile circuits for target hardware
  - `arvak run`: Execute circuits on backends
  - `arvak backends`: List available backends

#### Quantum Types (Qrisp-inspired)
- **arvak-types**: High-level quantum data types
  - `QuantumInt<N>`: Fixed-width quantum integers
  - `QuantumFloat<M, E>`: Quantum floating-point numbers
  - `QuantumArray<N, W>`: Arrays of quantum values
  - `QubitRegister`: Qubit allocation management

- **arvak-auto**: Automatic uncomputation framework
  - Gate inversion utilities
  - `UncomputeContext` for marking computation sections
  - Circuit analysis for determining uncomputable qubits
  - Computational cone detection

#### Backend Adapters
- **arvak-adapter-sim**: Local statevector simulator
  - Exact simulation up to ~25 qubits
  - All standard gates supported
  - Measurement sampling

- **arvak-adapter-iqm**: IQM Quantum backend
  - Resonance cloud API integration
  - LUMI (Helmi) and LRZ support
  - OIDC authentication

- **arvak-adapter-ibm**: IBM Quantum backend
  - Qiskit Runtime API integration
  - All IBM Quantum systems supported

#### HPC Integration
- **arvak-sched**: HPC job scheduler
  - SLURM adapter (sbatch, squeue, sacct, scancel)
  - PBS/Torque adapter (qsub, qstat, qdel, qhold)
  - Workflow orchestration with DAG dependencies
  - Priority-based job queuing
  - Persistent state storage (JSON, SQLite)

#### Demo Applications
- **demos**: Example quantum algorithms
  - Grover's search algorithm
  - Variational Quantum Eigensolver (VQE)
  - Quantum Approximate Optimization (QAOA)
  - Molecular Hamiltonians (H2, LiH, BeH2, H2O)
  - Error mitigation (ZNE, Pauli twirling)
  - Multi-algorithm benchmarking

#### Python Bindings
- **arvak-python**: PyO3-based Python interface
  - Circuit building from Python
  - Compilation and optimization
  - QASM import/export

### Performance
- Compilation optimized for large circuits
- DAG operations use efficient graph algorithms
- Simulator uses vectorized operations

### Documentation
- Comprehensive rustdoc for all public APIs
- README with quick start guide
- Examples for common use cases

## [0.1.0] - Initial Development

- Initial project structure
- Core circuit representation
- Basic gate set
- Proof-of-concept simulator

---

## Migration Guide

### From Pre-1.0 Development Versions

If upgrading from development versions:

1. **Circuit API**: Use the builder pattern
   ```rust
   // Old
   let mut dag = CircuitDag::new();
   dag.add_qubits(2);

   // New (1.0)
   let mut circuit = Circuit::new("my_circuit");
   circuit.add_qubits(2);
   circuit.h(QubitId(0))?;
   ```

2. **Compilation**: Use PassManagerBuilder
   ```rust
   // New (1.0)
   let (pm, mut props) = PassManagerBuilder::new()
       .with_optimization_level(2)
       .with_target(CouplingMap::star(5), BasisGates::iqm())
       .build();
   ```

3. **Backend execution**: Use async/await
   ```rust
   // New (1.0)
   let backend = SimulatorBackend::new();
   let job_id = backend.submit(&circuit, 1000).await?;
   let result = backend.wait(&job_id).await?;
   ```

---

[3.0.0]: https://github.com/hiq-lab/arvak/releases/tag/v3.0.0
[2.0.0]: https://github.com/hiq-lab/arvak/releases/tag/v2.0.0
[1.10.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.10.0
[1.9.2]: https://github.com/hiq-lab/arvak/releases/tag/v1.9.2
[1.9.1]: https://github.com/hiq-lab/arvak/releases/tag/v1.9.1
[1.9.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.9.0
[1.8.1]: https://github.com/hiq-lab/arvak/releases/tag/v1.8.1
[1.6.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.6.0
[1.5.2]: https://github.com/hiq-lab/arvak/releases/tag/v1.5.2
[1.5.1]: https://github.com/hiq-lab/arvak/releases/tag/v1.5.1
[1.5.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.5.0
[1.4.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.4.0
[1.3.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.3.0
[1.2.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.2.0
[1.1.1]: https://github.com/hiq-lab/arvak/releases/tag/v1.1.1
[1.1.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.1.0
[1.0.0]: https://github.com/hiq-lab/arvak/releases/tag/v1.0.0
[0.1.0]: https://github.com/hiq-lab/arvak/releases/tag/v0.1.0
