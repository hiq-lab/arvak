//! Every Arvak backend against the HAL Contract conformance suite.
//!
//! No credentials and no network: cloud adapters are built with dummy
//! credentials and only run the static checks, which a conforming backend
//! answers locally. Not covered: Braket, whose only constructor
//! (`BraketBackend::connect`) queries AWS, and `system-qdmi`.

use arvak_conformance::{ArvakCircuits, ContractBackend};
use arvak_hal::{Backend, BackendConfig};
use hal_contract::conformance::{check_execution, check_static};

/// `validate()` answers `Valid` for a gate outside `capabilities().gate_set`;
/// the circuit then fails during execution instead of before submission.
const GATE_SUPPORT: &str = "validate.gate_support";

/// `cancel()` turns a `Completed` job into `Cancelled`.
const COMPLETED_IS_FINAL: &str = "job.completed_is_final";

/// `known_gaps`: checks this backend is known to fail. The suite rejects
/// entries that pass, so remove them together with the fix.
async fn check(backend: impl Backend, known_gaps: &[&str]) {
    let backend = ContractBackend::new(backend);
    check_static(&backend, &ArvakCircuits)
        .await
        .assert_conforms(known_gaps);
}

#[tokio::test]
async fn sim() {
    let backend = ContractBackend::new(arvak_adapter_sim::SimulatorBackend::new());
    let mut report = check_static(&backend, &ArvakCircuits).await;
    report.extend(check_execution(&backend, &ArvakCircuits).await);
    report.assert_conforms(&[GATE_SUPPORT, COMPLETED_IS_FINAL]);
}

#[tokio::test]
async fn ddsim() {
    check(arvak_adapter_ddsim::DdsimBackend::new(), &[GATE_SUPPORT]).await;
}

#[tokio::test]
async fn qdmi_mock() {
    check(arvak_adapter_qdmi::QdmiBackend::new(), &[]).await;
}

#[tokio::test]
async fn aqt() {
    let backend =
        arvak_adapter_aqt::AqtBackend::with_token("default", "offline_simulator_no_noise", "test")
            .unwrap();
    check(backend, &[]).await;
}

#[tokio::test]
async fn cudaq() {
    let backend = arvak_adapter_cudaq::CudaqBackend::with_credentials(
        "http://127.0.0.1:9",
        "test",
        "nvidia-mqpu",
    )
    .unwrap();
    check(backend, &[GATE_SUPPORT]).await;
}

#[tokio::test]
async fn ibm() {
    let config = BackendConfig::new("ibm")
        .with_endpoint("http://127.0.0.1:9")
        .with_token("test");
    let backend = arvak_adapter_ibm::IbmBackend::with_config(config).unwrap();
    check(backend, &[]).await;
}

#[tokio::test]
async fn ionq() {
    let backend = arvak_adapter_ionq::IonQBackend::with_api_key("simulator", "test").unwrap();
    check(backend, &[]).await;
}

#[tokio::test]
async fn iqm() {
    let backend =
        arvak_adapter_iqm::IqmBackend::with_credentials("http://127.0.0.1:9", "test", "garnet")
            .unwrap();
    check(backend, &[]).await;
}

#[tokio::test]
async fn quandela() {
    let backend = arvak_adapter_quandela::QuandelaBackend::for_platform("sim:ascella").unwrap();
    check(backend, &[]).await;
}

#[tokio::test]
async fn quantinuum() {
    let backend =
        arvak_adapter_quantinuum::QuantinuumBackend::with_credentials("H2-1LE", "test", "test")
            .unwrap();
    check(backend, &[]).await;
}

#[tokio::test]
async fn scaleway() {
    let backend = arvak_adapter_scaleway::ScalewayBackend::with_credentials(
        "test",
        "test",
        "test",
        "QPU-GARNET-20PQ",
    )
    .unwrap();
    check(backend, &[]).await;
}
