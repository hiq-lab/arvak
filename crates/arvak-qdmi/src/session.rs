// SPDX-License-Identifier: Apache-2.0
//! QDMI device session management and job submission.
//!
//! A session is the primary handle for all queries and job submissions to a
//! QDMI device. Sessions follow a three-phase lifecycle:
//!
//! 1. **Alloc** – `session_alloc(&session)` allocates the handle
//! 2. **Configure** – `session_set_parameter(session, param, size, value)` (optional, repeatable)
//! 3. **Init** – `session_init(session)` connects/validates
//!
//! Sessions are automatically freed when dropped (RAII via `session_free`).

use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::{CString, c_void};

use crate::device_loader::{JobGetResultsFn, QdmiAbi, QdmiDevice};
use crate::error::{QdmiError, Result};
use crate::ffi;

/// An active session with a QDMI device.
///
/// All query and job operations require a session. Sessions are not `Send` or
/// `Sync` — the QDMI spec does not guarantee thread-safety within a single
/// session.
pub struct DeviceSession<'dev> {
    pub(crate) handle: ffi::QdmiDeviceSession,
    pub(crate) device: &'dev QdmiDevice,
}

impl<'dev> DeviceSession<'dev> {
    /// Open a new session on the given device (no parameters).
    pub fn open(device: &'dev QdmiDevice) -> Result<Self> {
        Self::open_with_params(device, &HashMap::new())
    }

    /// Open a new session with device session parameters.
    ///
    /// Parameters are key-value pairs where keys are `QdmiDeviceSessionParameter`
    /// constants and values are the raw byte representations.
    pub fn open_with_params(
        device: &'dev QdmiDevice,
        params: &HashMap<ffi::QdmiDeviceSessionParameter, Vec<u8>>,
    ) -> Result<Self> {
        // Phase 1: Allocate
        let mut handle: ffi::QdmiDeviceSession = std::ptr::null_mut();
        let ret = unsafe { (device.fn_session_alloc)(&raw mut handle) };

        if !ffi::is_success(ret) {
            return Err(QdmiError::SessionError(format!(
                "session_alloc failed on device '{}' (code {})",
                device.prefix(),
                ret
            )));
        }

        if handle.is_null() {
            return Err(QdmiError::SessionError(
                "session_alloc returned null handle".into(),
            ));
        }

        // Phase 2: Set parameters (optional)
        for (&param, value) in params {
            let ret = unsafe {
                (device.fn_session_set_parameter)(
                    handle,
                    param,
                    value.len(),
                    value.as_ptr().cast::<c_void>(),
                )
            };
            if !ffi::is_success(ret) {
                // Free the allocated session before returning error
                unsafe { (device.fn_session_free)(handle) };
                return Err(QdmiError::SessionError(format!(
                    "session_set_parameter({}) failed on device '{}' (code {})",
                    param,
                    device.prefix(),
                    ret
                )));
            }
        }

        // Phase 3: Initialize
        let ret = unsafe { (device.fn_session_init)(handle) };
        if !ffi::is_success(ret) {
            // Free the allocated session before returning error
            unsafe { (device.fn_session_free)(handle) };
            return Err(QdmiError::SessionError(format!(
                "session_init failed on device '{}' (code {})",
                device.prefix(),
                ret
            )));
        }

        tracing::debug!(
            "opened session on device '{}' (handle {:?})",
            device.prefix(),
            handle
        );

        Ok(Self { handle, device })
    }

    /// The underlying device this session belongs to.
    pub fn device(&self) -> &QdmiDevice {
        self.device
    }

    /// Whether the session handle is valid (non-null).
    pub fn is_active(&self) -> bool {
        !self.handle.is_null()
    }

    // -----------------------------------------------------------------------
    // Raw property queries (two-phase: size probe → data read)
    // -----------------------------------------------------------------------

    /// Query a device-level property. Returns the raw byte buffer.
    ///
    /// Uses the two-phase pattern (size probe, then read). The device writes
    /// at most the probed size into our buffer; see `two_phase_read` for how
    /// a size change between the two calls is handled.
    pub fn raw_query_device_property(&self, prop: ffi::QdmiDeviceProperty) -> Result<Vec<u8>> {
        // SAFETY: two-phase contract of `QDMI_device_session_query_device_property`.
        two_phase_read(|size, value, size_ret| unsafe {
            (self.device.fn_query_device_property)(self.handle, prop, size, value, size_ret)
        })
    }

    /// Single-call device property query into a caller-provided buffer.
    ///
    /// Returns the size the device reports for the value (`size_ret`). Per
    /// the QDMI spec a buffer smaller than the value yields
    /// [`QdmiError::InvalidArgument`]; an empty `buf` turns the call into a
    /// pure size probe (`value = NULL`). Mostly useful for testing a device's
    /// buffer negotiation; prefer [`DeviceSession::raw_query_device_property`].
    pub fn query_device_property_into(
        &self,
        prop: ffi::QdmiDeviceProperty,
        buf: &mut [u8],
    ) -> Result<usize> {
        let value = if buf.is_empty() {
            std::ptr::null_mut()
        } else {
            buf.as_mut_ptr().cast::<c_void>()
        };
        let mut size_ret: usize = 0;
        // SAFETY: `value` is null or points to `buf.len()` writable bytes.
        let ret = unsafe {
            (self.device.fn_query_device_property)(
                self.handle,
                prop,
                buf.len(),
                value,
                &raw mut size_ret,
            )
        };
        check_qdmi_result(ret)?;
        Ok(size_ret)
    }

    /// Query a site-level property for a specific site. Returns raw bytes.
    #[allow(clippy::not_unsafe_ptr_arg_deref, clippy::similar_names)] // opaque QDMI handle, deref is in C via FFI
    pub fn raw_query_site_property(
        &self,
        site: ffi::QdmiSite,
        prop: ffi::QdmiSiteProperty,
    ) -> Result<Vec<u8>> {
        // SAFETY: two-phase contract of `QDMI_device_session_query_site_property`.
        two_phase_read(|size, value, size_ret| unsafe {
            (self.device.fn_query_site_property)(self.handle, site, prop, size, value, size_ret)
        })
    }

    /// Query an operation-level property. Returns raw bytes.
    ///
    /// The QDMI v1.3.2 operation query takes additional site and parameter
    /// arrays for site-dependent properties. Pass `(&[], &[])` for
    /// site/parameter-independent queries.
    #[allow(clippy::not_unsafe_ptr_arg_deref)] // opaque QDMI handles, deref is in C via FFI
    pub fn raw_query_operation_property(
        &self,
        operation: ffi::QdmiOperation,
        sites: &[ffi::QdmiSite],
        params: &[f64],
        prop: ffi::QdmiOperationProperty,
    ) -> Result<Vec<u8>> {
        let sites_ptr = if sites.is_empty() {
            std::ptr::null()
        } else {
            sites.as_ptr()
        };
        let params_ptr = if params.is_empty() {
            std::ptr::null()
        } else {
            params.as_ptr()
        };

        // SAFETY: `sites_ptr`/`params_ptr` point to `sites.len()`/`params.len()`
        // live elements (or are null for empty slices); two-phase contract.
        two_phase_read(|size, value, size_ret| unsafe {
            (self.device.fn_query_operation_property)(
                self.handle,
                operation,
                sites.len(),
                sites_ptr,
                params.len(),
                params_ptr,
                prop,
                size,
                value,
                size_ret,
            )
        })
    }

    // -----------------------------------------------------------------------
    // Typed convenience queries
    // -----------------------------------------------------------------------

    /// Query a device property and interpret the result as a string.
    pub fn query_device_string(&self, prop: ffi::QdmiDeviceProperty) -> Result<String> {
        let buf = self.raw_query_device_property(prop)?;
        let s = std::ffi::CStr::from_bytes_until_nul(&buf)
            .map_err(|_| QdmiError::ParseError("invalid C string in property response".into()))?
            .to_str()
            .map_err(|e| QdmiError::ParseError(format!("invalid UTF-8: {e}")))?
            .to_string();
        Ok(s)
    }

    /// Query a device property and interpret the result as a `usize`.
    pub fn query_device_usize(&self, prop: ffi::QdmiDeviceProperty) -> Result<usize> {
        let buf = self.raw_query_device_property(prop)?;
        if buf.len() < std::mem::size_of::<usize>() {
            return Err(QdmiError::ParseError(format!(
                "expected {} bytes for usize, got {}",
                std::mem::size_of::<usize>(),
                buf.len()
            )));
        }
        let value = usize::from_ne_bytes(
            buf[..std::mem::size_of::<usize>()]
                .try_into()
                .map_err(|_| QdmiError::ParseError("usize conversion failed".into()))?,
        );
        Ok(value)
    }

    /// Query a device property and interpret the result as an `f64`.
    pub fn query_device_f64(&self, prop: ffi::QdmiDeviceProperty) -> Result<f64> {
        let buf = self.raw_query_device_property(prop)?;
        if buf.len() < std::mem::size_of::<f64>() {
            return Err(QdmiError::ParseError(format!(
                "expected {} bytes for f64, got {}",
                std::mem::size_of::<f64>(),
                buf.len()
            )));
        }
        let value = f64::from_ne_bytes(
            buf[..std::mem::size_of::<f64>()]
                .try_into()
                .map_err(|_| QdmiError::ParseError("f64 conversion failed".into()))?,
        );
        Ok(value)
    }

    /// Query a device property and interpret the result as a `u64`.
    pub fn query_device_u64(&self, prop: ffi::QdmiDeviceProperty) -> Result<u64> {
        let buf = self.raw_query_device_property(prop)?;
        if buf.len() < std::mem::size_of::<u64>() {
            return Err(QdmiError::ParseError(format!(
                "expected {} bytes for u64, got {}",
                std::mem::size_of::<u64>(),
                buf.len()
            )));
        }
        let value = u64::from_ne_bytes(
            buf[..std::mem::size_of::<u64>()]
                .try_into()
                .map_err(|_| QdmiError::ParseError("u64 conversion failed".into()))?,
        );
        Ok(value)
    }

    /// Query a site property as `f64`. Returns `Ok(None)` for unsupported props.
    pub fn query_site_f64_optional(
        &self,
        site: ffi::QdmiSite,
        prop: ffi::QdmiSiteProperty,
    ) -> Result<Option<f64>> {
        match self.raw_query_site_property(site, prop) {
            Ok(buf) => {
                if buf.len() < std::mem::size_of::<f64>() {
                    return Err(QdmiError::ParseError(format!(
                        "expected {} bytes for f64, got {}",
                        std::mem::size_of::<f64>(),
                        buf.len()
                    )));
                }
                let v = f64::from_ne_bytes(
                    buf[..std::mem::size_of::<f64>()]
                        .try_into()
                        .map_err(|_| QdmiError::ParseError("f64 conversion".into()))?,
                );
                Ok(Some(v))
            }
            Err(QdmiError::NotSupported) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Query a site property as `u64`. Returns `Ok(None)` for unsupported props.
    pub fn query_site_u64_optional(
        &self,
        site: ffi::QdmiSite,
        prop: ffi::QdmiSiteProperty,
    ) -> Result<Option<u64>> {
        match self.raw_query_site_property(site, prop) {
            Ok(buf) => {
                if buf.len() < std::mem::size_of::<u64>() {
                    return Err(QdmiError::ParseError(format!(
                        "expected {} bytes for u64, got {}",
                        std::mem::size_of::<u64>(),
                        buf.len()
                    )));
                }
                let v = u64::from_ne_bytes(
                    buf[..std::mem::size_of::<u64>()]
                        .try_into()
                        .map_err(|_| QdmiError::ParseError("u64 conversion".into()))?,
                );
                Ok(Some(v))
            }
            Err(QdmiError::NotSupported) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Query an operation property as `f64`. Returns `Ok(None)` if unsupported.
    pub fn query_operation_f64_optional(
        &self,
        operation: ffi::QdmiOperation,
        prop: ffi::QdmiOperationProperty,
    ) -> Result<Option<f64>> {
        match self.raw_query_operation_property(operation, &[], &[], prop) {
            Ok(buf) => {
                if buf.len() < std::mem::size_of::<f64>() {
                    return Err(QdmiError::ParseError(format!(
                        "expected {} bytes for f64, got {}",
                        std::mem::size_of::<f64>(),
                        buf.len()
                    )));
                }
                let v = f64::from_ne_bytes(
                    buf[..std::mem::size_of::<f64>()]
                        .try_into()
                        .map_err(|_| QdmiError::ParseError("f64 conversion".into()))?,
                );
                Ok(Some(v))
            }
            Err(QdmiError::NotSupported) => Ok(None),
            Err(e) => Err(e),
        }
    }

    // -----------------------------------------------------------------------
    // Job management
    // -----------------------------------------------------------------------

    /// Create a new device job for this session.
    pub fn create_job(&self) -> Result<DeviceJob<'_, 'dev>> {
        let create_fn = self
            .device
            .fn_create_device_job
            .ok_or(QdmiError::NotSupported)?;

        let mut job: ffi::QdmiDeviceJob = std::ptr::null_mut();
        let ret = unsafe { create_fn(self.handle, &raw mut job) };
        check_qdmi_result(ret)?;

        if job.is_null() {
            return Err(QdmiError::SessionError(
                "create_device_job returned null handle".into(),
            ));
        }

        Ok(DeviceJob {
            handle: job,
            session: self,
        })
    }

    /// Re-attach to an existing job by the ID from [`DeviceJob::id`].
    ///
    /// QDMI ≥ 1.4 only; returns [`QdmiError::NotSupported`] on 1.3 devices
    /// and on 1.4 devices that cannot reconstruct the job.
    pub fn retrieve_job(&self, job_id: &str) -> Result<DeviceJob<'_, 'dev>> {
        let retrieve_fn = self
            .device
            .fn_retrieve_device_job_by_id
            .ok_or(QdmiError::NotSupported)?;
        let c_id = CString::new(job_id).map_err(|_| QdmiError::InvalidArgument)?;

        let mut job: ffi::QdmiDeviceJob = std::ptr::null_mut();
        let ret = unsafe { retrieve_fn(self.handle, c_id.as_ptr(), &raw mut job) };
        check_qdmi_result(ret)?;

        if job.is_null() {
            return Err(QdmiError::SessionError(
                "retrieve_device_job_by_id returned null handle".into(),
            ));
        }

        Ok(DeviceJob {
            handle: job,
            session: self,
        })
    }
}

impl Drop for DeviceSession<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.device.fn_session_free)(self.handle) };
            tracing::debug!("freed session on device '{}'", self.device.prefix());
        }
    }
}

// ===========================================================================
// Device Job
// ===========================================================================

/// A QDMI device job with RAII lifetime management.
///
/// Jobs follow a multi-step lifecycle:
/// 1. Create via [`DeviceSession::create_job`]
/// 2. Set the program via [`DeviceJob::set_program`] and shots via
///    [`DeviceJob::set_parameter`]
/// 3. Submit via [`DeviceJob::submit`]
/// 4. Poll via [`DeviceJob::check`] or block via [`DeviceJob::wait`]
/// 5. Retrieve results via [`DeviceJob::get_results`]
///
/// The job is automatically freed when dropped.
pub struct DeviceJob<'sess, 'dev> {
    handle: ffi::QdmiDeviceJob,
    session: &'sess DeviceSession<'dev>,
}

impl DeviceJob<'_, '_> {
    /// Set a single program for this job, independent of the device's ABI.
    ///
    /// On QDMI 1.4 devices this calls `set_programs` with one program; on
    /// 1.2/1.3 devices it sets the `PROGRAMFORMAT` and `PROGRAM` parameters.
    pub fn set_program(&self, format: ffi::QdmiProgramFormat, program: &[u8]) -> Result<()> {
        self.set_programs(format, &[program])
    }

    /// Set an ordered list of programs sharing one format and shot count.
    ///
    /// Results for program `i` are read with [`DeviceJob::get_program_results`].
    /// QDMI 1.2/1.3 devices accept exactly one program; longer lists return
    /// [`QdmiError::NotSupported`], as do 1.4 devices without list support.
    ///
    /// Text formats get the single trailing `'\0'` that QDMI 1.4 requires
    /// appended if it is missing.
    pub fn set_programs(&self, format: ffi::QdmiProgramFormat, programs: &[&[u8]]) -> Result<()> {
        if programs.is_empty() || programs.iter().any(|p| p.is_empty()) {
            return Err(QdmiError::InvalidArgument);
        }

        match self.session.device.abi() {
            QdmiAbi::V1_4 => self.set_programs_v14(format, programs),
            QdmiAbi::V1_3 => {
                let [program] = programs else {
                    return Err(QdmiError::NotSupported);
                };
                self.set_parameter(
                    ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAMFORMAT,
                    &format.to_ne_bytes(),
                )?;
                self.set_parameter(ffi::QDMI_DEVICE_JOB_PARAMETER_PROGRAM, program)
            }
        }
    }

    fn set_programs_v14(&self, format: ffi::QdmiProgramFormat, programs: &[&[u8]]) -> Result<()> {
        let set_fn = self
            .session
            .device
            .fn_job_set_programs
            .ok_or(QdmiError::NotSupported)?;

        let payloads: Vec<Cow<'_, [u8]>> = programs
            .iter()
            .map(|p| {
                if ffi::is_text_program_format(format) && p.last() != Some(&0) {
                    Cow::Owned([*p, &[0u8]].concat())
                } else {
                    Cow::Borrowed(*p)
                }
            })
            .collect();
        let sizes: Vec<usize> = payloads.iter().map(|p| p.len()).collect();
        let ptrs: Vec<*const c_void> = payloads
            .iter()
            .map(|p| p.as_ptr().cast::<c_void>())
            .collect();

        // SAFETY: `sizes` and `ptrs` both hold `payloads.len()` elements and
        // every pointer refers to a live buffer of the matching size; the
        // device deep-copies all data before returning.
        let ret = unsafe {
            set_fn(
                self.handle,
                format,
                payloads.len(),
                sizes.as_ptr(),
                ptrs.as_ptr(),
            )
        };
        check_qdmi_result(ret)
    }

    /// Set a raw job parameter (e.g. `SHOTSNUM`, which takes a `size_t`).
    ///
    /// Prefer [`DeviceJob::set_program`] for programs: the `PROGRAMFORMAT` and
    /// `PROGRAM` parameters only exist up to QDMI 1.3.
    pub fn set_parameter(&self, param: ffi::QdmiDeviceJobParameter, value: &[u8]) -> Result<()> {
        let set_fn = self
            .session
            .device
            .fn_job_set_parameter
            .ok_or(QdmiError::NotSupported)?;

        let ret = unsafe {
            set_fn(
                self.handle,
                param,
                value.len(),
                value.as_ptr().cast::<c_void>(),
            )
        };
        check_qdmi_result(ret)
    }

    /// Submit the job for execution.
    pub fn submit(&self) -> Result<()> {
        let submit_fn = self
            .session
            .device
            .fn_job_submit
            .ok_or(QdmiError::NotSupported)?;

        let ret = unsafe { submit_fn(self.handle) };
        check_qdmi_result(ret)
    }

    /// Check the current status of the job (non-blocking).
    pub fn check(&self) -> Result<ffi::QdmiJobStatus> {
        let check_fn = self
            .session
            .device
            .fn_job_check
            .ok_or(QdmiError::NotSupported)?;

        let mut status: ffi::QdmiJobStatus = 0;
        let ret = unsafe { check_fn(self.handle, &raw mut status) };
        check_qdmi_result(ret)?;
        Ok(status)
    }

    /// Wait for the job to reach a terminal state (blocking).
    ///
    /// `timeout_secs` is in **seconds**, as specified by
    /// `QDMI_device_job_wait` in every QDMI version (1.2 – 1.4). Pass 0 to
    /// wait indefinitely. Returns [`QdmiError::Timeout`] if the job did not
    /// finish in time.
    pub fn wait(&self, timeout_secs: usize) -> Result<()> {
        let wait_fn = self
            .session
            .device
            .fn_job_wait
            .ok_or(QdmiError::NotSupported)?;

        let ret = unsafe { wait_fn(self.handle, timeout_secs) };
        check_qdmi_result(ret)
    }

    /// Like [`DeviceJob::wait`] with a [`Duration`](std::time::Duration),
    /// rounded **up** to whole seconds so a non-zero timeout never becomes
    /// "wait forever".
    pub fn wait_for(&self, timeout: std::time::Duration) -> Result<()> {
        let secs = timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0);
        self.wait(usize::try_from(secs).unwrap_or(usize::MAX))
    }

    /// Histogram of the first program's measurement results, as
    /// `(bitstring, count)` pairs in device order.
    ///
    /// Reads `QDMI_JOB_RESULT_HISTKEYS` (a comma-separated, NUL-terminated
    /// string per the QDMI spec) and `QDMI_JOB_RESULT_HISTVALUES` (`size_t`
    /// list). Keys in the NUL-separated layout written by Arvak's own device
    /// library before 3.0 are accepted too.
    pub fn histogram(&self) -> Result<Vec<(String, usize)>> {
        self.program_histogram(0)
    }

    /// Histogram of the program at `program_index`; see [`DeviceJob::histogram`].
    pub fn program_histogram(&self, program_index: usize) -> Result<Vec<(String, usize)>> {
        let keys = self.get_program_results(program_index, ffi::QDMI_JOB_RESULT_HISTKEYS)?;
        let values = self.get_program_results(program_index, ffi::QDMI_JOB_RESULT_HISTVALUES)?;
        parse_histogram(&keys, &values)
    }

    /// Per-shot results of the program at `program_index`
    /// (`QDMI_JOB_RESULT_SHOTS`, a comma-separated string).
    pub fn program_shots(&self, program_index: usize) -> Result<Vec<String>> {
        let buf = self.get_program_results(program_index, ffi::QDMI_JOB_RESULT_SHOTS)?;
        split_result_keys(&buf)
    }

    /// Cancel the job.
    pub fn cancel(&self) -> Result<()> {
        let cancel_fn = self
            .session
            .device
            .fn_job_cancel
            .ok_or(QdmiError::NotSupported)?;

        let ret = unsafe { cancel_fn(self.handle) };
        check_qdmi_result(ret)
    }

    /// Get results from a completed job (first program). Uses the two-phase
    /// query pattern.
    pub fn get_results(&self, result_type: ffi::QdmiJobResultType) -> Result<Vec<u8>> {
        self.get_program_results(0, result_type)
    }

    /// Get results for the program at `program_index` (zero-based).
    ///
    /// On QDMI 1.2/1.3 devices only index 0 exists; other indices return
    /// `QDMI_ERROR_OUTOFRANGE` as a [`QdmiError::DeviceError`].
    pub fn get_program_results(
        &self,
        program_index: usize,
        result_type: ffi::QdmiJobResultType,
    ) -> Result<Vec<u8>> {
        let get_fn = self
            .session
            .device
            .fn_job_get_results
            .ok_or(QdmiError::NotSupported)?;

        if matches!(get_fn, JobGetResultsFn::V1_3(_)) && program_index != 0 {
            return Err(QdmiError::from_code(ffi::QDMI_ERROR_OUTOFRANGE));
        }

        // SAFETY: the variant was resolved with the signature matching the
        // device's ABI; `value`/`size_ret` follow the two-phase contract.
        let call = |size: usize, value: *mut c_void, size_ret: *mut usize| unsafe {
            match get_fn {
                JobGetResultsFn::V1_4(f) => f(
                    self.handle,
                    program_index,
                    result_type,
                    size,
                    value,
                    size_ret,
                ),
                JobGetResultsFn::V1_3(f) => f(self.handle, result_type, size, value, size_ret),
            }
        };
        two_phase_read(call)
    }

    /// Fetch the bytes of the program at `program_index` back from the device.
    ///
    /// QDMI ≥ 1.4 only; text programs include their trailing `'\0'`.
    pub fn get_program(&self, program_index: usize) -> Result<Vec<u8>> {
        let get_fn = self
            .session
            .device
            .fn_job_get_program
            .ok_or(QdmiError::NotSupported)?;

        // SAFETY: signature resolved from a QDMI 1.4 device; two-phase contract.
        two_phase_read(|size, data, size_ret| unsafe {
            get_fn(self.handle, program_index, size, data, size_ret)
        })
    }

    /// Status of a single program within the job.
    ///
    /// QDMI ≥ 1.4 only, and optional for devices: returns
    /// [`QdmiError::NotSupported`] if the device only reports aggregate status
    /// (use [`DeviceJob::check`] then).
    pub fn program_status(&self, program_index: usize) -> Result<ffi::QdmiJobStatus> {
        let status_fn = self
            .session
            .device
            .fn_job_get_program_status
            .ok_or(QdmiError::NotSupported)?;

        let mut status: ffi::QdmiJobStatus = 0;
        let ret = unsafe { status_fn(self.handle, program_index, &raw mut status) };
        check_qdmi_result(ret)?;
        Ok(status)
    }

    /// Query a raw job property. Uses the two-phase query pattern.
    pub fn query_property(&self, prop: ffi::QdmiDeviceJobProperty) -> Result<Vec<u8>> {
        let query_fn = self
            .session
            .device
            .fn_job_query_property
            .ok_or(QdmiError::NotSupported)?;

        // SAFETY: two-phase contract of `QDMI_device_job_query_property`.
        two_phase_read(|size, value, size_ret| unsafe {
            query_fn(self.handle, prop, size, value, size_ret)
        })
    }

    /// The job's device-assigned ID (`QDMI_DEVICE_JOB_PROPERTY_ID`).
    pub fn id(&self) -> Result<String> {
        let buf = self.query_property(ffi::QDMI_DEVICE_JOB_PROPERTY_ID)?;
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        String::from_utf8(buf[..end].to_vec())
            .map_err(|e| QdmiError::ParseError(format!("job ID is not UTF-8: {e}")))
    }
}

impl Drop for DeviceJob<'_, '_> {
    fn drop(&mut self) {
        if let Some(free_fn) = self.session.device.fn_job_free {
            unsafe { free_fn(self.handle) };
            tracing::debug!("freed job on device '{}'", self.session.device.prefix());
        }
    }
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

/// Upper bound for a single QDMI query result (1 GiB). A device reporting a
/// larger size is treated as broken instead of letting it drive an allocation.
pub(crate) const MAX_QUERY_SIZE: usize = 1 << 30;

/// Run the QDMI two-phase buffer query: size probe, then data read.
///
/// The read passes `size_ret` too and truncates the buffer to the size the
/// device actually wrote, so a value that shrank between the two calls (e.g.
/// a queue length or a job-dependent string) does not leave stale zero bytes.
/// A value that grew makes the device return `INVALIDARGUMENT` (buffer too
/// small); the read is then retried once with the new size.
pub(crate) fn two_phase_read(
    call: impl Fn(usize, *mut c_void, *mut usize) -> i32,
) -> Result<Vec<u8>> {
    let mut size: usize = 0;
    check_qdmi_result(call(0, std::ptr::null_mut(), &raw mut size))?;

    for attempt in 0..2 {
        if size == 0 {
            return Ok(Vec::new());
        }
        if size > MAX_QUERY_SIZE {
            return Err(QdmiError::ParseError(format!(
                "device reported an implausible result size of {size} bytes"
            )));
        }

        let mut buf = vec![0u8; size];
        let mut written: usize = size;
        let ret = call(size, buf.as_mut_ptr().cast::<c_void>(), &raw mut written);
        if ret == ffi::QDMI_ERROR_INVALIDARGUMENT && attempt == 0 && written > size {
            // The value grew between probe and read; retry with the new size.
            size = written;
            continue;
        }
        check_qdmi_result(ret)?;
        // Never trust `written` beyond the buffer we handed out.
        buf.truncate(written.min(size));
        return Ok(buf);
    }
    Err(QdmiError::ParseError(
        "result size kept changing between size probe and read".into(),
    ))
}

/// Split a QDMI string result (`SHOTS`, `HISTKEYS`, sparse keys) into its
/// entries.
///
/// The QDMI spec defines these as one comma-separated, NUL-terminated string.
/// The NUL-separated, double-NUL-terminated layout produced by Arvak's device
/// library before 3.0 is accepted as well.
pub(crate) fn split_result_keys(buf: &[u8]) -> Result<Vec<String>> {
    // Drop trailing NULs, then decide the separator.
    let end = buf.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let body = &buf[..end];
    if body.is_empty() {
        return Ok(Vec::new());
    }
    let text = std::str::from_utf8(body)
        .map_err(|e| QdmiError::ParseError(format!("result keys are not UTF-8: {e}")))?;
    let sep = if text.contains('\0') { '\0' } else { ',' };
    Ok(text.split(sep).map(str::to_string).collect())
}

/// Pair histogram keys with their `size_t` counts.
pub(crate) fn parse_histogram(keys: &[u8], values: &[u8]) -> Result<Vec<(String, usize)>> {
    let keys = split_result_keys(keys)?;
    let width = std::mem::size_of::<usize>();
    if values.len() % width != 0 {
        return Err(QdmiError::ParseError(format!(
            "histogram values buffer of {} bytes is not a multiple of size_t",
            values.len()
        )));
    }
    let counts: Vec<usize> = values
        .chunks_exact(width)
        .map(|c| usize::from_ne_bytes(c.try_into().expect("chunk has size_t width")))
        .collect();
    if keys.len() != counts.len() {
        return Err(QdmiError::ParseError(format!(
            "histogram has {} keys but {} values",
            keys.len(),
            counts.len()
        )));
    }
    Ok(keys.into_iter().zip(counts).collect())
}

fn check_qdmi_result(code: i32) -> Result<()> {
    if ffi::is_success(code) {
        Ok(())
    } else {
        Err(QdmiError::from_code(code))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    /// Simulates a device value that is `sizes[k]` bytes long at the k-th
    /// call (last entry repeats), filled with `0xAB`, following the QDMI
    /// two-phase contract (size_ret always written; too-small buffer →
    /// INVALIDARGUMENT).
    fn device_value(sizes: Vec<usize>) -> impl Fn(usize, *mut c_void, *mut usize) -> i32 {
        let call = Cell::new(0usize);
        move |size, value, size_ret| {
            let k = call.get();
            call.set(k + 1);
            let len = sizes[k.min(sizes.len() - 1)];
            if !size_ret.is_null() {
                unsafe { *size_ret = len };
            }
            if value.is_null() {
                return ffi::QDMI_SUCCESS;
            }
            if size < len {
                return ffi::QDMI_ERROR_INVALIDARGUMENT;
            }
            unsafe { std::ptr::write_bytes(value.cast::<u8>(), 0xAB, len) };
            ffi::QDMI_SUCCESS
        }
    }

    #[test]
    fn two_phase_read_stable_size() {
        let buf = two_phase_read(device_value(vec![7])).unwrap();
        assert_eq!(buf, vec![0xAB; 7]);
    }

    #[test]
    fn two_phase_read_truncates_when_value_shrinks() {
        let buf = two_phase_read(device_value(vec![8, 3])).unwrap();
        assert_eq!(buf, vec![0xAB; 3]);
    }

    #[test]
    fn two_phase_read_retries_once_when_value_grows() {
        let buf = two_phase_read(device_value(vec![4, 9, 9])).unwrap();
        assert_eq!(buf, vec![0xAB; 9]);
    }

    #[test]
    fn two_phase_read_gives_up_when_value_keeps_growing() {
        let err = two_phase_read(device_value(vec![4, 9, 16, 32])).unwrap_err();
        assert!(matches!(err, QdmiError::InvalidArgument), "{err:?}");
    }

    #[test]
    fn two_phase_read_rejects_implausible_size() {
        let err = two_phase_read(device_value(vec![MAX_QUERY_SIZE + 1])).unwrap_err();
        assert!(matches!(err, QdmiError::ParseError(_)), "{err:?}");
    }

    #[test]
    fn two_phase_read_empty_value() {
        assert!(two_phase_read(device_value(vec![0])).unwrap().is_empty());
    }

    #[test]
    fn two_phase_read_never_trusts_size_ret_beyond_buffer() {
        // A broken device that claims to have written more than the buffer.
        let call = Cell::new(0);
        let buf = two_phase_read(|size, value, size_ret: *mut usize| {
            call.set(call.get() + 1);
            unsafe { *size_ret = if value.is_null() { 4 } else { size + 100 } };
            if !value.is_null() {
                unsafe { std::ptr::write_bytes(value.cast::<u8>(), 1, size) };
            }
            ffi::QDMI_SUCCESS
        })
        .unwrap();
        assert_eq!(buf, vec![1; 4]);
    }

    #[test]
    fn two_phase_read_propagates_probe_error() {
        let err = two_phase_read(|_, _, _| ffi::QDMI_ERROR_NOTSUPPORTED).unwrap_err();
        assert!(matches!(err, QdmiError::NotSupported));
    }

    #[test]
    fn split_keys_comma_separated_spec_format() {
        assert_eq!(
            split_result_keys(b"00,11\0").unwrap(),
            vec!["00".to_string(), "11".to_string()]
        );
        // Without trailing NUL as well.
        assert_eq!(
            split_result_keys(b"0101").unwrap(),
            vec!["0101".to_string()]
        );
    }

    #[test]
    fn split_keys_legacy_nul_separated() {
        assert_eq!(
            split_result_keys(b"00\x0011\0\0").unwrap(),
            vec!["00".to_string(), "11".to_string()]
        );
    }

    #[test]
    fn split_keys_empty_and_invalid_utf8() {
        assert!(split_result_keys(b"").unwrap().is_empty());
        assert!(split_result_keys(b"\0\0").unwrap().is_empty());
        assert!(matches!(
            split_result_keys(&[0xff, 0xfe, 0]),
            Err(QdmiError::ParseError(_))
        ));
    }

    fn sizes(v: &[usize]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_ne_bytes()).collect()
    }

    #[test]
    fn parse_histogram_pairs_keys_and_values() {
        let h = parse_histogram(b"00,11\0", &sizes(&[3, 5])).unwrap();
        assert_eq!(h, vec![("00".into(), 3), ("11".into(), 5)]);
    }

    #[test]
    fn parse_histogram_rejects_mismatch_and_bad_width() {
        assert!(matches!(
            parse_histogram(b"00,11\0", &sizes(&[3])),
            Err(QdmiError::ParseError(_))
        ));
        assert!(matches!(
            parse_histogram(b"00\0", &[1, 2, 3]),
            Err(QdmiError::ParseError(_))
        ));
    }
}
