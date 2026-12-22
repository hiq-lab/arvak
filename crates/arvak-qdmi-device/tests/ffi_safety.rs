// SPDX-License-Identifier: Apache-2.0
//! FFI-boundary safety and QDMI spec conformance of the Arvak device library
//! without a gRPC server: null pointers, unknown / freed handles, invalid
//! enum values, session state machine, buffer negotiation, lifecycle and
//! concurrent use. Everything here must return a QDMI status code — never
//! crash, hang or write through a null pointer.
//!
//! One sequential test, because the library has process-global state and
//! the test finalizes and re-initializes it.

#![allow(unsafe_code, unsafe_op_in_unsafe_fn)]

use std::ffi::{c_int, c_void};
use std::ptr::{null, null_mut};

use arvak_qdmi::ffi;
use arvak_qdmi_device::*;

const BOGUS: *mut c_void = 0xdead_beef as *mut c_void;

unsafe fn alloc_session() -> *mut c_void {
    let mut s: *mut c_void = null_mut();
    assert_eq!(
        ARVAK_QDMI_device_session_alloc(&raw mut s),
        ffi::QDMI_SUCCESS
    );
    assert!(!s.is_null());
    s
}

unsafe fn set_param(s: *mut c_void, p: c_int, v: &[u8]) -> c_int {
    ARVAK_QDMI_device_session_set_parameter(s, p, v.len(), v.as_ptr().cast())
}

unsafe fn query_dev(s: *mut c_void, prop: c_int) -> c_int {
    let mut sz = 0usize;
    ARVAK_QDMI_device_session_query_device_property(s, prop, 0, null_mut(), &raw mut sz)
}

#[cfg(feature = "qdmi-v1-3")]
unsafe fn get_results(job: *mut c_void, result: c_int) -> c_int {
    ARVAK_QDMI_device_job_get_results(job, result, 0, null_mut(), null_mut())
}
#[cfg(not(feature = "qdmi-v1-3"))]
unsafe fn get_results(job: *mut c_void, result: c_int) -> c_int {
    ARVAK_QDMI_device_job_get_results(job, 0, result, 0, null_mut(), null_mut())
}

#[test]
#[allow(clippy::too_many_lines)]
fn ffi_boundary_is_safe_without_server() {
    unsafe {
        // -- Before initialize ------------------------------------------------
        // (Only meaningful on the first run in this process.)
        let mut s: *mut c_void = null_mut();
        assert_eq!(
            ARVAK_QDMI_device_session_alloc(&raw mut s),
            ffi::QDMI_ERROR_BADSTATE
        );

        assert_eq!(ARVAK_QDMI_device_initialize(), ffi::QDMI_SUCCESS);
        assert_eq!(
            ARVAK_QDMI_device_initialize(),
            ffi::QDMI_SUCCESS,
            "repeat init tolerated"
        );

        // -- session_alloc ----------------------------------------------------
        assert_eq!(
            ARVAK_QDMI_device_session_alloc(null_mut()),
            ffi::QDMI_ERROR_INVALIDARGUMENT,
            "null out-pointer must be rejected, not written"
        );
        let session = alloc_session();

        // -- session_set_parameter -------------------------------------------
        for bad in [
            ffi::QDMI_DEVICE_SESSION_PARAMETER_MAX,
            99,
            -1,
            ffi::QDMI_CUSTOM5 + 1,
        ] {
            assert_eq!(
                set_param(session, bad, b"x\0"),
                ffi::QDMI_ERROR_INVALIDARGUMENT,
                "{bad}"
            );
        }
        for unsupported in [
            ffi::QDMI_DEVICE_SESSION_PARAMETER_AUTHFILE,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_PASSWORD,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_CHILDDEVICE,
            ffi::QDMI_CUSTOM1,
        ] {
            assert_eq!(
                set_param(session, unsupported, b"x\0"),
                ffi::QDMI_ERROR_NOTSUPPORTED,
                "{unsupported}"
            );
            // Support check (value = NULL) agrees.
            assert_eq!(
                ARVAK_QDMI_device_session_set_parameter(session, unsupported, 0, null()),
                ffi::QDMI_ERROR_NOTSUPPORTED
            );
        }
        // Support check for supported parameters.
        for p in [
            ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN,
        ] {
            assert_eq!(
                ARVAK_QDMI_device_session_set_parameter(session, p, 0, null()),
                ffi::QDMI_SUCCESS
            );
        }
        // Non-null value with size 0.
        assert_eq!(
            ARVAK_QDMI_device_session_set_parameter(
                session,
                ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN,
                0,
                b"x".as_ptr().cast()
            ),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        // Null / unknown session handles.
        assert_eq!(
            set_param(null_mut(), ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN, b"t\0"),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            set_param(BOGUS, ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN, b"t\0"),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        // Invalid UTF-8 value.
        assert_eq!(
            set_param(
                session,
                ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN,
                &[0xff, 0xfe]
            ),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        // Unreachable server for the init below.
        assert_eq!(
            set_param(
                session,
                ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL,
                b"http://127.0.0.1:1\0"
            ),
            ffi::QDMI_SUCCESS
        );

        // -- Queries and jobs before session_init → BADSTATE -------------------
        assert_eq!(
            query_dev(session, ffi::QDMI_DEVICE_PROPERTY_NAME),
            ffi::QDMI_ERROR_BADSTATE
        );
        let mut job: *mut c_void = null_mut();
        assert_eq!(
            ARVAK_QDMI_device_session_create_device_job(session, &raw mut job),
            ffi::QDMI_ERROR_BADSTATE
        );
        assert!(job.is_null());
        assert_eq!(
            ARVAK_QDMI_device_session_create_device_job(session, null_mut()),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        // Invalid arguments are reported before the session state.
        assert_eq!(query_dev(null_mut(), 0), ffi::QDMI_ERROR_INVALIDARGUMENT);
        assert_eq!(query_dev(BOGUS, 0), ffi::QDMI_ERROR_INVALIDARGUMENT);
        assert_eq!(query_dev(session, 1000), ffi::QDMI_ERROR_INVALIDARGUMENT);
        let mut sz = 0usize;
        assert_eq!(
            ARVAK_QDMI_device_session_query_site_property(
                session,
                null_mut(),
                ffi::QDMI_SITE_PROPERTY_INDEX,
                0,
                null_mut(),
                &raw mut sz
            ),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_session_query_operation_property(
                session,
                null_mut(),
                0,
                null(),
                0,
                null(),
                ffi::QDMI_OPERATION_PROPERTY_NAME,
                0,
                null_mut(),
                &raw mut sz
            ),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );

        // -- session_init against an unreachable server ------------------------
        assert_eq!(
            ARVAK_QDMI_device_session_init(session),
            ffi::QDMI_ERROR_FATAL
        );
        assert_eq!(
            ARVAK_QDMI_device_session_init(null_mut()),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_session_init(BOGUS),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        // Still uninitialized → still BADSTATE.
        assert_eq!(
            query_dev(session, ffi::QDMI_DEVICE_PROPERTY_NAME),
            ffi::QDMI_ERROR_BADSTATE
        );

        // -- Job functions on null / unknown handles ---------------------------
        let mut status: c_int = -1;
        assert_eq!(
            ARVAK_QDMI_device_job_check(BOGUS, null_mut()),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_check(BOGUS, &raw mut status),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_check(null_mut(), &raw mut status),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(status, -1, "status must not be written on error");
        assert_eq!(
            ARVAK_QDMI_device_job_wait(BOGUS, 1),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_wait(null_mut(), 0),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_submit(BOGUS),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_cancel(BOGUS),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            get_results(BOGUS, ffi::QDMI_JOB_RESULT_HISTKEYS),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(get_results(BOGUS, 1000), ffi::QDMI_ERROR_INVALIDARGUMENT);
        assert_eq!(
            get_results(BOGUS, ffi::QDMI_JOB_RESULT_SHOTS),
            ffi::QDMI_ERROR_NOTSUPPORTED
        );
        let shots = 10usize;
        assert_eq!(
            ARVAK_QDMI_device_job_set_parameter(
                BOGUS,
                ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM,
                8,
                (&raw const shots).cast()
            ),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_set_parameter(BOGUS, 1000, 0, null()),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        assert_eq!(
            ARVAK_QDMI_device_job_query_property(BOGUS, 1000, 0, null_mut(), null_mut()),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        #[cfg(not(feature = "qdmi-v1-3"))]
        {
            let p = b"OPENQASM 3;\0";
            let sizes = [p.len()];
            let progs = [p.as_ptr().cast::<c_void>()];
            assert_eq!(
                ARVAK_QDMI_device_job_set_programs(BOGUS, 1, 0, sizes.as_ptr(), progs.as_ptr()),
                ffi::QDMI_ERROR_INVALIDARGUMENT,
                "count 0"
            );
            assert_eq!(
                ARVAK_QDMI_device_job_set_programs(BOGUS, 1000, 1, sizes.as_ptr(), progs.as_ptr()),
                ffi::QDMI_ERROR_INVALIDARGUMENT,
                "invalid format"
            );
            assert_eq!(
                ARVAK_QDMI_device_job_get_program_status(BOGUS, 0, null_mut()),
                ffi::QDMI_ERROR_INVALIDARGUMENT
            );
            let mut out: *mut c_void = null_mut();
            assert_eq!(
                ARVAK_QDMI_device_session_retrieve_device_job_by_id(session, null(), &raw mut out),
                ffi::QDMI_ERROR_INVALIDARGUMENT
            );
            assert_eq!(
                ARVAK_QDMI_device_session_retrieve_device_job_by_id(
                    session,
                    c"id".as_ptr(),
                    null_mut()
                ),
                ffi::QDMI_ERROR_INVALIDARGUMENT
            );
            assert_eq!(
                ARVAK_QDMI_device_session_retrieve_device_job_by_id(
                    session,
                    c"".as_ptr(),
                    &raw mut out
                ),
                ffi::QDMI_ERROR_INVALIDARGUMENT
            );
        }
        // `void` frees tolerate null, unknown and double frees.
        ARVAK_QDMI_device_job_free(null_mut());
        ARVAK_QDMI_device_job_free(BOGUS);
        ARVAK_QDMI_device_session_free(null_mut());
        ARVAK_QDMI_device_session_free(BOGUS);

        // -- Concurrent session churn from many threads ------------------------
        let workers: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    for _ in 0..200 {
                        let s = alloc_session();
                        assert_eq!(
                            set_param(s, ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN, b"tok\0"),
                            ffi::QDMI_SUCCESS
                        );
                        assert_eq!(query_dev(s, 0), ffi::QDMI_ERROR_BADSTATE);
                        ARVAK_QDMI_device_session_free(s);
                        // Freed handle is now unknown.
                        assert_eq!(
                            set_param(s, ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN, b"t\0"),
                            ffi::QDMI_ERROR_INVALIDARGUMENT
                        );
                    }
                })
            })
            .collect();
        for w in workers {
            w.join().expect("worker panicked");
        }

        // -- Lifecycle: finalize, reject, re-initialize ------------------------
        assert_eq!(ARVAK_QDMI_device_finalize(), ffi::QDMI_SUCCESS);
        assert_eq!(ARVAK_QDMI_device_finalize(), ffi::QDMI_ERROR_BADSTATE);
        assert_eq!(
            set_param(session, ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN, b"t\0"),
            ffi::QDMI_ERROR_BADSTATE
        );
        assert_eq!(ARVAK_QDMI_device_initialize(), ffi::QDMI_SUCCESS);
        // Sessions of the previous lifecycle are gone.
        assert_eq!(
            set_param(session, ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN, b"t\0"),
            ffi::QDMI_ERROR_INVALIDARGUMENT
        );
        let fresh = alloc_session();
        ARVAK_QDMI_device_session_free(fresh);
        assert_eq!(ARVAK_QDMI_device_finalize(), ffi::QDMI_SUCCESS);
    }
}

#[test]
fn gate_arity_table() {
    assert_eq!(gate_arity("h"), Some((1, 0)));
    assert_eq!(gate_arity("rz"), Some((1, 1)));
    assert_eq!(gate_arity("prx"), Some((1, 2)));
    assert_eq!(gate_arity("u"), Some((1, 3)));
    for g in ["cx", "cy", "cz", "ch", "swap", "iswap", "ecr"] {
        assert_eq!(gate_arity(g), Some((2, 0)), "{g}");
    }
    for g in ["crx", "cry", "crz", "cp", "rxx", "ryy", "rzz"] {
        assert_eq!(gate_arity(g), Some((2, 1)), "{g}");
    }
    assert_eq!(gate_arity("ccx"), Some((3, 0)));
    assert_eq!(gate_arity("cswap"), Some((3, 0)));
    assert_eq!(gate_arity("frobnicate"), None);
}
