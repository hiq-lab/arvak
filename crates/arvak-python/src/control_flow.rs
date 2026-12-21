//! Classical feed-forward (`if`/`else`) for the Python bindings.
//!
//! - [`PyCondition`] (`arvak.Condition`): a condition on classical bits.
//! - [`PyIfTest`] / [`PyElse`]: the Qiskit-style context managers returned by
//!   `Circuit.if_test(...)`:
//!
//! ```python
//! with qc.if_test((0, 1)) as else_:
//!     qc.x(1)
//! with else_:
//!     qc.z(1)
//! ```
//!
//! While a body is open, the circuit's builder methods write into a scratch
//! circuit of the same width (swapped in on `__enter__`, swapped back on
//! `__exit__`), so every existing gate method works inside a body.
//! - [`PyIfElseOp`] (`arvak.IfElseOp`): read-only view of a block.

use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;

use arvak_ir::{ClbitId, Condition, IfElse, Instruction, NodeIndex};

use crate::circuit::PyCircuit;
use crate::error::ir_to_py_err;
use crate::qubits::{PyClbitId, PyQubitId};

/// A classical condition, evaluated once when control reaches the block.
///
/// Build with `Condition.bit(clbit, value=True)` or
/// `Condition.register(clbits, value)` (`clbits[0]` is the least
/// significant bit, OpenQASM 3 / Qiskit convention).
#[pyclass(name = "Condition", from_py_object)]
#[derive(Clone)]
pub struct PyCondition {
    pub(crate) inner: Condition,
}

#[pymethods]
impl PyCondition {
    /// `clbit == value`.
    #[staticmethod]
    #[pyo3(signature = (clbit, value=None))]
    fn bit(clbit: &Bound<'_, PyAny>, value: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let value = match value {
            Some(v) => bool_of(v)?,
            None => true,
        };
        Ok(Self {
            inner: Condition::bit(clbit_of(clbit)?, value),
        })
    }

    /// `int(clbits) == value`, `clbits[0]` least significant.
    #[staticmethod]
    fn register(clbits: &Bound<'_, PyAny>, value: u64) -> PyResult<Self> {
        let bits = clbit_list(clbits)?;
        let inner =
            Condition::register(bits, value).map_err(|e| PyValueError::new_err(e.to_string()))?;
        Ok(Self { inner })
    }

    /// `"bit"` or `"register"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match self.inner {
            Condition::Bit { .. } => "bit",
            Condition::Register { .. } => "register",
        }
    }

    /// The classical bit indices read (LSB first for registers).
    #[getter]
    fn clbits(&self) -> Vec<u32> {
        self.inner.clbits().iter().map(|c| c.0).collect()
    }

    /// The compared value (0/1 for a bit condition).
    #[getter]
    fn value(&self) -> u64 {
        match &self.inner {
            Condition::Bit { value, .. } => u64::from(*value),
            Condition::Register { value, .. } => *value,
        }
    }

    fn __eq__(&self, other: &PyCondition) -> bool {
        self.inner.clone().normalized() == other.inner.clone().normalized()
    }

    fn __repr__(&self) -> String {
        match &self.inner {
            Condition::Bit { clbit, value } => {
                format!(
                    "Condition.bit({}, {})",
                    clbit.0,
                    if *value { "True" } else { "False" }
                )
            }
            Condition::Register { clbits, value } => format!(
                "Condition.register([{}], {value})",
                clbits
                    .iter()
                    .map(|c| c.0.to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

fn clbit_of(obj: &Bound<'_, PyAny>) -> PyResult<ClbitId> {
    if let Ok(c) = obj.extract::<PyClbitId>() {
        return Ok(c.into());
    }
    if obj.extract::<bool>().is_ok() && obj.extract::<u32>().is_err() {
        return Err(PyTypeError::new_err("expected a clbit index or ClbitId"));
    }
    obj.extract::<u32>()
        .map(ClbitId)
        .map_err(|_| PyTypeError::new_err("expected a clbit index or ClbitId"))
}

fn clbit_list(obj: &Bound<'_, PyAny>) -> PyResult<Vec<ClbitId>> {
    if obj.extract::<String>().is_ok() {
        return Err(PyTypeError::new_err("expected a list of clbits"));
    }
    let items: Vec<Bound<'_, PyAny>> = obj
        .extract()
        .map_err(|_| PyTypeError::new_err("expected a list of clbits"))?;
    items.iter().map(clbit_of).collect()
}

fn bool_of(obj: &Bound<'_, PyAny>) -> PyResult<bool> {
    if let Ok(b) = obj.extract::<bool>() {
        return Ok(b);
    }
    match obj.extract::<u64>() {
        Ok(0) => Ok(false),
        Ok(1) => Ok(true),
        _ => Err(PyValueError::new_err(
            "a single-bit condition compares against True/False/0/1",
        )),
    }
}

/// Convert a Python condition specification.
///
/// Accepted forms:
/// - an `arvak.Condition`;
/// - `(clbit, value)` with `clbit` an int or `ClbitId` and `value` a bool or 0/1;
/// - `(clbits, value)` with `clbits` a list of ints / `ClbitId` (LSB first);
/// - `(creg_name, value)` for a register added with `add_creg`.
pub(crate) fn condition_of(
    circuit: &arvak_ir::Circuit,
    obj: &Bound<'_, PyAny>,
) -> PyResult<Condition> {
    if let Ok(c) = obj.extract::<PyCondition>() {
        return Ok(c.inner);
    }
    let Ok((target, value)) = obj.extract::<(Bound<'_, PyAny>, Bound<'_, PyAny>)>() else {
        return Err(PyTypeError::new_err(
            "condition must be a Condition or a (clbit | [clbits] | creg_name, value) tuple",
        ));
    };
    if let Ok(name) = target.extract::<String>() {
        let mut bits: Vec<(u32, ClbitId)> = circuit
            .clbits()
            .iter()
            .filter(|c| c.register.as_deref() == Some(name.as_str()))
            .map(|c| (c.index.unwrap_or(0), c.id))
            .collect();
        if bits.is_empty() {
            return Err(PyValueError::new_err(format!(
                "no classical register named '{name}'"
            )));
        }
        bits.sort_unstable();
        let value = value
            .extract::<u64>()
            .map_err(|_| PyTypeError::new_err("register value must be a non-negative int"))?;
        return Condition::register(bits.into_iter().map(|(_, c)| c), value)
            .map(Condition::normalized)
            .map_err(|e| PyValueError::new_err(e.to_string()));
    }
    if target.extract::<PyClbitId>().is_ok() || target.extract::<u32>().is_ok() {
        return Ok(Condition::bit(clbit_of(&target)?, bool_of(&value)?));
    }
    let bits = clbit_list(&target)?;
    let value = value
        .extract::<u64>()
        .map_err(|_| PyTypeError::new_err("register value must be a non-negative int"))?;
    Condition::register(bits, value).map_err(|e| PyValueError::new_err(e.to_string()))
}

/// Check that a body circuit has the outer circuit's width.
pub(crate) fn check_width(
    outer: &arvak_ir::Circuit,
    body: &arvak_ir::Circuit,
    what: &str,
) -> PyResult<()> {
    if body.num_qubits() != outer.num_qubits() || body.num_clbits() != outer.num_clbits() {
        return Err(PyValueError::new_err(format!(
            "{what} has {} qubits / {} clbits but the circuit has {} / {}; bodies must have \
             the same width",
            body.num_qubits(),
            body.num_clbits(),
            outer.num_qubits(),
            outer.num_clbits()
        )));
    }
    Ok(())
}

/// Append a block; returns its node (or `None` if both bodies were empty
/// and nothing was added) and the op count afterwards.
fn append_block(
    circuit: &mut arvak_ir::Circuit,
    block: IfElse,
) -> PyResult<(Option<NodeIndex>, usize)> {
    let node = if block.true_body.is_empty() && block.false_body.is_empty() {
        block.condition.validate().map_err(ir_to_py_err)?;
        None
    } else {
        let inst = Instruction::from_if_else(block).map_err(ir_to_py_err)?;
        Some(circuit.dag_mut().apply(inst).map_err(ir_to_py_err)?)
    };
    Ok((node, circuit.dag().num_ops()))
}

/// The outer circuit while a body is open, and the id of the body it is.
type Outer = (arvak_ir::Circuit, u64);

/// Swap a scratch body (with a fresh scope id) into `circuit` and return the
/// outer circuit with its scope id.
fn open_body(circuit: &Py<PyCircuit>, py: Python<'_>) -> Outer {
    let mut c = circuit.borrow_mut(py);
    let scratch = c.inner.empty_like();
    c.open_blocks += 1;
    let fresh = c.next_scope;
    c.next_scope += 1;
    let outer_scope = std::mem::replace(&mut c.scope, fresh);
    (std::mem::replace(&mut c.inner, scratch), outer_scope)
}

/// Swap the outer circuit (and its scope id) back in and return the finished
/// body.
fn close_body(circuit: &Py<PyCircuit>, py: Python<'_>, outer: Outer) -> arvak_ir::Circuit {
    let (outer, outer_scope) = outer;
    let mut c = circuit.borrow_mut(py);
    c.open_blocks -= 1;
    c.scope = outer_scope;
    std::mem::replace(&mut c.inner, outer)
}

/// State shared by an `if_test` context and its `else_` context.
struct Pending {
    condition: Condition,
    true_body: Vec<Instruction>,
    node: Option<NodeIndex>,
    ops_after: usize,
    /// The body (scope id) the one-armed block was appended to.
    scope: u64,
}

/// Context manager returned by `Circuit.if_test(condition)`.
#[pyclass(name = "IfTest", unsendable)]
pub struct PyIfTest {
    circuit: Py<PyCircuit>,
    condition: Condition,
    outer: Option<Outer>,
    else_ctx: Py<PyElse>,
}

impl PyIfTest {
    pub(crate) fn new(
        py: Python<'_>,
        circuit: Py<PyCircuit>,
        condition: Condition,
    ) -> PyResult<Self> {
        let else_ctx = Py::new(
            py,
            PyElse {
                circuit: circuit.clone_ref(py),
                pending: None,
                outer: None,
                used: false,
            },
        )?;
        Ok(Self {
            circuit,
            condition,
            outer: None,
            else_ctx,
        })
    }
}

#[pymethods]
impl PyIfTest {
    fn __enter__(&mut self, py: Python<'_>) -> PyResult<Py<PyElse>> {
        if self.outer.is_some() {
            return Err(PyRuntimeError::new_err("if_test block is already open"));
        }
        self.outer = Some(open_body(&self.circuit, py));
        Ok(self.else_ctx.clone_ref(py))
    }

    #[pyo3(signature = (exc_type=None, _exc_value=None, _traceback=None))]
    fn __exit__(
        &mut self,
        py: Python<'_>,
        exc_type: Option<&Bound<'_, PyAny>>,
        _exc_value: Option<&Bound<'_, PyAny>>,
        _traceback: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let outer = self
            .outer
            .take()
            .ok_or_else(|| PyRuntimeError::new_err("if_test block is not open"))?;
        let body = close_body(&self.circuit, py, outer);
        // On an exception inside the body nothing is appended.
        if exc_type.is_some_and(|t| !t.is_none()) {
            return Ok(false);
        }
        let mut c = self.circuit.borrow_mut(py);
        check_width(&c.inner, &body, "the if_test body")?;
        let true_body = body.to_body();
        let (node, ops_after) = append_block(
            &mut c.inner,
            IfElse::new(self.condition.clone(), true_body.clone(), vec![]),
        )?;
        let scope = c.scope;
        drop(c);
        self.else_ctx.borrow_mut(py).pending = Some(Pending {
            condition: self.condition.clone(),
            true_body,
            node,
            ops_after,
            scope,
        });
        Ok(false)
    }
}

/// The `else_` context of an `if_test` block.
#[pyclass(name = "ElseContext", unsendable)]
pub struct PyElse {
    circuit: Py<PyCircuit>,
    pending: Option<Pending>,
    outer: Option<Outer>,
    used: bool,
}

#[pymethods]
impl PyElse {
    fn __enter__(&mut self, py: Python<'_>) -> PyResult<()> {
        let misplaced = || PyRuntimeError::new_err("else_ must directly follow its if_test block");
        if self.used || self.outer.is_some() {
            return Err(PyRuntimeError::new_err("else_ can only be used once"));
        }
        let pending = self.pending.as_ref().ok_or_else(misplaced)?;
        {
            let mut c = self.circuit.borrow_mut(py);
            if c.scope != pending.scope || c.inner.dag().num_ops() != pending.ops_after {
                return Err(misplaced());
            }
            if let Some(node) = pending.node {
                let is_ours = c.inner.dag().get_instruction(node).is_some_and(|i| {
                    i.as_if_else().is_some_and(|b| {
                        b.condition == pending.condition.clone().normalized()
                            && b.false_body.is_empty()
                    })
                });
                if !is_ours {
                    return Err(misplaced());
                }
                c.inner.dag_mut().remove_op(node).map_err(ir_to_py_err)?;
            }
        }
        self.used = true;
        self.outer = Some(open_body(&self.circuit, py));
        Ok(())
    }

    #[pyo3(signature = (exc_type=None, _exc_value=None, _traceback=None))]
    fn __exit__(
        &mut self,
        py: Python<'_>,
        exc_type: Option<&Bound<'_, PyAny>>,
        _exc_value: Option<&Bound<'_, PyAny>>,
        _traceback: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<bool> {
        let outer = self
            .outer
            .take()
            .ok_or_else(|| PyRuntimeError::new_err("else_ block is not open"))?;
        let body = close_body(&self.circuit, py, outer);
        let pending = self
            .pending
            .take()
            .ok_or_else(|| PyRuntimeError::new_err("else_ without if_test"))?;
        let mut c = self.circuit.borrow_mut(py);
        let failed = exc_type.is_some_and(|t| !t.is_none());
        let false_body = if failed {
            // Restore the one-armed block that was removed on entry.
            vec![]
        } else {
            check_width(&c.inner, &body, "the else_ body")?;
            body.to_body()
        };
        append_block(
            &mut c.inner,
            IfElse::new(pending.condition, pending.true_body, false_body),
        )?;
        Ok(false)
    }
}

/// Read-only view of an `if`/`else` block (`Circuit.if_else_blocks()`).
#[pyclass(name = "IfElseOp", frozen)]
pub struct PyIfElseOp {
    condition: Condition,
    true_body: arvak_ir::Circuit,
    false_body: arvak_ir::Circuit,
    qubits: Vec<u32>,
    clbits: Vec<u32>,
}

impl PyIfElseOp {
    pub(crate) fn from_instruction(
        outer: &arvak_ir::Circuit,
        inst: &Instruction,
    ) -> PyResult<Self> {
        let block = inst
            .as_if_else()
            .ok_or_else(|| PyRuntimeError::new_err("not an if_else instruction"))?;
        let body = |ops: &[Instruction]| -> PyResult<arvak_ir::Circuit> {
            let mut c = outer.empty_like();
            for op in ops {
                c.dag_mut().apply(op.clone()).map_err(ir_to_py_err)?;
            }
            Ok(c)
        };
        Ok(Self {
            condition: block.condition.clone(),
            true_body: body(&block.true_body)?,
            false_body: body(&block.false_body)?,
            qubits: inst.qubits.iter().map(|q| q.0).collect(),
            clbits: inst.clbits.iter().map(|c| c.0).collect(),
        })
    }
}

#[pymethods]
impl PyIfElseOp {
    /// The block's condition.
    #[getter]
    fn condition(&self) -> PyCondition {
        PyCondition {
            inner: self.condition.clone(),
        }
    }

    /// The body run when the condition holds (same width as the circuit).
    #[getter]
    fn true_body(&self) -> PyCircuit {
        PyCircuit::wrap(self.true_body.clone())
    }

    /// The body run otherwise (empty circuit when there is no else).
    #[getter]
    fn false_body(&self) -> PyCircuit {
        PyCircuit::wrap(self.false_body.clone())
    }

    /// Every qubit used in either body.
    #[getter]
    fn qubits(&self) -> Vec<PyQubitId> {
        self.qubits.iter().map(|&q| PyQubitId(q)).collect()
    }

    /// The condition bits plus every clbit used in either body.
    #[getter]
    fn clbits(&self) -> Vec<PyClbitId> {
        self.clbits.iter().map(|&c| PyClbitId(c)).collect()
    }

    fn __repr__(&self) -> String {
        let cond = PyCondition {
            inner: self.condition.clone(),
        };
        format!(
            "IfElseOp({}, true_ops={}, false_ops={})",
            cond.__repr__(),
            self.true_body.dag().num_ops(),
            self.false_body.dag().num_ops()
        )
    }
}

/// Register the control-flow classes.
pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyCondition>()?;
    m.add_class::<PyIfTest>()?;
    m.add_class::<PyElse>()?;
    m.add_class::<PyIfElseOp>()?;
    Ok(())
}
