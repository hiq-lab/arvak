# QECX: QEC codes in Arvak

[QECX](https://pypi.org/project/python-qecx/) (QEC Exchange) is Haiqu's open,
Apache-2.0 file format for quantum error-correcting codes. One `.qecx` file holds a
code (stabilizers, logical operators, distance), a register template, and OpenQASM 3
circuits for its operations: state preparation, syndrome measurement, logical gates
and measurements, error-correction cycles and decoder hints.

`arvak.integrations.qecx` reads and writes these files and turns them into circuits
that run on a concrete device:

| Function | What it does |
|---|---|
| `load(path_or_dict)` | Read a QECX file (JSON or ZIP) or document dict into an immutable `QecxCode` |
| `export(code, path=None)` | Write it back; `load(export(code)) == code` |
| `QecxCode.from_stabilizers(...)` | Author a new code; the export validates with python-qecx |
| `operation_circuit(code, op, key, variant)` | Any operation variant of the file as an `arvak.Circuit` |
| `syndrome_circuit(code, rounds, layout)` | A memory experiment with detector bookkeeping |
| `embed(circuit, coupling_map)` | SWAP-free placement if one exists, else checked `arvak.compile` routing |
| `NoiseModel` | Uniform, or per-qubit and per-coupler from a calibration |
| `to_stim(circuit, noise)` / `logical_error_rate(...)` | Stim circuit with detectors; PyMatching decoding |

## Install

```bash
pip install "arvak[qecx]"          # python-qecx (Python >= 3.12)
pip install stim pymatching        # only for to_stim / logical_error_rate
```

Without python-qecx, plain JSON files and dicts still load (unvalidated). ZIP
archives, `$ref` resolution and validation need python-qecx. The module imports its
optional dependencies lazily and names the missing package in the error.

## Load and inspect a code

```python
import qecx
from arvak.integrations import qecx as aq

code = aq.load(qecx.examples.path("rotated_surface_d3.qecx"))
print(code)                         # QecxCode(name='Distance-3 Rotated Surface Code', ..., n=9, k=1, d=3, stabilizers=8)
assert code.n == 9 and code.k == 1 and code.d == 3
assert code.check_commutation() == []
assert [s.kind for s in code.stabilizers] == ["Z"] * 4 + ["X"] * 4
assert code.logical_z == ("ZZZIIIIII",)
assert code.syndrome_ancillas == 4      # the file shares 4 ancillas between the checks
assert code.check_order[1] == (1, 5, 2, 4)  # hook-aware CNOT order, taken from the file
```

Pauli strings are big-endian, as in QECX: character `i` acts on data qubit `i`.
For CSS codes the Z checks (rows of `H_Z`) come first, then the X checks.

## Operation circuits from the file

```python
import qecx
from arvak.integrations import qecx as aq

code = aq.load(qecx.examples.path("rotated_surface_d3.qecx"))
for info in code.operations():
    print(info.operation, info.key, info.variant, "feed-forward" if info.feed_forward else "")

syndrome = aq.operation_circuit(code, "syndrome_measurement")      # default variant
assert syndrome.variant == "sequential"
assert syndrome.qregs == {"q_data": (0, 9), "a_syndrome": (9, 4)}
assert aq.count_ops(syndrome.circuit) == {"barrier": 1, "cx": 24, "h": 8, "measure": 8, "reset": 8}

prep = aq.operation_circuit(code, "state_preparation", key="0", variant="css_encoder")
assert prep.circuit.num_qubits == 9
```

Registers are flattened in declaration order, the convention `arvak.from_qasm`
uses. Register-wide calls such as `cx q_ctrl, q_tgt;` or `measure q -> c;` are
expanded before the circuit reaches Arvak.

Variants with classical feed-forward (`if (c[i]) { ... }`, used by
`reset_and_project`, `knill_ec`, the teleported logical `s` and the
`encoded_helper` logical measurement) import as Arvak circuits with `if_else`
blocks (Arvak 3.0). They run on `arvak.run_sim` and compile like any other
circuit, and `to_stim` exports their corrections as Stim measurement feedback
(`CX rec[-k] q`, `CY ...`, `CZ ...`):

```python
import arvak
import qecx
from arvak.integrations import qecx as aq

code = aq.load(qecx.examples.path("color_666_d3.qecx"))
oc = aq.operation_circuit(code, "state_preparation", "0", "reset_and_project")
print(oc.circuit.has_control_flow(), aq.count_ops(oc)["if_else"])  # True 5
print(aq.to_stim(oc))  # ... M 7 8 9 / CZ rec[-3] 0 rec[-2] 0 ...
counts = arvak.run_sim(oc.circuit, 100)
```

Stim feedback needs a block that tests one clbit, has no `else` and applies a
Pauli (up to phase) on each qubit; other blocks raise `QecxUnsupportedError` in
`to_stim`. With a noise model, a corrected qubit gets a gate's depolarizing error
whether or not the branch runs, because Stim cannot condition noise. `while`,
`for`, `switch`, `&&`/`||` and classical assignment are still rejected with
`QecxUnsupportedError`.

## Memory experiments that fit the hardware

The circuits in a QECX file are logical descriptions. The rotated surface code file
reuses 4 ancillas for 8 checks, so one ancilla touches 6 data qubits, which no
square-lattice device offers. `syndrome_circuit` builds a memory experiment with one
dedicated ancilla per check (`layout="dedicated-ancilla"`, the default) or with the
file's shared ancillas (`layout="shared-ancilla"`):

```python
import qecx
from arvak.integrations import qecx as aq

GARNET = [(0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9), (5, 6),
          (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10), (9, 14), (10, 11),
          (10, 15), (11, 16), (12, 13), (13, 14), (13, 17), (14, 15), (14, 18), (15, 16),
          (15, 19), (17, 18), (18, 19)]  # IQM Garnet, 20 qubits

code = aq.load(qecx.examples.path("rotated_surface_d3.qecx"))
memory = aq.syndrome_circuit(code, rounds=3)           # 17 qubits, Z basis
placed = aq.embed(memory, GARNET)
assert placed.method == "embedding" and placed.swap_free
print(len(list(aq.placements(memory, GARNET))), "SWAP-free placements")   # 4

shared = aq.embed(aq.syndrome_circuit(code, rounds=3, layout="shared-ancilla"), GARNET)
assert shared.method == "routing"
print(shared.swaps, "SWAPs")                            # 136
```

`embed` searches for a subgraph monomorphism of the circuit's interaction graph in
the coupling graph (VF2-style backtracking with a step budget). With `noise=` it
scores up to `max_candidates` placements by summed calibrated error and takes the
cheapest. Without a placement it calls `arvak.compile(..., optimization_level=0)` by
default and checks the result: the number of measurements and resets must be
unchanged and every two-qubit gate must sit on a coupler (`fallback="error"` raises
`QecxEmbeddingError` instead). Detectors refer to classical bits, so they stay valid
after placement and routing.

## Noise and logical error rates

```python
import qecx
from arvak.integrations import qecx as aq

GARNET = [(0, 1), (0, 3), (1, 4), (2, 3), (2, 7), (3, 4), (3, 8), (4, 5), (4, 9), (5, 6),
          (5, 10), (6, 11), (7, 8), (7, 12), (8, 9), (8, 13), (9, 10), (9, 14), (10, 11),
          (10, 15), (11, 16), (12, 13), (13, 14), (13, 17), (14, 15), (14, 18), (15, 16),
          (15, 19), (17, 18), (18, 19)]

code = aq.load(qecx.examples.path("rotated_surface_d3.qecx"))
placed = aq.embed(aq.syndrome_circuit(code, rounds=3), GARNET)

uniform = aq.NoiseModel.uniform(p1=0.001, p2=0.0058, p_meas=0.0253)   # IQMFakeGarnet medians
dets, obs = aq.detector_samples(placed, shots=100, seed=1)           # noiseless
assert not dets.any() and not obs.any()

rate = aq.logical_error_rate(placed, uniform, shots=20_000, seed=1)
print(f"logical error over 3 rounds: {rate:.3f}")                    # about 0.06

calibration = {                                                       # prototype JSON shape
    "p_1q": {str(q): 0.001 for q in range(20)},
    "p_cz": {f"{a}-{b}": 0.006 for a, b in GARNET},
    "p_readout": {str(q): 0.025 for q in range(20)},
}
noise = aq.NoiseModel.from_calibration(calibration)   # also a path to a JSON file
best = aq.embed(aq.syndrome_circuit(code, rounds=3), GARNET, noise=noise)
print(aq.logical_error_rate(best, noise, shots=20_000, seed=1))
```

Error channels: `DEPOLARIZE1` after each single-qubit gate, `DEPOLARIZE2` after each
two-qubit gate, plus two single-qubit errors on the target of `cx`/`cy`
(`cx_as_cz=True`, a CZ-native device), three CNOT costs per `swap`, `X_ERROR` after
`reset` (default: the readout error) and before `measure`. Idle T1/T2 decoherence is
not modelled. A calibrated model raises an error for a qubit or coupler it does not
know, so a circuit that was not placed on the device cannot be scored by accident.
`NoiseModel.median()` gives the uniform model with the device medians.

`to_stim` accepts memory experiments, embed results, `arvak.Circuit`s and QASM text.
Circuits must be Clifford overall; Arvak's IQM-basis output (`prx`, `cz`) is
supported, including `prx` phases that are only Clifford together, because leftover
Z rotations are carried as a frame through `cz` and Z measurements.

## Export and authoring

```python
import tempfile, os
import qecx
from arvak.integrations import qecx as aq

code = aq.load(qecx.examples.path("steane_7_1_3.qecx"))
path = os.path.join(tempfile.mkdtemp(), "steane.qecx")
aq.export(code, path)
assert aq.load(path) == code
assert qecx.load_qecx(path).code["n"] == 7              # python-qecx reads it back

five = aq.QecxCode.from_stabilizers(
    ["XZZXI", "IXZZX", "XIXZZ", "ZXIXZ"], ["XXXXX"], ["ZZZZZ"], name="[[5,1,3]]", d=3)
doc = aq.export(five, validate=True)                    # passes python-qecx validation
assert doc["code"]["code_type"] == "stabilizer"
assert aq.load(doc) == five
```

An authored document contains the code section, a register template, a
`sequential` syndrome-measurement variant with one ancilla per check, a
reset-and-measure state preparation, a Z data measurement, transversal logical
X/Z (for `k = 1`) and a one-round error-correction cycle.

## Compiler regression coverage

QECX syndrome circuits are what exposed hiq-lab/arvak#59: `SabreRouting` dropped
barriers over 3+ qubits and every single-qubit operation behind them at
`optimization_level >= 1`. The QECX test suite compiles every operation circuit of
every python-qecx example onto linear, grid, IQM Garnet and heavy-hex coupling maps
at levels 0 to 3 and checks operation counts and semantics with Stim.

## Limitations

- Feed-forward is limited to `if`/`else`; QASM loops and classical arithmetic are
  rejected. `knill_ec` needs 3n qubits, so on `arvak.run_sim` (20 qubits) only the
  smallest codes fit; Stim handles all of them.
- `syndrome_circuit` measures checks one after another; it does not parallelise
  checks into layers.
- `logical_error_rate` uses PyMatching. For codes with hyperedge errors (color codes)
  matching is a suboptimal decoder, so the rate is an upper estimate.
