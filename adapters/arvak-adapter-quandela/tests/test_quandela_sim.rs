//! Integration test — Quandela sim:ascella / sim:belenos
//!
//! Submits a Bell state circuit to the Quandela Cloud simulator and asserts
//! that the |00⟩ + |11⟩ Bell fraction exceeds 90%.
//!
//! Requires:
//!   PCVL_CLOUD_TOKEN  — Quandela cloud token (or the key file)
//!   perceval          — importable by the bridge interpreter
//!                       (`QUANDELA_PYTHON`, default `python3`)
//!
//! Skipped automatically when either is missing.

use std::time::Duration;

use arvak_adapter_quandela::QuandelaBackend;
use arvak_hal::{Backend, JobStatus};

fn token_available() -> bool {
    let env_token = std::env::var("PCVL_CLOUD_TOKEN")
        .unwrap_or_default()
        .trim()
        .to_string();
    if !env_token.is_empty() {
        return true;
    }
    let keyfile = dirs::home_dir()
        .unwrap_or_default()
        .join(".openclaw/credentials/quandela/cloud.key");
    keyfile.exists() && std::fs::read_to_string(keyfile).is_ok_and(|s| !s.trim().is_empty())
}

/// The adapter shells out to `perceval_bridge.py`; without an importable
/// `perceval` every submit fails, which is an environment gap, not an
/// adapter bug.
fn perceval_available() -> bool {
    let python = std::env::var("QUANDELA_PYTHON").unwrap_or_else(|_| "python3".to_string());
    std::process::Command::new(python)
        .args(["-c", "import perceval"])
        .output()
        .is_ok_and(|o| o.status.success())
}

async fn poll_until_done(
    backend: &QuandelaBackend,
    job_id: &arvak_hal::JobId,
    max_wait_secs: u64,
) -> arvak_hal::HalResult<JobStatus> {
    let deadline = std::time::Instant::now() + Duration::from_secs(max_wait_secs);
    loop {
        let status = backend.status(job_id).await?;
        match &status {
            JobStatus::Completed | JobStatus::Failed(_) | JobStatus::Cancelled => {
                return Ok(status);
            }
            _ => {}
        }
        if std::time::Instant::now() >= deadline {
            return Ok(status);
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[tokio::test]
async fn test_bell_state_sim_ascella() {
    if !token_available() {
        eprintln!("SKIP: PCVL_CLOUD_TOKEN not set");
        return;
    }
    if !perceval_available() {
        eprintln!("SKIP: perceval is not importable by the bridge interpreter");
        return;
    }

    let backend =
        QuandelaBackend::for_platform("sim:ascella").expect("failed to create sim:ascella backend");

    let circuit = arvak_ir::Circuit::bell().expect("failed to build Bell circuit");
    // Photonic post-selection on `sim:ascella` (heralded CNOT plus dual-rail
    // decoding) typically yields ~15% of the requested shots as valid Bell
    // samples — at shots=500 we observed ~77 valid samples, which gives a
    // ~10% standard error on the Bell fraction. Bumping to 2000 yields ~300
    // samples and pulls the σ below the 90% assertion threshold.
    let shots = 2_000u32;

    // Validate first.
    let vr = backend
        .validate(&circuit, shots)
        .await
        .expect("validate failed");
    assert!(
        matches!(vr, arvak_hal::ValidationResult::Valid),
        "Bell circuit should be Valid, got {vr:?}"
    );

    // Submit.
    let job_id = backend
        .submit(&circuit, shots, None)
        .await
        .expect("submit failed");
    eprintln!("Submitted job: {job_id}");

    // Poll for completion (simulator should finish in < 60 s).
    let status = poll_until_done(&backend, &job_id, 120)
        .await
        .expect("status polling failed");
    assert!(
        matches!(status, JobStatus::Completed),
        "job did not complete (status: {status:?})"
    );

    // Fetch results.
    let result = backend.result(&job_id).await.expect("result fetch failed");
    eprintln!("Counts: {:?}", result.counts.sorted());

    let total = result.counts.total_shots();
    assert!(total > 0, "expected non-zero shot count");

    let bell = result.counts.get("00") + result.counts.get("11");
    #[allow(clippy::cast_precision_loss)]
    let frac = bell as f64 / total as f64;
    eprintln!("|00>+|11> fraction: {:.1}%", frac * 100.0);

    assert!(
        frac >= 0.90,
        "Bell fraction {:.1}% < 90% (counts: {:?})",
        frac * 100.0,
        result.counts.sorted()
    );
}
