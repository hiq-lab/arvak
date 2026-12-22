# Arvak Framework Integration Guide

This guide explains how to add new quantum framework integrations to Arvak, making it easy to support additional frameworks like Qrisp, Cirq, PennyLane, and more.

## Table of Contents

- [Overview](#overview)
- [Architecture](#architecture)
- [Quick Start](#quick-start)
- [Detailed Steps](#detailed-steps)
- [Testing](#testing)
- [Examples](#examples)
- [Best Practices](#best-practices)

## Overview

Arvak's integration system is designed to be:

- **Extensible**: Add new frameworks by implementing a simple interface
- **Modular**: Each integration is self-contained
- **Auto-discovered**: Frameworks are automatically registered when dependencies are available
- **Zero-dependency**: Core Arvak works without any framework integrations installed

### What You Get

When you add a framework integration:

1. **Bi-directional conversion**: Framework ↔ Arvak circuit conversion
2. **Backend provider**: Execute Arvak circuits through framework's API
3. **Auto-discovery**: Integration is automatically available when dependencies are installed
4. **Consistent API**: Users interact with all integrations the same way
5. **Template notebook**: Generate example notebooks automatically

## Architecture

### Directory Structure

```
crates/arvak-python/
├── python/arvak/
│   ├── __init__.py                    # Main API + integration exports
│   ├── integrations/
│   │   ├── __init__.py                # Registry + auto-discovery
│   │   ├── _base.py                   # Abstract base class
│   │   ├── qiskit/                    # Example integration
│   │   │   ├── __init__.py            # Integration class
│   │   │   ├── converter.py          # Circuit conversion
│   │   │   └── backend.py             # Backend provider
│   │   └── yourframework/             # Your new integration
│   │       ├── __init__.py
│   │       ├── converter.py
│   │       └── backend.py
├── notebooks/
│   ├── 01_core_arvak.ipynb
│   ├── 02_qiskit_integration.ipynb
│   ├── 0X_yourframework_integration.ipynb
│   └── templates/
│       └── framework_template.ipynb
└── tests/
    └── integrations/
        └── test_yourframework.py
```

### Key Components

1. **FrameworkIntegration** (`_base.py`): Abstract base class defining the integration interface
2. **IntegrationRegistry** (`integrations/__init__.py`): Auto-discovery and registration system
3. **Converter** (`converter.py`): Circuit conversion using OpenQASM 3.0
4. **Backend** (`backend.py`): Framework-specific backend provider

## Quick Start

Adding a new framework takes about 30 minutes:

```bash
# 1. Create directory structure
mkdir -p python/arvak/integrations/yourframework

# 2. Generate notebook from template
python notebooks/generate_notebook.py yourframework 03

# 3. Copy and adapt Qiskit integration
cp python/arvak/integrations/qiskit/__init__.py python/arvak/integrations/yourframework/
cp python/arvak/integrations/qiskit/converter.py python/arvak/integrations/yourframework/
cp python/arvak/integrations/qiskit/backend.py python/arvak/integrations/yourframework/

# 4. Update pyproject.toml
# Add: yourframework = ["yourframework>=X.Y.Z"]

# 5. Test it
pytest tests/integrations/test_yourframework.py
```

## Detailed Steps

### Step 1: Create Integration Module

Create the directory structure:

```bash
mkdir -p python/arvak/integrations/yourframework
touch python/arvak/integrations/yourframework/__init__.py
touch python/arvak/integrations/yourframework/converter.py
touch python/arvak/integrations/yourframework/backend.py
```

### Step 2: Implement FrameworkIntegration Class

Edit `yourframework/__init__.py`:

```python
"""YourFramework integration for Arvak."""

from typing import List
from .._base import FrameworkIntegration


class YourFrameworkIntegration(FrameworkIntegration):
    """YourFramework framework integration for Arvak."""

    @property
    def framework_name(self) -> str:
        """Name of the framework."""
        return "yourframework"

    @property
    def required_packages(self) -> List[str]:
        """Required packages for this integration."""
        return ["yourframework>=X.Y.Z"]

    def is_available(self) -> bool:
        """Check if YourFramework is installed."""
        try:
            import yourframework
            return True
        except ImportError:
            return False

    def to_arvak(self, circuit):
        """Convert YourFramework circuit to Arvak.

        Args:
            circuit: YourFramework Circuit

        Returns:
            Arvak Circuit
        """
        from .converter import yourframework_to_arvak
        return yourframework_to_arvak(circuit)

    def from_arvak(self, circuit):
        """Convert Arvak circuit to YourFramework.

        Args:
            circuit: Arvak Circuit

        Returns:
            YourFramework Circuit
        """
        from .converter import arvak_to_yourframework
        return arvak_to_yourframework(circuit)

    def get_backend_provider(self):
        """Get Arvak backend provider for YourFramework.

        Returns:
            YourFrameworkProvider instance
        """
        from .backend import YourFrameworkProvider
        return YourFrameworkProvider()


# Auto-register if available
_integration = YourFrameworkIntegration()
if _integration.is_available():
    from .. import IntegrationRegistry
    IntegrationRegistry.register(_integration)

    # Expose public API
    from .backend import YourFrameworkProvider
    from .converter import yourframework_to_arvak, arvak_to_yourframework

    __all__ = [
        'YourFrameworkProvider',
        'yourframework_to_arvak',
        'arvak_to_yourframework',
        'YourFrameworkIntegration'
    ]
else:
    __all__ = ['YourFrameworkIntegration']
```

### Step 3: Implement Converter

Edit `yourframework/converter.py`:

```python
"""YourFramework circuit conversion utilities."""

from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from yourframework import Circuit
    import arvak


def yourframework_to_arvak(circuit: 'Circuit') -> 'arvak.Circuit':
    """Convert YourFramework circuit to Arvak via OpenQASM 3.0.

    Args:
        circuit: YourFramework Circuit instance

    Returns:
        Arvak Circuit instance

    Raises:
        ImportError: If yourframework is not installed
        ValueError: If circuit cannot be converted
    """
    try:
        import yourframework
    except ImportError:
        raise ImportError(
            "YourFramework is required for this operation. "
            "Install with: pip install yourframework>=X.Y.Z"
        )

    import arvak

    # Convert to QASM3
    # Adapt this to your framework's QASM export method
    qasm_str = circuit.to_qasm3()  # or circuit.qasm() or dumps(circuit)

    # Import into Arvak
    arvak_circuit = arvak.from_qasm(qasm_str)

    return arvak_circuit


def arvak_to_yourframework(circuit: 'arvak.Circuit') -> 'Circuit':
    """Convert Arvak circuit to YourFramework via OpenQASM 3.0.

    Args:
        circuit: Arvak Circuit instance

    Returns:
        YourFramework Circuit instance

    Raises:
        ImportError: If yourframework is not installed
        ValueError: If circuit cannot be converted
    """
    try:
        import yourframework
    except ImportError:
        raise ImportError(
            "YourFramework is required for this operation. "
            "Install with: pip install yourframework>=X.Y.Z"
        )

    import arvak

    # Export Arvak to QASM3
    qasm_str = arvak.to_qasm(circuit)

    # Import into YourFramework
    # Adapt this to your framework's QASM import method
    yourframework_circuit = yourframework.from_qasm3(qasm_str)

    return yourframework_circuit
```

### Step 4: Implement Backend Provider

Edit `yourframework/backend.py`:

```python
"""YourFramework backend provider for Arvak."""

from typing import List, Optional, Union, TYPE_CHECKING
import warnings

if TYPE_CHECKING:
    from yourframework import Circuit


class YourFrameworkProvider:
    """YourFramework provider for Arvak backends.

    This provider allows users to access Arvak execution capabilities through
    YourFramework's standard provider interface.
    """

    def __init__(self):
        """Initialize the Arvak provider."""
        self._backends = {}

    def backends(self, name: Optional[str] = None, **filters) -> List:
        """Get list of available backends.

        Args:
            name: Optional backend name filter
            **filters: Additional filters

        Returns:
            List of ArvakBackend instances
        """
        if not self._backends:
            self._backends = {
                'sim': MyFrameworkSimulatorBackend(provider=self),
            }

        if name:
            backend = self._backends.get(name)
            return [backend] if backend else []

        return list(self._backends.values())

    def get_backend(self, name: str = 'sim'):
        """Get a specific backend by name.

        Args:
            name: Backend name (default: 'sim')

        Returns:
            ArvakBackend instance

        Raises:
            ValueError: If backend name is unknown
        """
        backends = self.backends(name=name)
        if not backends:
            available = list(self._backends.keys())
            raise ValueError(
                f"Unknown backend: {name}. "
                f"Available backends: {', '.join(available)}"
            )
        return backends[0]


class MyFrameworkSimulatorBackend:
    """Arvak simulator backend with YourFramework-compatible interface."""

    def __init__(self, provider: YourFrameworkProvider):
        """Initialize the simulator backend.

        Args:
            provider: Parent YourFrameworkProvider instance
        """
        self._provider = provider
        self.name = 'arvak_simulator'
        self.description = 'Arvak quantum circuit simulator'

    @property
    def num_qubits(self) -> int:
        """Number of qubits supported."""
        return 32

    def run(self, circuits: Union['Circuit', List['Circuit']],
            shots: int = 1024, **options):
        """Run circuits on the simulator.

        Args:
            circuits: Single circuit or list of circuits
            shots: Number of shots
            **options: Additional options

        Returns:
            Job instance
        """
        warnings.warn(
            "Arvak backend execution through YourFramework is not yet fully implemented. "
            "Use Arvak CLI for execution: 'arvak run circuit.qasm --backend sim --shots 1000'",
            RuntimeWarning
        )

        # Convert circuits to Arvak format
        from .converter import yourframework_to_arvak

        if not isinstance(circuits, list):
            circuits = [circuits]

        arvak_circuits = [yourframework_to_arvak(qc) for qc in circuits]

        # Create mock job (replace with actual execution)
        job = ArvakJob(
            backend=self,
            circuits=arvak_circuits,
            shots=shots,
            options=options
        )

        return job


class ArvakJob:
    """Mock job for Arvak backend execution."""

    def __init__(self, backend, circuits, shots, options):
        self._backend = backend
        self._circuits = circuits
        self._shots = shots
        self._options = options
        self._result = None

    def result(self):
        """Get job result."""
        if self._result is None:
            self._result = ArvakResult(
                backend_name=self._backend.name,
                circuits=self._circuits,
                shots=self._shots
            )
        return self._result

    def status(self) -> str:
        """Get job status."""
        return "DONE"


class ArvakResult:
    """Mock result for Arvak backend execution."""

    def __init__(self, backend_name, circuits, shots):
        self.backend_name = backend_name
        self._circuits = circuits
        self._shots = shots

    def get_counts(self, circuit=None):
        """Get measurement counts."""
        warnings.warn(
            "Returning mock results. Use Arvak CLI for actual execution.",
            RuntimeWarning
        )

        # Return mock Bell state results
        return {
            '00': self._shots // 2,
            '11': self._shots // 2,
        }
```

### Step 5: Update pyproject.toml

Add your framework to the optional dependencies:

```toml
[project.optional-dependencies]
yourframework = ["yourframework>=X.Y.Z", "additional-dependency>=A.B.C"]
all = ["arvak[qiskit,qrisp,cirq,yourframework,notebook]"]
```

### Step 6: Generate Notebook

```bash
python notebooks/generate_notebook.py yourframework 03
```

Then edit `notebooks/03_yourframework_integration.ipynb` to fill in framework-specific examples.

### Step 7: Add Tests

Create `tests/integrations/test_yourframework.py`:

```python
"""Tests for YourFramework integration."""

import pytest

try:
    import arvak
    import yourframework
    YOURFRAMEWORK_AVAILABLE = True
except ImportError:
    YOURFRAMEWORK_AVAILABLE = False

pytestmark = pytest.mark.skipif(
    not YOURFRAMEWORK_AVAILABLE,
    reason="YourFramework not installed"
)


def test_integration_registered():
    """Test that YourFramework integration is registered."""
    status = arvak.integration_status()
    assert 'yourframework' in status
    assert status['yourframework']['available'] is True


def test_yourframework_to_arvak():
    """Test converting YourFramework circuit to Arvak."""
    # Create YourFramework circuit
    circuit = yourframework.Circuit(2)
    circuit.h(0)
    circuit.cx(0, 1)

    # Convert to Arvak
    integration = arvak.get_integration('yourframework')
    arvak_circuit = integration.to_arvak(circuit)

    assert arvak_circuit.num_qubits == 2


def test_arvak_to_yourframework():
    """Test converting Arvak circuit to YourFramework."""
    arvak_circuit = arvak.Circuit.bell()

    integration = arvak.get_integration('yourframework')
    framework_circuit = integration.from_arvak(arvak_circuit)

    assert framework_circuit is not None


def test_backend_provider():
    """Test getting backend provider."""
    integration = arvak.get_integration('yourframework')
    provider = integration.get_backend_provider()

    assert provider is not None
    backends = provider.backends()
    assert len(backends) > 0
```

## Testing

### Run Tests

```bash
# Test registry system
pytest tests/integrations/test_registry.py -v

# Test your integration (requires framework installed)
pytest tests/integrations/test_yourframework.py -v

# Test without framework (should skip gracefully)
pip uninstall yourframework -y
pytest tests/integrations/test_yourframework.py -v
```

### Manual Testing

```python
import arvak

# Check integration status
status = arvak.integration_status()
print(status)

# Get integration
integration = arvak.get_integration('yourframework')
print(integration)

# Test conversion
import yourframework
circuit = yourframework.Circuit(2)
circuit.h(0)
circuit.cx(0, 1)

arvak_circuit = integration.to_arvak(circuit)
print(f"Converted: {arvak_circuit.num_qubits} qubits")

# Test backend
provider = integration.get_backend_provider()
backend = provider.get_backend('sim')
print(f"Backend: {backend.name}")
```

## Examples

### Minimal Integration (Qrisp)

See `python/arvak/integrations/qiskit/` for a complete working example.

Key points:
- OpenQASM 3.0 as interchange format
- Auto-registration when dependencies available
- Mock backend until Arvak execution is exposed to Python

## Best Practices

### 1. Use OpenQASM 3.0 for Conversion

This ensures compatibility and reduces framework-specific code:

```python
# Export to QASM
qasm_str = framework_circuit.to_qasm3()

# Import from QASM
framework_circuit = Framework.from_qasm3(qasm_str)
```

### 2. Handle Missing Dependencies Gracefully

```python
def is_available(self) -> bool:
    try:
        import yourframework
        return True
    except ImportError:
        return False
```

### 3. Provide Clear Error Messages

```python
if not integration.is_available():
    raise ImportError(
        "YourFramework integration not available. "
        "Install with: pip install yourframework>=X.Y.Z"
    )
```

### 4. Add Type Hints

```python
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from yourframework import Circuit
    import arvak

def to_arvak(circuit: 'Circuit') -> 'arvak.Circuit':
    ...
```

### 5. Test Optional Dependencies

Your tests should pass whether or not the framework is installed:

```python
pytestmark = pytest.mark.skipif(
    not FRAMEWORK_AVAILABLE,
    reason="Framework not installed"
)
```

### 6. Map Classical Feed-Forward to Arvak If/Else Blocks

Since 3.0, Arvak circuits can contain `if (cond) { ... } else { ... }` blocks
(`qc.if_else`, `qc.if_test`, `qc.if_else_blocks()`; OpenQASM 3 `if`/`else`).
If your framework has classically controlled operations, convert them in
both directions instead of rejecting or dropping them:

- Express conditions on clbits: a bit (`(clbit, 0|1)`) or an integer over a
  list of clbits (`([clbits], value)`, least significant bit first) compared
  with `==`; a `!=` condition swaps the bodies. Anything outside that subset
  (loops, `&&`/`||`, classical arithmetic) must raise an error naming the
  construct, never run unconditionally.
- Run blocks only on backends that advertise dynamic circuits (the HAL
  feature `"dynamic_circuits"`, today `sim` and IBM); other backends reject
  them at `validate()`/`submit()`.
- Test against your framework's own simulator with dynamic circuits: exact
  outcomes for deterministic feed-forward (teleportation, active reset),
  a statistical bound otherwise, uncompiled and after `arvak.compile`.
  `tests/integrations/test_qiskit_feedforward.py`,
  `test_cirq_feedforward.py`, `test_pennylane_feedforward.py` and
  `test_qrisp_feedforward.py` are the reference suites.

## FAQ

### Q: What if my framework doesn't support OpenQASM 3.0?

A: You can implement custom gate-by-gate conversion, but QASM is recommended for maintainability. If the framework supports QASM 2.0, you can convert to QASM 3.0.

### Q: How do I handle framework-specific gates?

A: Either decompose them into standard gates before conversion, or extend Arvak's gate set to include them.

### Q: Can I add hardware backends?

A: Yes! Just extend the backend provider to support additional backend names. The actual execution will happen through Arvak CLI or when Arvak execution is exposed to Python.

### Q: Do I need to modify core Arvak code?

A: No! Integrations are completely self-contained and auto-discovered.

### Q: How do I test my integration?

A: Create tests in `tests/integrations/test_yourframework.py` and use `pytest.mark.skipif` to skip when dependencies aren't available.

## Contributing

To contribute a new integration:

1. Follow this guide to implement the integration
2. Add comprehensive tests
3. Generate and fill in the notebook
4. Submit a PR with:
   - Integration code
   - Tests
   - Notebook
   - Updated pyproject.toml

## Resources

- Arvak GitHub: https://github.com/arvak-lab/arvak
- OpenQASM 3.0 Spec: https://openqasm.com/
- Example integrations: `python/arvak/integrations/qiskit/`

## Support

For questions or issues:
- GitHub Issues: https://github.com/arvak-lab/arvak/issues
- Discussions: https://github.com/arvak-lab/arvak/discussions
