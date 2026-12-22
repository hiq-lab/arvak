//! IonQ backend implementation.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rustc_hash::FxHashMap;
use tokio::sync::Mutex;
use tracing::{debug, info, instrument};

use arvak_hal::{
    Backend, BackendAvailability, BackendConfig, BackendFactory, Capabilities, Counts,
    ExecutionResult, HalError, HalResult, Job, JobId, JobStatus, ValidationResult,
};
use arvak_ir::{
    Circuit,
    gate::{GateKind, StandardGate},
    instruction::InstructionKind,
};

use crate::api::{BackendInfo, IonQClient, IonQGate, JobInput, JobRequest};
use crate::error::{IonQError, IonQResult};

/// IonQ simulator backend name.
pub const SIMULATOR: &str = "simulator";

/// Simulator qubit limit (free-tier).
const SIMULATOR_MAX_QUBITS: u32 = 29;

/// Aria QPU qubit limit (algorithmic qubits, Aria-1 and Aria-2).
const QPU_MAX_QUBITS: u32 = 25;

/// Per-target qubit count for known IonQ backends.
///
/// Mirrors the legacy `ArvakIonQBackend._BACKEND_QUBITS` dict so the
/// capabilities surface stays stable when the Python integration switches
/// to the native adapter. Forte-1 is 36 qubits — explicitly distinct from
/// Aria's 25. Falls back to [`QPU_MAX_QUBITS`] for unknown QPU names so
/// user-supplied targets still build a capability.
fn qubits_for_backend(backend_name: &str) -> u32 {
    match backend_name {
        SIMULATOR => SIMULATOR_MAX_QUBITS,
        "qpu.aria-1" | "qpu.aria-2" => 25,
        "qpu.forte-1" => 36,
        _ => QPU_MAX_QUBITS,
    }
}

/// Maximum number of cached job entries before evicting terminal-state entries.
const MAX_CACHED_JOBS: usize = 10_000;

/// TTL for cached backend info before re-fetching from the API.
const BACKEND_INFO_TTL: Duration = Duration::from_secs(5 * 60);

/// Cached job entry.
struct CachedJob {
    job: Job,
    result: Option<ExecutionResult>,
}

/// IonQ trapped-ion quantum computer backend.
///
/// Supports IonQ's cloud simulator (29 qubits, free) and QPU hardware
/// (Aria 25q, Forte 36q).  All IonQ devices have all-to-all qubit
/// connectivity; no routing is required.
///
/// Circuits are submitted using the QIS gateset (standard gates like
/// H, CX, RX, RY, RZ).  IonQ compiles these to native gates (GPI, GPI2, MS)
/// on the server side.
///
/// # Authentication
///
/// Set `IONQ_API_KEY` in the environment.  Get a free API key at
/// <https://cloud.ionq.com>.
///
/// # Example
///
/// ```ignore
/// use arvak_adapter_ionq::IonQBackend;
///
/// // Free simulator — requires IONQ_API_KEY
/// let backend = IonQBackend::new()?;
///
/// // QPU hardware
/// let backend = IonQBackend::with_backend("qpu.aria-1")?;
/// ```
pub struct IonQBackend {
    /// REST API client.
    client: IonQClient,
    /// Target backend name (e.g., "simulator", "qpu.aria-1").
    backend_name: String,
    /// Instance-unique name.
    name: String,
    /// Cached HAL capabilities.
    capabilities: Capabilities,
    /// Cached job metadata and results.
    jobs: Arc<Mutex<FxHashMap<String, CachedJob>>>,
    /// Cached backend info with TTL.
    backend_info: Arc<Mutex<Option<(BackendInfo, Instant)>>>,
}

impl IonQBackend {
    /// Create a backend targeting the IonQ simulator (29 qubits, free tier).
    ///
    /// Reads `IONQ_API_KEY` from the environment.
    pub fn new() -> IonQResult<Self> {
        Self::with_backend(SIMULATOR)
    }

    /// Create a backend targeting a specific IonQ backend.
    ///
    /// Reads `IONQ_API_KEY` from the environment.
    /// Reads `IONQ_API_URL` to override the default base URL.
    pub fn with_backend(backend_name: impl Into<String>) -> IonQResult<Self> {
        let api_key = std::env::var("IONQ_API_KEY").map_err(|_| IonQError::MissingApiKey)?;
        let base_url =
            std::env::var("IONQ_API_URL").unwrap_or_else(|_| crate::api::BASE_URL.to_string());

        let client = IonQClient::with_base_url(base_url, api_key)?;
        let backend_name = backend_name.into();
        let name = format!("ionq_{}", backend_name.replace('.', "_"));

        let max_qubits = qubits_for_backend(&backend_name);
        let capabilities = build_capabilities(&backend_name, max_qubits);

        Ok(Self {
            client,
            backend_name,
            name,
            capabilities,
            jobs: Arc::new(Mutex::new(FxHashMap::default())),
            backend_info: Arc::new(Mutex::new(None)),
        })
    }

    /// Create a backend with an explicit API key (useful for testing).
    pub fn with_api_key(
        backend_name: impl Into<String>,
        api_key: impl Into<String>,
    ) -> IonQResult<Self> {
        let client = IonQClient::new(api_key)?;
        let backend_name = backend_name.into();
        let name = format!("ionq_{}", backend_name.replace('.', "_"));

        let max_qubits = qubits_for_backend(&backend_name);
        let capabilities = build_capabilities(&backend_name, max_qubits);

        Ok(Self {
            client,
            backend_name,
            name,
            capabilities,
            jobs: Arc::new(Mutex::new(FxHashMap::default())),
            backend_info: Arc::new(Mutex::new(None)),
        })
    }

    /// Return the IonQ backend name (e.g., "simulator", "qpu.aria-1").
    pub fn backend_name(&self) -> &str {
        &self.backend_name
    }

    /// Fetch backend info from the API, using the cache if not stale.
    async fn fetch_backend_info(&self) -> IonQResult<BackendInfo> {
        {
            let cache = self.backend_info.lock().await;
            if let Some((ref info, fetched_at)) = *cache {
                if fetched_at.elapsed() < BACKEND_INFO_TTL {
                    return Ok(info.clone());
                }
            }
        }

        let info = self.client.get_backend(&self.backend_name).await?;

        {
            let mut cache = self.backend_info.lock().await;
            *cache = Some((info.clone(), Instant::now()));
        }

        Ok(info)
    }

    /// Serialize a circuit to IonQ's QIS JSON gate format.
    ///
    /// IonQ QIS gateset accepts standard gates (h, cx, rx, ry, rz, etc.)
    /// with rotation angles in radians.
    fn serialize_circuit(circuit: &Circuit) -> IonQResult<Vec<IonQGate>> {
        let mut gates: Vec<IonQGate> = Vec::new();

        for (_, inst) in circuit.dag().topological_ops() {
            match &inst.kind {
                InstructionKind::Gate(gate) => {
                    let ionq_gate = Self::gate_to_ionq(gate, &inst.qubits)?;
                    gates.push(ionq_gate);
                }
                // IonQ measures all qubits automatically at the end — skip explicit measures.
                InstructionKind::Measure => {}
                InstructionKind::Barrier => {}
                _other => {
                    return Err(IonQError::UnsupportedGate(format!(
                        "{} (unsupported instruction kind)",
                        inst.name()
                    )));
                }
            }
        }

        Ok(gates)
    }

    /// Convert a single Arvak IR gate to an IonQ QIS gate.
    fn gate_to_ionq(
        gate: &arvak_ir::gate::Gate,
        qubits: &[arvak_ir::qubit::QubitId],
    ) -> IonQResult<IonQGate> {
        let q0 = qubits.first().map_or(0, |q| q.0);

        match &gate.kind {
            GateKind::Standard(sg) => Self::standard_gate_to_ionq(sg, qubits, q0),
            GateKind::Custom(cg) => Err(IonQError::UnsupportedGate(cg.name.clone())),
        }
    }

    fn standard_gate_to_ionq(
        sg: &StandardGate,
        qubits: &[arvak_ir::qubit::QubitId],
        q0: u32,
    ) -> IonQResult<IonQGate> {
        match sg {
            // Single-qubit gates without parameters
            StandardGate::H => Ok(single("h", q0)),
            StandardGate::X => Ok(single("x", q0)),
            StandardGate::Y => Ok(single("y", q0)),
            StandardGate::Z => Ok(single("z", q0)),
            StandardGate::S => Ok(single("s", q0)),
            StandardGate::Sdg => Ok(single("si", q0)),
            StandardGate::T => Ok(single("t", q0)),
            StandardGate::Tdg => Ok(single("ti", q0)),
            StandardGate::SX => Ok(single("v", q0)),

            // Single-qubit rotation gates (angles in radians)
            StandardGate::Rx(angle) => {
                let rad = angle
                    .as_f64()
                    .ok_or_else(|| IonQError::SymbolicParameter("Rx".into()))?;
                Ok(single_rotation("rx", q0, rad))
            }
            StandardGate::Ry(angle) => {
                let rad = angle
                    .as_f64()
                    .ok_or_else(|| IonQError::SymbolicParameter("Ry".into()))?;
                Ok(single_rotation("ry", q0, rad))
            }
            StandardGate::Rz(angle) => {
                let rad = angle
                    .as_f64()
                    .ok_or_else(|| IonQError::SymbolicParameter("Rz".into()))?;
                Ok(single_rotation("rz", q0, rad))
            }

            // Two-qubit gates
            StandardGate::CX => {
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                Ok(controlled("cx", q0, q1))
            }
            StandardGate::CZ => {
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                Ok(controlled("cz", q0, q1))
            }
            StandardGate::Swap => {
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                Ok(two_target("swap", q0, q1))
            }
            StandardGate::RXX(angle) => {
                let rad = angle
                    .as_f64()
                    .ok_or_else(|| IonQError::SymbolicParameter("RXX".into()))?;
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                Ok(IonQGate {
                    gate: "xx".into(),
                    target: None,
                    targets: Some(vec![q0, q1]),
                    control: None,
                    controls: None,
                    rotation: Some(rad),
                })
            }
            StandardGate::RYY(angle) => {
                let rad = angle
                    .as_f64()
                    .ok_or_else(|| IonQError::SymbolicParameter("RYY".into()))?;
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                Ok(IonQGate {
                    gate: "yy".into(),
                    target: None,
                    targets: Some(vec![q0, q1]),
                    control: None,
                    controls: None,
                    rotation: Some(rad),
                })
            }
            StandardGate::RZZ(angle) => {
                let rad = angle
                    .as_f64()
                    .ok_or_else(|| IonQError::SymbolicParameter("RZZ".into()))?;
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                Ok(IonQGate {
                    gate: "zz".into(),
                    target: None,
                    targets: Some(vec![q0, q1]),
                    control: None,
                    controls: None,
                    rotation: Some(rad),
                })
            }

            // Three-qubit gates
            StandardGate::CCX => {
                let q1 = qubits.get(1).map_or(1, |q| q.0);
                let q2 = qubits.get(2).map_or(2, |q| q.0);
                Ok(IonQGate {
                    gate: "cx".into(),
                    target: None,
                    targets: Some(vec![q2]),
                    control: None,
                    controls: Some(vec![q0, q1]),
                    rotation: None,
                })
            }

            _ => Err(IonQError::UnsupportedGate(gate_name_str(sg))),
        }
    }

    /// Resolve a result distribution from the IonQ response.
    ///
    /// IonQ v0.4 returns result URLs (e.g., `{"url": "/v0.4/jobs/.../results/probabilities"}`)
    /// instead of inline data.  This method detects URLs and fetches the actual data.
    async fn resolve_distribution(
        &self,
        results: &crate::api::JobResults,
    ) -> IonQResult<std::collections::HashMap<String, f64>> {
        // Try histogram first, then probabilities.
        for value in [&results.histogram, &results.probabilities]
            .into_iter()
            .flatten()
        {
            // Check if it's a URL reference: {"url": "/v0.4/..."}
            if let Some(url) = value
                .as_object()
                .and_then(|o| o.get("url"))
                .and_then(|v| v.as_str())
            {
                return self.client.fetch_results(url).await;
            }
            // Otherwise try to parse as inline distribution.
            if let Ok(dist) =
                serde_json::from_value::<std::collections::HashMap<String, f64>>(value.clone())
            {
                return Ok(dist);
            }
        }
        Err(IonQError::JobFailed(
            "No resolvable distribution in results".into(),
        ))
    }

    /// Convert IonQ probability/histogram distribution to `Counts`.
    ///
    /// IonQ returns values keyed by decimal state index (e.g., "0", "3")
    /// with probability or fractional count values. Per the IonQ API docs the
    /// integer is BIG-endian with qubit 0 as the most significant bit, while
    /// the HAL Contract bit order puts qubit 0 in the RIGHTMOST character
    /// (OpenQASM 3 / Qiskit convention) — so the binary expansion is
    /// reversed.
    fn distribution_to_counts(
        distribution: &std::collections::HashMap<String, f64>,
        n_qubits: u32,
        shots: u32,
    ) -> Counts {
        let mut counts = Counts::new();

        for (state_str, &prob) in distribution {
            let state_idx: u64 = state_str.parse().unwrap_or(0);
            let bitstring: String = format!("{:0>width$b}", state_idx, width = n_qubits as usize)
                .chars()
                .rev()
                .collect();
            let count = (prob * f64::from(shots)).round() as u64;
            if count > 0 {
                counts.insert(bitstring, count);
            }
        }

        counts
    }
}

/// Build `Capabilities` for an IonQ backend.
fn build_capabilities(backend_name: &str, num_qubits: u32) -> Capabilities {
    let mut caps = Capabilities::ionq(backend_name, num_qubits);
    if backend_name == SIMULATOR {
        caps.is_simulator = true;
    }
    caps
}

// ---------------------------------------------------------------------------
// Gate construction helpers
// ---------------------------------------------------------------------------

fn single(name: &str, target: u32) -> IonQGate {
    IonQGate {
        gate: name.into(),
        target: Some(target),
        targets: None,
        control: None,
        controls: None,
        rotation: None,
    }
}

fn single_rotation(name: &str, target: u32, rotation: f64) -> IonQGate {
    IonQGate {
        gate: name.into(),
        target: Some(target),
        targets: None,
        control: None,
        controls: None,
        rotation: Some(rotation),
    }
}

fn controlled(name: &str, control: u32, target: u32) -> IonQGate {
    IonQGate {
        gate: name.into(),
        target: Some(target),
        targets: None,
        control: Some(control),
        controls: None,
        rotation: None,
    }
}

fn two_target(name: &str, q0: u32, q1: u32) -> IonQGate {
    IonQGate {
        gate: name.into(),
        target: None,
        targets: Some(vec![q0, q1]),
        control: None,
        controls: None,
        rotation: None,
    }
}

fn gate_name_str(sg: &StandardGate) -> String {
    format!("{sg:?}")
}

#[async_trait]
impl Backend for IonQBackend {
    #[allow(clippy::unnecessary_literal_bound)]
    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    #[instrument(skip(self))]
    async fn availability(&self) -> HalResult<BackendAvailability> {
        match self.fetch_backend_info().await {
            Ok(info) => {
                if info.is_available() {
                    Ok(BackendAvailability {
                        is_available: true,
                        queue_depth: None,
                        estimated_wait: None,
                        status_message: Some(format!("status: {}", info.status)),
                    })
                } else {
                    Ok(BackendAvailability::unavailable(format!(
                        "IonQ {} is {}",
                        self.backend_name, info.status
                    )))
                }
            }
            Err(e) => {
                debug!("IonQ availability check failed: {}", e);
                Ok(BackendAvailability::unavailable(e.to_string()))
            }
        }
    }

    async fn validate(&self, circuit: &Circuit, shots: u32) -> HalResult<ValidationResult> {
        // Feed-forward (if/else) only on backends advertising dynamic circuits.
        if let Some(invalid) = arvak_hal::check_dynamic_circuits(circuit, self.capabilities()) {
            return Ok(invalid);
        }
        let caps = self.capabilities();
        let mut reasons = Vec::new();

        // Check qubit count.
        if circuit.num_qubits() > caps.num_qubits as usize {
            reasons.push(format!(
                "Circuit has {} qubits but IonQ {} supports at most {}",
                circuit.num_qubits(),
                self.backend_name,
                caps.num_qubits
            ));
        }

        // Check shot count.
        if shots == 0 {
            reasons.push("Shot count must be at least 1".to_string());
        } else if shots > caps.max_shots {
            reasons.push(format!(
                "Requested {} shots but IonQ {} allows at most {}",
                shots, self.backend_name, caps.max_shots
            ));
        }

        // Check operation count.
        if let Some(max_ops) = caps.max_circuit_ops {
            let num_ops = circuit.dag().num_ops();
            if num_ops > max_ops as usize {
                reasons.push(format!(
                    "Circuit has {num_ops} operations but IonQ {} allows at most {max_ops}",
                    self.backend_name
                ));
            }
        }

        // Check gate set.
        let gate_set = &caps.gate_set;
        for (_, inst) in circuit.dag().topological_ops() {
            match &inst.kind {
                InstructionKind::Gate(gate) => {
                    let name = gate.name();
                    if !gate_set.contains(name) {
                        reasons.push(format!("Unsupported gate: {name}"));
                        break;
                    }
                    // Check for unbound symbolic parameters.
                    if let GateKind::Standard(sg) = &gate.kind {
                        for param in sg.parameters() {
                            if param.is_symbolic() {
                                reasons
                                    .push(format!("Gate '{name}' has unbound symbolic parameter"));
                                break;
                            }
                        }
                    }
                }
                InstructionKind::Measure | InstructionKind::Barrier => {}
                _ => {
                    reasons.push(format!("Unsupported instruction: {}", inst.name()));
                    break;
                }
            }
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
                "IonQ backend does not support runtime parameter binding".into(),
            ));
        }

        info!(
            "Submitting circuit to IonQ {}: {} qubits, {} shots",
            self.backend_name,
            circuit.num_qubits(),
            shots
        );

        if shots == 0 {
            return Err(HalError::InvalidShots(
                "Shot count must be at least 1".into(),
            ));
        }

        // Pre-submission validation: catch constraint violations before dispatch.
        if let ValidationResult::Invalid { reasons } = self.validate(circuit, shots).await? {
            return Err(HalError::InvalidCircuit(reasons.join("; ")));
        }

        let caps = self.capabilities();
        let n_qubits = u32::try_from(circuit.num_qubits()).unwrap_or(caps.num_qubits);

        let gates =
            Self::serialize_circuit(circuit).map_err(|e| HalError::Backend(e.to_string()))?;

        let req = JobRequest {
            job_type: "ionq.circuit.v1".into(),
            backend: self.backend_name.clone(),
            shots,
            name: Some(format!("arvak-{}", &self.backend_name)),
            input: JobInput {
                gateset: "qis".into(),
                qubits: n_qubits,
                circuit: gates,
            },
        };

        let response = self
            .client
            .submit_job(&req)
            .await
            .map_err(|e| HalError::Backend(e.to_string()))?;

        let job_id = JobId::new(&response.id);
        info!("IonQ job submitted: {}", job_id);

        let job = Job::new(job_id.clone(), shots).with_backend(&self.backend_name);
        {
            let mut jobs = self.jobs.lock().await;
            if jobs.len() >= MAX_CACHED_JOBS {
                jobs.retain(|_, j| !j.job.status.is_terminal());
            }
            jobs.insert(job_id.0.clone(), CachedJob { job, result: None });
        }

        Ok(job_id)
    }

    #[instrument(skip(self))]
    async fn status(&self, job_id: &JobId) -> HalResult<JobStatus> {
        let response = self.client.get_job(&job_id.0).await.map_err(|e| match e {
            IonQError::JobNotFound(_) => HalError::JobNotFound(job_id.0.clone()),
            _ => HalError::Backend(e.to_string()),
        })?;

        let status = match response.status.as_str() {
            "completed" => JobStatus::Completed,
            "failed" => {
                let msg = response
                    .error
                    .and_then(|e| e.message)
                    .unwrap_or_else(|| "unknown error".into());
                JobStatus::Failed(msg)
            }
            "canceled" => JobStatus::Cancelled,
            "running" | "ready" => JobStatus::Running,
            "submitted" => JobStatus::Queued,
            _ => JobStatus::Queued,
        };

        {
            let mut jobs = self.jobs.lock().await;
            if let Some(cached) = jobs.get_mut(&job_id.0) {
                cached.job = cached.job.clone().with_status(status.clone());
            }
        }

        Ok(status)
    }

    #[instrument(skip(self))]
    async fn result(&self, job_id: &JobId) -> HalResult<ExecutionResult> {
        // Return from cache if available.
        {
            let jobs = self.jobs.lock().await;
            if let Some(cached) = jobs.get(&job_id.0) {
                if let Some(ref result) = cached.result {
                    return Ok(result.clone());
                }
            }
        }

        let response = self.client.get_job(&job_id.0).await.map_err(|e| match e {
            IonQError::JobNotFound(_) => HalError::JobNotFound(job_id.0.clone()),
            _ => HalError::Backend(e.to_string()),
        })?;

        if response.status == "failed" {
            let msg = response
                .error
                .and_then(|e| e.message)
                .unwrap_or_else(|| "unknown error".into());
            return Err(HalError::JobFailed(msg));
        }

        if response.status != "completed" {
            return Err(HalError::Backend(format!(
                "Job {} is not yet completed (status: {})",
                job_id, response.status
            )));
        }

        let results = response
            .results
            .ok_or_else(|| HalError::JobFailed("Completed job returned no results".into()))?;

        // qubits may be in stats.qubits (v0.4) or response.qubits (older).
        let n_qubits = response
            .stats
            .as_ref()
            .and_then(|s| s.qubits)
            .or(response.qubits)
            .unwrap_or(1);

        // Shots are cached from submit; response may not include them.
        let shots = response.shots.unwrap_or_else(|| {
            let jobs = self.jobs.try_lock();
            jobs.ok()
                .and_then(|j| j.get(&job_id.0).map(|c| c.job.shots))
                .unwrap_or(100)
        });

        // IonQ v0.4: results may contain URLs to fetch, or inline data.
        let distribution = self
            .resolve_distribution(&results)
            .await
            .map_err(|e| HalError::Backend(e.to_string()))?;

        let counts = Self::distribution_to_counts(&distribution, n_qubits, shots);

        let actual_shots = u32::try_from(counts.total_shots()).unwrap_or(shots);
        let result = ExecutionResult::new(counts, actual_shots);

        {
            let mut jobs = self.jobs.lock().await;
            if let Some(cached) = jobs.get_mut(&job_id.0) {
                cached.result = Some(result.clone());
                cached.job = cached.job.clone().with_status(JobStatus::Completed);
            }
        }

        Ok(result)
    }

    #[instrument(skip(self))]
    async fn cancel(&self, job_id: &JobId) -> HalResult<()> {
        self.client
            .cancel_job(&job_id.0)
            .await
            .map_err(|e| match e {
                IonQError::JobNotFound(_) => HalError::JobNotFound(job_id.0.clone()),
                _ => HalError::Backend(e.to_string()),
            })?;

        {
            let mut jobs = self.jobs.lock().await;
            if let Some(cached) = jobs.get_mut(&job_id.0) {
                cached.job = cached.job.clone().with_status(JobStatus::Cancelled);
            }
        }

        info!("IonQ job cancelled: {}", job_id);
        Ok(())
    }
}

impl BackendFactory for IonQBackend {
    fn from_config(config: BackendConfig) -> HalResult<Self> {
        let backend_name = config
            .extra
            .get("backend")
            .and_then(|v| v.as_str())
            .unwrap_or(SIMULATOR)
            .to_string();

        Self::with_backend(backend_name).map_err(|e| HalError::Backend(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn test_probabilities_to_counts_bell_state() {
        let mut probs = HashMap::new();
        probs.insert("0".to_string(), 0.5);
        probs.insert("3".to_string(), 0.5);

        let counts = IonQBackend::distribution_to_counts(&probs, 2, 1000);
        let sorted = counts.sorted();
        let map: HashMap<String, u64> = sorted.into_iter().map(|(k, v)| (k.clone(), *v)).collect();
        assert_eq!(map["00"], 500);
        assert_eq!(map["11"], 500);
    }

    #[test]
    fn test_probabilities_to_counts_single_qubit() {
        let mut probs = HashMap::new();
        probs.insert("1".to_string(), 1.0);

        let counts = IonQBackend::distribution_to_counts(&probs, 1, 100);
        let sorted = counts.sorted();
        let map: HashMap<String, u64> = sorted.into_iter().map(|(k, v)| (k.clone(), *v)).collect();
        assert_eq!(map["1"], 100);
    }

    #[test]
    fn test_probabilities_to_counts_empty() {
        let probs = HashMap::new();
        let counts = IonQBackend::distribution_to_counts(&probs, 2, 100);
        assert_eq!(counts.total_shots(), 0);
    }

    #[test]
    fn test_distribution_bit_order() {
        // HAL Contract conformance: qubit 0 is the RIGHTMOST character.
        // IonQ state index "2" on 2 qubits is big-endian "10" with q0 = MSB,
        // i.e. q0=1, q1=0 — which must become the key "01".
        let mut probs = HashMap::new();
        probs.insert("2".to_string(), 1.0);
        let counts = IonQBackend::distribution_to_counts(&probs, 2, 100);
        assert_eq!(counts.get("01"), 100, "q0=1 must be the rightmost bit");
        assert_eq!(counts.get("10"), 0);
    }

    #[test]
    fn test_histogram_to_counts() {
        let mut hist = HashMap::new();
        hist.insert("0".to_string(), 0.48);
        hist.insert("3".to_string(), 0.52);

        let counts = IonQBackend::distribution_to_counts(&hist, 2, 100);
        let sorted = counts.sorted();
        let map: HashMap<String, u64> = sorted.into_iter().map(|(k, v)| (k.clone(), *v)).collect();
        assert_eq!(map["00"], 48);
        assert_eq!(map["11"], 52);
    }

    #[test]
    fn test_gate_to_ionq_h() {
        use arvak_ir::{gate::Gate, qubit::QubitId};

        let gate = Gate::standard(StandardGate::H);
        let qubits = vec![QubitId(0)];
        let ionq = IonQBackend::gate_to_ionq(&gate, &qubits).unwrap();
        assert_eq!(ionq.gate, "h");
        assert_eq!(ionq.target, Some(0));
        assert!(ionq.rotation.is_none());
    }

    #[test]
    fn test_gate_to_ionq_cx() {
        use arvak_ir::{gate::Gate, qubit::QubitId};

        let gate = Gate::standard(StandardGate::CX);
        let qubits = vec![QubitId(0), QubitId(1)];
        let ionq = IonQBackend::gate_to_ionq(&gate, &qubits).unwrap();
        assert_eq!(ionq.gate, "cx");
        assert_eq!(ionq.control, Some(0));
        assert_eq!(ionq.target, Some(1));
    }

    #[test]
    fn test_gate_to_ionq_rx() {
        use arvak_ir::{gate::Gate, parameter::ParameterExpression, qubit::QubitId};

        let angle = ParameterExpression::Constant(std::f64::consts::FRAC_PI_2);
        let gate = Gate::standard(StandardGate::Rx(angle));
        let qubits = vec![QubitId(0)];
        let ionq = IonQBackend::gate_to_ionq(&gate, &qubits).unwrap();
        assert_eq!(ionq.gate, "rx");
        assert_eq!(ionq.target, Some(0));
        assert!((ionq.rotation.unwrap() - std::f64::consts::FRAC_PI_2).abs() < 1e-10);
    }

    #[test]
    fn test_gate_to_ionq_swap() {
        use arvak_ir::{gate::Gate, qubit::QubitId};

        let gate = Gate::standard(StandardGate::Swap);
        let qubits = vec![QubitId(0), QubitId(1)];
        let ionq = IonQBackend::gate_to_ionq(&gate, &qubits).unwrap();
        assert_eq!(ionq.gate, "swap");
        assert_eq!(ionq.targets, Some(vec![0, 1]));
        assert!(ionq.target.is_none());
    }

    #[test]
    fn test_gate_to_ionq_ccx() {
        use arvak_ir::{gate::Gate, qubit::QubitId};

        let gate = Gate::standard(StandardGate::CCX);
        let qubits = vec![QubitId(0), QubitId(1), QubitId(2)];
        let ionq = IonQBackend::gate_to_ionq(&gate, &qubits).unwrap();
        assert_eq!(ionq.gate, "cx");
        assert_eq!(ionq.controls, Some(vec![0, 1]));
        assert_eq!(ionq.targets, Some(vec![2]));
    }

    #[test]
    fn test_gate_to_ionq_unsupported() {
        use arvak_ir::{gate::Gate, parameter::ParameterExpression, qubit::QubitId};

        // PRX is not in IonQ QIS gateset
        let gate = Gate::standard(StandardGate::PRX(
            ParameterExpression::Constant(1.0),
            ParameterExpression::Constant(0.0),
        ));
        let qubits = vec![QubitId(0)];
        let result = IonQBackend::gate_to_ionq(&gate, &qubits);
        assert!(matches!(result, Err(IonQError::UnsupportedGate(_))));
    }

    #[tokio::test]
    async fn test_validate_rejects_feed_forward() {
        let backend = IonQBackend::with_api_key(SIMULATOR, "test-key").unwrap();
        let mut circuit = Circuit::with_size("ff", 1, 1);
        circuit
            .measure(arvak_ir::QubitId(0), arvak_ir::ClbitId(0))
            .unwrap();
        circuit
            .if_then(arvak_ir::Condition::bit(arvak_ir::ClbitId(0), true), |b| {
                b.x(arvak_ir::QubitId(0))?;
                Ok(())
            })
            .unwrap();
        assert!(!backend.capabilities().supports_dynamic_circuits());
        match backend.validate(&circuit, 10).await.unwrap() {
            ValidationResult::Invalid { reasons } => assert!(
                reasons.iter().any(|r| r.contains("dynamic circuits")),
                "{reasons:?}"
            ),
            other => panic!("feed-forward must be rejected, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_validate_rejects_excess_shots() {
        let backend = IonQBackend::with_api_key(SIMULATOR, "test-key").unwrap();
        let circuit = Circuit::with_size("test", 2, 2);

        let max_shots = backend.capabilities().max_shots;
        let result = backend.validate(&circuit, max_shots + 1).await.unwrap();
        match result {
            ValidationResult::Invalid { reasons } => {
                assert!(reasons.iter().any(|r| r.contains("shots")));
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn test_build_capabilities_simulator() {
        let caps = build_capabilities("simulator", 29);
        assert!(caps.is_simulator);
        assert_eq!(caps.num_qubits, 29);
    }

    #[test]
    fn test_build_capabilities_qpu() {
        let caps = build_capabilities("qpu.aria-1", 25);
        assert!(!caps.is_simulator);
        assert_eq!(caps.num_qubits, 25);
    }
}
