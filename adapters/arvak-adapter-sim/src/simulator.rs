//! Simulator backend implementation.

use async_trait::async_trait;
use rustc_hash::FxHashMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing::{debug, instrument};
use uuid::Uuid;

use arvak_hal::{
    Backend, BackendAvailability, BackendConfig, BackendFactory, Capabilities, Counts,
    ExecutionResult, HalError, HalResult, Job, JobId, JobStatus, ValidationResult,
};
use arvak_ir::{Circuit, Instruction, InstructionKind};

use crate::statevector::Statevector;

/// Maximum number of cached jobs before evicting completed entries.
const MAX_CACHED_JOBS: usize = 10_000;

/// Job data for the simulator.
struct SimJob {
    job: Job,
    #[allow(dead_code)]
    circuit: Circuit,
    result: Option<ExecutionResult>,
}

/// Local simulator backend.
///
/// This backend simulates quantum circuits using a statevector simulation.
/// It supports circuits up to ~20 qubits (limited by memory).
pub struct SimulatorBackend {
    /// Backend configuration.
    config: BackendConfig,
    /// Cached capabilities (HAL Contract v2: sync introspection).
    capabilities: Capabilities,
    /// Active jobs.
    jobs: Arc<Mutex<FxHashMap<String, SimJob>>>,
    /// Maximum number of qubits supported.
    max_qubits: u32,
    /// Optional RNG seed for reproducible sampling.
    seed: Option<u64>,
}

impl SimulatorBackend {
    /// Create a new simulator backend with default settings.
    pub fn new() -> Self {
        let max_qubits = 20;
        Self {
            config: BackendConfig::new("simulator"),
            capabilities: Capabilities::simulator(max_qubits),
            jobs: Arc::new(Mutex::new(FxHashMap::default())),
            max_qubits,
            seed: None,
        }
    }

    /// Create a simulator with custom max qubits.
    pub fn with_max_qubits(max_qubits: u32) -> Self {
        Self {
            config: BackendConfig::new("simulator"),
            capabilities: Capabilities::simulator(max_qubits),
            jobs: Arc::new(Mutex::new(FxHashMap::default())),
            max_qubits,
            seed: None,
        }
    }

    /// Set the RNG seed for reproducible measurement sampling.
    #[must_use]
    pub fn with_seed(mut self, seed: u64) -> Self {
        self.seed = Some(seed);
        self
    }

    /// Run simulation synchronously.
    ///
    /// This is the core simulation engine. Circuits without `Reset`
    /// instructions are deterministic up to the final measurement, so the
    /// statevector is evolved ONCE and the histogram is sampled from the
    /// final distribution — O(G·2^n + shots·n) instead of the previous
    /// O(shots·G·2^n) per-shot re-simulation. Circuits containing `Reset`
    /// collapse stochastically mid-circuit and are re-run per shot.
    ///
    /// Returns an error if a gate has unresolved symbolic parameters or if an
    /// unsupported gate type is encountered.
    ///
    /// The method is public so that the Python bindings can call it directly
    /// without going through the async [`Backend`] trait.
    #[instrument(skip(self, circuit))]
    pub fn run_simulation(&self, circuit: &Circuit, shots: u32) -> Result<ExecutionResult, String> {
        run_simulation_seeded(circuit, shots, self.seed)
    }
}

/// Free-standing simulation engine (does not need backend state).
///
/// `seed` makes runs reproducible; `None` seeds from OS entropy.
pub fn run_simulation_seeded(
    circuit: &Circuit,
    shots: u32,
    seed: Option<u64>,
) -> Result<ExecutionResult, String> {
    use rand::SeedableRng;

    let start = Instant::now();

    let num_qubits = circuit.num_qubits();
    debug!(
        "Starting simulation: {} qubits, {} shots",
        num_qubits, shots
    );

    let mut rng = match seed {
        Some(s) => rand::rngs::StdRng::seed_from_u64(s),
        None => rand::rngs::StdRng::from_entropy(),
    };

    // Collect instructions
    let instructions: Vec<_> = circuit
        .dag()
        .topological_ops()
        .map(|(_, inst)| inst.clone())
        .collect();

    debug!("Circuit has {} instructions", instructions.len());

    // Idle qubits stay |0> and only cost memory (2^n amplitudes) and time.
    // When results are keyed by clbits, simulate only the qubits that some
    // operation touches; e.g. a 4-qubit circuit routed onto a 20-qubit
    // device then runs on 4 qubits. Without measurements the result covers
    // the full register, so nothing is dropped.
    let (instructions, num_qubits) = if clbit_readout(&instructions, circuit.num_clbits()).is_some()
    {
        compact_active_qubits(&instructions)
    } else {
        (instructions, num_qubits)
    };
    if num_qubits > MAX_STATEVECTOR_QUBITS {
        return Err(format!(
            "circuit acts on {num_qubits} qubits; the statevector simulator supports at most \
             {MAX_STATEVECTOR_QUBITS}"
        ));
    }

    let readout = clbit_readout(&instructions, circuit.num_clbits());
    let key = |sv: &Statevector, outcome: usize| match &readout {
        Some(sources) => clbits_to_bitstring(sources, outcome),
        None => sv.outcome_to_bitstring(outcome),
    };

    let mut counts = Counts::new();

    if needs_trajectories(&instructions) {
        // Mid-circuit measurement or reset: each shot is an independent
        // trajectory that collapses at every measurement and records the
        // classical bit at that moment (later gates on the measured qubit
        // must not change it).
        let num_clbits = readout.as_ref().map_or(0, Vec::len);
        // The unitary prefix before the first measurement or reset is the
        // same for every shot: simulate it once.
        let split = instructions
            .iter()
            .position(|i| matches!(i.kind, InstructionKind::Measure | InstructionKind::Reset))
            .unwrap_or(instructions.len());
        let (prefix, rest) = instructions.split_at(split);
        let mut base = Statevector::new(num_qubits);
        for inst in prefix {
            base.apply(inst, &mut rng)?;
        }
        for shot in 0..shots {
            let mut sv = base.clone();
            let mut clbits = vec![false; num_clbits];
            for inst in rest {
                if matches!(inst.kind, InstructionKind::Measure) {
                    for (qubit, clbit) in inst.qubits.iter().zip(&inst.clbits) {
                        let r: f64 = rand::Rng::r#gen(&mut rng);
                        clbits[clbit.0 as usize] = sv.measure_qubit(qubit.0 as usize, r);
                    }
                } else {
                    sv.apply(inst, &mut rng)?;
                }
            }
            let bitstring = if readout.is_some() {
                clbits
                    .iter()
                    .rev()
                    .map(|&b| if b { '1' } else { '0' })
                    .collect()
            } else {
                let outcome = sv.sample(&mut rng);
                sv.outcome_to_bitstring(outcome)
            };
            counts.insert(bitstring, 1);

            if shot > 0 && shot % 1000 == 0 {
                debug!("Completed {} shots", shot);
            }
        }
    } else {
        // Only terminal measurements: simulate once, sample the final
        // distribution and read each clbit from the qubit measured into it.
        let mut sv = Statevector::new(num_qubits);
        for inst in &instructions {
            sv.apply(inst, &mut rng)?;
        }
        for (outcome, count) in sv.sample_counts(shots, &mut rng) {
            counts.insert(key(&sv, outcome), count.into());
        }
    }

    let elapsed = start.elapsed();
    debug!("Simulation completed in {:?}", elapsed);

    Ok(ExecutionResult::new(counts, shots).with_execution_time(elapsed.as_millis() as u64))
}

/// Largest register the dense statevector engine allocates (2^26 amplitudes,
/// 1 GiB).
const MAX_STATEVECTOR_QUBITS: usize = 26;

/// Renumber the qubits that any non-barrier, non-delay operation touches to
/// `0..k` (in ascending id order) and drop barriers and delays, which are
/// no-ops for the simulator. Clbits are unchanged. Returns the rewritten
/// instructions and `k`.
fn compact_active_qubits(instructions: &[Instruction]) -> (Vec<Instruction>, usize) {
    let is_noop = |i: &Instruction| {
        matches!(
            i.kind,
            InstructionKind::Barrier | InstructionKind::Delay { .. }
        )
    };
    let mut active: Vec<u32> = instructions
        .iter()
        .filter(|i| !is_noop(i))
        .flat_map(|i| i.qubits.iter().map(|q| q.0))
        .collect();
    active.sort_unstable();
    active.dedup();
    let index: FxHashMap<u32, u32> = active
        .iter()
        .enumerate()
        .map(|(new, &old)| (old, new as u32))
        .collect();
    let rewritten = instructions
        .iter()
        .filter(|i| !is_noop(i))
        .map(|i| Instruction {
            kind: i.kind.clone(),
            qubits: i
                .qubits
                .iter()
                .map(|q| arvak_ir::QubitId(index[&q.0]))
                .collect(),
            clbits: i.clbits.clone(),
        })
        .collect();
    (rewritten, active.len())
}

/// Whether sampling the final state is NOT enough: a reset anywhere, or
/// any operation (other than another measurement, barrier or delay) on a
/// qubit after it was measured. Such circuits need per-shot trajectories.
fn needs_trajectories(instructions: &[Instruction]) -> bool {
    let mut measured = std::collections::HashSet::new();
    for inst in instructions {
        match inst.kind {
            InstructionKind::Reset => return true,
            InstructionKind::Measure => measured.extend(inst.qubits.iter().copied()),
            InstructionKind::Barrier | InstructionKind::Delay { .. } => {}
            _ => {
                if inst.qubits.iter().any(|q| measured.contains(q)) {
                    return true;
                }
            }
        }
    }
    false
}

/// For each classical bit, the qubit last measured into it.
///
/// Returns `None` for circuits without measurements, whose results keep
/// covering the full qubit register. Only used for circuits whose
/// measurements are all terminal (see [`needs_trajectories`]).
fn clbit_readout(instructions: &[Instruction], num_clbits: usize) -> Option<Vec<Option<usize>>> {
    let mut sources: Vec<Option<usize>> = vec![None; num_clbits];
    let mut any = false;
    for inst in instructions {
        if !matches!(inst.kind, InstructionKind::Measure) {
            continue;
        }
        for (qubit, clbit) in inst.qubits.iter().zip(&inst.clbits) {
            let clbit = clbit.0 as usize;
            if clbit >= sources.len() {
                sources.resize(clbit + 1, None);
            }
            sources[clbit] = Some(qubit.0 as usize);
            any = true;
        }
    }
    any.then_some(sources)
}

/// Classical register value of a sampled basis state.
///
/// HAL Contract bit order: clbit 0 is the rightmost character. Clbits that
/// were never measured read 0.
fn clbits_to_bitstring(sources: &[Option<usize>], outcome: usize) -> String {
    sources
        .iter()
        .rev()
        .map(|source| match source {
            Some(qubit) if (outcome >> qubit) & 1 == 1 => '1',
            _ => '0',
        })
        .collect()
}

impl Default for SimulatorBackend {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Backend for SimulatorBackend {
    fn name(&self) -> &str {
        &self.config.name
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    async fn availability(&self) -> HalResult<BackendAvailability> {
        Ok(BackendAvailability::always_available())
    }

    async fn validate(&self, circuit: &Circuit, shots: u32) -> HalResult<ValidationResult> {
        let mut reasons = Vec::new();

        if circuit.num_qubits() > self.max_qubits as usize {
            reasons.push(format!(
                "Circuit has {} qubits but simulator only supports {}",
                circuit.num_qubits(),
                self.max_qubits
            ));
        }

        if shots > self.capabilities.max_shots {
            reasons.push(format!(
                "Requested {} shots but simulator supports max {}",
                shots, self.capabilities.max_shots
            ));
        }

        if reasons.is_empty() {
            Ok(ValidationResult::Valid)
        } else {
            Ok(ValidationResult::Invalid { reasons })
        }
    }

    #[instrument(skip(self, circuit, parameters))]
    async fn submit(
        &self,
        circuit: &Circuit,
        shots: u32,
        parameters: Option<&std::collections::HashMap<String, f64>>,
    ) -> HalResult<JobId> {
        // DEBT-25: reject non-empty parameter bindings (not yet supported).
        if parameters.is_some_and(|p| !p.is_empty()) {
            return Err(HalError::Unsupported(
                "Simulator does not support runtime parameter binding".into(),
            ));
        }

        // HAL Contract v2 §3.3 rule 4: validate before dispatching.
        match self.validate(circuit, shots).await? {
            ValidationResult::Invalid { reasons } => {
                return Err(HalError::InvalidCircuit(reasons.join("; ")));
            }
            ValidationResult::Valid | ValidationResult::RequiresTranspilation { .. } => {}
        }

        // Generate job ID
        let job_id = JobId::new(Uuid::new_v4().to_string());

        // Create job
        let job = Job::new(job_id.clone(), shots).with_backend("simulator");

        let sim_job = SimJob {
            job,
            circuit: circuit.clone(),
            result: None,
        };

        // Store job, evicting completed entries if the cache is full.
        {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if jobs.len() >= MAX_CACHED_JOBS {
                jobs.retain(|_, j| !j.job.status.is_terminal());
            }
            jobs.insert(job_id.0.clone(), sim_job);
        }

        debug!("Submitted job: {}", job_id);

        // Run simulation on a blocking thread to avoid starving the async runtime.
        let circuit_clone = circuit.clone();
        let seed = self.seed;
        let result =
            tokio::task::spawn_blocking(move || run_simulation_seeded(&circuit_clone, shots, seed))
                .await
                .map_err(|e| HalError::Backend(format!("simulation task panicked: {e}")))?
                .map_err(|e| HalError::Backend(format!("simulation failed: {e}")))?;

        // Update job with result
        {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(sim_job) = jobs.get_mut(&job_id.0) {
                sim_job.result = Some(result);
                sim_job.job = sim_job.job.clone().with_status(JobStatus::Completed);
            }
        }

        Ok(job_id)
    }

    async fn status(&self, job_id: &JobId) -> HalResult<JobStatus> {
        let jobs = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        jobs.get(&job_id.0)
            .map(|j| j.job.status.clone())
            .ok_or_else(|| HalError::JobNotFound(job_id.0.clone()))
    }

    async fn result(&self, job_id: &JobId) -> HalResult<ExecutionResult> {
        let jobs = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let sim_job = jobs
            .get(&job_id.0)
            .ok_or_else(|| HalError::JobNotFound(job_id.0.clone()))?;
        // HAL Contract v2 §3.3 rule 5: result() is only valid in Completed.
        if !matches!(sim_job.job.status, JobStatus::Completed) {
            return Err(HalError::Backend(format!(
                "result() called on job {} in state {} (expected Completed)",
                job_id.0, sim_job.job.status
            )));
        }
        sim_job
            .result
            .clone()
            .ok_or_else(|| HalError::JobNotFound(job_id.0.clone()))
    }

    async fn cancel(&self, job_id: &JobId) -> HalResult<()> {
        let mut jobs = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(sim_job) = jobs.get_mut(&job_id.0) {
            sim_job.job = sim_job.job.clone().with_status(JobStatus::Cancelled);
            Ok(())
        } else {
            Err(HalError::JobNotFound(job_id.0.clone()))
        }
    }
}

impl BackendFactory for SimulatorBackend {
    fn from_config(config: BackendConfig) -> HalResult<Self> {
        let max_qubits = config
            .extra
            .get("max_qubits")
            .and_then(serde_json::value::Value::as_u64)
            .map_or(20, |v| u32::try_from(v).unwrap_or(20));

        if max_qubits == 0 {
            return Err(HalError::Backend(
                "max_qubits must be greater than 0".to_string(),
            ));
        }

        let seed = config
            .extra
            .get("seed")
            .and_then(serde_json::value::Value::as_u64);

        Ok(Self {
            capabilities: Capabilities::simulator(max_qubits),
            config,
            jobs: Arc::new(Mutex::new(FxHashMap::default())),
            max_qubits,
            seed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arvak_ir::{ClbitId, QubitId};

    #[tokio::test]
    async fn test_simulator_capabilities() {
        let backend = SimulatorBackend::new();
        let caps = backend.capabilities();

        assert!(caps.is_simulator);
        assert_eq!(caps.num_qubits, 20);
    }

    #[tokio::test]
    async fn test_bitstring_convention_q0_rightmost() {
        // HAL Contract conformance: qubit 0 is the RIGHTMOST character
        // (OpenQASM 3 / Qiskit convention). X on q0 of a 2-qubit register
        // must yield "01", never "10".
        let backend = SimulatorBackend::new();

        let mut circuit = Circuit::with_size("conformance", 2, 2);
        circuit.x(arvak_ir::QubitId(0)).unwrap();
        circuit.measure_all().unwrap();

        let job_id = backend.submit(&circuit, 100, None).await.unwrap();
        let result = backend.result(&job_id).await.unwrap();
        assert_eq!(
            result.counts.get("01"),
            100,
            "X(q0) must produce \"01\" — q0 is the rightmost bit"
        );
        assert_eq!(result.counts.get("10"), 0);
    }

    #[test]
    fn test_counts_keyed_by_measured_clbits() {
        // Bell pair on physical qubits 5 and 7 of a 20-qubit device, read
        // into a 2-bit register — the shape a routed/laid-out circuit has.
        // Keys must be 2 characters wide, not 20.
        let mut circuit = Circuit::with_size("routed_bell", 20, 2);
        circuit.h(QubitId(5)).unwrap();
        circuit.cx(QubitId(5), QubitId(7)).unwrap();
        circuit.measure(QubitId(5), ClbitId(0)).unwrap();
        circuit.measure(QubitId(7), ClbitId(1)).unwrap();

        let result = run_simulation_seeded(&circuit, 1000, Some(7)).unwrap();
        assert!(result.counts.iter().all(|(k, _)| k.len() == 2));
        assert_eq!(result.counts.get("00") + result.counts.get("11"), 1000);
    }

    #[test]
    fn test_counts_follow_clbit_not_qubit_order() {
        // X on q0, measured into c1: clbit 1 is set → "10" (c0 rightmost).
        let mut circuit = Circuit::with_size("swapped_readout", 2, 2);
        circuit.x(QubitId(0)).unwrap();
        circuit.measure(QubitId(0), ClbitId(1)).unwrap();
        circuit.measure(QubitId(1), ClbitId(0)).unwrap();

        let result = run_simulation_seeded(&circuit, 100, Some(1)).unwrap();
        assert_eq!(result.counts.get("10"), 100);
    }

    /// Regression (integration run 2026-12-21): per-shot trajectories ran on
    /// the full device register, so a 4-qubit circuit routed onto a
    /// 20-qubit device with a SWAP behind a measurement took minutes (4000
    /// shots x 2^20 amplitudes). Idle qubits are now dropped, which also
    /// lets wide-but-sparse circuits (> 26 declared qubits) run at all.
    #[test]
    fn test_trajectories_only_simulate_active_qubits() {
        let mut circuit = Circuit::with_size("routed_mid", 40, 3);
        circuit.h(QubitId(31)).unwrap();
        circuit.cx(QubitId(31), QubitId(33)).unwrap();
        circuit.measure(QubitId(31), ClbitId(0)).unwrap();
        // SWAP-like reuse of the measured qubit forces trajectory mode.
        circuit.swap(QubitId(31), QubitId(35)).unwrap();
        circuit.x(QubitId(31)).unwrap();
        circuit.measure(QubitId(31), ClbitId(1)).unwrap();
        circuit.measure(QubitId(33), ClbitId(2)).unwrap();
        circuit.barrier(vec![QubitId(0), QubitId(39)]).unwrap();

        let start = std::time::Instant::now();
        let result = run_simulation_seeded(&circuit, 4000, Some(11)).unwrap();
        assert!(start.elapsed().as_secs() < 5, "took {:?}", start.elapsed());
        // c0 = c2 = Bell outcome, c1 = 1 always (q35 was |0>, then X).
        let total: u64 = result.counts.iter().map(|(_, n)| *n).sum();
        assert_eq!(total, 4000);
        assert_eq!(result.counts.get("010") + result.counts.get("111"), 4000);
        let ones = result.counts.get("111");
        assert!((1700..=2300).contains(&ones), "expected ~50%, got {ones}");
    }

    #[test]
    fn test_too_many_active_qubits_is_an_error_not_a_panic() {
        let mut circuit = Circuit::with_size("wide", 27, 27);
        for q in 0..27 {
            circuit.h(QubitId(q)).unwrap();
            circuit.measure(QubitId(q), ClbitId(q)).unwrap();
        }
        let err = run_simulation_seeded(&circuit, 1, Some(1)).unwrap_err();
        assert!(err.contains("at most 26"), "{err}");
    }

    /// Regression: measurement used to be a no-op and clbits were read
    /// from the FINAL state, so `h; measure; h` always reported 0.
    #[test]
    fn test_measurement_result_is_fixed_at_measure_time() {
        let mut circuit = Circuit::with_size("mid", 1, 1);
        circuit.h(QubitId(0)).unwrap();
        circuit.measure(QubitId(0), ClbitId(0)).unwrap();
        circuit.h(QubitId(0)).unwrap();
        let result = run_simulation_seeded(&circuit, 4000, Some(3)).unwrap();
        let ones = result.counts.get("1");
        assert!(
            (1700..=2300).contains(&ones),
            "expected ~50% ones, got {ones}/4000"
        );
    }

    /// Regression: `h; measure -> c0; reset; measure -> c1` always gave
    /// "00" — c0 must be ~50/50 and c1 always 0.
    #[test]
    fn test_measure_then_reset_keeps_first_result() {
        let mut circuit = Circuit::with_size("mr", 1, 2);
        circuit.h(QubitId(0)).unwrap();
        circuit.measure(QubitId(0), ClbitId(0)).unwrap();
        circuit.reset(QubitId(0)).unwrap();
        circuit.measure(QubitId(0), ClbitId(1)).unwrap();
        let result = run_simulation_seeded(&circuit, 4000, Some(5)).unwrap();
        let (c00, c01) = (result.counts.get("00"), result.counts.get("01"));
        assert_eq!(c00 + c01, 4000, "c1 must always read 0");
        assert!(
            (1700..=2300).contains(&c01),
            "c0 should be ~50% ones, got {c01}"
        );
    }

    /// Mid-circuit measurement collapses the state: measuring one half of a
    /// Bell pair, then rotating the other, gives correlated outcomes.
    #[test]
    fn test_mid_circuit_measurement_collapses_entangled_partner() {
        let mut circuit = Circuit::with_size("collapse", 2, 2);
        circuit.h(QubitId(0)).unwrap();
        circuit.cx(QubitId(0), QubitId(1)).unwrap();
        circuit.measure(QubitId(0), ClbitId(0)).unwrap();
        circuit.x(QubitId(0)).unwrap(); // must not affect c0
        circuit.measure(QubitId(1), ClbitId(1)).unwrap();
        let result = run_simulation_seeded(&circuit, 2000, Some(9)).unwrap();
        assert_eq!(result.counts.get("00") + result.counts.get("11"), 2000);
    }

    #[test]
    fn test_unmeasured_clbits_read_zero() {
        let mut circuit = Circuit::with_size("partial", 2, 3);
        circuit.x(QubitId(0)).unwrap();
        circuit.x(QubitId(1)).unwrap();
        circuit.measure(QubitId(1), ClbitId(2)).unwrap();

        let result = run_simulation_seeded(&circuit, 50, Some(1)).unwrap();
        assert_eq!(result.counts.get("100"), 50);
    }

    #[test]
    fn test_counts_without_measurements_cover_all_qubits() {
        // No measure instructions: keep reporting the full register.
        let mut circuit = Circuit::with_size("no_measure", 3, 0);
        circuit.x(QubitId(2)).unwrap();

        let result = run_simulation_seeded(&circuit, 10, Some(1)).unwrap();
        assert_eq!(result.counts.get("100"), 10);
    }

    #[tokio::test]
    async fn test_seeded_simulation_reproducible() {
        let backend = SimulatorBackend::new().with_seed(42);
        let circuit = Circuit::bell().unwrap();

        let job_a = backend.submit(&circuit, 500, None).await.unwrap();
        let counts_a = backend.result(&job_a).await.unwrap().counts;
        let job_b = backend.submit(&circuit, 500, None).await.unwrap();
        let counts_b = backend.result(&job_b).await.unwrap().counts;
        assert_eq!(counts_a.get("00"), counts_b.get("00"));
        assert_eq!(counts_a.get("11"), counts_b.get("11"));
    }

    #[tokio::test]
    async fn test_simulator_bell_state() {
        let backend = SimulatorBackend::new();

        let circuit = Circuit::bell().unwrap();
        let job_id = backend.submit(&circuit, 1000, None).await.unwrap();

        let status = backend.status(&job_id).await.unwrap();
        assert!(status.is_success());

        let result = backend.result(&job_id).await.unwrap();
        assert_eq!(result.shots, 1000);

        // Bell state should produce only 00 and 11
        let counts = &result.counts;
        assert!(counts.get("00") + counts.get("11") == 1000);
        assert!(counts.get("01") + counts.get("10") == 0);
    }

    #[tokio::test]
    async fn test_simulator_ghz_state() {
        let backend = SimulatorBackend::new();

        let circuit = Circuit::ghz(3).unwrap();
        let job_id = backend.submit(&circuit, 1000, None).await.unwrap();

        let result = backend.result(&job_id).await.unwrap();

        // GHZ state should produce only 000 and 111
        let counts = &result.counts;
        assert!(counts.get("000") + counts.get("111") == 1000);
    }

    #[tokio::test]
    async fn test_simulator_too_many_qubits() {
        let backend = SimulatorBackend::with_max_qubits(5);

        let circuit = Circuit::with_size("test", 10, 0);
        let result = backend.submit(&circuit, 100, None).await;

        assert!(matches!(result, Err(HalError::InvalidCircuit(_))));
    }

    #[tokio::test]
    async fn test_simulator_validate_too_many_shots() {
        let backend = SimulatorBackend::new();
        let max_shots = backend.capabilities().max_shots;

        let circuit = Circuit::bell().unwrap();
        let result = backend.validate(&circuit, max_shots + 1).await.unwrap();

        assert!(matches!(result, ValidationResult::Invalid { .. }));
    }

    #[tokio::test]
    async fn test_result_rejects_non_completed_job() {
        let backend = SimulatorBackend::new();
        let circuit = Circuit::bell().unwrap();

        let job_id = backend.submit(&circuit, 100, None).await.unwrap();
        backend.cancel(&job_id).await.unwrap();

        // §3.3 rule 5: result() in a non-Completed state returns
        // HalError::Backend instead of the cached result.
        let err = backend.result(&job_id).await.unwrap_err();
        assert!(matches!(err, HalError::Backend(ref msg) if msg.contains("Cancelled")));
    }
}
