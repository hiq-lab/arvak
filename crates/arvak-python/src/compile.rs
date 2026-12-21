//! Python wrappers for compilation types.

use pyo3::prelude::*;

use crate::circuit::PyCircuit;
use crate::qubits::PyQubitId;

/// Build and run the default pass pipeline, returning the compiled circuit
/// together with the final property set (layouts).
fn run_pipeline(
    circuit: &PyCircuit,
    coupling_map: Option<PyCouplingMap>,
    basis_gates: Option<PyBasisGates>,
    optimization_level: u8,
) -> PyResult<(arvak_ir::Circuit, arvak_compile::PropertySet)> {
    // The pass manager clamps to 3; from Python a level above 3 is almost
    // always a typo, so it is rejected instead of silently lowered.
    if optimization_level > 3 {
        return Err(pyo3::exceptions::PyValueError::new_err(format!(
            "optimization_level must be 0, 1, 2 or 3, got {optimization_level}"
        )));
    }
    let mut props = arvak_compile::PropertySet::new();
    props.coupling_map = coupling_map.map(|cm| cm.inner);
    props.basis_gates = basis_gates.map(|bg| bg.inner);
    let (pm, mut props) = arvak_compile::PassManagerBuilder::new()
        .with_optimization_level(optimization_level)
        .with_properties(props)
        .build();
    let mut dag = circuit.inner.clone().into_dag();

    pm.run(&mut dag, &mut props).map_err(|e| {
        pyo3::exceptions::PyRuntimeError::new_err(format!("Compilation failed: {e}"))
    })?;

    Ok((arvak_ir::Circuit::from_dag(dag), props))
}

/// Compile a circuit for target hardware.
///
/// Runs Arvak's full compilation pipeline: layout mapping, SWAP routing,
/// basis translation, and gate optimization.
///
/// Args:
///     circuit: An Arvak Circuit to compile.
///     coupling_map: Target device coupling map (optional).
///     basis_gates: Target native gate set (optional).
///     optimization_level: Optimization level 0-3 (default: 1).
///
/// Returns:
///     A new compiled Circuit ready for hardware execution.
///
/// Raises:
///     RuntimeError: If compilation fails.
#[pyfunction]
#[pyo3(signature = (circuit, coupling_map=None, basis_gates=None, optimization_level=1))]
pub fn compile(
    circuit: &PyCircuit,
    coupling_map: Option<PyCouplingMap>,
    basis_gates: Option<PyBasisGates>,
    optimization_level: u8,
) -> PyResult<PyCircuit> {
    let (inner, _) = run_pipeline(circuit, coupling_map, basis_gates, optimization_level)?;
    Ok(PyCircuit::wrap(inner))
}

/// Compile a circuit and also return the qubit layouts.
///
/// Routing permutes qubits: logical qubit `v` starts on physical qubit
/// `initial_layout.get_physical(v)` and ends on
/// `final_layout.get_physical(v)`. Without a coupling map no layout is
/// applied and both layouts are `None`.
///
/// Args:
///     circuit: An Arvak Circuit to compile.
///     coupling_map: Target device coupling map (optional).
///     basis_gates: Target native gate set (optional).
///     optimization_level: Optimization level 0-3 (default: 1).
///
/// Returns:
///     A tuple ``(compiled_circuit, initial_layout, final_layout)``.
///
/// Raises:
///     RuntimeError: If compilation fails.
#[pyfunction]
#[pyo3(signature = (circuit, coupling_map=None, basis_gates=None, optimization_level=1))]
pub fn compile_with_layout(
    circuit: &PyCircuit,
    coupling_map: Option<PyCouplingMap>,
    basis_gates: Option<PyBasisGates>,
    optimization_level: u8,
) -> PyResult<(PyCircuit, Option<PyLayout>, Option<PyLayout>)> {
    let (inner, props) = run_pipeline(circuit, coupling_map, basis_gates, optimization_level)?;
    Ok((
        PyCircuit::wrap(inner),
        props.initial_layout.map(|l| PyLayout { inner: l }),
        props.layout.map(|l| PyLayout { inner: l }),
    ))
}

/// A mapping from logical qubits to physical qubits.
///
/// The layout defines how logical qubits in a circuit map to physical
/// qubits on the target hardware.
#[pyclass(name = "Layout", from_py_object)]
#[derive(Clone)]
pub struct PyLayout {
    pub(crate) inner: arvak_compile::Layout,
}

#[pymethods]
impl PyLayout {
    /// Create a new empty layout.
    #[new]
    fn new() -> Self {
        Self {
            inner: arvak_compile::Layout::new(),
        }
    }

    /// Create a trivial layout (logical qubit i maps to physical qubit i).
    ///
    /// Args:
    ///     num_qubits: The number of qubits.
    ///
    /// Returns:
    ///     A Layout with trivial mapping.
    #[staticmethod]
    fn trivial(num_qubits: u32) -> Self {
        Self {
            inner: arvak_compile::Layout::trivial(num_qubits),
        }
    }

    /// Add a mapping from logical to physical qubit.
    ///
    /// Args:
    ///     logical: The logical qubit (QubitId or int).
    ///     physical: The physical qubit index.
    fn add(&mut self, logical: u32, physical: u32) {
        self.inner.add(arvak_ir::QubitId(logical), physical);
    }

    /// Get the physical qubit for a logical qubit.
    ///
    /// Args:
    ///     logical: The logical qubit index.
    ///
    /// Returns:
    ///     The physical qubit index, or None if not mapped.
    fn get_physical(&self, logical: u32) -> Option<u32> {
        self.inner.get_physical(arvak_ir::QubitId(logical))
    }

    /// Get the logical qubit for a physical qubit.
    ///
    /// Args:
    ///     physical: The physical qubit index.
    ///
    /// Returns:
    ///     The logical QubitId, or None if not mapped.
    fn get_logical(&self, physical: u32) -> Option<PyQubitId> {
        self.inner.get_logical(physical).map(|q| PyQubitId(q.0))
    }

    /// Swap two physical qubits in the layout.
    fn swap(&mut self, p1: u32, p2: u32) {
        self.inner.swap(p1, p2);
    }

    /// Get the number of mapped qubits.
    fn __len__(&self) -> usize {
        self.inner.len()
    }

    fn __repr__(&self) -> String {
        let mappings: Vec<String> = self
            .inner
            .iter()
            .map(|(l, p)| format!("{}→{}", l.0, p))
            .collect();
        format!("Layout({{{}}})", mappings.join(", "))
    }
}

/// Target device coupling map.
///
/// The coupling map defines which pairs of physical qubits can
/// interact with two-qubit gates.
#[pyclass(name = "CouplingMap", from_py_object)]
#[derive(Clone)]
pub struct PyCouplingMap {
    pub(crate) inner: arvak_compile::CouplingMap,
}

#[pymethods]
impl PyCouplingMap {
    /// Create a new coupling map with the given number of qubits.
    #[new]
    fn new(num_qubits: u32) -> Self {
        Self {
            inner: arvak_compile::CouplingMap::new(num_qubits),
        }
    }

    /// Add an edge between two qubits (bidirectional).
    fn add_edge(&mut self, q1: u32, q2: u32) {
        self.inner.add_edge(q1, q2);
    }

    /// Check if two qubits are directly connected.
    fn is_connected(&self, q1: u32, q2: u32) -> bool {
        self.inner.is_connected(q1, q2)
    }

    /// Get the number of physical qubits.
    #[getter]
    fn num_qubits(&self) -> u32 {
        self.inner.num_qubits()
    }

    /// Get the coupling edges as a list of tuples.
    fn edges(&self) -> Vec<(u32, u32)> {
        self.inner.edges().to_vec()
    }

    /// Calculate shortest path distance between two qubits.
    ///
    /// Returns None if the qubits are not connected.
    fn distance(&self, from: u32, to: u32) -> Option<u32> {
        self.inner.distance(from, to)
    }

    /// Create a linear coupling map (0-1-2-3-...).
    #[staticmethod]
    fn linear(n: u32) -> Self {
        Self {
            inner: arvak_compile::CouplingMap::linear(n),
        }
    }

    /// Create a fully connected coupling map.
    #[staticmethod]
    fn full(n: u32) -> Self {
        Self {
            inner: arvak_compile::CouplingMap::full(n),
        }
    }

    /// Create a star topology (center qubit connected to all others).
    #[staticmethod]
    fn star(n: u32) -> Self {
        Self {
            inner: arvak_compile::CouplingMap::star(n),
        }
    }

    /// Create a coupling map from an explicit edge list.
    ///
    /// Args:
    ///     num_qubits: Total number of physical qubits.
    ///     edges: List of (q1, q2) tuples representing bidirectional edges.
    ///
    /// Raises:
    ///     ValueError: If an edge names a qubit >= num_qubits or is a self-loop.
    #[staticmethod]
    fn from_edge_list(num_qubits: u32, edges: Vec<(u32, u32)>) -> PyResult<Self> {
        // Out-of-range indices used to panic inside the distance-matrix
        // precomputation, which aborted the interpreter.
        if let Some(&(a, b)) = edges
            .iter()
            .find(|&&(a, b)| a >= num_qubits || b >= num_qubits)
        {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "edge ({a}, {b}) references a qubit outside 0..{num_qubits}"
            )));
        }
        if let Some(&(a, _)) = edges.iter().find(|&&(a, b)| a == b) {
            return Err(pyo3::exceptions::PyValueError::new_err(format!(
                "edge ({a}, {a}) is a self-loop"
            )));
        }
        Ok(Self {
            inner: arvak_compile::CouplingMap::from_edge_list(num_qubits, &edges),
        })
    }

    fn __repr__(&self) -> String {
        format!(
            "CouplingMap(num_qubits={}, edges={})",
            self.inner.num_qubits(),
            self.inner.edges().len()
        )
    }
}

/// Basis gates for the target device.
///
/// The basis gates define the native gate set that the target
/// hardware supports.
#[pyclass(name = "BasisGates", from_py_object)]
#[derive(Clone)]
pub struct PyBasisGates {
    pub(crate) inner: arvak_compile::BasisGates,
}

#[pymethods]
impl PyBasisGates {
    /// Create a new basis gates set from a list of gate names.
    #[new]
    fn new(gates: Vec<String>) -> Self {
        Self {
            inner: arvak_compile::BasisGates::new(gates),
        }
    }

    /// Check if a gate is in the basis.
    fn contains(&self, gate: &str) -> bool {
        self.inner.contains(gate)
    }

    /// Get the basis gates as a list.
    fn gates(&self) -> Vec<String> {
        self.inner.gates().to_vec()
    }

    /// Create IQM basis gates (PRX + CZ).
    #[staticmethod]
    fn iqm() -> Self {
        Self {
            inner: arvak_compile::BasisGates::iqm(),
        }
    }

    /// Create IBM basis gates (RZ + SX + X + CX).
    #[staticmethod]
    fn ibm() -> Self {
        Self {
            inner: arvak_compile::BasisGates::ibm(),
        }
    }

    /// Create IBM Heron basis gates (RZ + SX + X + CZ + RX + RZZ).
    #[staticmethod]
    fn heron() -> Self {
        Self {
            inner: arvak_compile::BasisGates::heron(),
        }
    }

    /// Create IBM Eagle basis gates (RZ + SX + X + ECR).
    #[staticmethod]
    fn eagle() -> Self {
        Self {
            inner: arvak_compile::BasisGates::eagle(),
        }
    }

    /// Create neutral-atom basis gates (RZ + RX + RY + CZ).
    #[staticmethod]
    fn neutral_atom() -> Self {
        Self {
            inner: arvak_compile::BasisGates::neutral_atom(),
        }
    }

    /// Create a universal basis (all standard gates).
    #[staticmethod]
    fn universal() -> Self {
        Self {
            inner: arvak_compile::BasisGates::universal(),
        }
    }

    fn __repr__(&self) -> String {
        format!("BasisGates({:?})", self.inner.gates())
    }
}

/// Properties shared between compilation passes.
///
/// The PropertySet allows passes to communicate by storing target
/// configuration and intermediate results.
#[pyclass(name = "PropertySet")]
pub struct PyPropertySet {
    pub(crate) inner: arvak_compile::PropertySet,
}

#[pymethods]
impl PyPropertySet {
    /// Create a new empty property set.
    #[new]
    fn new() -> Self {
        Self {
            inner: arvak_compile::PropertySet::new(),
        }
    }

    /// Set the layout.
    fn set_layout(&mut self, layout: PyLayout) {
        self.inner.layout = Some(layout.inner);
    }

    /// Get the layout.
    fn get_layout(&self) -> Option<PyLayout> {
        self.inner.layout.clone().map(|l| PyLayout { inner: l })
    }

    /// Set the coupling map.
    fn set_coupling_map(&mut self, coupling_map: PyCouplingMap) {
        self.inner.coupling_map = Some(coupling_map.inner);
    }

    /// Get the coupling map.
    fn get_coupling_map(&self) -> Option<PyCouplingMap> {
        self.inner
            .coupling_map
            .clone()
            .map(|c| PyCouplingMap { inner: c })
    }

    /// Set the basis gates.
    fn set_basis_gates(&mut self, basis_gates: PyBasisGates) {
        self.inner.basis_gates = Some(basis_gates.inner);
    }

    /// Get the basis gates.
    fn get_basis_gates(&self) -> Option<PyBasisGates> {
        self.inner
            .basis_gates
            .clone()
            .map(|b| PyBasisGates { inner: b })
    }

    /// Configure the property set with target hardware.
    ///
    /// Args:
    ///     coupling_map: The device coupling map.
    ///     basis_gates: The native gate set.
    ///
    /// Returns:
    ///     self for method chaining.
    fn with_target(
        mut slf: PyRefMut<'_, Self>,
        coupling_map: PyCouplingMap,
        basis_gates: PyBasisGates,
    ) -> PyRefMut<'_, Self> {
        slf.inner.coupling_map = Some(coupling_map.inner);
        slf.inner.basis_gates = Some(basis_gates.inner);
        slf
    }

    fn __repr__(&self) -> String {
        let has_layout = self.inner.layout.is_some();
        let has_coupling = self.inner.coupling_map.is_some();
        let has_basis = self.inner.basis_gates.is_some();
        format!(
            "PropertySet(layout={}, coupling_map={}, basis_gates={})",
            has_layout, has_coupling, has_basis
        )
    }
}
