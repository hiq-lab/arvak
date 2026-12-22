// SPDX-License-Identifier: Apache-2.0
#![allow(unsafe_op_in_unsafe_fn, clippy::missing_safety_doc)]
//! QDMI device library exposing Arvak as a composite quantum device.
//!
//! This crate produces `libqdmi_arvak.so` (or `.dylib` on macOS). When loaded
//! by a QDMI driver (e.g. MQT Core), it connects to a remote Arvak server via
//! gRPC and exposes Arvak's 13 backend adapters through the standard QDMI
//! device interface.
//!
//! All functions use the `ARVAK_` prefix for QDMI name-shifting.
//!
//! # QDMI ABI
//!
//! By default the library implements the **QDMI 1.4** device interface: 22
//! functions, programs via `ARVAK_QDMI_device_job_set_programs`, and
//! `get_results` with a program index. Building with the `qdmi-v1-3` feature
//! produces the legacy **QDMI 1.2/1.3** interface (18 functions, programs via
//! the `PROGRAMFORMAT`/`PROGRAM` job parameters) for older drivers. The 1.4-only
//! symbols are not exported in that build, so loaders that detect the ABI by
//! `set_programs` (MQT Core, `arvak-qdmi`) pick the right path.
//!
//! # Configuration
//!
//! The server URL is determined in order of precedence:
//! 1. `session_set_parameter(BASEURL, "https://...")` (per-session)
//! 2. `ARVAK_QDMI_URL` environment variable
//! 3. Default: `https://arvak.io/qdmi`

mod job;
mod session;
mod state;

#[cfg(not(feature = "qdmi-v1-3"))]
use std::ffi::c_char;
use std::ffi::{CStr, c_int, c_void};
use std::slice;

use arvak_grpc::proto::{
    CancelJobRequest, CircuitPayload, GetJobResultRequest, GetJobStatusRequest, JobState,
    SubmitJobRequest, circuit_payload,
};
use arvak_qdmi::ffi;
use tonic::Request;

// ---------------------------------------------------------------------------
// Helper: catch panics at the FFI boundary
// ---------------------------------------------------------------------------

macro_rules! qdmi_guard {
    ($body:expr) => {
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body)) {
            Ok(code) => code,
            Err(_) => ffi::QDMI_ERROR_FATAL,
        }
    };
}

/// Like `qdmi_guard!` for the `void` functions (`session_free`, `job_free`).
macro_rules! qdmi_guard_void {
    ($body:expr) => {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| $body));
    };
}

/// The QDMI version this build implements (`QDMI_DEVICE_PROPERTY_LIBRARYVERSION`).
#[cfg(not(feature = "qdmi-v1-3"))]
const QDMI_LIBRARY_VERSION: &[u8] = b"1.4.0\0";
#[cfg(feature = "qdmi-v1-3")]
const QDMI_LIBRARY_VERSION: &[u8] = b"1.3.2\0";

/// Device version (`QDMI_DEVICE_PROPERTY_VERSION`): the crate version.
const DEVICE_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "\0");

/// Operation handles start here so they never collide with site handles.
const OPERATION_HANDLE_BASE: usize = 0x1000;

/// `(qubits, parameters)` of a gate by its OpenQASM / Arvak name.
///
/// The gRPC `BackendInfo` only carries a flat gate-name list, so the arity
/// is derived from the name. Unknown names report `None` (→ NOTSUPPORTED)
/// instead of a guess.
pub fn gate_arity(name: &str) -> Option<(usize, usize)> {
    Some(match name {
        "id" | "i" | "x" | "y" | "z" | "h" | "s" | "sdg" | "t" | "tdg" | "sx" | "sxdg"
        | "measure" | "reset" => (1, 0),
        "rx" | "ry" | "rz" | "p" | "u1" | "phase" => (1, 1),
        "prx" | "r" | "u2" => (1, 2),
        "u" | "u3" => (1, 3),
        "cx" | "cnot" | "cy" | "cz" | "ch" | "swap" | "iswap" | "ecr" | "dcx" | "cs" | "csdg"
        | "csx" => (2, 0),
        "crx" | "cry" | "crz" | "cp" | "cu1" | "rxx" | "ryy" | "rzz" | "rzx" | "xx" => (2, 1),
        "xx_plus_yy" | "xx_minus_yy" => (2, 2),
        "cu3" => (2, 3),
        "cu" => (2, 4),
        "ccx" | "toffoli" | "cswap" | "fredkin" | "ccz" | "rccx" => (3, 0),
        _ => return None,
    })
}

// ---------------------------------------------------------------------------
// Two-phase query helper
// ---------------------------------------------------------------------------

/// Handle the two-phase buffer query pattern (QDMI spec):
///
/// - `size_ret`, if non-null, always receives the size of the value;
/// - `value == NULL` is a size probe;
/// - a non-null `value` with `size` smaller than the value is
///   `QDMI_ERROR_INVALIDARGUMENT` and nothing is written.
unsafe fn write_query_result(
    data: &[u8],
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    if !size_ret.is_null() {
        *size_ret = data.len();
    }
    if value.is_null() {
        return ffi::QDMI_SUCCESS;
    }
    if size < data.len() {
        return ffi::QDMI_ERROR_INVALIDARGUMENT;
    }
    std::ptr::copy_nonoverlapping(data.as_ptr(), value.cast::<u8>(), data.len());
    ffi::QDMI_SUCCESS
}

/// Bytes of a slice of plain values (handles, ints) for a query result.
fn as_bytes<T: Copy>(values: &[T]) -> &[u8] {
    // SAFETY: `T` is a plain `Copy` value type (pointers / integers); viewing
    // its storage as bytes is sound for the slice's lifetime.
    unsafe { slice::from_raw_parts(values.as_ptr().cast::<u8>(), std::mem::size_of_val(values)) }
}

/// Look up an *initialized* session: unknown handle → INVALIDARGUMENT,
/// not yet `session_init`-ed → BADSTATE (QDMI: queries and jobs "may only be
/// called after the session has been initialized").
fn initialized_session(
    sessions: &std::collections::HashMap<usize, session::ArvakSession>,
    handle: *mut c_void,
) -> Result<&session::ArvakSession, c_int> {
    let id = state::handle_to_id(handle).ok_or(ffi::QDMI_ERROR_INVALIDARGUMENT)?;
    let sess = sessions.get(&id).ok_or(ffi::QDMI_ERROR_INVALIDARGUMENT)?;
    if sess.client.is_none() {
        return Err(ffi::QDMI_ERROR_BADSTATE);
    }
    Ok(sess)
}

// ===========================================================================
// Device lifecycle
// ===========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_initialize() -> c_int {
    qdmi_guard!({
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
            )
            .try_init();

        // First initialization, a tolerated repeat call, or a new lifecycle
        // after `finalize` (which used to leave the device dead forever).
        state::initialize();
        tracing::info!("arvak-qdmi-device initialized");
        ffi::QDMI_SUCCESS
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_finalize() -> c_int {
    qdmi_guard!({
        if state::finalize() {
            tracing::info!("arvak-qdmi-device finalized");
            ffi::QDMI_SUCCESS
        } else {
            ffi::QDMI_ERROR_BADSTATE
        }
    })
}

// ===========================================================================
// Session lifecycle
// ===========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_alloc(session_out: *mut *mut c_void) -> c_int {
    qdmi_guard!({
        if session_out.is_null() {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(id) = gs.alloc_session_id() else {
            return ffi::QDMI_ERROR_OUTOFMEM;
        };
        gs.runtime.block_on(async {
            gs.sessions
                .write()
                .await
                .insert(id, session::ArvakSession::new());
        });
        *session_out = state::id_to_handle(id);
        ffi::QDMI_SUCCESS
    })
}

/// Decode a session parameter string: NUL-terminated (spec) or raw UTF-8.
unsafe fn param_string(value: *const c_void, size: usize) -> Option<String> {
    let bytes = slice::from_raw_parts(value.cast::<u8>(), size);
    match CStr::from_bytes_until_nul(bytes) {
        Ok(c) => c.to_str().ok().map(str::to_owned),
        Err(_) => std::str::from_utf8(bytes).ok().map(str::to_owned),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_set_parameter(
    session: *mut c_void,
    param: c_int,
    size: usize,
    value: *const c_void,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(id) = state::handle_to_id(session) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        if ffi::is_invalid_enum_value(param, ffi::QDMI_DEVICE_SESSION_PARAMETER_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        let supported = matches!(
            param,
            ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL | ffi::QDMI_DEVICE_SESSION_PARAMETER_TOKEN
        );
        if !value.is_null() && size == 0 {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            let mut sessions = gs.sessions.write().await;
            let Some(sess) = sessions.get_mut(&id) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            if !supported {
                return ffi::QDMI_ERROR_NOTSUPPORTED;
            }
            if value.is_null() {
                return ffi::QDMI_SUCCESS; // support check only
            }
            if sess.client.is_some() {
                return ffi::QDMI_ERROR_BADSTATE; // already initialized
            }
            let Some(s) = param_string(value, size) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            if param == ffi::QDMI_DEVICE_SESSION_PARAMETER_BASEURL {
                sess.server_url = Some(s);
            } else {
                sess.token = Some(s);
            }
            ffi::QDMI_SUCCESS
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_init(session: *mut c_void) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(id) = state::handle_to_id(session) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            let mut sessions = gs.sessions.write().await;
            let Some(sess) = sessions.get_mut(&id) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            if sess.client.is_some() {
                return ffi::QDMI_ERROR_BADSTATE; // may only be initialized once
            }
            match sess.connect().await {
                Ok(()) => ffi::QDMI_SUCCESS,
                Err(e) => {
                    tracing::error!("session_init failed: {e}");
                    ffi::QDMI_ERROR_FATAL
                }
            }
        })
    })
}

/// `void PREFIX_QDMI_device_session_free(session)` — frees the session and
/// all its jobs. Unknown or null handles are ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_free(session: *mut c_void) {
    qdmi_guard_void!({
        let (Some(gs), Some(id)) = (state::get(), state::handle_to_id(session)) else {
            return;
        };
        gs.runtime.block_on(async {
            gs.sessions.write().await.remove(&id);
            gs.jobs.write().await.retain(|_, j| j.session_id != id);
        });
    });
}

// ===========================================================================
// Property queries
// ===========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_query_device_property(
    session: *mut c_void,
    prop: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        if ffi::is_invalid_enum_value(prop, ffi::QDMI_DEVICE_PROPERTY_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            let sessions = gs.sessions.read().await;
            let sess = match initialized_session(&sessions, session) {
                Ok(s) => s,
                Err(code) => return code,
            };
            let num_qubits = sess
                .active_backend
                .as_ref()
                .map_or(0usize, |b| b.max_qubits as usize);

            match prop {
                ffi::QDMI_DEVICE_PROPERTY_NAME => {
                    write_query_result(b"arvak\0", size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_VERSION => {
                    write_query_result(DEVICE_VERSION.as_bytes(), size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_LIBRARYVERSION => {
                    write_query_result(QDMI_LIBRARY_VERSION, size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_STATUS => {
                    let status: c_int = if sess.active_backend.is_some() {
                        ffi::QDMI_DEVICE_STATUS_IDLE
                    } else {
                        ffi::QDMI_DEVICE_STATUS_OFFLINE
                    };
                    write_query_result(&status.to_ne_bytes(), size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM => {
                    write_query_result(&num_qubits.to_ne_bytes(), size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_SITES => {
                    // Opaque site handles: 1-based IDs as pointers.
                    let handles: Vec<*mut c_void> =
                        (1..=num_qubits).map(state::id_to_handle).collect();
                    write_query_result(as_bytes(&handles), size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_OPERATIONS => {
                    let gates = sess
                        .active_backend
                        .as_ref()
                        .map_or(&[][..], |b| &b.supported_gates);
                    let handles: Vec<*mut c_void> = (0..gates.len())
                        .map(|i| state::id_to_handle(OPERATION_HANDLE_BASE + i))
                        .collect();
                    write_query_result(as_bytes(&handles), size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_COUPLINGMAP => {
                    let topo_json = sess
                        .active_backend
                        .as_ref()
                        .map_or("", |b| &b.topology_json);
                    // {"kind":"...", "edges":[[0,1],...]} or a bare edge list.
                    let edges: Vec<Vec<usize>> =
                        serde_json::from_str::<serde_json::Value>(topo_json)
                            .ok()
                            .and_then(|v| {
                                let arr = v.get("edges").unwrap_or(&v);
                                serde_json::from_value(arr.clone()).ok()
                            })
                            .unwrap_or_default();
                    let mut handles: Vec<*mut c_void> = Vec::new();
                    for edge in &edges {
                        // Only edges between reported sites (1-based handles).
                        if let [a, b] = edge[..] {
                            if a < num_qubits && b < num_qubits {
                                handles.push(state::id_to_handle(a + 1));
                                handles.push(state::id_to_handle(b + 1));
                            }
                        }
                    }
                    if handles.is_empty() {
                        // QDMI: no coupling map means all-to-all.
                        return ffi::QDMI_ERROR_NOTSUPPORTED;
                    }
                    write_query_result(as_bytes(&handles), size, value, size_ret)
                }
                ffi::QDMI_DEVICE_PROPERTY_SUPPORTEDPROGRAMFORMATS => {
                    let formats: [c_int; 1] = [ffi::QDMI_PROGRAM_FORMAT_QASM3];
                    write_query_result(as_bytes(&formats), size, value, size_ret)
                }
                _ => ffi::QDMI_ERROR_NOTSUPPORTED,
            }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_query_site_property(
    session: *mut c_void,
    site: *mut c_void,
    prop: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        if site.is_null() || ffi::is_invalid_enum_value(prop, ffi::QDMI_SITE_PROPERTY_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            let sessions = gs.sessions.read().await;
            let sess = match initialized_session(&sessions, session) {
                Ok(s) => s,
                Err(code) => return code,
            };
            let num_qubits = sess
                .active_backend
                .as_ref()
                .map_or(0usize, |b| b.max_qubits as usize);
            // 1-based handle → 0-based index; anything else is not our site.
            let site_idx = (site as usize) - 1;
            if site_idx >= num_qubits {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }

            match prop {
                ffi::QDMI_SITE_PROPERTY_INDEX => {
                    write_query_result(&site_idx.to_ne_bytes(), size, value, size_ret)
                }
                ffi::QDMI_SITE_PROPERTY_NAME => {
                    let name = format!("q{site_idx}\0");
                    write_query_result(name.as_bytes(), size, value, size_ret)
                }
                _ => ffi::QDMI_ERROR_NOTSUPPORTED,
            }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_query_operation_property(
    session: *mut c_void,
    operation: *mut c_void,
    _num_sites: usize,
    _sites: *const *mut c_void,
    _num_params: usize,
    _params: *const f64,
    prop: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        if operation.is_null() || ffi::is_invalid_enum_value(prop, ffi::QDMI_OPERATION_PROPERTY_MAX)
        {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            let sessions = gs.sessions.read().await;
            let sess = match initialized_session(&sessions, session) {
                Ok(s) => s,
                Err(code) => return code,
            };
            let gates = sess
                .active_backend
                .as_ref()
                .map_or(&[][..], |b| &b.supported_gates);
            let Some(gate_name) = (operation as usize)
                .checked_sub(OPERATION_HANDLE_BASE)
                .and_then(|i| gates.get(i))
            else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT; // not one of our handles
            };
            let arity = gate_arity(gate_name);

            match (prop, arity) {
                (ffi::QDMI_OPERATION_PROPERTY_NAME, _) => {
                    let name = format!("{gate_name}\0");
                    write_query_result(name.as_bytes(), size, value, size_ret)
                }
                (ffi::QDMI_OPERATION_PROPERTY_QUBITSNUM, Some((qubits, _))) => {
                    write_query_result(&qubits.to_ne_bytes(), size, value, size_ret)
                }
                (ffi::QDMI_OPERATION_PROPERTY_PARAMETERSNUM, Some((_, params))) => {
                    write_query_result(&params.to_ne_bytes(), size, value, size_ret)
                }
                _ => ffi::QDMI_ERROR_NOTSUPPORTED,
            }
        })
    })
}

// ===========================================================================
// Job interface
// ===========================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_create_device_job(
    session: *mut c_void,
    job_out: *mut *mut c_void,
) -> c_int {
    qdmi_guard!({
        if job_out.is_null() {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(sess_id) = state::handle_to_id(session) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            if let Err(code) = initialized_session(&*gs.sessions.read().await, session) {
                return code;
            }
            let Some(job_id) = gs.alloc_job_id() else {
                return ffi::QDMI_ERROR_OUTOFMEM;
            };
            gs.jobs
                .write()
                .await
                .insert(job_id, job::ArvakJob::new(sess_id));
            *job_out = state::id_to_handle(job_id);
            ffi::QDMI_SUCCESS
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_set_parameter(
    job_handle: *mut c_void,
    param: c_int,
    size: usize,
    value: *const c_void,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        if ffi::is_invalid_enum_value(param, ffi::QDMI_DEVICE_JOB_PARAMETER_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        if !value.is_null() && size == 0 {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            let mut jobs = gs.jobs.write().await;
            let Some(job) = jobs.get_mut(&jid) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };

            // `value == NULL`: support check only (QDMI spec).
            if value.is_null() {
                return match param {
                    ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM => ffi::QDMI_SUCCESS,
                    #[cfg(feature = "qdmi-v1-3")]
                    ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAMFORMAT
                    | ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAM => ffi::QDMI_SUCCESS,
                    _ => ffi::QDMI_ERROR_NOTSUPPORTED,
                };
            }

            if job.retrieved || job.grpc_job_id.is_some() {
                return ffi::QDMI_ERROR_BADSTATE;
            }

            match param {
                #[cfg(feature = "qdmi-v1-3")]
                ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAMFORMAT => {
                    // Recorded but not enforced: 1.3 clients historically
                    // sent QASM3 text regardless of the declared format.
                    if !value.is_null() && size >= std::mem::size_of::<c_int>() {
                        job.format = Some(value.cast::<c_int>().read_unaligned());
                    }
                    ffi::QDMI_SUCCESS
                }
                #[cfg(feature = "qdmi-v1-3")]
                ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAM => {
                    if value.is_null() || size == 0 {
                        return ffi::QDMI_ERROR_INVALIDARGUMENT;
                    }
                    let bytes = slice::from_raw_parts(value.cast::<u8>(), size);
                    let program = CStr::from_bytes_until_nul(bytes).map_or_else(
                        |_| String::from_utf8_lossy(bytes).into_owned(),
                        |c| c.to_string_lossy().into_owned(),
                    );
                    job.program = Some(program);
                    ffi::QDMI_SUCCESS
                }
                // Removed in QDMI 1.4; the values stay reserved.
                #[cfg(not(feature = "qdmi-v1-3"))]
                ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAMFORMAT
                | ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAM => ffi::QDMI_ERROR_NOTSUPPORTED,
                ffi::QDMI_DEVICE_JOB_PARAMETER_SHOTSNUM => match read_shots(value, size) {
                    Some(shots) if shots > 0 => {
                        job.shots = u32::try_from(shots).unwrap_or(u32::MAX);
                        ffi::QDMI_SUCCESS
                    }
                    _ => ffi::QDMI_ERROR_INVALIDARGUMENT,
                },
                // Valid (custom) parameters this device does not implement.
                _ => ffi::QDMI_ERROR_NOTSUPPORTED,
            }
        })
    })
}

/// Read the `SHOTSNUM` value: `size_t` per the QDMI spec. Older Arvak
/// clients passed a C `int`, so a 4-byte value is accepted as well.
unsafe fn read_shots(value: *const c_void, size: usize) -> Option<u64> {
    if value.is_null() {
        return None;
    }
    if size == std::mem::size_of::<usize>() {
        u64::try_from(value.cast::<usize>().read_unaligned()).ok()
    } else if size == std::mem::size_of::<c_int>() {
        u64::try_from(value.cast::<c_int>().read_unaligned()).ok()
    } else {
        None
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_submit(job_handle: *mut c_void) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            // Read job data
            let (sess_id, program, shots, backend_id) = {
                let jobs = gs.jobs.read().await;
                let Some(job) = jobs.get(&jid) else {
                    return ffi::QDMI_ERROR_INVALIDARGUMENT;
                };
                if job.retrieved || job.grpc_job_id.is_some() {
                    return ffi::QDMI_ERROR_BADSTATE;
                }
                let Some(program) = job.program.clone() else {
                    tracing::error!("job_submit: no program set");
                    return ffi::QDMI_ERROR_BADSTATE;
                };
                let sessions = gs.sessions.read().await;
                let backend_id = sessions
                    .get(&job.session_id)
                    .map_or("simulator".into(), |s| s.backend_id.clone());
                (job.session_id, program, job.shots, backend_id)
            };

            // Submit via gRPC
            let mut sessions = gs.sessions.write().await;
            let Some(sess) = sessions.get_mut(&sess_id) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            let Ok(client) = sess.client_mut() else {
                return ffi::QDMI_ERROR_BADSTATE;
            };

            let req = Request::new(SubmitJobRequest {
                circuit: Some(CircuitPayload {
                    format: Some(circuit_payload::Format::Qasm3(program)),
                }),
                backend_id,
                shots,
                optimization_level: 1,
            });

            match client.submit_job(req).await {
                Ok(resp) => {
                    let grpc_id = resp.into_inner().job_id;
                    tracing::info!("submitted job {jid} → gRPC {grpc_id}");
                    drop(sessions);
                    gs.jobs.write().await.get_mut(&jid).unwrap().grpc_job_id = Some(grpc_id);
                    ffi::QDMI_SUCCESS
                }
                Err(e) => {
                    tracing::error!("job_submit gRPC error: {e}");
                    ffi::QDMI_ERROR_FATAL
                }
            }
        })
    })
}

/// Async helper: check job status via gRPC without calling `block_on`.
/// Used by both `job_check` and `job_wait` to avoid nested runtime panics.
async unsafe fn check_job_status_async(
    gs: &state::GlobalState,
    job_handle: *mut c_void,
    status_out: *mut c_int,
) -> c_int {
    let Some(jid) = state::handle_to_id(job_handle) else {
        return ffi::QDMI_ERROR_INVALIDARGUMENT;
    };

    let (sess_id, grpc_id) = {
        let jobs = gs.jobs.read().await;
        let Some(job) = jobs.get(&jid) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        let Some(grpc_id) = job.grpc_job_id.clone() else {
            *status_out = ffi::QDMI_JOB_STATUS_CREATED;
            return ffi::QDMI_SUCCESS;
        };
        (job.session_id, grpc_id)
    };

    let mut sessions = gs.sessions.write().await;
    let Some(sess) = sessions.get_mut(&sess_id) else {
        return ffi::QDMI_ERROR_INVALIDARGUMENT;
    };
    let Ok(client) = sess.client_mut() else {
        return ffi::QDMI_ERROR_BADSTATE;
    };

    match client
        .get_job_status(Request::new(GetJobStatusRequest { job_id: grpc_id }))
        .await
    {
        Ok(resp) => {
            let job_state = resp.into_inner().job.map_or(JobState::Unspecified, |j| {
                JobState::try_from(j.state).unwrap_or(JobState::Unspecified)
            });
            *status_out = match job_state {
                JobState::Queued => ffi::QDMI_JOB_STATUS_QUEUED,
                JobState::Running => ffi::QDMI_JOB_STATUS_RUNNING,
                JobState::Completed => ffi::QDMI_JOB_STATUS_DONE,
                JobState::Failed => ffi::QDMI_JOB_STATUS_FAILED,
                JobState::Canceled => ffi::QDMI_JOB_STATUS_CANCELED,
                // QDMI has no expired-result state; execution did complete.
                JobState::ResultExpired => ffi::QDMI_JOB_STATUS_DONE,
                JobState::Unspecified => ffi::QDMI_JOB_STATUS_SUBMITTED,
            };
            ffi::QDMI_SUCCESS
        }
        Err(e) => {
            tracing::error!("job_check gRPC error: {e}");
            ffi::QDMI_ERROR_FATAL
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_check(
    job_handle: *mut c_void,
    status_out: *mut c_int,
) -> c_int {
    qdmi_guard!({
        if status_out.is_null() {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        gs.runtime
            .block_on(check_job_status_async(gs, job_handle, status_out))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_wait(
    job_handle: *mut c_void,
    timeout: usize,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            // A job that was never submitted can never finish: report it
            // instead of blocking forever (same as MQT's reference device).
            match gs.jobs.read().await.get(&jid) {
                None => return ffi::QDMI_ERROR_INVALIDARGUMENT,
                Some(job) if job.grpc_job_id.is_none() => return ffi::QDMI_ERROR_BADSTATE,
                Some(_) => {}
            }
            // `timeout` is in seconds (QDMI spec); 0 waits indefinitely.
            // `checked_add` guards against huge values overflowing Instant.
            let deadline = if timeout == 0 {
                None
            } else {
                tokio::time::Instant::now().checked_add(std::time::Duration::from_secs(
                    u64::try_from(timeout).unwrap_or(u64::MAX),
                ))
            };

            loop {
                let mut status: c_int = 0;
                let ret = check_job_status_async(gs, job_handle, &raw mut status).await;
                if ret != ffi::QDMI_SUCCESS {
                    return ret;
                }
                match status {
                    ffi::QDMI_JOB_STATUS_DONE
                    | ffi::QDMI_JOB_STATUS_FAILED
                    | ffi::QDMI_JOB_STATUS_CANCELED => return ffi::QDMI_SUCCESS,
                    _ => {}
                }
                if let Some(dl) = deadline {
                    if tokio::time::Instant::now() >= dl {
                        return ffi::QDMI_ERROR_TIMEOUT;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_cancel(job_handle: *mut c_void) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            let (sess_id, grpc_id) = {
                let jobs = gs.jobs.read().await;
                let Some(job) = jobs.get(&jid) else {
                    return ffi::QDMI_ERROR_INVALIDARGUMENT;
                };
                let Some(grpc_id) = job.grpc_job_id.clone() else {
                    return ffi::QDMI_SUCCESS; // Not submitted yet
                };
                (job.session_id, grpc_id)
            };

            let mut sessions = gs.sessions.write().await;
            let Some(sess) = sessions.get_mut(&sess_id) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            let Ok(client) = sess.client_mut() else {
                return ffi::QDMI_ERROR_BADSTATE;
            };

            match client
                .cancel_job(Request::new(CancelJobRequest { job_id: grpc_id }))
                .await
            {
                Ok(_) => ffi::QDMI_SUCCESS,
                Err(e) => {
                    tracing::error!("job_cancel gRPC error: {e}");
                    ffi::QDMI_ERROR_FATAL
                }
            }
        })
    })
}

/// QDMI 1.4: `get_results(job, program_index, result, size, data, size_ret)`.
#[cfg(not(feature = "qdmi-v1-3"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_get_results(
    job_handle: *mut c_void,
    program_index: usize,
    result_type: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!(get_results_impl(
        job_handle,
        program_index,
        result_type,
        size,
        value,
        size_ret
    ))
}

/// QDMI 1.2/1.3: `get_results(job, result, size, data, size_ret)`.
#[cfg(feature = "qdmi-v1-3")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_get_results(
    job_handle: *mut c_void,
    result_type: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!(get_results_impl(
        job_handle,
        0,
        result_type,
        size,
        value,
        size_ret
    ))
}

#[allow(clippy::too_many_lines)]
unsafe fn get_results_impl(
    job_handle: *mut c_void,
    program_index: usize,
    result_type: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    {
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        if ffi::is_invalid_enum_value(result_type, ffi::QDMI_JOB_RESULT_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        if !matches!(
            result_type,
            ffi::QDMI_JOB_RESULT_HISTKEYS | ffi::QDMI_JOB_RESULT_HISTVALUES
        ) {
            // Only aggregated counts come back over gRPC: no per-shot list
            // (SHOTS), no statevector / probabilities.
            return ffi::QDMI_ERROR_NOTSUPPORTED;
        }

        gs.runtime.block_on(async {
            // Fetch results if not cached
            {
                let jobs = gs.jobs.read().await;
                let Some(job) = jobs.get(&jid) else {
                    return ffi::QDMI_ERROR_INVALIDARGUMENT;
                };
                if program_index >= job.num_programs().max(1) {
                    return ffi::QDMI_ERROR_OUTOFRANGE;
                }
                if job.cached_results.is_none() {
                    let Some(grpc_id) = job.grpc_job_id.clone() else {
                        return ffi::QDMI_ERROR_BADSTATE;
                    };
                    let sess_id = job.session_id;
                    drop(jobs);

                    // QDMI: BADSTATE unless the program has succeeded.
                    let mut status: c_int = 0;
                    let ret = check_job_status_async(gs, job_handle, &raw mut status).await;
                    if ret != ffi::QDMI_SUCCESS {
                        return ret;
                    }
                    if status != ffi::QDMI_JOB_STATUS_DONE {
                        return ffi::QDMI_ERROR_BADSTATE;
                    }

                    let mut sessions = gs.sessions.write().await;
                    let Some(sess) = sessions.get_mut(&sess_id) else {
                        return ffi::QDMI_ERROR_INVALIDARGUMENT;
                    };
                    let Ok(client) = sess.client_mut() else {
                        return ffi::QDMI_ERROR_BADSTATE;
                    };

                    match client
                        .get_job_result(Request::new(GetJobResultRequest { job_id: grpc_id }))
                        .await
                    {
                        Ok(resp) => {
                            let result = resp.into_inner().result;
                            let mut counts: Vec<(String, u64)> =
                                result.map_or(Vec::new(), |r| r.counts.into_iter().collect());
                            counts.sort_by(|a, b| a.0.cmp(&b.0));
                            drop(sessions);
                            gs.jobs.write().await.get_mut(&jid).unwrap().cached_results =
                                Some(counts);
                        }
                        Err(e) => {
                            tracing::error!("get_results gRPC error: {e}");
                            return ffi::QDMI_ERROR_FATAL;
                        }
                    }
                }
            }

            let jobs = gs.jobs.read().await;
            let job = jobs.get(&jid).unwrap();
            let results = job.cached_results.as_ref().unwrap();

            match result_type {
                ffi::QDMI_JOB_RESULT_HISTKEYS => {
                    // QDMI: one comma-separated, NUL-terminated string.
                    let mut data = results
                        .iter()
                        .map(|(bs, _)| bs.as_str())
                        .collect::<Vec<_>>()
                        .join(",")
                        .into_bytes();
                    data.push(0);
                    write_query_result(&data, size, value, size_ret)
                }
                ffi::QDMI_JOB_RESULT_HISTVALUES => {
                    // `size_t` counts, same order as HISTKEYS.
                    let vals: Vec<usize> = results
                        .iter()
                        .map(|(_, c)| usize::try_from(*c).unwrap_or(usize::MAX))
                        .collect();
                    write_query_result(as_bytes(&vals), size, value, size_ret)
                }
                _ => ffi::QDMI_ERROR_NOTSUPPORTED,
            }
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_query_property(
    job_handle: *mut c_void,
    prop: c_int,
    size: usize,
    value: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        if ffi::is_invalid_enum_value(prop, ffi::QDMI_DEVICE_JOB_PROPERTY_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            let jobs = gs.jobs.read().await;
            let Some(job) = jobs.get(&jid) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };

            match prop {
                // The gRPC job ID: unique per server and accepted by
                // `retrieve_device_job_by_id`. Assigned on submission.
                ffi::QDMI_DEVICE_JOB_PROPERTY_ID => match &job.grpc_job_id {
                    Some(id) => {
                        let data = [id.as_bytes(), b"\0"].concat();
                        write_query_result(&data, size, value, size_ret)
                    }
                    None => ffi::QDMI_ERROR_BADSTATE,
                },
                ffi::QDMI_DEVICE_JOB_PROPERTY_SHOTSNUM if !job.retrieved => {
                    let data = (job.shots as usize).to_ne_bytes();
                    write_query_result(&data, size, value, size_ret)
                }
                #[cfg(not(feature = "qdmi-v1-3"))]
                ffi::QDMI_DEVICE_JOB_PROPERTY_PROGRAMFORMAT => match job.format {
                    Some(format) => {
                        write_query_result(&format.to_ne_bytes(), size, value, size_ret)
                    }
                    None if job.retrieved => ffi::QDMI_ERROR_NOTSUPPORTED,
                    None => ffi::QDMI_ERROR_BADSTATE,
                },
                #[cfg(not(feature = "qdmi-v1-3"))]
                ffi::QDMI_DEVICE_JOB_PROPERTY_PROGRAMSNUM => match job.num_programs() {
                    0 => ffi::QDMI_ERROR_BADSTATE,
                    n => write_query_result(&n.to_ne_bytes(), size, value, size_ret),
                },
                _ => ffi::QDMI_ERROR_NOTSUPPORTED,
            }
        })
    })
}

/// `void PREFIX_QDMI_device_job_free(job)`. Unknown or null handles are
/// ignored.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_free(job_handle: *mut c_void) {
    qdmi_guard_void!({
        let (Some(gs), Some(jid)) = (state::get(), state::handle_to_id(job_handle)) else {
            return;
        };
        gs.runtime.block_on(async {
            gs.jobs.write().await.remove(&jid);
        });
    });
}

// ===========================================================================
// QDMI 1.4 job interface
// ===========================================================================

/// Set the job's program list. Arvak runs one gRPC job per QDMI job, so only
/// a single QASM3 program is accepted; longer lists return `NOTSUPPORTED`
/// (the spec's signal for clients to submit separate jobs).
#[cfg(not(feature = "qdmi-v1-3"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_set_programs(
    job_handle: *mut c_void,
    format: c_int,
    count: usize,
    sizes: *const usize,
    programs: *const *const c_void,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        if count == 0 || ffi::is_invalid_enum_value(format, ffi::QDMI_PROGRAM_FORMAT_MAX) {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        if format != ffi::QDMI_PROGRAM_FORMAT_QASM3 || count != 1 {
            return ffi::QDMI_ERROR_NOTSUPPORTED;
        }

        gs.runtime.block_on(async {
            let mut jobs = gs.jobs.write().await;
            let Some(job) = jobs.get_mut(&jid) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            if programs.is_null() {
                return ffi::QDMI_SUCCESS; // support check only
            }
            if job.retrieved || job.grpc_job_id.is_some() {
                return ffi::QDMI_ERROR_BADSTATE;
            }
            if sizes.is_null() {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }
            let (ptr, len) = (*programs, *sizes);
            if ptr.is_null() || len == 0 {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }

            // Text programs carry exactly one '\0', as the final byte.
            let bytes = slice::from_raw_parts(ptr.cast::<u8>(), len);
            let Some((&0, text)) = bytes.split_last() else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            if text.contains(&0) {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }
            let Ok(text) = std::str::from_utf8(text) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };

            job.format = Some(format);
            job.program = Some(text.to_owned());
            ffi::QDMI_SUCCESS
        })
    })
}

#[cfg(not(feature = "qdmi-v1-3"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_get_program(
    job_handle: *mut c_void,
    program_index: usize,
    size: usize,
    data: *mut c_void,
    size_ret: *mut usize,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            let jobs = gs.jobs.read().await;
            let Some(job) = jobs.get(&jid) else {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            };
            if job.num_programs() == 0 {
                return ffi::QDMI_ERROR_BADSTATE;
            }
            if program_index >= job.num_programs() {
                return ffi::QDMI_ERROR_OUTOFRANGE;
            }
            // Retrieved jobs do not carry the original program bytes.
            let Some(program) = &job.program else {
                return ffi::QDMI_ERROR_NOTSUPPORTED;
            };
            let bytes = [program.as_bytes(), b"\0"].concat();
            if !data.is_null() && size < bytes.len() {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }
            write_query_result(&bytes, size, data, size_ret)
        })
    })
}

/// Per-program status. A QDMI job here is exactly one gRPC job, so the
/// single program's status is the job status.
#[cfg(not(feature = "qdmi-v1-3"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_job_get_program_status(
    job_handle: *mut c_void,
    program_index: usize,
    status: *mut c_int,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(jid) = state::handle_to_id(job_handle) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };

        gs.runtime.block_on(async {
            let num_programs = {
                let jobs = gs.jobs.read().await;
                let Some(job) = jobs.get(&jid) else {
                    return ffi::QDMI_ERROR_INVALIDARGUMENT;
                };
                job.num_programs()
            };
            if num_programs == 0 {
                return ffi::QDMI_ERROR_BADSTATE;
            }
            if program_index >= num_programs {
                return ffi::QDMI_ERROR_OUTOFRANGE;
            }
            if status.is_null() {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }
            check_job_status_async(gs, job_handle, status).await
        })
    })
}

/// Re-attach to a submitted job by its gRPC job ID (the value of
/// `QDMI_DEVICE_JOB_PROPERTY_ID`).
#[cfg(not(feature = "qdmi-v1-3"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ARVAK_QDMI_device_session_retrieve_device_job_by_id(
    session: *mut c_void,
    job_id: *const c_char,
    job_out: *mut *mut c_void,
) -> c_int {
    qdmi_guard!({
        let Some(gs) = state::get() else {
            return ffi::QDMI_ERROR_BADSTATE;
        };
        let Some(sess_id) = state::handle_to_id(session) else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        if job_id.is_null() || job_out.is_null() {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }
        let Ok(job_id) = CStr::from_ptr(job_id).to_str() else {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        };
        if job_id.is_empty() {
            return ffi::QDMI_ERROR_INVALIDARGUMENT;
        }

        gs.runtime.block_on(async {
            {
                let mut sessions = gs.sessions.write().await;
                let Some(sess) = sessions.get_mut(&sess_id) else {
                    return ffi::QDMI_ERROR_INVALIDARGUMENT;
                };
                let Ok(client) = sess.client_mut() else {
                    return ffi::QDMI_ERROR_BADSTATE;
                };
                let req = Request::new(GetJobStatusRequest {
                    job_id: job_id.to_owned(),
                });
                if let Err(e) = client.get_job_status(req).await {
                    return match e.code() {
                        tonic::Code::NotFound => ffi::QDMI_ERROR_NOTFOUND,
                        tonic::Code::PermissionDenied | tonic::Code::Unauthenticated => {
                            ffi::QDMI_ERROR_PERMISSIONDENIED
                        }
                        _ => {
                            tracing::error!("retrieve_device_job_by_id gRPC error: {e}");
                            ffi::QDMI_ERROR_FATAL
                        }
                    };
                }
            }

            let Some(jid) = gs.alloc_job_id() else {
                return ffi::QDMI_ERROR_OUTOFMEM;
            };
            gs.jobs
                .write()
                .await
                .insert(jid, job::ArvakJob::retrieved(sess_id, job_id.to_owned()));
            *job_out = state::id_to_handle(jid);
            ffi::QDMI_SUCCESS
        })
    })
}
