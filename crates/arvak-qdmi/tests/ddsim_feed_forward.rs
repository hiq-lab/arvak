// SPDX-License-Identifier: Apache-2.0
//! Classical feed-forward (OpenQASM 3 `if`/`else`) submitted through
//! `arvak-qdmi` to the real MQT DDSIM QDMI device.
//!
//! Runs only when `DDSIM_QDMI_DEVICE_PATH` points to the DDSIM device library
//! (see `ddsim_integration.rs`); otherwise every test returns early.
//!
//! What this pins down (checked against mqt-core v3.12.0 / QDMI 1.4):
//! - DDSIM executes the condition forms `c[i]`, `c[i] == v`, `!c[i]`,
//!   `reg == v`, `reg != v` and `if/else` correctly: deterministic programs
//!   give their single outcome on every shot, teleportation included.
//! - Arvak-compiled feed-forward circuits (DDSIM's basis, several coupling
//!   maps, levels 0-3) whose conditions are single bits or the whole
//!   register run on DDSIM with the same distribution as Arvak's own
//!   simulator (the oracle) on the uncompiled circuit.
//! - Forms Arvak's emitter also produces but DDSIM's OpenQASM 3 parser does
//!   not accept — a register slice (`c[0:1] == v`), a `let` alias, a nested
//!   `if`, a measurement inside a block — make the job FAIL. That is a loud
//!   rejection, never a silently wrong histogram. If a future mqt-core
//!   accepts one of them, the test notes it and checks the outcome instead.
//!
//! The HAL QDMI adapter (`arvak-adapter-qdmi`) does not advertise
//! `dynamic_circuits` and rejects feed-forward before submission: QDMI has
//! no device property for it, so a generic QDMI client cannot know which
//! forms a device executes.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use arvak_adapter_sim::SimulatorBackend;
use arvak_compile::PassManagerBuilder;
use arvak_compile::property::{BasisGates, CouplingMap};
use arvak_ir::{Circuit, ClbitId, Condition, Instruction, QubitId};
use arvak_qdmi::capabilities::DeviceCapabilities;
use arvak_qdmi::device_loader::QdmiDevice;
use arvak_qdmi::ffi;
use arvak_qdmi::session::DeviceSession;

const SHOTS: usize = 20_000;
/// Same sampling tolerance as `ddsim_e2e.rs` (two independent 20k-shot
/// samples over at most 32 outcomes; expected TVD ≲ 0.03).
const TVD_TOLERANCE: f64 = 0.08;

fn load_ddsim() -> Option<QdmiDevice> {
    let path = std::env::var("DDSIM_QDMI_DEVICE_PATH").ok()?;
    Some(QdmiDevice::load(Path::new(&path), "MQT_DDSIM").expect("failed to load DDSIM"))
}

macro_rules! require_ddsim {
    () => {
        match load_ddsim() {
            Some(d) => d,
            None => {
                eprintln!("DDSIM_QDMI_DEVICE_PATH not set — skipping DDSIM feed-forward test");
                return;
            }
        }
    };
}

/// Outcome of one job: the histogram, or the job status when it did not finish.
fn run_qasm(
    device: &QdmiDevice,
    qasm: &str,
    shots: usize,
) -> Result<BTreeMap<String, usize>, ffi::QdmiJobStatus> {
    let session = DeviceSession::open(device).unwrap();
    let job = session.create_job().unwrap();
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, qasm.as_bytes())
        .unwrap_or_else(|e| panic!("set_program failed: {e}\n{qasm}"));
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &shots.to_ne_bytes(),
    )
    .unwrap();
    job.submit().unwrap();
    job.wait(120).unwrap();
    let status = job.check().unwrap();
    if status != ffi::QDMI_JOB_STATUS_DONE {
        return Err(status);
    }
    let counts: BTreeMap<String, usize> = job
        .histogram()
        .unwrap_or_else(|e| panic!("histogram failed: {e}\n{qasm}"))
        .into_iter()
        .collect();
    assert_eq!(counts.values().sum::<usize>(), shots, "{qasm}");
    Ok(counts)
}

/// `pattern` with `?` for a random bit; clbit 0 is the rightmost character.
fn matches(pattern: &str, key: &str) -> bool {
    pattern.len() == key.len()
        && pattern
            .chars()
            .zip(key.chars())
            .all(|(p, k)| p == '?' || p == k)
}

const HEAD: &str = "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[3] q;\nbit[3] c;\n";

/// (name, body, the single expected outcome)
const SUPPORTED: &[(&str, &str, &str)] = &[
    (
        "bit",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { x q[1]; }\nc[1] = measure q[1];\n",
        "011",
    ),
    (
        "bit==1",
        "x q[0];\nc[0] = measure q[0];\nif (c[0] == 1) { x q[1]; }\nc[1] = measure q[1];\n",
        "011",
    ),
    (
        "bit-false",
        "c[0] = measure q[0];\nif (c[0]) { x q[1]; }\nc[1] = measure q[1];\n",
        "000",
    ),
    (
        "not-bit",
        "c[0] = measure q[0];\nif (!c[0]) { x q[1]; }\nc[1] = measure q[1];\n",
        "010",
    ),
    (
        "else-true",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { x q[1]; } else { x q[2]; }\n\
         c[1] = measure q[1];\nc[2] = measure q[2];\n",
        "011",
    ),
    (
        "else-false",
        "c[0] = measure q[0];\nif (c[0]) { x q[1]; } else { x q[2]; }\n\
         c[1] = measure q[1];\nc[2] = measure q[2];\n",
        "100",
    ),
    (
        "register",
        "x q[1];\nc[1] = measure q[1];\nif (c == 2) { x q[2]; }\nc[2] = measure q[2];\n",
        "110",
    ),
    (
        "register-miss",
        "x q[0];\nc[0] = measure q[0];\nif (c == 2) { x q[2]; }\nc[2] = measure q[2];\n",
        "001",
    ),
    (
        "register!=",
        "x q[1];\nc[1] = measure q[1];\nif (c != 2) { x q[0]; }\nc[0] = measure q[0];\n",
        "010",
    ),
    (
        "teleport|1>",
        "x q[0];\nh q[1];\ncx q[1], q[2];\ncx q[0], q[1];\nh q[0];\n\
         c[0] = measure q[0];\nc[1] = measure q[1];\n\
         if (c[1]) { x q[2]; }\nif (c[0]) { z q[2]; }\nc[2] = measure q[2];\n",
        "1??",
    ),
    (
        "teleport|0>",
        "h q[1];\ncx q[1], q[2];\ncx q[0], q[1];\nh q[0];\n\
         c[0] = measure q[0];\nc[1] = measure q[1];\n\
         if (c[1]) { x q[2]; }\nif (c[0]) { z q[2]; }\nc[2] = measure q[2];\n",
        "0??",
    ),
];

/// Forms DDSIM's parser rejects (mqt-core v3.12.0), with their correct outcome.
const REJECTED: &[(&str, &str, &str)] = &[
    (
        "slice",
        "x q[1];\nc[1] = measure q[1];\nif (c[0:1] == 2) { x q[2]; }\nc[2] = measure q[2];\n",
        "110",
    ),
    (
        "alias",
        "let a = c[{0, 1}];\nx q[1];\nc[1] = measure q[1];\nif (a == 2) { x q[2]; }\n\
         c[2] = measure q[2];\n",
        "110",
    ),
    (
        "nested",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { if (!c[1]) { x q[2]; } }\nc[2] = measure q[2];\n",
        "101",
    ),
    (
        "measure-in-body",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { x q[1]; c[1] = measure q[1]; }\n\
         if (c[1]) { x q[2]; }\nc[2] = measure q[2];\n",
        "111",
    ),
];

fn run_oracle(circuit: &Circuit, shots: usize, seed: u64) -> BTreeMap<String, usize> {
    SimulatorBackend::new()
        .with_seed(seed)
        .run_simulation(circuit, u32::try_from(shots).unwrap())
        .expect("arvak simulation failed")
        .counts
        .iter()
        .map(|(k, v)| (k.clone(), usize::try_from(*v).unwrap()))
        .collect()
}

#[test]
fn ddsim_executes_supported_feed_forward_exactly() {
    let device = require_ddsim!();
    for (name, body, want) in SUPPORTED {
        let qasm = format!("{HEAD}{body}");
        let counts = run_qasm(&device, &qasm, 2000)
            .unwrap_or_else(|s| panic!("{name}: DDSIM job ended with status {s}\n{qasm}"));
        assert!(
            counts.keys().all(|k| matches(want, k)),
            "{name}: expected {want} on every shot, got {counts:?}"
        );
        if want.contains('?') {
            assert!(
                counts.len() > 1,
                "{name}: random bits never varied: {counts:?}"
            );
        }
        // The Arvak simulator agrees on the same program text.
        let circuit = arvak_qasm3::parse(&qasm).expect("arvak parses the program");
        let oracle = run_oracle(&circuit, 500, 1);
        assert!(
            oracle.keys().all(|k| matches(want, k)),
            "{name}: oracle {oracle:?}"
        );
    }
}

#[test]
fn ddsim_rejects_unsupported_feed_forward_loudly() {
    let device = require_ddsim!();
    for (name, body, want) in REJECTED {
        let qasm = format!("{HEAD}{body}");
        // Arvak itself runs every one of these exactly.
        let circuit = arvak_qasm3::parse(&qasm).expect("arvak parses the program");
        let oracle = run_oracle(&circuit, 500, 2);
        assert!(
            oracle.keys().all(|k| matches(want, k)),
            "{name}: oracle {oracle:?}"
        );
        match run_qasm(&device, &qasm, 500) {
            Err(status) => assert_eq!(
                status,
                ffi::QDMI_JOB_STATUS_FAILED,
                "{name}: expected a FAILED job"
            ),
            Ok(counts) => {
                // A newer DDSIM accepts the form: then it must be right.
                eprintln!("NOTE: DDSIM now accepts the '{name}' form");
                assert!(
                    counts.keys().all(|k| matches(want, k)),
                    "{name}: DDSIM accepted the program but returned {counts:?}, expected {want}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Arvak-compiled feed-forward on DDSIM vs. the Arvak simulator
// ---------------------------------------------------------------------------

/// Deterministic xorshift64* PRNG so failures are reproducible from the seed.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
    #[allow(clippy::cast_precision_loss)]
    fn angle(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * std::f64::consts::TAU
            - std::f64::consts::PI
    }
}

fn q(i: usize) -> QubitId {
    QubitId(u32::try_from(i).unwrap())
}

fn c(i: usize) -> ClbitId {
    ClbitId(u32::try_from(i).unwrap())
}

fn random_gates(circ: &mut Circuit, rng: &mut Rng, n: usize, k: usize) {
    for _ in 0..k {
        let a = rng.below(n);
        match rng.below(6) {
            0 => {
                circ.h(q(a)).unwrap();
            }
            1 => {
                circ.rx(rng.angle(), q(a)).unwrap();
            }
            2 => {
                circ.ry(rng.angle(), q(a)).unwrap();
            }
            3 => {
                circ.x(q(a)).unwrap();
            }
            4 => {
                let b = (a + 1 + rng.below(n - 1)) % n;
                circ.cx(q(a), q(b)).unwrap();
            }
            _ => {
                let b = (a + 1 + rng.below(n - 1)) % n;
                circ.cz(q(a), q(b)).unwrap();
            }
        }
    }
}

/// A random feed-forward circuit in the forms DDSIM executes: conditions on
/// one measured bit (either value) or on the whole register, optional else,
/// no nesting and no measurement inside a block.
fn random_feed_forward(seed: u64) -> Circuit {
    let mut rng = Rng::new(seed);
    let n = 3 + rng.below(2);
    let width = u32::try_from(n).unwrap();
    let mut circ = Circuit::with_size("ff", width, width);
    let mut measured = Vec::new();
    for _ in 0..2 + rng.below(2) {
        let k = 1 + rng.below(4);
        random_gates(&mut circ, &mut rng, n, k);
        let (qi, ci) = (rng.below(n), rng.below(n));
        circ.measure(q(qi), c(ci)).unwrap();
        measured.push(ci);
        let cond = if rng.below(4) == 0 {
            let value = u64::try_from(rng.below(1 << n)).unwrap();
            Condition::register((0..n).map(c), value).unwrap()
        } else {
            Condition::bit(c(measured[rng.below(measured.len())]), rng.below(2) == 1)
        };
        let k_true = 1 + rng.below(3);
        let k_false = if rng.below(2) == 0 {
            0
        } else {
            1 + rng.below(2)
        };
        let mut r1 = Rng::new(rng.next());
        let mut r2 = Rng::new(rng.next());
        circ.if_else(
            cond,
            |t| {
                random_gates(t, &mut r1, n, k_true);
                Ok(())
            },
            |f| {
                random_gates(f, &mut r2, n, k_false);
                Ok(())
            },
        )
        .unwrap();
    }
    let k = rng.below(3);
    random_gates(&mut circ, &mut rng, n, k);
    for i in 0..n {
        circ.measure(q(i), c(i)).unwrap();
    }
    circ
}

fn compile(circuit: &Circuit, cmap: &CouplingMap, basis: &BasisGates, level: u8) -> Circuit {
    let (pm, mut props) = PassManagerBuilder::new()
        .with_optimization_level(level)
        .with_target(cmap.clone(), basis.clone())
        .build();
    let mut dag = circuit.clone().into_dag();
    pm.run(&mut dag, &mut props)
        .unwrap_or_else(|e| panic!("compile failed at level {level}: {e}"));
    Circuit::from_dag(dag)
}

#[allow(clippy::cast_precision_loss)]
fn tvd(a: &BTreeMap<String, usize>, b: &BTreeMap<String, usize>) -> f64 {
    let na = a.values().sum::<usize>() as f64;
    let nb = b.values().sum::<usize>() as f64;
    let keys: HashSet<&String> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .map(|k| (*a.get(k).unwrap_or(&0) as f64 / na - *b.get(k).unwrap_or(&0) as f64 / nb).abs())
        .sum::<f64>()
        / 2.0
}

/// Checks every gate, inside blocks too, against DDSIM's operations; returns
/// the number of blocks.
fn assert_native(ops: &[Instruction], native: &HashSet<String>, context: &str) -> usize {
    let mut blocks = 0;
    for inst in ops {
        if let Some(block) = inst.as_if_else() {
            blocks += 1 + assert_native(&block.true_body, native, context);
            blocks += assert_native(&block.false_body, native, context);
            continue;
        }
        let name = inst.name();
        if matches!(name, "measure" | "barrier" | "reset") {
            continue;
        }
        assert!(
            native.contains(name),
            "{context}: '{name}' is not a DDSIM operation"
        );
    }
    blocks
}

fn bidirectional(n: u32, edges: &[(u32, u32)]) -> CouplingMap {
    let all: Vec<(u32, u32)> = edges.iter().flat_map(|&(a, b)| [(a, b), (b, a)]).collect();
    CouplingMap::from_edge_list(n, &all)
}

#[test]
fn ddsim_runs_arvak_compiled_feed_forward() {
    let device = require_ddsim!();
    let native: HashSet<String> = {
        let session = DeviceSession::open(&device).unwrap();
        DeviceCapabilities::query(&session)
            .expect("capability query failed")
            .operation_names()
            .into_iter()
            .collect()
    };
    let basis = BasisGates::new(["rz", "sx", "x", "cx", "measure", "barrier", "reset"]);
    let maps = [
        ("linear5", CouplingMap::linear(5)),
        ("star5", bidirectional(5, &[(0, 1), (0, 2), (0, 3), (0, 4)])),
        (
            "grid2x3",
            bidirectional(6, &[(0, 1), (1, 2), (3, 4), (4, 5), (0, 3), (1, 4), (2, 5)]),
        ),
    ];
    let seeds = 12u64;
    let mut checked = 0;
    for seed in 0..seeds {
        let circuit = random_feed_forward(seed);
        assert!(circuit.has_control_flow());
        let oracle = run_oracle(&circuit, SHOTS, 1000 + seed);
        for (map_name, cmap) in &maps {
            for level in 0..=3u8 {
                let context = format!("seed {seed}, {map_name}, level {level}");
                let compiled = compile(&circuit, cmap, &basis, level);
                let ops: Vec<Instruction> = compiled
                    .dag()
                    .topological_ops()
                    .map(|(_, inst)| inst.clone())
                    .collect();
                let blocks = assert_native(&ops, &native, &context);
                assert!(blocks > 0, "{context}: compilation lost the blocks");
                let qasm = arvak_qasm3::emit(&compiled).expect("emit");
                assert!(
                    !qasm.contains("let ") && !qasm.contains(':'),
                    "{context}: emitted a condition form DDSIM rejects:\n{qasm}"
                );
                let counts = run_qasm(&device, &qasm, SHOTS)
                    .unwrap_or_else(|s| panic!("{context}: DDSIM job status {s}\n{qasm}"));
                let d = tvd(&counts, &oracle);
                assert!(d < TVD_TOLERANCE, "{context}: TVD {d:.4}\n{qasm}");
                checked += 1;
            }
        }
    }
    eprintln!("ddsim feed-forward: {checked} compiled circuits matched the Arvak oracle");
    assert_eq!(checked, seeds * 3 * 4);
}
