//! Runs the HAL Contract conformance suite against Arvak's backends.
//!
//! Arvak has its own [`arvak_hal::Backend`] trait, so [`ContractBackend`]
//! presents an Arvak backend through the contract's trait. The conversions
//! are written without wildcards or defaults: a new required method or
//! capability field in the contract breaks this crate's build, which is the
//! signal that Arvak has to follow.
//!
//! The checks themselves live in `hal_contract::conformance`; the tests are
//! in `tests/hal_contract.rs`.

use std::collections::HashMap;

use arvak_hal as hal;
use arvak_ir::{Circuit, CustomGate, Gate, QubitId, StandardGate};
use async_trait::async_trait;
use hal_contract::conformance::CircuitBuilder;
use hal_contract::{
    Backend, BackendAvailability, Capabilities, ExecutionResult, GateSet, HalError, HalResult,
    JobId, JobStatus, ValidationResult,
};

/// An Arvak backend seen through the contract's `Backend` trait.
pub struct ContractBackend<B> {
    inner: B,
    capabilities: Capabilities,
}

impl<B: hal::Backend> ContractBackend<B> {
    /// Wrap a backend; its capabilities are converted once.
    pub fn new(inner: B) -> Self {
        let capabilities = convert_capabilities(inner.capabilities());
        Self {
            inner,
            capabilities,
        }
    }
}

fn convert_capabilities(caps: &hal::Capabilities) -> Capabilities {
    Capabilities {
        name: caps.name.clone(),
        num_qubits: caps.num_qubits,
        gate_set: GateSet {
            single_qubit: caps.gate_set.single_qubit.clone(),
            two_qubit: caps.gate_set.two_qubit.clone(),
            three_qubit: caps.gate_set.three_qubit.clone(),
            native: caps.gate_set.native.clone(),
        },
        topology: caps.topology.clone(),
        max_shots: caps.max_shots,
        max_circuit_ops: caps.max_circuit_ops,
        is_simulator: caps.is_simulator,
        features: caps.features.clone(),
        noise_profile: caps.noise_profile.clone(),
    }
}

fn convert_error(error: hal::HalError) -> HalError {
    use hal::HalError as E;
    match error {
        E::BackendUnavailable(s) => HalError::BackendUnavailable(s),
        E::AuthenticationFailed(s) | E::Auth(s) => HalError::AuthenticationFailed(s),
        E::SubmissionFailed(s) => HalError::SubmissionFailed(s),
        E::JobFailed(s) => HalError::JobFailed(s),
        E::JobCancelled => HalError::JobCancelled,
        E::JobNotFound(s) => HalError::JobNotFound(s),
        E::ResultExpired(s) => HalError::ResultExpired(s),
        E::InvalidCircuit(s) => HalError::InvalidCircuit(s),
        E::CircuitTooLarge(s) => HalError::CircuitTooLarge(s),
        E::InvalidShots(s) => HalError::InvalidShots(s),
        E::Unsupported(s) => HalError::Unsupported(s),
        E::Timeout(s) => HalError::Timeout(s),
        E::Configuration(s) => HalError::Configuration(s),
        E::Network(e) => HalError::BackendUnavailable(e.to_string()),
        // `Backend`, `Serialization`, and variants added later
        // (`arvak_hal::HalError` is non-exhaustive).
        other => HalError::Backend(other.to_string()),
    }
}

#[async_trait]
impl<B: hal::Backend> Backend<Circuit> for ContractBackend<B> {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    async fn availability(&self) -> HalResult<BackendAvailability> {
        let a = self.inner.availability().await.map_err(convert_error)?;
        Ok(BackendAvailability {
            is_available: a.is_available,
            queue_depth: a.queue_depth,
            estimated_wait: a.estimated_wait,
            status_message: a.status_message,
        })
    }

    async fn validate(&self, circuit: &Circuit, shots: u32) -> HalResult<ValidationResult> {
        self.inner
            .validate(circuit, shots)
            .await
            .map_err(convert_error)
    }

    async fn submit(&self, circuit: &Circuit, shots: u32) -> HalResult<JobId> {
        self.inner
            .submit(circuit, shots, None)
            .await
            .map_err(convert_error)
    }

    async fn submit_with_parameters(
        &self,
        circuit: &Circuit,
        shots: u32,
        parameters: &HashMap<String, f64>,
    ) -> HalResult<JobId> {
        self.inner
            .submit(circuit, shots, Some(parameters))
            .await
            .map_err(convert_error)
    }

    async fn status(&self, job_id: &JobId) -> HalResult<JobStatus> {
        self.inner.status(job_id).await.map_err(convert_error)
    }

    async fn result(&self, job_id: &JobId) -> HalResult<ExecutionResult> {
        self.inner.result(job_id).await.map_err(convert_error)
    }

    async fn cancel(&self, job_id: &JobId) -> HalResult<()> {
        self.inner.cancel(job_id).await.map_err(convert_error)
    }
}

/// Builds the suite's circuits as Arvak IR.
pub struct ArvakCircuits;

impl CircuitBuilder<Circuit> for ArvakCircuits {
    fn circuit(&self, num_qubits: u32, gate: &str, repeat: u32) -> Option<Circuit> {
        let gate = match gate {
            "x" => Gate::standard(StandardGate::X),
            "h" => Gate::standard(StandardGate::H),
            "sx" => Gate::standard(StandardGate::SX),
            "rx" => Gate::standard(StandardGate::Rx(0.5.into())),
            "rz" => Gate::standard(StandardGate::Rz(0.5.into())),
            "prx" => Gate::standard(StandardGate::PRX(0.5.into(), 0.25.into())),
            hal_contract::conformance::UNSUPPORTED_GATE => Gate::custom(CustomGate::new(gate, 1)),
            _ => return None,
        };
        let mut circuit = Circuit::with_size("conformance", num_qubits, num_qubits);
        for _ in 0..repeat {
            circuit.gate(gate.clone(), [QubitId(0)]).ok()?;
        }
        circuit.measure_all().ok()?;
        Some(circuit)
    }
}
