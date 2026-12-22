// SPDX-License-Identifier: Apache-2.0
//! Classical feed-forward (OpenQASM 3 `if`/`else`) through the Arvak QDMI
//! device: QDMI job -> gRPC -> `arvak_qasm3::parse` -> Arvak simulator.
//!
//! Needs `ARVAK_QDMI_TEST_URL` (a running `arvak-grpc-server`) and
//! `ARVAK_QDMI_DEVICE_LIB` (the built `libarvak_qdmi_device.{so,dylib}`,
//! either ABI); skipped otherwise, like `loader_roundtrip.rs`.
//!
//! Oracle: every program here is deterministic (the condition bits are
//! fixed by `x`/`measure`, or the corrections make the output deterministic,
//! as in teleportation), so each check is exact: one outcome, on every shot.
//! QDMI 1.4 has no device property for feed-forward; the device accepts it
//! because the gRPC simulator backend advertises `dynamic_circuits`.

use std::collections::HashMap;
use std::path::Path;

use arvak_qdmi::device_loader::QdmiDevice;
use arvak_qdmi::ffi;
use arvak_qdmi::session::DeviceSession;

fn env() -> Option<(String, String)> {
    let url = std::env::var("ARVAK_QDMI_TEST_URL").ok()?;
    let lib = std::env::var("ARVAK_QDMI_DEVICE_LIB").ok()?;
    Some((url, lib))
}

const HEAD: &str = "OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[3] q;\nbit[3] c;\n";

/// (name, program body, the single expected outcome; clbit 0 is rightmost)
const CASES: &[(&str, &str, &str)] = &[
    (
        "bit",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { x q[1]; }\nc[1] = measure q[1];\n",
        "011",
    ),
    (
        "bit==1",
        "x q[0];\nc[0] = measure q[0];\nif (c[0] == 1) { x q[1]; }\nc[1] = measure q[1];\n",
        "011",
    ),
    (
        "not-bit",
        "c[0] = measure q[0];\nif (!c[0]) { x q[1]; }\nc[1] = measure q[1];\n",
        "010",
    ),
    (
        "else-taken",
        "c[0] = measure q[0];\nif (c[0]) { x q[1]; } else { x q[2]; }\nc[1] = measure q[1];\nc[2] = measure q[2];\n",
        "100",
    ),
    (
        "register",
        "x q[1];\nc[1] = measure q[1];\nif (c == 2) { x q[2]; }\nc[2] = measure q[2];\n",
        "110",
    ),
    (
        "register!=",
        "x q[1];\nc[1] = measure q[1];\nif (c != 2) { x q[0]; }\nc[0] = measure q[0];\n",
        "010",
    ),
    (
        "slice",
        "x q[1];\nc[1] = measure q[1];\nif (c[0:1] == 2) { x q[2]; }\nc[2] = measure q[2];\n",
        "110",
    ),
    (
        "alias",
        "let a = c[{0, 1}];\nx q[1];\nc[1] = measure q[1];\nif (a == 2) { x q[2]; }\nc[2] = measure q[2];\n",
        "110",
    ),
    (
        "nested",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { if (!c[1]) { x q[2]; } }\nc[2] = measure q[2];\n",
        "101",
    ),
    (
        "measure-in-body",
        "x q[0];\nc[0] = measure q[0];\nif (c[0]) { x q[1]; c[1] = measure q[1]; }\nif (c[1]) { x q[2]; }\nc[2] = measure q[2];\n",
        "111",
    ),
    (
        "teleport|1>",
        "x q[0];\nh q[1];\ncx q[1], q[2];\ncx q[0], q[1];\nh q[0];\nc[0] = measure q[0];\nc[1] = measure q[1];\nif (c[1]) { x q[2]; }\nif (c[0]) { z q[2]; }\nc[2] = measure q[2];\n",
        "1??",
    ),
    (
        "teleport|0>",
        "h q[1];\ncx q[1], q[2];\ncx q[0], q[1];\nh q[0];\nc[0] = measure q[0];\nc[1] = measure q[1];\nif (c[1]) { x q[2]; }\nif (c[0]) { z q[2]; }\nc[2] = measure q[2];\n",
        "0??",
    ),
];

fn matches(pattern: &str, key: &str) -> bool {
    pattern.len() == key.len()
        && pattern
            .chars()
            .zip(key.chars())
            .all(|(p, k)| p == '?' || p == k)
}

#[test]
fn feed_forward_programs_execute_exactly() {
    let Some((url, lib)) = env() else {
        eprintln!("SKIP: set ARVAK_QDMI_TEST_URL and ARVAK_QDMI_DEVICE_LIB");
        return;
    };
    let device = QdmiDevice::load(Path::new(&lib), "ARVAK").expect("load libarvak_qdmi_device");
    let mut url_param = url.into_bytes();
    url_param.push(0);
    let params = HashMap::from([(ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL, url_param)]);
    let session = DeviceSession::open_with_params(&device, &params).expect("session");
    let shots = 300usize;
    for (name, body, want) in CASES {
        let program = format!("{HEAD}{body}");
        let job = session.create_job().unwrap();
        job.set_program(ffi::QDMI_PROGRAM_FORMAT_QASM3, program.as_bytes())
            .unwrap_or_else(|e| panic!("{name}: set_program failed: {e}"));
        job.set_parameter(
            ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
            &shots.to_ne_bytes(),
        )
        .unwrap();
        job.submit()
            .unwrap_or_else(|e| panic!("{name}: submit failed: {e}"));
        job.wait(60).unwrap();
        assert_eq!(job.check().unwrap(), ffi::QDMI_JOB_STATUS_DONE, "{name}");
        let hist = job.histogram().unwrap();
        assert_eq!(
            hist.iter().map(|(_, n)| n).sum::<usize>(),
            shots,
            "{name}: {hist:?}"
        );
        assert!(
            hist.iter().all(|(k, _)| matches(want, k)),
            "{name}: expected every shot to match {want}, got {hist:?}"
        );
        if want.contains('?') {
            assert!(
                hist.len() > 1,
                "{name}: the random Bell-measurement bits never varied"
            );
        }
    }
}
