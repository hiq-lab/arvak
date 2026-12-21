// SPDX-License-Identifier: Apache-2.0
//! `system-qdmi` against a real QDMI driver: MQT Core's
//! `mqt-core-qdmi-driver` with the MQT DDSIM device registered through
//! `MQT_CORE_QDMI_CONFIG_JSON`.
//!
//! ```bash
//! # build the shared driver + DDSIM (see crates/arvak-qdmi/ci/ddsim_shim)
//! cmake -S crates/arvak-qdmi/ci/ddsim_shim -B build-driver -G Ninja \
//!       -DCMAKE_BUILD_TYPE=Release -DBUILD_MQT_CORE_SHARED_LIBS=ON
//! cmake --build build-driver --target mqt-core-qdmi-driver mqt-core-qdmi-ddsim-device
//! export QDMI_LIB_NAME=mqt-core-qdmi-driver
//! export QDMI_LIB_DIR=$PWD/build-driver/_deps/mqt-core-build/src/qdmi/driver
//! export MQT_CORE_QDMI_CONFIG_JSON='{"schema-version":1,"qdmi":{"devices":[
//!   {"id":"ddsim","library":"<path to libmqt-core-qdmi-ddsim-device>","prefix":"MQT_DDSIM"}]}}'
//! cargo test -p arvak-adapter-qdmi --features system-qdmi --test system_qdmi_driver
//! ```
//!
//! For the QDMI 1.3 client ABI build mqt-core v3.7.0 instead and run with
//! `--features qdmi-client-v1-3`; that driver loads its built-in devices by
//! file name, so put the DDSIM device directory on `DYLD_LIBRARY_PATH` /
//! `LD_LIBRARY_PATH` and set `MQT_CORE_QDMI_CONFIG_JSON` to any value.
//!
//! Skipped unless `MQT_CORE_QDMI_CONFIG_JSON` is set.
#![cfg(feature = "system-qdmi")]

use arvak_adapter_qdmi::QdmiBackend;
use arvak_hal::Backend;
use arvak_ir::{Circuit, ClbitId, QubitId};

fn configured() -> bool {
    std::env::var_os("MQT_CORE_QDMI_CONFIG_JSON").is_some()
}

#[tokio::test]
async fn bell_and_basis_states_through_real_driver() {
    if !configured() {
        eprintln!("SKIP: MQT_CORE_QDMI_CONFIG_JSON not set");
        return;
    }
    let backend = QdmiBackend::new();
    backend.initialize().expect("QDMI session init via driver");

    // Bell state.
    let mut bell = Circuit::with_size("bell", 2, 2);
    bell.h(QubitId(0)).unwrap();
    bell.cx(QubitId(0), QubitId(1)).unwrap();
    bell.measure(QubitId(0), ClbitId(0)).unwrap();
    bell.measure(QubitId(1), ClbitId(1)).unwrap();
    let job = backend.submit(&bell, 2000, None).await.unwrap();
    let result = backend.wait(&job).await.unwrap();
    let total: u64 = result.counts.iter().map(|(_, c)| *c).sum();
    assert_eq!(total, 2000);
    for (k, _) in result.counts.iter() {
        assert!(
            k == "00" || k == "11",
            "unexpected key {k}: {:?}",
            result.counts
        );
    }
    let p00 = result.counts.get("00") as f64 / 2000.0;
    assert!((p00 - 0.5).abs() < 0.06, "P(00) = {p00}");

    // Deterministic |110> (q0 = 0, q1 = 1, q2 = 1): clbit 0 rightmost.
    let mut basis = Circuit::with_size("basis", 3, 3);
    basis.x(QubitId(1)).unwrap();
    basis.x(QubitId(2)).unwrap();
    for q in 0..3 {
        basis.measure(QubitId(q), ClbitId(q)).unwrap();
    }
    let job = backend.submit(&basis, 50, None).await.unwrap();
    let result = backend.wait(&job).await.unwrap();
    assert_eq!(result.counts.get("110"), 50, "{:?}", result.counts);
}
