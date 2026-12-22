// SPDX-License-Identifier: Apache-2.0
//! Integration tests against the real MQT Core DDSIM QDMI device.
//!
//! These tests only run when the `DDSIM_QDMI_DEVICE_PATH` environment
//! variable points to a compiled `libmqt-core-qdmi-ddsim-device.so`.
//!
//! In CI, this is built by the nightly `ddsim-compat` job using the `CMake`
//! wrapper at `ci/ddsim_shim/` (mqt-core v3.12.0 → QDMI 1.4; pass
//! `-DMQT_CORE_VERSION=v3.7.0` for a QDMI 1.3 device). The tests are
//! ABI-agnostic. Locally, you can build the `.so` yourself:
//!
//! ```bash
//! cmake -S crates/arvak-qdmi/ci/ddsim_shim -B build-ddsim \
//!       -G Ninja -DCMAKE_BUILD_TYPE=Release
//! cmake --build build-ddsim --target mqt-core-qdmi-ddsim-device
//! export DDSIM_QDMI_DEVICE_PATH=$(find build-ddsim -name 'libmqt-core-qdmi-ddsim-device.so')
//! cargo test -p arvak-qdmi --test ddsim_integration
//! ```

use std::path::Path;

use arvak_qdmi::capabilities::DeviceCapabilities;
use arvak_qdmi::device_loader::{QdmiAbi, QdmiDevice};
use arvak_qdmi::ffi;
use arvak_qdmi::format::CircuitFormat;
use arvak_qdmi::session::DeviceSession;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn ddsim_device_path() -> Option<String> {
    std::env::var("DDSIM_QDMI_DEVICE_PATH").ok()
}

fn load_ddsim() -> Option<QdmiDevice> {
    let path = ddsim_device_path()?;
    Some(
        QdmiDevice::load(Path::new(&path), "MQT_DDSIM")
            .expect("failed to load MQT DDSIM QDMI device"),
    )
}

/// Skip the test gracefully when DDSIM is not available.
macro_rules! require_ddsim {
    () => {
        match load_ddsim() {
            Some(d) => d,
            None => {
                eprintln!("DDSIM_QDMI_DEVICE_PATH not set — skipping DDSIM integration test");
                return;
            }
        }
    };
}

// ---------------------------------------------------------------------------
// Device loading & lifecycle
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_load() {
    let device = require_ddsim!();
    assert_eq!(device.prefix(), "MQT_DDSIM");
    assert!(
        device.supports_jobs(),
        "DDSIM should support the full job interface"
    );
}

#[test]
fn test_ddsim_device_debug() {
    let device = require_ddsim!();
    let debug = format!("{device:?}");
    assert!(debug.contains("MQT_DDSIM"), "debug = {debug}");
    assert!(debug.contains("supports_jobs: true"), "debug = {debug}");
}

// ---------------------------------------------------------------------------
// Session lifecycle
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_session_open_close() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).expect("session open failed");
    assert!(session.is_active());
    // session is dropped here — RAII calls session_free
}

// ---------------------------------------------------------------------------
// Device property queries
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_device_name() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let name = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_NAME)
        .unwrap();
    // MQT DDSIM reports its name as something containing "DDSIM"
    assert!(
        name.to_ascii_uppercase().contains("DDSIM"),
        "expected device name to contain 'DDSIM', got '{name}'"
    );
}

#[test]
fn test_ddsim_num_qubits() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let n = session
        .query_device_usize(ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM)
        .unwrap();
    // DDSIM supports many qubits (typically 128+ based on dd::Qubit max)
    assert!(n > 0, "expected non-zero qubits, got {n}");
    // Should be significantly more than a toy device
    assert!(n >= 10, "expected at least 10 qubits, got {n}");
}

#[test]
fn test_ddsim_version() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    // Version may or may not be reported — just verify no panic
    let _version = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_VERSION)
        .ok();
}

// ---------------------------------------------------------------------------
// Supported formats
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_supported_formats() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let caps = DeviceCapabilities::query(&session).expect("capability query failed");

    assert!(
        caps.supported_formats.contains(&CircuitFormat::OpenQasm2),
        "DDSIM should support OpenQASM 2; formats = {:?}",
        caps.supported_formats
    );
    assert!(
        caps.supported_formats.contains(&CircuitFormat::OpenQasm3),
        "DDSIM should support OpenQASM 3; formats = {:?}",
        caps.supported_formats
    );
}

// ---------------------------------------------------------------------------
// Full capability query
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_full_capabilities() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let caps = DeviceCapabilities::query(&session).expect("capability query failed");

    // Basic device info
    assert!(
        caps.name.to_ascii_uppercase().contains("DDSIM"),
        "name = {}",
        caps.name
    );
    assert!(caps.num_qubits > 0, "num_qubits = {}", caps.num_qubits);

    // DDSIM should have many operations (57+ in the full gate set)
    assert!(
        caps.operations.len() >= 10,
        "expected at least 10 operations, got {}",
        caps.operations.len()
    );

    // Sites should be reported
    assert!(
        !caps.sites.is_empty(),
        "DDSIM should report sites (one per qubit)"
    );

    // Check for well-known gates in operation names
    let op_names: Vec<String> = caps
        .operations
        .iter()
        .filter_map(|op| {
            caps.operation_properties
                .get(op)
                .and_then(|p| p.name.clone())
        })
        .collect();

    // H gate should be present
    assert!(
        op_names.iter().any(|n| n == "h"),
        "H gate not found in operations: {op_names:?}"
    );

    // CX (CNOT) gate should be present
    assert!(
        op_names.iter().any(|n| n == "cx"),
        "CX gate not found in operations: {op_names:?}"
    );

    // DDSIM is a simulator — coupling map may be empty (all-to-all implied)
    // but should not cause an error
    let _ = caps.coupling_map.num_edges();
}

// ---------------------------------------------------------------------------
// Job submission: Bell state (QASM2)
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_bell_state_qasm2() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();

    let job = session.create_job().expect("create_job failed");

    // Bell state circuit in OpenQASM 2.0
    let program = b"OPENQASM 2.0;\n\
                    include \"qelib1.inc\";\n\
                    qreg q[2];\n\
                    creg c[2];\n\
                    h q[0];\n\
                    cx q[0],q[1];\n\
                    measure q -> c;\n";
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM2, program)
        .expect("set program failed");

    // 1024 shots
    let shots: usize = 1024;
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &shots.to_ne_bytes(),
    )
    .expect("set shots failed");

    // Submit and wait
    job.submit().expect("submit failed");
    // DDSIM runs asynchronously; timeout is in seconds (not ms!)
    job.wait(30).expect("wait failed or timed out");

    // Verify job is done
    let status = job.check().expect("check failed");
    assert_eq!(
        status,
        ffi::QDMI_JOB_STATUS_DONE,
        "expected DONE ({}), got {}",
        ffi::QDMI_JOB_STATUS_DONE,
        status
    );

    // Retrieve histogram values (array of usize counts)
    let hist_values_buf = job
        .get_results(ffi::QDMI_JOB_RESULT_HISTVALUES)
        .expect("get histogram values failed");
    assert!(
        !hist_values_buf.is_empty(),
        "histogram values should not be empty"
    );

    // Parse the counts
    let value_size = std::mem::size_of::<usize>();
    assert_eq!(
        hist_values_buf.len() % value_size,
        0,
        "hist values buffer length {} not a multiple of usize size {}",
        hist_values_buf.len(),
        value_size
    );

    let num_entries = hist_values_buf.len() / value_size;
    let counts: Vec<usize> = (0..num_entries)
        .map(|i| {
            let start = i * value_size;
            usize::from_ne_bytes(
                hist_values_buf[start..start + value_size]
                    .try_into()
                    .unwrap(),
            )
        })
        .collect();

    // Total counts should equal number of shots
    let total: usize = counts.iter().sum();
    assert_eq!(
        total, 1024,
        "total counts should be 1024, got {total} (counts = {counts:?})"
    );

    // Bell state |Phi+> = (|00> + |11>) / sqrt(2)
    // We expect exactly 2 histogram entries (00 and 11)
    assert_eq!(
        num_entries, 2,
        "Bell state should produce 2 outcomes, got {num_entries} (counts = {counts:?})"
    );

    // Each outcome should have a significant number of counts
    for (i, &c) in counts.iter().enumerate() {
        assert!(
            c > 100,
            "entry {i} has only {c} counts; expected ~512 for Bell state"
        );
    }

    // Retrieve histogram keys to verify they're returned
    let hist_keys_buf = job
        .get_results(ffi::QDMI_JOB_RESULT_HISTKEYS)
        .expect("get histogram keys failed");
    assert!(
        !hist_keys_buf.is_empty(),
        "histogram keys should not be empty"
    );
}

// ---------------------------------------------------------------------------
// Job submission: Bell state (QASM3)
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_bell_state_qasm3() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();

    let job = session.create_job().expect("create_job failed");

    // Bell state in OpenQASM 3
    let program = b"OPENQASM 3;\n\
                    include \"stdgates.inc\";\n\
                    qubit[2] q;\n\
                    bit[2] c;\n\
                    h q[0];\n\
                    cx q[0], q[1];\n\
                    c = measure q;\n";
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, program)
        .expect("set program failed");

    let shots: usize = 512;
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &shots.to_ne_bytes(),
    )
    .expect("set shots failed");

    job.submit().expect("submit failed");
    job.wait(30).expect("wait failed");

    let status = job.check().expect("check failed");
    assert_eq!(
        status,
        ffi::QDMI_JOB_STATUS_DONE,
        "expected DONE, got {status}"
    );

    // Verify total counts
    let hist_values_buf = job
        .get_results(ffi::QDMI_JOB_RESULT_HISTVALUES)
        .expect("get histogram values failed");
    let value_size = std::mem::size_of::<usize>();
    let num_entries = hist_values_buf.len() / value_size;
    let total: usize = (0..num_entries)
        .map(|i| {
            let start = i * value_size;
            usize::from_ne_bytes(
                hist_values_buf[start..start + value_size]
                    .try_into()
                    .unwrap(),
            )
        })
        .sum();

    assert_eq!(
        total, 512,
        "total counts for QASM3 submission should be 512, got {total}"
    );
    assert_eq!(
        num_entries, 2,
        "Bell state via QASM3 should produce 2 outcomes, got {num_entries}"
    );
}

// ---------------------------------------------------------------------------
// QDMI 1.4: ABI detection and program round-trip
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_abi_detected() {
    let device = require_ddsim!();
    eprintln!("DDSIM device ABI: {}", device.abi());
    if let Ok(expected) = std::env::var("DDSIM_EXPECTED_ABI") {
        let expected = match expected.as_str() {
            "1.3" => QdmiAbi::V1_3,
            "1.4" => QdmiAbi::V1_4,
            other => panic!("DDSIM_EXPECTED_ABI must be 1.3 or 1.4, got {other}"),
        };
        assert_eq!(device.abi(), expected);
    }
}

#[test]
fn test_ddsim_v14_program_roundtrip() {
    let device = require_ddsim!();
    if device.abi() != QdmiAbi::V1_4 {
        eprintln!("DDSIM device is {} — skipping 1.4-only test", device.abi());
        return;
    }
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();

    // No trailing NUL here: set_program must add exactly one for text formats.
    let program = b"OPENQASM 2.0;\ninclude \"qelib1.inc\";\nqreg q[1];\ncreg c[1];\nx q[0];\nmeasure q -> c;\n";
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM2, program)
        .expect("set_programs failed");

    let stored = job.get_program(0).expect("get_program failed");
    assert_eq!(stored.last(), Some(&0), "text program must end with NUL");
    assert_eq!(&stored[..stored.len() - 1], &program[..]);

    let num = job
        .query_property(ffi::QDMI_DEVICE_JOB_PROPERTY_PROGRAMSNUM)
        .expect("PROGRAMSNUM query failed");
    assert_eq!(usize::from_ne_bytes(num[..8].try_into().unwrap()), 1);

    let shots: usize = 100;
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &shots.to_ne_bytes(),
    )
    .unwrap();
    job.submit().unwrap();
    job.wait(30).unwrap();
    assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_DONE);

    // |1> deterministically: one histogram entry with all shots.
    let values = job
        .get_program_results(0, ffi::QDMI_JOB_RESULT_HISTVALUES)
        .unwrap();
    assert_eq!(values.len(), std::mem::size_of::<usize>());
    assert_eq!(usize::from_ne_bytes(values[..8].try_into().unwrap()), 100);
    let keys = job
        .get_program_results(0, ffi::QDMI_JOB_RESULT_HISTKEYS)
        .unwrap();
    eprintln!("HISTKEYS raw = {:?}", String::from_utf8_lossy(&keys));
    assert!(String::from_utf8_lossy(&keys).contains('1'));

    // Index 1 does not exist in a single-program job.
    let err = job
        .get_program_results(1, ffi::QDMI_JOB_RESULT_HISTVALUES)
        .unwrap_err();
    eprintln!("index 1 → {err:?}");
    assert!(matches!(
        err,
        arvak_qdmi::QdmiError::DeviceError(ffi::QDMI_ERROR_OUTOFRANGE)
    ));
}

// ---------------------------------------------------------------------------
// Property sweep: every device / site / operation property
// ---------------------------------------------------------------------------

/// Codes a QDMI query may legally return for a *valid* property value.
fn assert_query_outcome(what: &str, r: &arvak_qdmi::error::Result<Vec<u8>>) {
    match r {
        Ok(_) | Err(arvak_qdmi::QdmiError::NotSupported) => {}
        Err(e) => panic!("{what}: unexpected error {e:?}"),
    }
}

#[test]
fn test_ddsim_device_property_sweep() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let max = if device.abi() == QdmiAbi::V1_4 {
        ffi::QDMI_DEVICE_PROPERTY_MAX
    } else {
        17
    };
    for prop in 0..max {
        let r = session.raw_query_device_property(prop);
        eprintln!(
            "device prop {prop:2}: {}",
            match &r {
                Ok(b) => format!("{} bytes", b.len()),
                Err(e) => format!("{e:?}"),
            }
        );
        assert_query_outcome(&format!("device property {prop}"), &r);
    }
    // Required-by-spec properties must be present and well-formed.
    let name = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_NAME)
        .unwrap();
    assert!(!name.is_empty());
    let lib = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_LIBRARYVERSION)
        .unwrap();
    eprintln!("LIBRARYVERSION = {lib}");
    let expected_prefix = if device.abi() == QdmiAbi::V1_4 {
        "1.4"
    } else {
        "1."
    };
    assert!(lib.starts_with(expected_prefix), "LIBRARYVERSION {lib}");
    let status = session
        .raw_query_device_property(ffi::QDMI_DEVICE_PROPERTY_STATUS)
        .unwrap();
    assert_eq!(status.len(), std::mem::size_of::<i32>());
    let unit = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_DURATIONUNIT)
        .unwrap();
    assert!(
        ["s", "ms", "us", "ns", "ps"].contains(&unit.as_str()),
        "unit {unit}"
    );
}

#[test]
fn test_ddsim_invalid_property_values_rejected() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    // Out-of-range values must be rejected, never crash. The spec mandates
    // INVALIDARGUMENT; accept NOTSUPPORTED too (QDMI 1.3 devices predate
    // QDMI_IS_INVALID_ENUM_VALUE) but log it.
    for prop in [-1, 1000, ffi::QDMI_CUSTOM5 + 1, i32::MAX, i32::MIN] {
        let r = session.raw_query_device_property(prop);
        eprintln!("device prop {prop}: {r:?}");
        assert!(r.is_err(), "property {prop} unexpectedly succeeded");
    }
}

#[test]
fn test_ddsim_site_and_operation_sweep() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let caps = DeviceCapabilities::query(&session).unwrap();
    assert_eq!(caps.sites.len(), caps.num_qubits);

    // Every site: index present and unique; every site property queryable.
    let indices = caps.site_indices();
    let mut seen = std::collections::HashSet::new();
    for (pos, site) in caps.sites.iter().enumerate() {
        let props = &caps.site_properties[site];
        let idx = props.index.expect("SITE_PROPERTY_INDEX is required");
        assert!(seen.insert(idx), "duplicate site index {idx}");
        assert_eq!(indices[site], idx);
        if pos < 4 {
            for prop in 0..ffi::QDMI_SITE_PROPERTY_MAX {
                let r = session.raw_query_site_property(site.0 as ffi::QdmiSite, prop);
                assert_query_outcome(&format!("site {pos} property {prop}"), &r);
            }
        }
    }

    // Every operation: name, qubit and parameter count.
    for op in &caps.operations {
        let props = &caps.operation_properties[op];
        let name = props.name.clone().expect("operation without a name");
        for prop in 0..ffi::QDMI_OPERATION_PROPERTY_MAX {
            let r =
                session.raw_query_operation_property(op.0 as ffi::QdmiOperation, &[], &[], prop);
            assert_query_outcome(&format!("operation {name} property {prop}"), &r);
        }
        let expect_q = match name.as_str() {
            "h" | "x" | "sx" | "rz" | "u" => Some(1),
            "cx" | "cz" | "swap" | "rzz" | "crx" => Some(2),
            "ccx" | "cswap" => Some(3),
            _ => None,
        };
        if let Some(q) = expect_q {
            assert_eq!(props.num_qubits, Some(q), "QUBITSNUM of {name}");
        }
        let expect_p = match name.as_str() {
            "rz" | "rx" | "p" | "rzz" | "crx" => Some(1),
            "u" | "u3" => Some(3),
            "h" | "cx" => Some(0),
            _ => None,
        };
        if let Some(p) = expect_p {
            assert_eq!(props.num_parameters, Some(p), "PARAMETERSNUM of {name}");
        }
    }
}

// ---------------------------------------------------------------------------
// Buffer negotiation at the FFI boundary
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_buffer_negotiation() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();

    let needed = session
        .query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_NAME, &mut [])
        .unwrap();
    let name = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_NAME)
        .unwrap();
    assert_eq!(needed, name.len() + 1);

    let mut small = vec![0u8; needed - 1];
    assert!(matches!(
        session.query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_NAME, &mut small),
        Err(arvak_qdmi::QdmiError::InvalidArgument)
    ));

    // A larger buffer is fine; DDSIM may zero-fill the slack (it is inside
    // the buffer we handed over, so that is allowed).
    let mut big = vec![0xEEu8; needed + 32];
    let got = session
        .query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_NAME, &mut big)
        .unwrap();
    assert_eq!(got, needed);
    assert_eq!(&big[..needed - 1], name.as_bytes());
    assert_eq!(big[needed - 1], 0);

    let mut four = [0u8; 4];
    assert!(matches!(
        session.query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM, &mut four),
        Err(arvak_qdmi::QdmiError::InvalidArgument)
    ));
}

// ---------------------------------------------------------------------------
// Job lifecycle and error paths
// ---------------------------------------------------------------------------

fn set_shots(job: &arvak_qdmi::session::DeviceJob<'_, '_>, shots: usize) {
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &shots.to_ne_bytes(),
    )
    .unwrap();
}

#[test]
fn test_ddsim_job_lifecycle_and_errors() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();

    assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_CREATED);
    assert!(
        job.get_results(ffi::QDMI_JOB_RESULT_HISTVALUES).is_err(),
        "results before submission must fail"
    );
    // QDMI 1.4: BADSTATE when no program is set. The QDMI 1.3 DDSIM build
    // accepts the submission (upstream behaviour), so only log it there.
    let empty_submit = job.submit();
    if device.abi() == QdmiAbi::V1_4 {
        assert!(
            matches!(empty_submit, Err(arvak_qdmi::QdmiError::BadState)),
            "submit without a program: {empty_submit:?}"
        );
    } else {
        eprintln!("1.3 DDSIM: submit without program → {empty_submit:?}");
    }
    // Continue on a fresh job (the 1.3 one may now be submitted).
    drop(job);
    let job = session.create_job().unwrap();

    let program = b"OPENQASM 2.0;\ninclude \"qelib1.inc\";\nqreg q[3];\ncreg c[3];\nx q[0];\nx q[2];\nmeasure q -> c;\n";
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM2, program)
        .unwrap();
    set_shots(&job, 77);
    let shots_prop = job
        .query_property(ffi::QDMI_DEVICE_JOB_PROPERTY_SHOTSNUM)
        .unwrap();
    assert_eq!(
        usize::from_ne_bytes(shots_prop[..8].try_into().unwrap()),
        77
    );
    let id = job.id().unwrap();
    assert!(!id.is_empty());

    job.submit().unwrap();
    // Timeout is in seconds (QDMI spec); a 1 s bound is plenty for DDSIM.
    job.wait(1).unwrap();
    assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_DONE);

    // Deterministic |101>: clbit 0 is the rightmost character.
    let hist = job.histogram().unwrap();
    assert_eq!(hist, vec![("101".to_string(), 77)]);
    match job.program_shots(0) {
        Ok(shots) => {
            assert_eq!(shots.len(), 77);
            assert!(shots.iter().all(|s| s == "101"));
        }
        // The QDMI 1.3 DDSIM build has no per-shot results.
        Err(arvak_qdmi::QdmiError::NotSupported) if device.abi() == QdmiAbi::V1_3 => {}
        Err(e) => panic!("SHOTS result: {e:?}"),
    }

    // Statevector results require shots == 0.
    assert!(
        job.get_results(ffi::QDMI_JOB_RESULT_STATEVECTORDENSE)
            .is_err()
    );
    // Changing the program after submission is a state error.
    assert!(
        job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM2, program)
            .is_err()
    );
}

#[test]
fn test_ddsim_statevector_with_zero_shots() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();
    // H on q0 of 2 qubits: amplitudes 1/sqrt2 at |00> and |01>.
    let program = b"OPENQASM 3;\nqubit[2] q;\nh q[0];\n";
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, program)
        .unwrap();
    set_shots(&job, 0);
    job.submit().unwrap();
    job.wait(5).unwrap();
    let buf = job
        .get_results(ffi::QDMI_JOB_RESULT_STATEVECTORDENSE)
        .unwrap();
    let amps: Vec<f64> = buf
        .chunks_exact(8)
        .map(|c| f64::from_ne_bytes(c.try_into().unwrap()))
        .collect();
    assert_eq!(amps.len(), 8, "4 complex amplitudes");
    let h = std::f64::consts::FRAC_1_SQRT_2;
    let expected = [h, 0.0, h, 0.0, 0.0, 0.0, 0.0, 0.0];
    for (a, e) in amps.iter().zip(expected) {
        assert!((a - e).abs() < 1e-9, "amplitudes {amps:?}");
    }
    let probs: Vec<f64> = job
        .get_results(ffi::QDMI_JOB_RESULT_PROBABILITIESDENSE)
        .unwrap()
        .chunks_exact(8)
        .map(|c| f64::from_ne_bytes(c.try_into().unwrap()))
        .collect();
    assert!((probs[0] - 0.5).abs() < 1e-9 && (probs[1] - 0.5).abs() < 1e-9);
}

#[test]
fn test_ddsim_invalid_program_fails_cleanly() {
    let device = require_ddsim!();
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();
    let r = job
        .set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, b"this is not qasm")
        .and_then(|()| job.submit())
        .and_then(|()| job.wait(5));
    let status = job.check().unwrap();
    eprintln!("invalid program: {r:?}, status {status}");
    assert!(
        r.is_err() || status == ffi::QDMI_JOB_STATUS_FAILED,
        "an unparsable program must not report success"
    );
    assert!(job.histogram().is_err());
}

#[test]
fn test_ddsim_v14_multi_program_job() {
    let device = require_ddsim!();
    if device.abi() != QdmiAbi::V1_4 {
        return;
    }
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();
    let p0: &[u8] = b"OPENQASM 3;\nqubit[2] q;\nbit[2] c;\nx q[0];\nc = measure q;\n";
    let p1: &[u8] = b"OPENQASM 3;\nqubit[2] q;\nbit[2] c;\nx q[1];\nc = measure q;\n";
    match job.set_programs(ffi::QDMI_PROGRAM_FORMAT_QASM3, &[p0, p1]) {
        Ok(()) => {}
        Err(arvak_qdmi::QdmiError::NotSupported) => {
            eprintln!("DDSIM does not support program lists — skipping");
            return;
        }
        Err(e) => panic!("set_programs: {e:?}"),
    }
    set_shots(&job, 20);
    job.submit().unwrap();
    job.wait(5).unwrap();
    assert_eq!(
        job.program_histogram(0).unwrap(),
        vec![("01".to_string(), 20)]
    );
    assert_eq!(
        job.program_histogram(1).unwrap(),
        vec![("10".to_string(), 20)]
    );
    assert!(matches!(
        job.program_histogram(2),
        Err(arvak_qdmi::QdmiError::DeviceError(
            ffi::QDMI_ERROR_OUTOFRANGE
        ))
    ));
    assert_eq!(job.get_program(1).unwrap().last(), Some(&0));
}

// ---------------------------------------------------------------------------
// Concurrency
// ---------------------------------------------------------------------------

#[test]
fn test_ddsim_concurrent_sessions_and_jobs() {
    let Some(path) = ddsim_device_path() else {
        return;
    };
    let shared = std::sync::Arc::new(require_ddsim!());
    let handles: Vec<_> = (0..8usize)
        .map(|t| {
            let shared = std::sync::Arc::clone(&shared);
            let path = path.clone();
            std::thread::spawn(move || {
                for i in 0..10usize {
                    // Alternate between the shared handle and a fresh load so
                    // loader init/finalize races with live sessions.
                    let own;
                    let device: &QdmiDevice = if (t + i) % 2 == 0 {
                        &shared
                    } else {
                        own = QdmiDevice::load(Path::new(&path), "MQT_DDSIM").unwrap();
                        &own
                    };
                    let session = DeviceSession::open(device).unwrap();
                    let job = session.create_job().unwrap();
                    let prog = format!(
                        "OPENQASM 3;\nqubit[3] q;\nbit[3] c;\nx q[{}];\nc = measure q;\n",
                        t % 3
                    );
                    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, prog.as_bytes())
                        .unwrap();
                    set_shots(&job, 10 + i);
                    job.submit().unwrap();
                    job.wait(30).unwrap();
                    let hist = job.histogram().unwrap();
                    let mut key = ['0'; 3];
                    key[2 - t % 3] = '1';
                    assert_eq!(hist, vec![(key.iter().collect::<String>(), 10 + i)]);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker panicked");
    }
}
