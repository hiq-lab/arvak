// SPDX-License-Identifier: Apache-2.0
//! Load the built `libarvak_qdmi_device` through Arvak's own QDMI loader
//! (`arvak-qdmi`, the same dlopen + prefixed dlsym path a QDMI driver uses)
//! and run a full session against a live Arvak gRPC server.
//!
//! Needs `ARVAK_QDMI_TEST_URL` (gRPC server) and `ARVAK_QDMI_DEVICE_LIB`
//! (path to the built `libarvak_qdmi_device.{so,dylib}`, either ABI);
//! skipped otherwise.

use std::collections::HashMap;
use std::path::Path;

use arvak_qdmi::capabilities::DeviceCapabilities;
use arvak_qdmi::device_loader::{QdmiAbi, QdmiDevice};
use arvak_qdmi::session::DeviceSession;
use arvak_qdmi::{QdmiError, ffi};

fn env() -> Option<(String, String)> {
    let url = std::env::var("ARVAK_QDMI_TEST_URL").ok()?;
    let lib = std::env::var("ARVAK_QDMI_DEVICE_LIB").ok()?;
    Some((url, lib))
}

#[test]
fn arvak_device_through_arvak_loader() {
    let Some((url, lib)) = env() else {
        eprintln!("SKIP: set ARVAK_QDMI_TEST_URL and ARVAK_QDMI_DEVICE_LIB");
        return;
    };
    let device = QdmiDevice::load(Path::new(&lib), "ARVAK").expect("load libarvak_qdmi_device");
    eprintln!("loaded {} ({})", device.library_path(), device.abi());
    assert!(device.supports_jobs());

    let mut url_param = url.into_bytes();
    url_param.push(0);
    let params = HashMap::from([(ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL, url_param)]);
    let session = DeviceSession::open_with_params(&device, &params).expect("session");

    let caps = DeviceCapabilities::query(&session).expect("capabilities");
    assert_eq!(caps.name, "arvak");
    assert!(caps.num_qubits > 0);
    assert_eq!(caps.sites.len(), caps.num_qubits);
    let mut idx: Vec<usize> = caps.site_indices().into_values().collect();
    idx.sort_unstable();
    assert_eq!(idx, (0..caps.num_qubits).collect::<Vec<_>>());
    for op in &caps.operations {
        let p = &caps.operation_properties[op];
        let name = p.name.as_deref().unwrap();
        if let Some((q, n)) = arvak_qdmi_device::gate_arity(name) {
            assert_eq!(p.num_qubits, Some(q), "{name}");
            assert_eq!(p.num_parameters, Some(n), "{name}");
        }
    }
    for (a, b) in caps.coupling_edges() {
        assert!(a < caps.num_qubits && b < caps.num_qubits);
    }

    // Bell state through the ABI-independent job API.
    let job = session.create_job().unwrap();
    assert!(
        matches!(job.wait(1), Err(QdmiError::BadState)),
        "wait before submit"
    );
    job.set_program(
        ffi::QDMI_PROGRAM_FORMAT_QASM3,
        b"OPENQASM 3;\nqubit[2] q;\nbit[2] c;\nh q[0];\ncx q[0], q[1];\nc = measure q;\n",
    )
    .unwrap();
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &256usize.to_ne_bytes(),
    )
    .unwrap();
    job.submit().unwrap();
    job.wait(60).unwrap();
    assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_DONE);
    let hist = job.histogram().unwrap();
    assert_eq!(hist.iter().map(|(_, c)| c).sum::<usize>(), 256);
    assert!(hist.iter().all(|(k, _)| k == "00" || k == "11"), "{hist:?}");
    assert!(matches!(job.program_shots(0), Err(QdmiError::NotSupported)));
    if device.abi() == QdmiAbi::V1_4 {
        let id = job.id().unwrap();
        let again = session.retrieve_job(&id).unwrap();
        assert_eq!(again.histogram().unwrap().len(), hist.len());
    }

    // A second loader handle must not finalize the device under the first.
    let second = QdmiDevice::load(Path::new(&lib), "ARVAK").unwrap();
    drop(second);
    assert_eq!(
        session
            .query_device_string(ffi::QDMI_DEVICE_PROPERTY_NAME)
            .unwrap(),
        "arvak"
    );
}
