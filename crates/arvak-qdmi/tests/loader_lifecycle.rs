// SPDX-License-Identifier: Apache-2.0
//! Device lifecycle regression tests for the loader.
//!
//! QDMI guarantees a device that `QDMI_device_initialize` is called exactly
//! once before any other call and `QDMI_device_finalize` exactly once at the
//! end. `dlopen` hands repeated loads of one library the same image, so the
//! loader must initialize on the first `QdmiDevice` handle and finalize only
//! when the last one is dropped. Before 3.0 it initialized per handle and
//! finalized whenever any handle dropped, tearing the device down under the
//! remaining handles.
//!
//! The mock device enforces the contract strictly and counts violations.
//! This file holds a single test so the exact call counts are not disturbed
//! by other tests running concurrently in the same process.

use std::path::Path;

use arvak_qdmi::device_loader::{QdmiDevice, live_handle_count};
use arvak_qdmi::session::DeviceSession;
use arvak_qdmi::{QdmiError, ffi};

fn mock_path() -> &'static Path {
    Path::new(env!("MOCK_QDMI_DEVICE_PATH"))
}

/// Read one of the mock's `int (void)` test hooks.
fn mock_counter(name: &str) -> i32 {
    // SAFETY: the mock exports these hooks as `int name(void)`.
    unsafe {
        let lib = libloading::Library::new(mock_path()).unwrap();
        let f: libloading::Symbol<unsafe extern "C" fn() -> i32> =
            lib.get(name.as_bytes()).unwrap();
        f()
    }
}

#[test]
fn initialize_and_finalize_once_per_lifecycle() {
    // Pin the image: without a live handle the library is unloaded when the
    // last `QdmiDevice` drops, which would reset the mock's counters.
    // SAFETY: loading the test mock library.
    let _pin = unsafe { libloading::Library::new(mock_path()).unwrap() };
    assert_eq!(mock_counter("MOCK_test_initialize_calls"), 0);

    // -- Two handles share one initialization -------------------------------
    let first = QdmiDevice::load(mock_path(), "MOCK").unwrap();
    let second = QdmiDevice::load(mock_path(), "MOCK").unwrap();
    assert_eq!(live_handle_count(mock_path(), "MOCK"), 2);
    assert_eq!(mock_counter("MOCK_test_initialize_calls"), 1);

    // Dropping one handle must not finalize the device under the other.
    drop(first);
    assert_eq!(live_handle_count(mock_path(), "MOCK"), 1);
    {
        let session = DeviceSession::open(&second).expect("device was finalized too early");
        let n = session
            .query_device_usize(ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM)
            .unwrap();
        assert_eq!(n, 5);
    }
    drop(second);
    assert_eq!(live_handle_count(mock_path(), "MOCK"), 0);

    // -- A new lifecycle after the last handle is gone re-initializes -------
    let third = QdmiDevice::load(mock_path(), "MOCK").unwrap();
    assert_eq!(mock_counter("MOCK_test_initialize_calls"), 2);
    DeviceSession::open(&third).unwrap();
    drop(third);

    // -- A failed load (wrong prefix) touches neither device nor registry ---
    let err = QdmiDevice::load(mock_path(), "WRONG").unwrap_err();
    assert!(matches!(err, QdmiError::SymbolNotFound { .. }), "{err:?}");
    assert_eq!(live_handle_count(mock_path(), "WRONG"), 0);

    // -- A symlinked path resolves to the same device -----------------------
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("libmock_link.dylib");
    std::os::unix::fs::symlink(mock_path(), &link).unwrap();
    let via_path = QdmiDevice::load(mock_path(), "MOCK").unwrap();
    let via_link = QdmiDevice::load(&link, "MOCK").unwrap();
    assert_eq!(live_handle_count(mock_path(), "MOCK"), 2);
    assert_eq!(mock_counter("MOCK_test_initialize_calls"), 3);
    drop(via_path);
    DeviceSession::open(&via_link).unwrap();
    drop(via_link);

    assert_eq!(mock_counter("MOCK_test_lifecycle_violations"), 0);
}
