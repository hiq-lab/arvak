// SPDX-License-Identifier: Apache-2.0
//! Integration test for the QDMI device interface functions.
//!
//! Connects to a live Arvak gRPC server and exercises every function of the
//! device interface with the `ARVAK_` prefix: the 18 shared by all QDMI
//! versions plus, in the default (QDMI 1.4) build, the four 1.4 additions.
//! Run with `--features qdmi-v1-3` to test the legacy ABI build.
//!
//! Requires `ARVAK_QDMI_TEST_URL` to be set to a reachable
//! `http://host:port` of an `arvak-grpc` server. Without it the test
//! is silently skipped (so it does not gate CI for downstream users
//! who do not run their own gRPC server).

#![allow(
    unsafe_code,
    unsafe_op_in_unsafe_fn,
    clippy::let_and_return,
    clippy::manual_range_contains
)]

use std::ffi::{c_int, c_void};

use arvak_qdmi::ffi;
use arvak_qdmi_device::*;

/// Resolve the gRPC server URL from the env, or return `None` to skip.
fn server_url() -> Option<String> {
    std::env::var("ARVAK_QDMI_TEST_URL")
        .ok()
        .filter(|s| !s.is_empty())
}

/// Helper: two-phase query returning raw bytes.
unsafe fn query_bytes(f: impl Fn(usize, *mut c_void, *mut usize) -> c_int) -> Vec<u8> {
    let mut size: usize = 0;
    let ret = f(0, std::ptr::null_mut(), &raw mut size);
    assert_eq!(ret, ffi::QDMI_SUCCESS, "size probe failed");
    assert!(size > 0, "size probe returned 0");
    let mut buf = vec![0u8; size];
    let ret = f(size, buf.as_mut_ptr().cast(), &raw mut size);
    assert_eq!(ret, ffi::QDMI_SUCCESS, "data read failed");
    buf
}

/// Helper: two-phase query returning a nul-terminated string.
unsafe fn query_string(f: impl Fn(usize, *mut c_void, *mut usize) -> c_int) -> String {
    let buf = query_bytes(f);
    let s = std::ffi::CStr::from_bytes_until_nul(&buf)
        .expect("not nul-terminated")
        .to_string_lossy()
        .into_owned();
    s
}

/// Helper: two-phase query returning a native-endian usize.
unsafe fn query_usize(f: impl Fn(usize, *mut c_void, *mut usize) -> c_int) -> usize {
    let buf = query_bytes(f);
    assert!(buf.len() >= std::mem::size_of::<usize>());
    usize::from_ne_bytes(buf[..std::mem::size_of::<usize>()].try_into().unwrap())
}

/// Helper: two-phase query returning a native-endian c_int.
unsafe fn query_cint(f: impl Fn(usize, *mut c_void, *mut usize) -> c_int) -> c_int {
    let buf = query_bytes(f);
    assert!(buf.len() >= std::mem::size_of::<c_int>());
    c_int::from_ne_bytes(buf[..std::mem::size_of::<c_int>()].try_into().unwrap())
}

/// `get_results` for the first program, independent of the built ABI.
unsafe fn get_results(
    job: *mut c_void,
    result: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    #[cfg(feature = "qdmi-v1-3")]
    {
        ARVAK_QDMI_device_job_get_results(job, result, size, value, size_ret)
    }
    #[cfg(not(feature = "qdmi-v1-3"))]
    {
        ARVAK_QDMI_device_job_get_results(job, 0, result, size, value, size_ret)
    }
}

/// Set a NUL-terminated QASM3 program through the built ABI's mechanism.
unsafe fn set_qasm3(job: *mut c_void, qasm: &[u8]) -> c_int {
    #[cfg(feature = "qdmi-v1-3")]
    {
        let format = ffi::QDMI_PROGRAM_FORMAT_QASM3;
        let ret = ARVAK_QDMI_device_job_set_parameter(
            job,
            ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAMFORMAT,
            std::mem::size_of::<c_int>(),
            (&raw const format).cast(),
        );
        if ret != ffi::QDMI_SUCCESS {
            return ret;
        }
        ARVAK_QDMI_device_job_set_parameter(
            job,
            ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAM,
            qasm.len(),
            qasm.as_ptr().cast(),
        )
    }
    #[cfg(not(feature = "qdmi-v1-3"))]
    {
        let sizes = [qasm.len()];
        let programs = [qasm.as_ptr().cast::<c_void>()];
        ARVAK_QDMI_device_job_set_programs(
            job,
            ffi::QDMI_PROGRAM_FORMAT_QASM3,
            1,
            sizes.as_ptr(),
            programs.as_ptr(),
        )
    }
}

// All functions tested in a single sequential test because they share
// global state (OnceLock) and must run in lifecycle order.
#[test]
fn test_all_18_qdmi_functions() {
    let Some(url) = server_url() else {
        eprintln!(
            "SKIP: ARVAK_QDMI_TEST_URL not set — \
             this test requires a live arvak-grpc server. \
             Start one with `cargo run --bin arvak-grpc-server` and set \
             ARVAK_QDMI_TEST_URL=http://localhost:50051."
        );
        return;
    };
    eprintln!("QDMI integration test against {url}");

    unsafe {
        // ── Function 1: device_initialize ────────────────────────────
        eprintln!("[1/18] device_initialize");
        let ret = ARVAK_QDMI_device_initialize();
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // Double init should also succeed (idempotent per QDMI spec)
        let ret = ARVAK_QDMI_device_initialize();
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // ── Function 3: session_alloc ────────────────────────────────
        eprintln!("[3/18] session_alloc");
        let mut session: *mut c_void = std::ptr::null_mut();
        let ret = ARVAK_QDMI_device_session_alloc(&raw mut session);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        assert!(!session.is_null());

        // ── Function 4: session_set_parameter (BASEURL) ──────────────
        eprintln!("[4/18] session_set_parameter(BASEURL)");
        let url_bytes = url.as_bytes();
        let ret = ARVAK_QDMI_device_session_set_parameter(
            session,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL,
            url_bytes.len(),
            url_bytes.as_ptr().cast(),
        );
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // Also test TOKEN parameter (empty string is fine)
        eprintln!("       session_set_parameter(TOKEN)");
        let token = b"test-token\0";
        let ret = ARVAK_QDMI_device_session_set_parameter(
            session,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN,
            token.len(),
            token.as_ptr().cast(),
        );
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // Invalid parameter should fail
        let ret = ARVAK_QDMI_device_session_set_parameter(
            session,
            99, // invalid
            0,
            std::ptr::null(),
        );
        assert_eq!(ret, ffi::QDMI_ERROR_INVALIDARGUMENT);

        // ── Function 5: session_init ─────────────────────────────────
        eprintln!("[5/18] session_init (connects to gRPC server)");
        let ret = ARVAK_QDMI_device_session_init(session);
        assert_eq!(
            ret,
            ffi::QDMI_SUCCESS,
            "session_init failed — is the gRPC server running at {url}?"
        );

        // ── Function 7: query_device_property ────────────────────────
        eprintln!("[7/18] query_device_property");

        // NAME
        let name = query_string(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_NAME,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       NAME = {name}");
        assert_eq!(name, "arvak");

        // VERSION
        let version = query_string(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_VERSION,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       VERSION = {version}");
        assert!(!version.is_empty());

        // STATUS
        let status = query_cint(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_STATUS,
                sz,
                val,
                szr,
            )
        });
        eprintln!(
            "       STATUS = {status} (IDLE={})",
            ffi::QDMI_DEVICE_STATUS_IDLE
        );
        assert_eq!(status, ffi::QDMI_DEVICE_STATUS_IDLE);

        // QUBITSNUM
        let num_qubits = query_usize(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       QUBITSNUM = {num_qubits}");
        assert!(num_qubits > 0, "expected at least 1 qubit");

        // SITES (array of opaque handles)
        let sites_buf = query_bytes(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_SITES,
                sz,
                val,
                szr,
            )
        });
        let num_sites = sites_buf.len() / std::mem::size_of::<*mut c_void>();
        eprintln!("       SITES = {num_sites} site handles");
        assert_eq!(num_sites, num_qubits);

        // Parse site handles
        let site_handles: Vec<*mut c_void> = (0..num_sites)
            .map(|i| {
                let offset = i * std::mem::size_of::<*mut c_void>();
                let bytes = &sites_buf[offset..offset + std::mem::size_of::<*mut c_void>()];
                usize::from_ne_bytes(bytes.try_into().unwrap()) as *mut c_void
            })
            .collect();

        // OPERATIONS (array of operation handles)
        let ops_buf = query_bytes(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_OPERATIONS,
                sz,
                val,
                szr,
            )
        });
        let num_ops = ops_buf.len() / std::mem::size_of::<*mut c_void>();
        eprintln!("       OPERATIONS = {num_ops} operation handles");
        assert!(num_ops > 0, "expected at least 1 operation");

        let op_handles: Vec<*mut c_void> = (0..num_ops)
            .map(|i| {
                let offset = i * std::mem::size_of::<*mut c_void>();
                let bytes = &ops_buf[offset..offset + std::mem::size_of::<*mut c_void>()];
                usize::from_ne_bytes(bytes.try_into().unwrap()) as *mut c_void
            })
            .collect();

        // COUPLINGMAP
        let coupling_buf = query_bytes(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_COUPLINGMAP,
                sz,
                val,
                szr,
            )
        });
        let num_edges = coupling_buf.len() / std::mem::size_of::<*mut c_void>() / 2;
        eprintln!("       COUPLINGMAP = {num_edges} edges");
        assert!(num_edges > 0, "expected at least 1 coupling edge");

        // SUPPORTEDPROGRAMFORMATS
        let formats_buf = query_bytes(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_SUPPORTEDPROGRAMFORMATS,
                sz,
                val,
                szr,
            )
        });
        let format = c_int::from_ne_bytes(formats_buf[..4].try_into().unwrap());
        eprintln!(
            "       SUPPORTEDPROGRAMFORMATS = [{}] (QASM3={})",
            format,
            ffi::QDMI_PROGRAM_FORMAT_QASM3
        );
        assert_eq!(format, ffi::QDMI_PROGRAM_FORMAT_QASM3);

        // Valid but unsupported property → NOTSUPPORTED.
        let mut sz_ret: usize = 0;
        let ret = ARVAK_QDMI_device_session_query_device_property(
            session,
            ffi::QDMI_DEVICE_PROPERTY_MINATOMDISTANCE,
            0,
            std::ptr::null_mut(),
            &raw mut sz_ret,
        );
        assert_eq!(ret, ffi::QDMI_ERROR_NOTSUPPORTED);
        // Out-of-range enum value (QDMI_IS_INVALID_ENUM_VALUE) → INVALIDARGUMENT.
        let ret = ARVAK_QDMI_device_session_query_device_property(
            session,
            999,
            0,
            std::ptr::null_mut(),
            &raw mut sz_ret,
        );
        assert_eq!(ret, ffi::QDMI_ERROR_INVALIDARGUMENT);
        // LIBRARYVERSION names the implemented QDMI version.
        let lib = query_string(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_device_property(
                session,
                ffi::QDMI_DEVICE_PROPERTY_LIBRARYVERSION,
                sz,
                val,
                szr,
            )
        });
        #[cfg(not(feature = "qdmi-v1-3"))]
        assert_eq!(lib, "1.4.0");
        #[cfg(feature = "qdmi-v1-3")]
        assert_eq!(lib, "1.3.2");
        // A second session_init on an initialized session → BADSTATE.
        assert_eq!(
            ARVAK_QDMI_device_session_init(session),
            ffi::QDMI_ERROR_BADSTATE
        );
        // ...and so does changing its parameters.
        let ret = ARVAK_QDMI_device_session_set_parameter(
            session,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN,
            token.len(),
            token.as_ptr().cast(),
        );
        assert_eq!(ret, ffi::QDMI_ERROR_BADSTATE);
        // Out-of-range site handle → INVALIDARGUMENT.
        let ret = ARVAK_QDMI_device_session_query_site_property(
            session,
            (num_sites + 1) as *mut c_void,
            ffi::QDMI_SITE_PROPERTY_INDEX,
            0,
            std::ptr::null_mut(),
            &raw mut sz_ret,
        );
        assert_eq!(ret, ffi::QDMI_ERROR_INVALIDARGUMENT);

        // ── Function 8: query_site_property ──────────────────────────
        eprintln!("[8/18] query_site_property");
        let site0 = site_handles[0];

        // INDEX
        let idx = query_usize(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_site_property(
                session,
                site0,
                ffi::QDMI_SITE_PROPERTY_INDEX,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       site[0] INDEX = {idx}");
        assert_eq!(idx, 0);

        // NAME
        let site_name = query_string(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_site_property(
                session,
                site0,
                ffi::QDMI_SITE_PROPERTY_NAME,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       site[0] NAME = {site_name}");
        assert_eq!(site_name, "q0");

        // ── Function 9: query_operation_property ─────────────────────
        eprintln!("[9/18] query_operation_property");
        let op0 = op_handles[0];

        // NAME
        let op_name = query_string(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_operation_property(
                session,
                op0,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                ffi::QDMI_OPERATION_PROPERTY_NAME,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       op[0] NAME = {op_name}");
        assert!(!op_name.is_empty());

        // QUBITSNUM
        let op_qubits = query_usize(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_operation_property(
                session,
                op0,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                ffi::QDMI_OPERATION_PROPERTY_QUBITSNUM,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       op[0] QUBITSNUM = {op_qubits}");
        assert!(op_qubits >= 1 && op_qubits <= 3);

        // PARAMETERSNUM
        let op_params = query_usize(|sz, val, szr| {
            ARVAK_QDMI_device_session_query_operation_property(
                session,
                op0,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                ffi::QDMI_OPERATION_PROPERTY_PARAMETERSNUM,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       op[0] PARAMETERSNUM = {op_params}");

        // Print all operations
        eprintln!("       All operations:");
        for (i, &handle) in op_handles.iter().enumerate() {
            let name = query_string(|sz, val, szr| {
                ARVAK_QDMI_device_session_query_operation_property(
                    session,
                    handle,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    ffi::QDMI_OPERATION_PROPERTY_NAME,
                    sz,
                    val,
                    szr,
                )
            });
            let qubits = query_usize(|sz, val, szr| {
                ARVAK_QDMI_device_session_query_operation_property(
                    session,
                    handle,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    ffi::QDMI_OPERATION_PROPERTY_QUBITSNUM,
                    sz,
                    val,
                    szr,
                )
            });
            let params = query_usize(|sz, val, szr| {
                ARVAK_QDMI_device_session_query_operation_property(
                    session,
                    handle,
                    0,
                    std::ptr::null(),
                    0,
                    std::ptr::null(),
                    ffi::QDMI_OPERATION_PROPERTY_PARAMETERSNUM,
                    sz,
                    val,
                    szr,
                )
            });
            eprintln!("         [{i:2}] {name:6} {qubits}q {params}p");
            // Arity must match the gate's definition (cy/ch/crx/... used to
            // be reported as 1-qubit, rxx/rzz with 2 parameters).
            let expected = match name.as_str() {
                "x" | "h" | "sx" | "s" | "t" => Some((1, 0)),
                "rx" | "ry" | "rz" | "p" => Some((1, 1)),
                "prx" => Some((1, 2)),
                "u" => Some((1, 3)),
                "cx" | "cy" | "cz" | "ch" | "swap" | "iswap" => Some((2, 0)),
                "crx" | "cry" | "crz" | "cp" | "rxx" | "ryy" | "rzz" => Some((2, 1)),
                "ccx" | "cswap" => Some((3, 0)),
                _ => None,
            };
            if let Some(exp) = expected {
                assert_eq!((qubits, params), exp, "arity of {name}");
            }
        }

        // ── Function 10: create_device_job ───────────────────────────
        eprintln!("[10/18] create_device_job");
        let mut job: *mut c_void = std::ptr::null_mut();
        let ret = ARVAK_QDMI_device_session_create_device_job(session, &raw mut job);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        assert!(!job.is_null());

        // ── Function 11: job_set_parameter / set_programs ────────────
        eprintln!("[11/18] job_set_parameter + program");

        // Bell state QASM3
        let qasm = b"OPENQASM 3.0;\ninclude \"stdgates.inc\";\nqubit[2] q;\nbit[2] c;\nh q[0];\ncx q[0], q[1];\nc = measure q;\n\0";
        let ret = set_qasm3(job, qasm);
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // SHOTSNUM = 512 (`size_t` per the QDMI spec)
        let shots: usize = 512;
        let ret = ARVAK_QDMI_device_job_set_parameter(
            job,
            ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
            std::mem::size_of::<usize>(),
            (&raw const shots).cast(),
        );
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        #[cfg(not(feature = "qdmi-v1-3"))]
        {
            eprintln!("[1.4] removed parameters, set_programs validation, get_program");
            // PROGRAMFORMAT / PROGRAM are reserved in QDMI 1.4.
            let format = ffi::QDMI_PROGRAM_FORMAT_QASM3;
            for param in [
                ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAMFORMAT,
                ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAM,
            ] {
                let ret = ARVAK_QDMI_device_job_set_parameter(
                    job,
                    param,
                    std::mem::size_of::<c_int>(),
                    (&raw const format).cast(),
                );
                assert_eq!(ret, ffi::QDMI_ERROR_NOTSUPPORTED, "param {param}");
            }

            // One gRPC job per QDMI job: lists of two are not supported.
            let ret = ARVAK_QDMI_device_job_set_programs(
                job,
                ffi::QDMI_PROGRAM_FORMAT_QASM3,
                2,
                std::ptr::null(),
                std::ptr::null(),
            );
            assert_eq!(ret, ffi::QDMI_ERROR_NOTSUPPORTED);
            // QASM2 is not offered (SUPPORTEDPROGRAMFORMATS = [QASM3]).
            let ret = ARVAK_QDMI_device_job_set_programs(
                job,
                ffi::QDMI_PROGRAM_FORMAT_QASM2,
                1,
                std::ptr::null(),
                std::ptr::null(),
            );
            assert_eq!(ret, ffi::QDMI_ERROR_NOTSUPPORTED);
            // Text without the trailing NUL is invalid.
            let unterminated = &qasm[..qasm.len() - 1];
            let sizes = [unterminated.len()];
            let programs = [unterminated.as_ptr().cast::<c_void>()];
            let ret = ARVAK_QDMI_device_job_set_programs(
                job,
                ffi::QDMI_PROGRAM_FORMAT_QASM3,
                1,
                sizes.as_ptr(),
                programs.as_ptr(),
            );
            assert_eq!(ret, ffi::QDMI_ERROR_INVALIDARGUMENT);

            // The failed calls left the valid program in place.
            let stored =
                query_bytes(|sz, val, szr| ARVAK_QDMI_device_job_get_program(job, 0, sz, val, szr));
            assert_eq!(stored, qasm.to_vec());
            let n = query_usize(|sz, val, szr| {
                ARVAK_QDMI_device_job_query_property(
                    job,
                    ffi::QDMI_DEVICE_JOB_PROPERTY_PROGRAMSNUM,
                    sz,
                    val,
                    szr,
                )
            });
            assert_eq!(n, 1);
            let ret = ARVAK_QDMI_device_job_get_program(
                job,
                1,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert_eq!(ret, ffi::QDMI_ERROR_OUTOFRANGE);
        }

        // Invalid parameter
        let ret = ARVAK_QDMI_device_job_set_parameter(job, 99, 0, std::ptr::null());
        assert_eq!(ret, ffi::QDMI_ERROR_INVALIDARGUMENT);

        // ── Function 12: job_submit ──────────────────────────────────
        eprintln!("[12/18] job_submit");
        let ret = ARVAK_QDMI_device_job_submit(job);
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // ── Function 13: job_check ───────────────────────────────────
        eprintln!("[13/18] job_check");
        let mut status: c_int = -1;
        let ret = ARVAK_QDMI_device_job_check(job, &raw mut status);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        eprintln!(
            "       status = {status} (DONE={}, QUEUED={}, RUNNING={})",
            ffi::QDMI_JOB_STATUS_DONE,
            ffi::QDMI_JOB_STATUS_QUEUED,
            ffi::QDMI_JOB_STATUS_RUNNING
        );

        // ── Function 14: job_wait ────────────────────────────────────
        eprintln!("[14/18] job_wait (timeout=30s)");
        let ret = ARVAK_QDMI_device_job_wait(job, 30_000);
        assert_eq!(ret, ffi::QDMI_SUCCESS, "job_wait timed out");

        // Verify status is DONE after wait
        let ret = ARVAK_QDMI_device_job_check(job, &raw mut status);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        assert_eq!(status, ffi::QDMI_JOB_STATUS_DONE, "job not DONE after wait");
        eprintln!("       job completed successfully");

        // ── Function 16: job_get_results ─────────────────────────────
        eprintln!("[16/18] job_get_results");

        // HISTKEYS: one comma-separated, NUL-terminated string (QDMI spec)
        let keys_buf = query_bytes(|sz, val, szr| {
            get_results(job, ffi::QDMI_JOB_RESULT_HISTKEYS, sz, val, szr)
        });
        assert_eq!(keys_buf.last(), Some(&0), "HISTKEYS must be NUL-terminated");
        let keys: Vec<&str> = std::str::from_utf8(&keys_buf[..keys_buf.len() - 1])
            .unwrap()
            .split(',')
            .collect();
        assert!(keys.iter().all(|k| !k.is_empty() && !k.contains('\0')));
        eprintln!("       HISTKEYS = {:?}", keys);
        assert!(!keys.is_empty(), "no histogram keys");

        // HISTVALUES (array of u64)
        let vals_buf = query_bytes(|sz, val, szr| {
            get_results(job, ffi::QDMI_JOB_RESULT_HISTVALUES, sz, val, szr)
        });
        let num_vals = vals_buf.len() / std::mem::size_of::<u64>();
        let values: Vec<u64> = (0..num_vals)
            .map(|i| {
                let off = i * 8;
                u64::from_ne_bytes(vals_buf[off..off + 8].try_into().unwrap())
            })
            .collect();
        eprintln!("       HISTVALUES = {:?}", values);
        assert_eq!(keys.len(), values.len());

        // SHOTS is a per-shot `char*` list in QDMI; the gRPC result only
        // carries aggregated counts, so the device reports NOTSUPPORTED
        // (it used to return a u64 total, which violated the spec).
        let mut sz = 0usize;
        let ret = get_results(
            job,
            ffi::QDMI_JOB_RESULT_SHOTS,
            0,
            std::ptr::null_mut(),
            &raw mut sz,
        );
        assert_eq!(ret, ffi::QDMI_ERROR_NOTSUPPORTED);
        let total_shots: u64 = values.iter().sum();
        eprintln!("       total shots = {total_shots}");
        assert_eq!(total_shots, 512);
        // Too-small buffer → INVALIDARGUMENT (QDMI spec), nothing written.
        let mut one = [0u8; 1];
        let ret = get_results(
            job,
            ffi::QDMI_JOB_RESULT_HISTVALUES,
            one.len(),
            one.as_mut_ptr().cast(),
            std::ptr::null_mut(),
        );
        assert_eq!(ret, ffi::QDMI_ERROR_INVALIDARGUMENT);
        assert_eq!(one, [0]);

        // Verify Bell state: should be ~50/50 |00⟩ and |11⟩
        eprintln!("       Histogram:");
        for (k, v) in keys.iter().zip(&values) {
            let pct = *v as f64 / total_shots as f64 * 100.0;
            eprintln!("         |{k}⟩ = {v} ({pct:.1}%)");
        }
        let bell_counts: u64 = keys
            .iter()
            .zip(&values)
            .filter(|(k, _)| **k == "00" || **k == "11")
            .map(|(_, v)| *v)
            .sum();
        let bell_frac = bell_counts as f64 / total_shots as f64;
        eprintln!("       Bell fidelity: {:.1}%", bell_frac * 100.0);
        assert!(bell_frac > 0.95, "Bell fidelity too low: {bell_frac:.3}");

        // ── Function 17: job_query_property ──────────────────────────
        eprintln!("[17/18] job_query_property");
        let job_id = query_string(|sz, val, szr| {
            ARVAK_QDMI_device_job_query_property(
                job,
                ffi::QDMI_DEVICE_JOB_PROPERTY_ID,
                sz,
                val,
                szr,
            )
        });
        eprintln!("       ID = {job_id}");
        assert!(!job_id.is_empty());
        let job_shots = query_usize(|sz, val, szr| {
            ARVAK_QDMI_device_job_query_property(
                job,
                ffi::QDMI_DEVICE_JOB_PROPERTY_SHOTSNUM,
                sz,
                val,
                szr,
            )
        });
        assert_eq!(job_shots, 512);

        // A submitted job is immutable.
        let ret = set_qasm3(job, qasm);
        assert_eq!(ret, ffi::QDMI_ERROR_BADSTATE);

        #[cfg(not(feature = "qdmi-v1-3"))]
        {
            eprintln!("[1.4] program index, program status, retrieve by ID");
            let ret = ARVAK_QDMI_device_job_get_results(
                job,
                1,
                ffi::QDMI_JOB_RESULT_HISTVALUES,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert_eq!(ret, ffi::QDMI_ERROR_OUTOFRANGE);

            let mut prog_status: c_int = -1;
            let ret = ARVAK_QDMI_device_job_get_program_status(job, 0, &raw mut prog_status);
            assert_eq!(ret, ffi::QDMI_SUCCESS);
            assert_eq!(prog_status, ffi::QDMI_JOB_STATUS_DONE);

            // Re-attach to the finished job through a fresh handle.
            let c_id = std::ffi::CString::new(job_id.clone()).unwrap();
            let mut job3: *mut c_void = std::ptr::null_mut();
            let ret = ARVAK_QDMI_device_session_retrieve_device_job_by_id(
                session,
                c_id.as_ptr(),
                &raw mut job3,
            );
            assert_eq!(ret, ffi::QDMI_SUCCESS);
            let vals3 = query_bytes(|sz, val, szr| {
                get_results(job3, ffi::QDMI_JOB_RESULT_HISTVALUES, sz, val, szr)
            });
            let total3: u64 = vals3
                .chunks_exact(8)
                .map(|c| u64::from_ne_bytes(c.try_into().unwrap()))
                .sum();
            assert_eq!(total3, 512);
            // The original program is not recoverable from a retrieved job.
            let ret = ARVAK_QDMI_device_job_get_program(
                job3,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            assert_eq!(ret, ffi::QDMI_ERROR_NOTSUPPORTED);
            // ...and it cannot be resubmitted.
            assert_eq!(ARVAK_QDMI_device_job_submit(job3), ffi::QDMI_ERROR_BADSTATE);
            ARVAK_QDMI_device_job_free(job3);

            let unknown = c"00000000-0000-0000-0000-000000000000";
            let ret = ARVAK_QDMI_device_session_retrieve_device_job_by_id(
                session,
                unknown.as_ptr(),
                &raw mut job3,
            );
            eprintln!("       retrieve unknown ID → {ret}");
            assert_eq!(ret, ffi::QDMI_ERROR_NOTFOUND);
        }

        // ── Function 15: job_cancel (test with a second job) ─────────
        eprintln!("[15/18] job_cancel");
        let mut job2: *mut c_void = std::ptr::null_mut();
        let ret = ARVAK_QDMI_device_session_create_device_job(session, &raw mut job2);
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // Cancel before submit — should succeed silently
        let ret = ARVAK_QDMI_device_job_cancel(job2);
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // Submit and then cancel
        let ret = set_qasm3(job2, qasm);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        let ret = ARVAK_QDMI_device_job_submit(job2);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        let ret = ARVAK_QDMI_device_job_cancel(job2);
        // Cancel may succeed or fail (job may have completed already)
        eprintln!("       cancel after submit: ret={ret}");
        assert!(ret == ffi::QDMI_SUCCESS || ret == ffi::QDMI_ERROR_FATAL);

        // ── Function 18: job_free ────────────────────────────────────
        eprintln!("[18/18] job_free");
        // `void` per the QDMI spec; freeing twice or a null handle is a no-op.
        ARVAK_QDMI_device_job_free(job);
        ARVAK_QDMI_device_job_free(job2);
        ARVAK_QDMI_device_job_free(job2);
        ARVAK_QDMI_device_job_free(std::ptr::null_mut());
        // A freed job handle is rejected, not dereferenced.
        let mut st: c_int = 0;
        assert_eq!(
            ARVAK_QDMI_device_job_check(job, &raw mut st),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );

        // ── Function 6: session_free ─────────────────────────────────
        eprintln!("[6/18] session_free");
        ARVAK_QDMI_device_session_free(session);
        ARVAK_QDMI_device_session_free(std::ptr::null_mut());

        // ── Function 2: device_finalize ──────────────────────────────
        eprintln!("[2/18] device_finalize");
        let ret = ARVAK_QDMI_device_finalize();
        assert_eq!(ret, ffi::QDMI_SUCCESS);

        // After finalize, all functions should return BADSTATE
        let ret = ARVAK_QDMI_device_session_alloc(&raw mut session);
        assert_eq!(ret, ffi::QDMI_ERROR_BADSTATE);

        // A new lifecycle after finalize works again (used to stay dead).
        assert_eq!(ARVAK_QDMI_device_initialize(), ffi::QDMI_SUCCESS);
        let ret = ARVAK_QDMI_device_session_alloc(&raw mut session);
        assert_eq!(ret, ffi::QDMI_SUCCESS);
        ARVAK_QDMI_device_session_free(session);
        assert_eq!(ARVAK_QDMI_device_finalize(), ffi::QDMI_SUCCESS);

        eprintln!("\n=== ALL QDMI DEVICE FUNCTIONS TESTED SUCCESSFULLY ===");
    }
}
