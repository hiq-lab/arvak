// SPDX-License-Identifier: Apache-2.0
//! Robustness tests for the QDMI loader against the mock devices: ABI
//! fallback, error paths and invalid input, FFI buffer negotiation, duration
//! units, and concurrent use from many threads.
//!
//! AddressSanitizer (stable Rust, macOS shown; use `LD_PRELOAD` on Linux):
//! instrument the C side and interpose the ASan runtime, whose malloc then
//! also guards every Rust buffer handed across the FFI boundary.
//!
//! ```bash
//! MOCK_QDMI_CFLAGS="-fsanitize=address -fno-omit-frame-pointer" \
//!   cargo test -p arvak-qdmi --no-run
//! DYLD_INSERT_LIBRARIES=$(clang -print-file-name=libclang_rt.asan_osx_dynamic.dylib) \
//!   ASAN_OPTIONS=detect_leaks=0 target/debug/deps/loader_robustness-<hash>
//! ```
//!
//! The same works for `ddsim_integration` / `ddsim_e2e` with a DDSIM device
//! built with `-DCMAKE_CXX_FLAGS=-fsanitize=address`.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use arvak_qdmi::capabilities::DeviceCapabilities;
use arvak_qdmi::device_loader::{QdmiAbi, QdmiDevice};
use arvak_qdmi::session::DeviceSession;
use arvak_qdmi::{QdmiError, ffi};

fn v13_path() -> &'static Path {
    Path::new(env!("MOCK_QDMI_DEVICE_PATH"))
}

fn v14_path() -> &'static Path {
    Path::new(env!("MOCK_QDMI_DEVICE_V14_PATH"))
}

fn load(path: &Path) -> QdmiDevice {
    QdmiDevice::load(path, "MOCK").expect("failed to load mock device")
}

fn lifecycle_violations(path: &Path) -> i32 {
    // SAFETY: test hook exported by the mock as `int (void)`.
    unsafe {
        let lib = libloading::Library::new(path).unwrap();
        let f: libloading::Symbol<unsafe extern "C" fn() -> i32> =
            lib.get(b"MOCK_test_lifecycle_violations").unwrap();
        f()
    }
}

const BELL_QASM3: &[u8] =
    b"OPENQASM 3;\nqubit[2] q;\nbit[2] c;\nh q[0];\ncx q[0], q[1];\nc = measure q;\n";

// ---------------------------------------------------------------------------
// Thread-safety contract (compile-time)
// ---------------------------------------------------------------------------

#[test]
fn device_handle_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<QdmiDevice>();
    assert_send_sync::<DeviceCapabilities>();
}

// ---------------------------------------------------------------------------
// ABI detection and fallback
// ---------------------------------------------------------------------------

#[test]
fn abi_detection_per_library() {
    assert_eq!(load(v13_path()).abi(), QdmiAbi::V1_3);
    assert_eq!(load(v14_path()).abi(), QdmiAbi::V1_4);
    assert!(QdmiAbi::V1_3 < QdmiAbi::V1_4);
    assert_eq!(QdmiAbi::V1_4.to_string(), "QDMI 1.4");
}

#[test]
fn v14_only_calls_report_not_supported_on_v13() {
    let device = load(v13_path());
    let session = DeviceSession::open(&device).unwrap();
    assert!(matches!(
        session.retrieve_job("any"),
        Err(QdmiError::NotSupported)
    ));
    let job = session.create_job().unwrap();
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, BELL_QASM3)
        .unwrap();
    assert!(matches!(job.get_program(0), Err(QdmiError::NotSupported)));
    assert!(matches!(
        job.program_status(0),
        Err(QdmiError::NotSupported)
    ));
}

// ---------------------------------------------------------------------------
// Error paths and invalid input
// ---------------------------------------------------------------------------

#[test]
fn load_errors_are_typed() {
    let err = QdmiDevice::load(Path::new("/nonexistent/libqdmi.dylib"), "X").unwrap_err();
    assert!(matches!(err, QdmiError::LoadFailed { .. }), "{err:?}");
    let err = QdmiDevice::load(v14_path(), "NOPE").unwrap_err();
    assert!(matches!(err, QdmiError::SymbolNotFound { .. }), "{err:?}");
    // A non-library file.
    let dir = tempfile::tempdir().unwrap();
    let junk = dir.path().join("libjunk.so");
    std::fs::write(&junk, b"not a shared library").unwrap();
    let err = QdmiDevice::load(&junk, "MOCK").unwrap_err();
    assert!(matches!(err, QdmiError::LoadFailed { .. }), "{err:?}");
}

#[test]
fn retrieve_job_rejects_interior_nul_and_unknown_ids() {
    let device = load(v14_path());
    let session = DeviceSession::open(&device).unwrap();
    assert!(matches!(
        session.retrieve_job("a\0b"),
        Err(QdmiError::InvalidArgument)
    ));
    // Empty ID: the device must reject it (INVALIDARGUMENT per spec).
    assert!(matches!(
        session.retrieve_job(""),
        Err(QdmiError::InvalidArgument)
    ));
    assert!(matches!(
        session.retrieve_job("does-not-exist"),
        Err(QdmiError::DeviceError(ffi::QDMI_ERROR_NOTFOUND))
    ));
}

#[test]
fn job_state_machine_errors() {
    let device = load(v14_path());
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();

    // Nothing set yet.
    assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_CREATED);
    assert!(matches!(job.get_program(0), Err(QdmiError::BadState)));
    assert!(matches!(
        job.query_property(ffi::QDMI_DEVICE_JOB_PROPERTY_PROGRAMSNUM),
        Err(QdmiError::BadState)
    ));
    assert!(matches!(
        job.get_results(ffi::QDMI_JOB_RESULT_HISTVALUES),
        Err(QdmiError::BadState)
    ));
    // Empty program and empty program list are rejected before the FFI call.
    assert!(matches!(
        job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, b""),
        Err(QdmiError::InvalidArgument)
    ));
    assert!(matches!(
        job.set_programs(ffi::QDMI_PROGRAM_FORMAT_QASM3, &[]),
        Err(QdmiError::InvalidArgument)
    ));

    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, BELL_QASM3)
        .unwrap();
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &100usize.to_ne_bytes(),
    )
    .unwrap();
    job.submit().unwrap();
    job.wait_for(Duration::from_millis(1)).unwrap();
    assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_DONE);

    // Programs cannot change after submission.
    assert!(matches!(
        job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, BELL_QASM3),
        Err(QdmiError::BadState)
    ));
    // Out-of-range program index.
    assert!(matches!(
        job.get_program(1),
        Err(QdmiError::DeviceError(ffi::QDMI_ERROR_OUTOFRANGE))
    ));
    assert!(matches!(
        job.program_histogram(1),
        Err(QdmiError::DeviceError(ffi::QDMI_ERROR_OUTOFRANGE))
    ));
    // Unsupported result type.
    assert!(matches!(
        job.get_results(ffi::QDMI_JOB_RESULT_STATEVECTORDENSE),
        Err(QdmiError::NotSupported)
    ));

    // The typed histogram parses the spec's comma-separated keys.
    let hist = job.histogram().unwrap();
    assert_eq!(
        hist,
        vec![("00000".to_string(), 50), ("11111".to_string(), 50)]
    );
}

#[test]
fn histogram_on_v13_device() {
    let device = load(v13_path());
    let session = DeviceSession::open(&device).unwrap();
    let job = session.create_job().unwrap();
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, BELL_QASM3)
        .unwrap();
    job.submit().unwrap();
    job.wait(0).unwrap();
    let hist = job.histogram().unwrap();
    assert_eq!(hist.iter().map(|(_, c)| c).sum::<usize>(), 1024);
    assert_eq!(hist[0].0, "00000");
}

// ---------------------------------------------------------------------------
// FFI buffer negotiation
// ---------------------------------------------------------------------------

#[test]
fn buffer_negotiation_follows_spec() {
    let device = load(v14_path());
    let session = DeviceSession::open(&device).unwrap();

    // Size probe with value = NULL.
    let needed = session
        .query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_NAME, &mut [])
        .unwrap();
    let name = session
        .query_device_string(ffi::QDMI_DEVICE_PROPERTY_NAME)
        .unwrap();
    assert_eq!(needed, name.len() + 1, "size must include the NUL");

    // Too small by one byte → INVALIDARGUMENT, buffer untouched past its end.
    let mut small = vec![0u8; needed - 1];
    assert!(matches!(
        session.query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_NAME, &mut small),
        Err(QdmiError::InvalidArgument)
    ));

    // Larger than needed → success, size_ret reports the real size.
    let mut big = vec![0xEEu8; needed + 16];
    let got = session
        .query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_NAME, &mut big)
        .unwrap();
    assert_eq!(got, needed);
    assert_eq!(big[needed - 1], 0);
    assert!(
        big[needed..].iter().all(|&b| b == 0xEE),
        "device wrote past the value"
    );

    // Fixed-size values: a size_t buffer that is too small.
    let mut four = [0u8; 4];
    assert!(matches!(
        session.query_device_property_into(ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM, &mut four),
        Err(QdmiError::InvalidArgument)
    ));

    // Unknown / unsupported properties.
    for prop in [
        ffi::QDMI_DEVICE_PROPERTY_MINATOMDISTANCE,
        ffi::QDMI_DEVICE_PROPERTY_MAX,
        ffi::QDMI_CUSTOM1,
        -1,
    ] {
        assert!(
            session.raw_query_device_property(prop).is_err(),
            "property {prop} unexpectedly succeeded"
        );
    }
}

// ---------------------------------------------------------------------------
// Capability semantics
// ---------------------------------------------------------------------------

#[test]
fn durations_honour_duration_unit() {
    // v1.4 mock: raw nanoseconds, scale factor 1.0, DURATIONUNIT "ns".
    let device = load(v14_path());
    let session = DeviceSession::open(&device).unwrap();
    let caps = DeviceCapabilities::query(&session).unwrap();
    assert_eq!(caps.duration_unit.as_deref(), Some("ns"));
    assert!((caps.duration_scale_factor - 1.0).abs() < f64::EPSILON);

    let t1 = caps.site_properties[&caps.sites[0]].t1.unwrap();
    assert_eq!(t1, Duration::from_micros(100), "T1 must be 100000 ns");
    let cx = caps
        .operations
        .iter()
        .find(|op| caps.operation_properties[op].name.as_deref() == Some("cx"))
        .unwrap();
    assert_eq!(
        caps.operation_properties[cx].duration.unwrap(),
        Duration::from_nanos(300)
    );

    // v1.3 mock: no unit, scale factor 1e-9 → same physical values.
    let legacy = load(v13_path());
    let session = DeviceSession::open(&legacy).unwrap();
    let caps13 = DeviceCapabilities::query(&session).unwrap();
    assert_eq!(caps13.duration_unit, None);
    let t1_13 = caps13.site_properties[&caps13.sites[0]].t1.unwrap();
    assert!((t1_13.as_secs_f64() - t1.as_secs_f64()).abs() < 1e-12);
}

#[test]
fn coupling_edges_use_site_indices() {
    let device = load(v14_path());
    let session = DeviceSession::open(&device).unwrap();
    let caps = DeviceCapabilities::query(&session).unwrap();

    let mut indices: Vec<usize> = caps.site_indices().into_values().collect();
    indices.sort_unstable();
    assert_eq!(indices, vec![0, 1, 2, 3, 4]);

    let mut edges = caps.coupling_edges();
    edges.sort_unstable();
    assert_eq!(
        edges,
        vec![
            (0, 1),
            (1, 0),
            (1, 2),
            (2, 1),
            (2, 3),
            (3, 2),
            (3, 4),
            (4, 3)
        ]
    );
    assert_eq!(caps.operation_names(), vec!["h", "cx", "rz"]);
}

// ---------------------------------------------------------------------------
// Concurrency
// ---------------------------------------------------------------------------

fn run_bell(device: &QdmiDevice, shots: usize) -> Vec<(String, usize)> {
    let session = DeviceSession::open(device).unwrap();
    let caps = DeviceCapabilities::query(&session).unwrap();
    assert_eq!(caps.num_qubits, 5);
    let job = session.create_job().unwrap();
    job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, BELL_QASM3)
        .unwrap();
    job.set_parameter(
        ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
        &shots.to_ne_bytes(),
    )
    .unwrap();
    job.submit().unwrap();
    job.wait(0).unwrap();
    job.histogram().unwrap()
}

#[test]
fn concurrent_loads_sessions_and_jobs() {
    const THREADS: usize = 8;
    const ITERS: usize = 25;
    let handles: Vec<_> = (0..THREADS)
        .map(|t| {
            std::thread::spawn(move || {
                for i in 0..ITERS {
                    // Every iteration loads and drops its own handle, so
                    // init/finalize races with other threads' sessions.
                    let path = if (t + i) % 2 == 0 {
                        v14_path()
                    } else {
                        v13_path()
                    };
                    let device = load(path);
                    let hist = run_bell(&device, 64 + i);
                    let total: usize = hist.iter().map(|(_, c)| c).sum();
                    if device.abi() == QdmiAbi::V1_4 {
                        assert_eq!(total, 64 + i);
                    }
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker thread panicked");
    }
    assert_eq!(lifecycle_violations(v13_path()), 0);
    assert_eq!(lifecycle_violations(v14_path()), 0);
}

#[test]
fn one_device_shared_across_threads() {
    let device = Arc::new(load(v14_path()));
    let handles: Vec<_> = (0..8)
        .map(|t| {
            let device = Arc::clone(&device);
            std::thread::spawn(move || {
                for _ in 0..20 {
                    let hist = run_bell(&device, 10 + t);
                    assert_eq!(hist.iter().map(|(_, c)| c).sum::<usize>(), 10 + t);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().expect("worker thread panicked");
    }
    assert_eq!(lifecycle_violations(v14_path()), 0);
}
