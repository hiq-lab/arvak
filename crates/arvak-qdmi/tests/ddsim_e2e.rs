// SPDX-License-Identifier: Apache-2.0
//! End-to-end: circuit → Arvak compile against the QDMI-reported target →
//! execute on the real MQT DDSIM QDMI device → compare with Arvak's own
//! simulator (the oracle) on the uncompiled circuit.
//!
//! Runs only when `DDSIM_QDMI_DEVICE_PATH` points to the DDSIM device library
//! (see `ddsim_integration.rs` for how to build it); otherwise every test
//! returns early. Works against both the QDMI 1.3 and 1.4 builds.
//!
//! Coverage:
//! - deterministic basis-state circuits: the single outcome must match the
//!   oracle bit-for-bit (catches bit-order / endianness bugs),
//! - seeded random circuits over the standard gate set (parametric gates with
//!   random angles, multi-controlled gates, barriers): total variation
//!   distance between DDSIM and the oracle below a sampling tolerance,
//! - every optimization level 0–3 on several coupling maps (linear, grid,
//!   IQM Garnet-like, heavy-hex) and the device's own reported coupling map,
//! - compiled programs use only operations the device reports,
//! - mid-circuit measurement + reset, partial measurement / bit mapping,
//! - wide GHZ circuits, empty and 1-qubit circuits.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use arvak_adapter_sim::SimulatorBackend;
use arvak_compile::PassManagerBuilder;
use arvak_compile::property::{BasisGates, CouplingMap};
use arvak_ir::{Circuit, ClbitId, QubitId};
use arvak_qdmi::capabilities::DeviceCapabilities;
use arvak_qdmi::device_loader::QdmiDevice;
use arvak_qdmi::ffi;
use arvak_qdmi::session::DeviceSession;

const SHOTS: usize = 20_000;
/// Sampling tolerance on the total variation distance between two
/// independent 20k-shot samples over ≤ 32 outcomes (expected TVD ≲ 0.03).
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
                eprintln!("DDSIM_QDMI_DEVICE_PATH not set — skipping DDSIM e2e test");
                return;
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Helpers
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
        (self.next() % n as u64) as usize
    }
    #[allow(clippy::cast_precision_loss)]
    fn angle(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64 * std::f64::consts::TAU
            - std::f64::consts::PI
    }
    /// `k` distinct qubits out of `n`.
    fn distinct(&mut self, n: usize, k: usize) -> Vec<QubitId> {
        let mut pool: Vec<u32> = (0..u32::try_from(n).unwrap()).collect();
        (0..k)
            .map(|_| QubitId(pool.swap_remove(self.below(pool.len()))))
            .collect()
    }
}

/// The device target as Arvak sees it.
struct Target {
    caps: DeviceCapabilities,
    native: HashSet<String>,
    basis: BasisGates,
}

fn device_target(session: &DeviceSession<'_>) -> Target {
    let caps = DeviceCapabilities::query(session).expect("capability query failed");
    let native: HashSet<String> = caps.operation_names().into_iter().collect();
    // Compile to the IBM basis restricted to what the device reports.
    let wanted = ["rz", "sx", "x", "cx"];
    for g in wanted {
        assert!(
            native.contains(g),
            "DDSIM no longer reports native op '{g}'; ops = {native:?}"
        );
    }
    let basis = BasisGates::new(
        wanted
            .iter()
            .copied()
            .chain(["measure", "barrier", "reset"]),
    );
    Target {
        caps,
        native,
        basis,
    }
}

fn compile(
    circuit: &Circuit,
    cmap: Option<&CouplingMap>,
    basis: &BasisGates,
    level: u8,
) -> Circuit {
    let mut builder = PassManagerBuilder::new().with_optimization_level(level);
    let cmap = cmap
        .cloned()
        .unwrap_or_else(|| CouplingMap::full(u32::try_from(circuit.num_qubits()).unwrap()));
    builder = builder.with_target(cmap, basis.clone());
    let (pm, mut props) = builder.build();
    let mut dag = circuit.clone().into_dag();
    pm.run(&mut dag, &mut props)
        .unwrap_or_else(|e| panic!("compile failed at level {level}: {e}"));
    Circuit::from_dag(dag)
}

/// Run on DDSIM and return counts keyed by bitstring.
fn run_on_device(device: &QdmiDevice, circuit: &Circuit, shots: usize) -> BTreeMap<String, usize> {
    let qasm = arvak_qasm3::emit(circuit).expect("QASM3 emission failed");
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
    assert_eq!(
        status,
        ffi::QDMI_JOB_STATUS_DONE,
        "DDSIM job did not finish (status {status}) for program:\n{qasm}"
    );
    let hist = job
        .histogram()
        .unwrap_or_else(|e| panic!("histogram failed: {e}\n{qasm}"));
    let counts: BTreeMap<String, usize> = hist.into_iter().collect();
    assert_eq!(counts.values().sum::<usize>(), shots, "{qasm}");
    counts
}

fn run_oracle(circuit: &Circuit, shots: usize, seed: u64) -> BTreeMap<String, usize> {
    let result = SimulatorBackend::new()
        .with_seed(seed)
        .run_simulation(circuit, u32::try_from(shots).unwrap())
        .expect("arvak simulation failed");
    result
        .counts
        .iter()
        .map(|(k, v)| (k.clone(), usize::try_from(*v).unwrap()))
        .collect()
}

#[allow(clippy::cast_precision_loss)]
fn tvd(a: &BTreeMap<String, usize>, b: &BTreeMap<String, usize>) -> f64 {
    let na = a.values().sum::<usize>() as f64;
    let nb = b.values().sum::<usize>() as f64;
    let keys: HashSet<&String> = a.keys().chain(b.keys()).collect();
    keys.into_iter()
        .map(|k| {
            let pa = *a.get(k).unwrap_or(&0) as f64 / na;
            let pb = *b.get(k).unwrap_or(&0) as f64 / nb;
            (pa - pb).abs()
        })
        .sum::<f64>()
        / 2.0
}

fn assert_native(compiled: &Circuit, native: &HashSet<String>, context: &str) {
    for (_, inst) in compiled.dag().topological_ops() {
        let name = inst.name();
        if matches!(name, "measure" | "barrier" | "reset") {
            continue;
        }
        assert!(
            native.contains(name),
            "{context}: compiled circuit uses '{name}', which the device does not report"
        );
    }
}

// ---------------------------------------------------------------------------
// Coupling maps
// ---------------------------------------------------------------------------

fn bidirectional(n: u32, edges: &[(u32, u32)]) -> CouplingMap {
    let all: Vec<(u32, u32)> = edges.iter().flat_map(|&(a, b)| [(a, b), (b, a)]).collect();
    CouplingMap::from_edge_list(n, &all)
}

fn grid(rows: u32, cols: u32) -> CouplingMap {
    let mut edges = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            let q = r * cols + c;
            if c + 1 < cols {
                edges.push((q, q + 1));
            }
            if r + 1 < rows {
                edges.push((q, q + cols));
            }
        }
    }
    bidirectional(rows * cols, &edges)
}

/// IQM Garnet: 20 qubits, square lattice with 30 couplers (rows of
/// 1-3-5-5-3-... laid out as in IQM's published connectivity).
fn garnet_like() -> CouplingMap {
    let edges = [
        (0, 1),
        (0, 3),
        (1, 4),
        (2, 3),
        (2, 7),
        (3, 4),
        (3, 8),
        (4, 5),
        (4, 9),
        (5, 6),
        (5, 10),
        (6, 11),
        (7, 8),
        (7, 12),
        (8, 9),
        (8, 13),
        (9, 10),
        (9, 14),
        (10, 11),
        (10, 15),
        (11, 16),
        (12, 13),
        (13, 14),
        (13, 17),
        (14, 15),
        (14, 18),
        (15, 16),
        (15, 19),
        (17, 18),
        (18, 19),
    ];
    bidirectional(20, &edges)
}

/// One heavy-hex cell plus a tail: degree ≤ 3, bridge qubits between rows.
fn heavy_hex() -> CouplingMap {
    let edges = [
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 4),
        (0, 5),
        (4, 6),
        (5, 7),
        (6, 11),
        (7, 8),
        (8, 9),
        (9, 10),
        (10, 11),
    ];
    bidirectional(12, &edges)
}

fn coupling_maps(device_edges: &[(usize, usize)]) -> Vec<(&'static str, Option<CouplingMap>)> {
    let mut maps = vec![
        ("linear6", Some(CouplingMap::linear(6))),
        ("grid2x3", Some(grid(2, 3))),
        ("garnet20", Some(garnet_like())),
        ("heavyhex12", Some(heavy_hex())),
    ];
    if device_edges.is_empty() {
        // QDMI: no coupling map means all-to-all connectivity.
        maps.push(("device(all-to-all)", None));
    } else {
        let n = device_edges.iter().map(|&(a, b)| a.max(b)).max().unwrap() + 1;
        let edges: Vec<(u32, u32)> = device_edges
            .iter()
            .map(|&(a, b)| (u32::try_from(a).unwrap(), u32::try_from(b).unwrap()))
            .collect();
        maps.push((
            "device",
            Some(CouplingMap::from_edge_list(
                u32::try_from(n).unwrap(),
                &edges,
            )),
        ));
    }
    maps
}

// ---------------------------------------------------------------------------
// Random circuits
// ---------------------------------------------------------------------------

/// Measure every qubit into the clbit of the same index, one instruction per
/// qubit. (`Circuit::measure_all` emits a single n-qubit measure that the
/// routers reject for n ≥ 3; see the 3.0 release notes / open bug list.)
fn measure_each(c: &mut Circuit) {
    for q in 0..u32::try_from(c.num_qubits()).unwrap() {
        c.measure(QubitId(q), ClbitId(q)).unwrap();
    }
}

/// Two-qubit gates Arvak's statevector simulator cannot execute yet
/// (`Unhandled gate type in simulation`). Tests that use the Arvak simulator
/// as oracle leave them out; `e2e_sim_unsupported_gates_compile_correctly`
/// covers them with DDSIM itself as the oracle.
const SIM_UNSUPPORTED_2Q: [usize; 5] = [6, 7, 10, 11, 12]; // crx cry rxx ryy rzz

#[allow(clippy::too_many_lines)]
fn random_circuit(n: usize, depth: usize, seed: u64) -> Circuit {
    random_circuit_with(n, depth, seed, true)
}

#[allow(clippy::too_many_lines)]
fn random_circuit_with(n: usize, depth: usize, seed: u64, sim_safe: bool) -> Circuit {
    let mut rng = Rng::new(seed);
    let mut c = Circuit::with_size(
        format!("rand_{n}_{seed}"),
        u32::try_from(n).unwrap(),
        u32::try_from(n).unwrap(),
    );
    let one_q = 15;
    let two_q = 14;
    let three_q = 2;
    for _ in 0..depth {
        let pool = one_q + if n >= 2 { two_q } else { 0 } + if n >= 3 { three_q } else { 0 };
        let pick = rng.below(pool);
        if pick < one_q {
            let q = rng.distinct(n, 1)[0];
            match pick {
                0 => c.h(q),
                1 => c.x(q),
                2 => c.y(q),
                3 => c.z(q),
                4 => c.s(q),
                5 => c.sdg(q),
                6 => c.t(q),
                7 => c.tdg(q),
                8 => c.sx(q),
                9 => c.sxdg(q),
                10 => c.rx(rng.angle(), q),
                11 => c.ry(rng.angle(), q),
                12 => c.rz(rng.angle(), q),
                13 => c.p(rng.angle(), q),
                _ => c.u(rng.angle(), rng.angle(), rng.angle(), q),
            }
            .unwrap();
        } else if pick < one_q + two_q && n >= 2 {
            let qs = rng.distinct(n, 2);
            let (a, b) = (qs[0], qs[1]);
            let mut which = pick - one_q;
            if sim_safe && SIM_UNSUPPORTED_2Q.contains(&which) {
                which = 0; // cx
            }
            match which {
                0 => c.cx(a, b),
                1 => c.cy(a, b),
                2 => c.cz(a, b),
                3 => c.ch(a, b),
                4 => c.swap(a, b),
                5 => c.iswap(a, b),
                6 => c.crx(rng.angle(), a, b),
                7 => c.cry(rng.angle(), a, b),
                8 => c.crz(rng.angle(), a, b),
                9 => c.cp(rng.angle(), a, b),
                10 => c.rxx(rng.angle(), a, b),
                11 => c.ryy(rng.angle(), a, b),
                12 => c.rzz(rng.angle(), a, b),
                _ => c.barrier(vec![a, b]),
            }
            .unwrap();
        } else {
            let qs = rng.distinct(n, 3);
            if rng.below(2) == 0 {
                c.ccx(qs[0], qs[1], qs[2]).unwrap();
            } else {
                c.cswap(qs[0], qs[1], qs[2]).unwrap();
            }
        }
    }
    if n >= 3 && rng.below(2) == 0 {
        c.barrier_all().unwrap();
    }
    measure_each(&mut c);
    c
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn e2e_reports_target() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let target = device_target(&session);
    eprintln!(
        "DDSIM ({}): {} qubits, {} ops, {} coupling edges, duration unit {:?}",
        device.abi(),
        target.caps.num_qubits,
        target.native.len(),
        target.caps.coupling_map.num_edges(),
        target.caps.duration_unit
    );
    let mut names: Vec<_> = target.native.iter().cloned().collect();
    names.sort();
    eprintln!("native ops: {names:?}");
    assert!(target.caps.num_qubits >= 20);
}

#[test]
fn e2e_basis_states_match_bit_for_bit() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let target = device_target(&session);
    let maps = coupling_maps(&target.caps.coupling_edges());

    let mut rng = Rng::new(0xB17_00DE);
    for n in 1..=6usize {
        for _ in 0..3 {
            let mask = rng.below(1 << n);
            let mut c = Circuit::with_size("basis", n as u32, n as u32);
            for q in 0..n {
                if mask >> q & 1 == 1 {
                    c.x(QubitId(q as u32)).unwrap();
                }
            }
            measure_each(&mut c);
            let oracle = run_oracle(&c, 16, 1);
            assert_eq!(oracle.len(), 1);
            let expected = oracle.keys().next().unwrap().clone();
            // HAL contract: clbit 0 is the rightmost character.
            let manual: String = (0..n)
                .rev()
                .map(|q| if mask >> q & 1 == 1 { '1' } else { '0' })
                .collect();
            assert_eq!(expected, manual, "oracle bit order");

            for (map_name, cmap) in &maps {
                for level in 0..=3u8 {
                    let ctx = format!("n={n} mask={mask:#b} map={map_name} level={level}");
                    let compiled = compile(&c, cmap.as_ref(), &target.basis, level);
                    assert_native(&compiled, &target.native, &ctx);
                    let counts = run_on_device(&device, &compiled, 32);
                    assert_eq!(
                        counts.keys().collect::<Vec<_>>(),
                        vec![&expected],
                        "{ctx}: DDSIM {counts:?} vs oracle {expected}"
                    );
                }
            }
        }
    }
}

#[test]
fn e2e_random_circuits_match_oracle_distribution() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let target = device_target(&session);
    let maps = coupling_maps(&target.caps.coupling_edges());

    let mut worst = 0.0f64;
    for seed in 0..6u64 {
        let n = 2 + (seed as usize % 4); // 2..=5 qubits
        let circuit = random_circuit(n, 18, seed);
        let oracle = run_oracle(&circuit, SHOTS, 1000 + seed);
        for (map_name, cmap) in &maps {
            for level in 0..=3u8 {
                let ctx = format!("seed={seed} n={n} map={map_name} level={level}");
                let compiled = compile(&circuit, cmap.as_ref(), &target.basis, level);
                assert_native(&compiled, &target.native, &ctx);
                let counts = run_on_device(&device, &compiled, SHOTS);
                let d = tvd(&counts, &oracle);
                worst = worst.max(d);
                assert!(
                    d < TVD_TOLERANCE,
                    "{ctx}: TVD {d:.4} ≥ {TVD_TOLERANCE}\nDDSIM  {counts:?}\noracle {oracle:?}\n{}",
                    arvak_qasm3::emit(&compiled).unwrap()
                );
            }
        }
    }
    eprintln!("worst TVD over all random runs: {worst:.4}");
}

#[test]
fn e2e_uncompiled_standard_gates_match_oracle() {
    // The device's own gate set without Arvak's basis translation: checks
    // that QASM3 emission of every standard gate means the same thing to
    // DDSIM as to Arvak.
    let device = require_ddsim!();
    for seed in 100..112u64 {
        let n = 3 + (seed as usize % 3);
        let circuit = random_circuit(n, 24, seed);
        let oracle = run_oracle(&circuit, SHOTS, seed);
        let counts = run_on_device(&device, &circuit, SHOTS);
        let d = tvd(&counts, &oracle);
        assert!(
            d < TVD_TOLERANCE,
            "seed={seed}: TVD {d:.4}\nDDSIM  {counts:?}\noracle {oracle:?}\n{}",
            arvak_qasm3::emit(&circuit).unwrap()
        );
    }
}

#[test]
fn e2e_partial_measurement_and_bit_mapping() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let target = device_target(&session);
    // 4 qubits, 2 clbits; qubit 3 → c[0], qubit 1 → c[1].
    let mut c = Circuit::with_size("partial", 4, 2);
    c.x(QubitId(3)).unwrap();
    c.h(QubitId(0)).unwrap();
    c.measure(QubitId(3), ClbitId(0)).unwrap();
    c.measure(QubitId(1), ClbitId(1)).unwrap();
    let oracle = run_oracle(&c, 64, 3);
    assert_eq!(oracle.keys().collect::<Vec<_>>(), vec!["01"]);
    for level in 0..=3u8 {
        let compiled = compile(&c, Some(&CouplingMap::linear(4)), &target.basis, level);
        let counts = run_on_device(&device, &compiled, 64);
        assert_eq!(
            counts.keys().collect::<Vec<_>>(),
            vec!["01"],
            "level {level}"
        );
    }
}

#[test]
fn e2e_mid_circuit_measure_and_reset() {
    let device = require_ddsim!();
    // x q0; c0 = measure q0; reset q0; c1 = measure q0  →  c1=0, c0=1 → "01".
    // Expected value derived by hand: Arvak's simulator reads every
    // measurement from the final state and reports "00" here (open bug), so
    // it cannot serve as the oracle for mid-circuit measurement.
    let mut c = Circuit::with_size("midcircuit", 1, 2);
    c.x(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c.reset(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(1)).unwrap();
    let counts = run_on_device(&device, &c, 64);
    assert_eq!(
        counts.keys().collect::<Vec<_>>(),
        vec!["01"],
        "{}",
        arvak_qasm3::emit(&c).unwrap()
    );

    // Measurement in superposition followed by a conditional-free reuse:
    // h q0; c0 = measure q0; reset q0; x q0; c1 = measure q0 → c1 = 1 always,
    // c0 uniform.
    let mut c = Circuit::with_size("midcircuit2", 1, 2);
    c.h(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(0)).unwrap();
    c.reset(QubitId(0)).unwrap();
    c.x(QubitId(0)).unwrap();
    c.measure(QubitId(0), ClbitId(1)).unwrap();
    let counts = run_on_device(&device, &c, 4000);
    assert_eq!(counts.keys().collect::<Vec<_>>(), vec!["10", "11"]);
    #[allow(clippy::cast_precision_loss)]
    let p = counts["11"] as f64 / 4000.0;
    assert!((p - 0.5).abs() < 0.05, "P(c0=1) = {p}");
}

#[test]
fn e2e_sim_unsupported_gates_compile_correctly() {
    // crx / cry / rxx / ryy / rzz: oracle is DDSIM running the uncompiled
    // circuit (it implements these gates natively).
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let target = device_target(&session);
    for seed in 200..206u64 {
        let n = 2 + (seed as usize % 3);
        let circuit = random_circuit_with(n, 16, seed, false);
        let reference = run_on_device(&device, &circuit, SHOTS);
        for level in 0..=3u8 {
            let compiled = compile(
                &circuit,
                Some(&CouplingMap::linear(4)),
                &target.basis,
                level,
            );
            let counts = run_on_device(&device, &compiled, SHOTS);
            let d = tvd(&counts, &reference);
            assert!(
                d < TVD_TOLERANCE,
                "seed={seed} level={level}: TVD {d:.4}\ncompiled {counts:?}\nreference {reference:?}"
            );
        }
    }
}

#[test]
fn e2e_wide_ghz() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let target = device_target(&session);
    for n in [16u32, 24] {
        let c = Circuit::ghz(n).unwrap();
        let compiled = compile(&c, Some(&CouplingMap::linear(n)), &target.basis, 2);
        let counts = run_on_device(&device, &compiled, 2000);
        let zeros = "0".repeat(n as usize);
        let ones = "1".repeat(n as usize);
        assert!(
            counts.keys().all(|k| *k == zeros || *k == ones),
            "GHZ-{n}: unexpected outcomes {:?}",
            counts.keys().take(5).collect::<Vec<_>>()
        );
        assert_eq!(counts.len(), 2, "GHZ-{n}: {counts:?}");
    }
}

#[test]
fn e2e_single_qubit_and_measure_only() {
    let device = require_ddsim!();
    // Measure-only circuit: all zeros.
    let mut c = Circuit::with_size("measure_only", 3, 3);
    measure_each(&mut c);
    let counts = run_on_device(&device, &c, 50);
    assert_eq!(counts.keys().collect::<Vec<_>>(), vec!["000"]);

    // 1 qubit, Ry(pi/3): P(1) = sin^2(pi/6) = 0.25.
    let mut c = Circuit::with_size("ry", 1, 1);
    c.ry(std::f64::consts::FRAC_PI_3, QubitId(0)).unwrap();
    measure_each(&mut c);
    let counts = run_on_device(&device, &c, SHOTS);
    #[allow(clippy::cast_precision_loss)]
    let p1 = *counts.get("1").unwrap_or(&0) as f64 / SHOTS as f64;
    assert!((p1 - 0.25).abs() < 0.02, "P(1) = {p1}");
}
