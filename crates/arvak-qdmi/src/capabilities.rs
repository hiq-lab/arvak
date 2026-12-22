// SPDX-License-Identifier: Apache-2.0
//! Structured device capability model.
//!
//! Queries a QDMI device session for all available properties and assembles
//! them into a [`DeviceCapabilities`] struct that the Arvak compiler can
//! consume for topology-aware routing, noise-aware optimisation, and gate
//! decomposition.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use crate::error::{QdmiError, Result};
use crate::ffi;
use crate::format::CircuitFormat;
use crate::session::DeviceSession;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Opaque identifier for a qubit site on a device.
///
/// We store the raw pointer value as a `usize` so that `SiteId` is `Copy`,
/// `Hash`, etc. The actual pointer is only meaningful within a single session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SiteId(pub usize);

/// Opaque identifier for a gate operation on a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OperationId(pub usize);

/// Complete device capabilities extracted from QDMI.
#[derive(Debug, Clone)]
pub struct DeviceCapabilities {
    /// Human-readable device name.
    pub name: String,

    /// Device version (if reported).
    pub version: Option<String>,

    /// Device status code.
    pub status: Option<i32>,

    /// Total number of qubits.
    pub num_qubits: usize,

    /// `QDMI_DEVICE_PROPERTY_DURATIONSCALEFACTOR`: raw `uint64_t` durations
    /// times this factor give a value in [`Self::duration_unit`] (default 1.0).
    pub duration_scale_factor: f64,

    /// `QDMI_DEVICE_PROPERTY_DURATIONUNIT` (e.g. `"ns"`), if reported. Durations
    /// in [`SiteProperties`] / [`OperationProperties`] are already converted to
    /// [`Duration`] using this unit; when the device reports no unit, scaled
    /// values are taken to be seconds.
    pub duration_unit: Option<String>,

    /// Ordered list of site (qubit) identifiers.
    pub sites: Vec<SiteId>,

    /// Qubit connectivity graph.
    pub coupling_map: CouplingMap,

    /// Available gate operations.
    pub operations: Vec<OperationId>,

    /// Per-qubit physical properties.
    pub site_properties: HashMap<SiteId, SiteProperties>,

    /// Per-gate properties, keyed by (operation, site-tuple).
    pub operation_properties: HashMap<OperationId, OperationProperties>,

    /// Circuit formats the device can accept.
    pub supported_formats: Vec<CircuitFormat>,
}

/// Per-qubit properties (QDMI v1.3.2 spec-compliant).
#[derive(Debug, Clone, Default)]
pub struct SiteProperties {
    /// Site index (required in QDMI v1.3.2).
    pub index: Option<usize>,
    /// T₁ relaxation time.
    pub t1: Option<Duration>,
    /// T₂ dephasing time.
    pub t2: Option<Duration>,
    /// Site name (optional).
    pub name: Option<String>,
}

/// Per-gate properties (QDMI v1.3.2 spec-compliant).
#[derive(Debug, Clone, Default)]
pub struct OperationProperties {
    /// Gate name (e.g. "cx", "rz", "h").
    pub name: Option<String>,
    /// Gate execution time.
    pub duration: Option<Duration>,
    /// Gate fidelity (0.0 – 1.0).
    pub fidelity: Option<f64>,
    /// Number of qubits this gate acts on.
    pub num_qubits: Option<usize>,
    /// Number of parameters this gate takes.
    pub num_parameters: Option<usize>,
}

// ---------------------------------------------------------------------------
// Coupling map
// ---------------------------------------------------------------------------

/// Sparse directed graph representing qubit connectivity.
#[derive(Debug, Clone, Default)]
pub struct CouplingMap {
    edges: Vec<(SiteId, SiteId)>,
    adjacency: HashMap<SiteId, Vec<SiteId>>,
}

impl CouplingMap {
    /// Build from QDMI-style flat pairs `[(a0,b0), (a1,b1), ...]`.
    pub fn from_pairs(pairs: Vec<(SiteId, SiteId)>) -> Self {
        let mut adjacency: HashMap<SiteId, Vec<SiteId>> = HashMap::new();
        for &(a, b) in &pairs {
            adjacency.entry(a).or_default().push(b);
        }
        Self {
            edges: pairs,
            adjacency,
        }
    }

    /// All directed edges.
    pub fn edges(&self) -> &[(SiteId, SiteId)] {
        &self.edges
    }

    /// Number of directed edges.
    pub fn num_edges(&self) -> usize {
        self.edges.len()
    }

    /// Whether a directed edge `a → b` exists.
    pub fn is_connected(&self, a: SiteId, b: SiteId) -> bool {
        self.adjacency.get(&a).is_some_and(|nbrs| nbrs.contains(&b))
    }

    /// Neighbours reachable from `site` in one hop.
    pub fn neighbors(&self, site: SiteId) -> &[SiteId] {
        self.adjacency.get(&site).map_or(&[], |v| v.as_slice())
    }

    /// BFS shortest-path distance from `from` to `to`. Returns `None` if
    /// unreachable.
    pub fn distance(&self, from: SiteId, to: SiteId) -> Option<usize> {
        if from == to {
            return Some(0);
        }

        let mut visited: HashMap<SiteId, usize> = HashMap::new();
        let mut queue = VecDeque::new();

        visited.insert(from, 0);
        queue.push_back(from);

        while let Some(current) = queue.pop_front() {
            let d = visited[&current];
            for &nbr in self.neighbors(current) {
                if nbr == to {
                    return Some(d + 1);
                }
                if let std::collections::hash_map::Entry::Vacant(e) = visited.entry(nbr) {
                    e.insert(d + 1);
                    queue.push_back(nbr);
                }
            }
        }

        None
    }

    /// Diameter: the maximum shortest-path distance between any two connected
    /// sites.
    pub fn diameter(&self) -> Option<usize> {
        let sites: Vec<_> = self.adjacency.keys().copied().collect();
        let mut max_d = 0usize;
        for &a in &sites {
            for &b in &sites {
                if let Some(d) = self.distance(a, b) {
                    max_d = max_d.max(d);
                }
            }
        }
        if max_d == 0 && sites.len() > 1 {
            None // disconnected
        } else {
            Some(max_d)
        }
    }
}

// ---------------------------------------------------------------------------
// Capability query orchestrator
// ---------------------------------------------------------------------------

impl DeviceCapabilities {
    /// Query all available capabilities from a QDMI device session.
    ///
    /// Properties that the device does not support are silently set to `None`.
    /// Only truly fatal errors (e.g. session failure) propagate.
    pub fn query(session: &DeviceSession<'_>) -> Result<Self> {
        // -- Device-level properties -----------------------------------------

        let name = session
            .query_device_string(ffi::QDMI_DEVICE_PROPERTY_NAME)
            .unwrap_or_else(|_| "<unnamed>".into());

        let version = session
            .query_device_string(ffi::QDMI_DEVICE_PROPERTY_VERSION)
            .ok();

        let status = session
            .raw_query_device_property(ffi::QDMI_DEVICE_PROPERTY_STATUS)
            .ok()
            .and_then(|buf| {
                if buf.len() >= std::mem::size_of::<i32>() {
                    Some(i32::from_ne_bytes(buf[..4].try_into().unwrap()))
                } else {
                    None
                }
            });

        let num_qubits = session
            .query_device_usize(ffi::QDMI_DEVICE_PROPERTY_QUBITSNUM)
            .unwrap_or(0);

        // Duration scale factor (spec default 1.0) and unit. Physical duration
        // = raw * scale factor, expressed in DURATIONUNIT.
        let duration_scale_factor = session
            .query_device_f64(ffi::QDMI_DEVICE_PROPERTY_DURATIONSCALEFACTOR)
            .unwrap_or(1.0);
        let duration_unit = session
            .query_device_string(ffi::QDMI_DEVICE_PROPERTY_DURATIONUNIT)
            .ok()
            .filter(|u| !u.is_empty());
        let seconds_per_unit = match duration_unit.as_deref() {
            None => 1.0,
            Some(unit) => unit_to_seconds(unit).unwrap_or_else(|| {
                tracing::warn!("unknown QDMI duration unit '{unit}'; assuming seconds");
                1.0
            }),
        };
        // Raw value → seconds.
        let raw_to_seconds = duration_scale_factor * seconds_per_unit;

        // -- Sites -----------------------------------------------------------

        let sites = query_sites(session)?;

        // -- Coupling map ----------------------------------------------------

        let coupling_map = query_coupling_map(session)?;

        // -- Operations ------------------------------------------------------

        let operations = query_operations(session)?;

        // -- Per-site properties ---------------------------------------------

        let mut site_properties = HashMap::new();
        for &site in &sites {
            let props = query_site_properties(session, site, raw_to_seconds)?;
            site_properties.insert(site, props);
        }

        // -- Per-operation properties ----------------------------------------

        let mut operation_properties = HashMap::new();
        for &op in &operations {
            let props = query_operation_props(session, op, raw_to_seconds)?;
            operation_properties.insert(op, props);
        }

        // -- Supported formats -----------------------------------------------

        let supported_formats = query_supported_formats(session);

        Ok(Self {
            name,
            version,
            status,
            num_qubits,
            duration_scale_factor,
            duration_unit,
            sites,
            coupling_map,
            operations,
            site_properties,
            operation_properties,
            supported_formats,
        })
    }
}

impl DeviceCapabilities {
    /// Map each site handle to its program index (`QDMI_SITE_PROPERTY_INDEX`,
    /// required by the spec). Sites without a reported index fall back to
    /// their position in [`Self::sites`].
    pub fn site_indices(&self) -> HashMap<SiteId, usize> {
        self.sites
            .iter()
            .enumerate()
            .map(|(pos, site)| {
                let idx = self
                    .site_properties
                    .get(site)
                    .and_then(|p| p.index)
                    .unwrap_or(pos);
                (*site, idx)
            })
            .collect()
    }

    /// The coupling map as `(control, target)` program indices, ready for a
    /// compiler coupling map. Edges with a site that is not in
    /// [`Self::sites`] are skipped. Empty when the device reports no coupling
    /// map (QDMI: all-to-all connectivity).
    pub fn coupling_edges(&self) -> Vec<(usize, usize)> {
        let index = self.site_indices();
        self.coupling_map
            .edges()
            .iter()
            .filter_map(|(a, b)| Some((*index.get(a)?, *index.get(b)?)))
            .collect()
    }

    /// Names of all operations that reported a name, in device order.
    pub fn operation_names(&self) -> Vec<String> {
        self.operations
            .iter()
            .filter_map(|op| self.operation_properties.get(op)?.name.clone())
            .collect()
    }
}

/// Seconds per QDMI duration unit. QDMI requires a "known SI unit"; the
/// common spellings are accepted.
fn unit_to_seconds(unit: &str) -> Option<f64> {
    Some(match unit.trim() {
        "s" => 1.0,
        "ms" => 1e-3,
        "us" | "\u{b5}s" | "\u{3bc}s" => 1e-6,
        "ns" => 1e-9,
        "ps" => 1e-12,
        "fs" => 1e-15,
        _ => return None,
    })
}

/// `Duration::from_secs_f64` panics on negative, NaN or overflowing input; a
/// misbehaving device must not be able to crash the caller, so such values
/// are dropped (`None`).
fn seconds_to_duration(secs: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(secs).ok()
}

// ---------------------------------------------------------------------------
// Internal query helpers
// ---------------------------------------------------------------------------

/// Retrieve the list of site handles from the device.
fn query_sites(session: &DeviceSession<'_>) -> Result<Vec<SiteId>> {
    let buf = match session.raw_query_device_property(ffi::QDMI_DEVICE_PROPERTY_SITES) {
        Ok(b) => b,
        Err(QdmiError::NotSupported) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let ptr_size = std::mem::size_of::<ffi::QdmiSite>();
    if buf.len() % ptr_size != 0 {
        return Err(QdmiError::ParseError(format!(
            "sites buffer length {} not a multiple of pointer size {}",
            buf.len(),
            ptr_size
        )));
    }

    let count = buf.len() / ptr_size;
    let sites: Vec<SiteId> = (0..count)
        .map(|i| {
            let offset = i * ptr_size;
            let ptr_bytes = &buf[offset..offset + ptr_size];
            let raw = usize::from_ne_bytes(ptr_bytes.try_into().unwrap());
            SiteId(raw)
        })
        .collect();

    tracing::debug!("queried {} sites from device", sites.len());
    Ok(sites)
}

/// Parse the coupling map from the device.
///
/// The QDMI coupling map is returned as a flat array of `QDMI_Site` pairs:
/// `[a0, b0, a1, b1, ...]` where each `(aᵢ, bᵢ)` is a directed edge.
fn query_coupling_map(session: &DeviceSession<'_>) -> Result<CouplingMap> {
    let buf = match session.raw_query_device_property(ffi::QDMI_DEVICE_PROPERTY_COUPLINGMAP) {
        Ok(b) => b,
        Err(QdmiError::NotSupported) => {
            tracing::warn!("device does not report a coupling map");
            return Ok(CouplingMap::default());
        }
        Err(e) => return Err(e),
    };

    let ptr_size = std::mem::size_of::<ffi::QdmiSite>();
    let pair_size = ptr_size * 2;

    if buf.is_empty() {
        return Ok(CouplingMap::default());
    }

    if buf.len() % pair_size != 0 {
        return Err(QdmiError::ParseError(format!(
            "coupling map buffer length {} not a multiple of pair size {}",
            buf.len(),
            pair_size
        )));
    }

    let num_pairs = buf.len() / pair_size;
    let mut pairs = Vec::with_capacity(num_pairs);

    for i in 0..num_pairs {
        let offset = i * pair_size;
        let a_bytes = &buf[offset..offset + ptr_size];
        let b_bytes = &buf[offset + ptr_size..offset + pair_size];
        let a = SiteId(usize::from_ne_bytes(a_bytes.try_into().unwrap()));
        let b = SiteId(usize::from_ne_bytes(b_bytes.try_into().unwrap()));
        pairs.push((a, b));
    }

    tracing::debug!("queried coupling map with {} edges", pairs.len());
    Ok(CouplingMap::from_pairs(pairs))
}

/// Retrieve the list of operation handles.
fn query_operations(session: &DeviceSession<'_>) -> Result<Vec<OperationId>> {
    let buf = match session.raw_query_device_property(ffi::QDMI_DEVICE_PROPERTY_OPERATIONS) {
        Ok(b) => b,
        Err(QdmiError::NotSupported) => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };

    let ptr_size = std::mem::size_of::<ffi::QdmiOperation>();
    if buf.len() % ptr_size != 0 {
        return Err(QdmiError::ParseError(
            "operations buffer not aligned to pointer size".into(),
        ));
    }

    let count = buf.len() / ptr_size;
    let ops: Vec<OperationId> = (0..count)
        .map(|i| {
            let offset = i * ptr_size;
            let raw = usize::from_ne_bytes(buf[offset..offset + ptr_size].try_into().unwrap());
            OperationId(raw)
        })
        .collect();

    tracing::debug!("queried {} operations from device", ops.len());
    Ok(ops)
}

/// Query per-site physical properties, gracefully handling unsupported ones.
#[allow(clippy::cast_precision_loss)]
fn query_site_properties(
    session: &DeviceSession<'_>,
    site: SiteId,
    raw_to_seconds: f64,
) -> Result<SiteProperties> {
    let site_ptr = site.0 as ffi::QdmiSite;

    // Index (usize, but stored as size_t by QDMI)
    let index = match session.raw_query_site_property(site_ptr, ffi::QDMI_SITE_PROPERTY_INDEX) {
        Ok(buf) if buf.len() >= std::mem::size_of::<usize>() => Some(usize::from_ne_bytes(
            buf[..std::mem::size_of::<usize>()].try_into().unwrap(),
        )),
        _ => None,
    };

    // T1 and T2: raw uint64_t values; scale factor and unit give seconds
    let t1 = session
        .query_site_u64_optional(site_ptr, ffi::QDMI_SITE_PROPERTY_T1)?
        .and_then(|raw| seconds_to_duration(raw as f64 * raw_to_seconds));

    let t2 = session
        .query_site_u64_optional(site_ptr, ffi::QDMI_SITE_PROPERTY_T2)?
        .and_then(|raw| seconds_to_duration(raw as f64 * raw_to_seconds));

    // Site name
    let name = match session.raw_query_site_property(site_ptr, ffi::QDMI_SITE_PROPERTY_NAME) {
        Ok(buf) => std::ffi::CStr::from_bytes_until_nul(&buf)
            .ok()
            .and_then(|c| c.to_str().ok())
            .map(std::string::ToString::to_string),
        Err(_) => None,
    };

    Ok(SiteProperties {
        index,
        t1,
        t2,
        name,
    })
}

/// Query per-operation properties.
#[allow(clippy::cast_precision_loss)]
fn query_operation_props(
    session: &DeviceSession<'_>,
    op: OperationId,
    raw_to_seconds: f64,
) -> Result<OperationProperties> {
    let op_ptr = op.0 as ffi::QdmiOperation;

    // Name (string property)
    let name = {
        match session.raw_query_operation_property(
            op_ptr,
            &[],
            &[],
            ffi::QDMI_OPERATION_PROPERTY_NAME,
        ) {
            Ok(buf) => std::ffi::CStr::from_bytes_until_nul(&buf)
                .ok()
                .and_then(|c| c.to_str().ok())
                .map(std::string::ToString::to_string),
            Err(_) => None,
        }
    };

    // Duration: raw uint64_t * scale factor → Duration
    let duration = {
        match session.raw_query_operation_property(
            op_ptr,
            &[],
            &[],
            ffi::QDMI_OPERATION_PROPERTY_DURATION,
        ) {
            Ok(buf) if buf.len() >= std::mem::size_of::<u64>() => {
                let raw = u64::from_ne_bytes(buf[..8].try_into().unwrap());
                seconds_to_duration(raw as f64 * raw_to_seconds)
            }
            _ => None,
        }
    };

    let fidelity =
        session.query_operation_f64_optional(op_ptr, ffi::QDMI_OPERATION_PROPERTY_FIDELITY)?;

    let num_qubits = {
        match session.raw_query_operation_property(
            op_ptr,
            &[],
            &[],
            ffi::QDMI_OPERATION_PROPERTY_QUBITSNUM,
        ) {
            Ok(buf) if buf.len() >= std::mem::size_of::<usize>() => Some(usize::from_ne_bytes(
                buf[..std::mem::size_of::<usize>()].try_into().unwrap(),
            )),
            _ => None,
        }
    };

    let num_parameters = {
        match session.raw_query_operation_property(
            op_ptr,
            &[],
            &[],
            ffi::QDMI_OPERATION_PROPERTY_PARAMETERSNUM,
        ) {
            Ok(buf) if buf.len() >= std::mem::size_of::<usize>() => Some(usize::from_ne_bytes(
                buf[..std::mem::size_of::<usize>()].try_into().unwrap(),
            )),
            _ => None,
        }
    };

    Ok(OperationProperties {
        name,
        duration,
        fidelity,
        num_qubits,
        num_parameters,
    })
}

/// Query supported circuit formats from the device.
///
/// If the device reports `QDMI_DEVICE_PROPERTY_SUPPORTEDPROGRAMFORMATS`, we
/// parse the array of `QDMI_Program_Format` (`c_int`) values and map them to
/// `CircuitFormat`. Otherwise we fall back to `[OpenQasm3]`.
fn query_supported_formats(session: &DeviceSession<'_>) -> Vec<CircuitFormat> {
    if let Ok(buf) =
        session.raw_query_device_property(ffi::QDMI_DEVICE_PROPERTY_SUPPORTEDPROGRAMFORMATS)
    {
        let int_size = std::mem::size_of::<i32>();
        if buf.len() % int_size != 0 || buf.is_empty() {
            tracing::warn!(
                "supported program formats buffer has unexpected size {}; falling back",
                buf.len()
            );
            return vec![CircuitFormat::OpenQasm3];
        }
        let count = buf.len() / int_size;
        let formats: Vec<CircuitFormat> = (0..count)
            .filter_map(|i| {
                let offset = i * int_size;
                let fmt_code =
                    i32::from_ne_bytes(buf[offset..offset + int_size].try_into().unwrap());
                CircuitFormat::from_qdmi_format(fmt_code)
            })
            .collect();
        if formats.is_empty() {
            tracing::warn!("device reported formats but none are supported by Arvak; falling back");
            vec![CircuitFormat::OpenQasm3]
        } else {
            tracing::debug!("device supports formats: {formats:?}");
            formats
        }
    } else {
        tracing::debug!(
            "device does not report supported program formats; defaulting to OpenQASM 3"
        );
        vec![CircuitFormat::OpenQasm3]
    }
}

// ---------------------------------------------------------------------------
// Unit tests for CouplingMap
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn linear_3q() -> CouplingMap {
        // 0 ↔ 1 ↔ 2
        CouplingMap::from_pairs(vec![
            (SiteId(0), SiteId(1)),
            (SiteId(1), SiteId(0)),
            (SiteId(1), SiteId(2)),
            (SiteId(2), SiteId(1)),
        ])
    }

    #[test]
    fn test_connectivity() {
        let cm = linear_3q();
        assert!(cm.is_connected(SiteId(0), SiteId(1)));
        assert!(cm.is_connected(SiteId(1), SiteId(0)));
        assert!(!cm.is_connected(SiteId(0), SiteId(2)));
    }

    #[test]
    fn test_neighbors() {
        let cm = linear_3q();
        let n = cm.neighbors(SiteId(1));
        assert_eq!(n.len(), 2);
        assert!(n.contains(&SiteId(0)));
        assert!(n.contains(&SiteId(2)));
    }

    #[test]
    fn test_distance() {
        let cm = linear_3q();
        assert_eq!(cm.distance(SiteId(0), SiteId(0)), Some(0));
        assert_eq!(cm.distance(SiteId(0), SiteId(1)), Some(1));
        assert_eq!(cm.distance(SiteId(0), SiteId(2)), Some(2));
    }

    #[test]
    fn test_distance_unreachable() {
        // Directed graph: 0 → 1 (no reverse)
        let cm = CouplingMap::from_pairs(vec![(SiteId(0), SiteId(1))]);
        assert_eq!(cm.distance(SiteId(0), SiteId(1)), Some(1));
        assert_eq!(cm.distance(SiteId(1), SiteId(0)), None);
    }

    #[test]
    fn test_diameter() {
        let cm = linear_3q();
        assert_eq!(cm.diameter(), Some(2));
    }

    #[test]
    fn test_empty_coupling_map() {
        let cm = CouplingMap::default();
        assert_eq!(cm.num_edges(), 0);
    }

    #[test]
    fn test_star_topology() {
        // 0 is the hub connected to 1,2,3
        let cm = CouplingMap::from_pairs(vec![
            (SiteId(0), SiteId(1)),
            (SiteId(1), SiteId(0)),
            (SiteId(0), SiteId(2)),
            (SiteId(2), SiteId(0)),
            (SiteId(0), SiteId(3)),
            (SiteId(3), SiteId(0)),
        ]);
        assert_eq!(cm.distance(SiteId(1), SiteId(2)), Some(2));
        assert_eq!(cm.distance(SiteId(1), SiteId(3)), Some(2));
        assert_eq!(cm.neighbors(SiteId(0)).len(), 3);
    }
}
