"""Tests for Qrisp integration.

These tests require Qrisp to be installed. They will be skipped if Qrisp
is not available.
"""

import pytest

# Try to import dependencies
try:
    import arvak
    from qrisp import QuantumCircuit, QuantumVariable, QuantumSession
    QRISP_AVAILABLE = True
except ImportError:
    QRISP_AVAILABLE = False

# Skip all tests if Qrisp not available
pytestmark = pytest.mark.skipif(
    not QRISP_AVAILABLE,
    reason="Qrisp not installed"
)


@pytest.fixture
def qrisp_bell_circuit():
    """Create a simple Bell state circuit in Qrisp."""
    qc = QuantumCircuit(2)
    qc.h(0)
    qc.cx(0, 1)
    for qubit in qc.qubits:
        qc.measure(qubit)
    return qc


@pytest.fixture
def qrisp_quantum_variable():
    """Create a QuantumVariable with simple operations."""
    from qrisp import QuantumVariable, h, cx
    qv = QuantumVariable(2)
    h(qv[0])
    cx(qv[0], qv[1])
    return qv


@pytest.fixture
def arvak_bell_circuit():
    """Create a simple Bell state circuit in Arvak."""
    return arvak.Circuit.bell()


class TestQrispIntegration:
    """Tests for Qrisp integration."""

    def test_integration_registered(self):
        """Test that Qrisp integration is registered."""
        status = arvak.integration_status()
        assert 'qrisp' in status
        assert status['qrisp']['available'] is True

    def test_get_qrisp_integration(self):
        """Test retrieving Qrisp integration."""
        integration = arvak.get_integration('qrisp')
        assert integration is not None
        assert integration.framework_name == 'qrisp'

    def test_required_packages(self):
        """Test that required packages are declared."""
        integration = arvak.get_integration('qrisp')
        packages = integration.required_packages
        assert len(packages) > 0
        assert any('qrisp' in pkg.lower() for pkg in packages)


class TestQrispToArvak:
    """Tests for Qrisp -> Arvak conversion."""

    def test_qrisp_to_arvak_via_integration(self, qrisp_bell_circuit):
        """Test converting Qrisp circuit to Arvak using integration API."""
        integration = arvak.get_integration('qrisp')
        arvak_circuit = integration.to_arvak(qrisp_bell_circuit)

        assert arvak_circuit is not None
        assert arvak_circuit.num_qubits >= 2

    def test_qrisp_to_arvak_via_qasm(self, qrisp_bell_circuit):
        """Test converting Qrisp circuit to Arvak via QASM."""
        from arvak.integrations._qasm import qasm2_to_qasm3

        # Export to QASM (Qrisp produces QASM 2.0)
        qasm_str = qrisp_bell_circuit.qasm()
        assert qasm_str is not None

        # Up-convert to QASM 3.0 for Arvak
        qasm3_str = qasm2_to_qasm3(qasm_str)

        # Import to Arvak
        arvak_circuit = arvak.from_qasm(qasm3_str)
        assert arvak_circuit is not None
        assert arvak_circuit.num_qubits >= 2

    def test_qrisp_to_arvak_preserves_qubits(self, qrisp_bell_circuit):
        """Test that qubit count is preserved."""
        integration = arvak.get_integration('qrisp')
        arvak_circuit = integration.to_arvak(qrisp_bell_circuit)

        assert arvak_circuit.num_qubits >= qrisp_bell_circuit.num_qubits()

    def test_qrisp_to_arvak_complex_circuit(self):
        """Test converting a more complex circuit."""
        # GHZ-3 state
        qc = QuantumCircuit(3)
        qc.h(0)
        qc.cx(0, 1)
        qc.cx(1, 2)
        for i in range(3):
            qc.measure(qc.qubits[i])

        integration = arvak.get_integration('qrisp')
        arvak_circuit = integration.to_arvak(qc)

        assert arvak_circuit.num_qubits >= 3

    def test_quantum_variable_to_arvak(self, qrisp_quantum_variable):
        """Test converting QuantumVariable to Arvak."""
        integration = arvak.get_integration('qrisp')

        # Get compiled circuit from QuantumVariable
        compiled = qrisp_quantum_variable.qs.compile()

        # Convert to Arvak
        arvak_circuit = integration.to_arvak(compiled)

        assert arvak_circuit is not None
        assert arvak_circuit.num_qubits >= 2

    def test_quantum_session_to_arvak(self, qrisp_quantum_variable):
        """Test converting QuantumSession to Arvak."""
        integration = arvak.get_integration('qrisp')

        # Pass QuantumSession directly
        arvak_circuit = integration.to_arvak(qrisp_quantum_variable.qs)

        assert arvak_circuit is not None
        assert arvak_circuit.num_qubits >= 2


class TestArvakToQrisp:
    """Tests for Arvak -> Qrisp conversion."""

    def test_arvak_to_qrisp_via_integration(self, arvak_bell_circuit):
        """Test converting Arvak circuit to Qrisp using integration API."""
        integration = arvak.get_integration('qrisp')
        qrisp_circuit = integration.from_arvak(arvak_bell_circuit)

        assert qrisp_circuit is not None
        assert isinstance(qrisp_circuit, QuantumCircuit)
        assert qrisp_circuit.num_qubits() >= 2

    def test_arvak_to_qrisp_via_qasm(self, arvak_bell_circuit):
        """Test converting Arvak circuit to Qrisp via QASM."""
        from arvak.integrations._qasm import qasm3_to_qasm2

        # Export to QASM (Arvak produces QASM 3.0)
        qasm_str = arvak.to_qasm(arvak_bell_circuit)
        assert qasm_str is not None

        # Down-convert to QASM 2.0 for Qrisp
        qasm2_str = qasm3_to_qasm2(qasm_str)

        # Import to Qrisp
        qrisp_circuit = QuantumCircuit.from_qasm_str(qasm2_str)
        assert qrisp_circuit is not None
        assert qrisp_circuit.num_qubits() >= 2

    def test_arvak_to_qrisp_preserves_structure(self):
        """Test that circuit structure is preserved."""
        # Create Arvak GHZ-3
        arvak_circuit = arvak.Circuit.ghz(3)

        integration = arvak.get_integration('qrisp')
        qrisp_circuit = integration.from_arvak(arvak_circuit)

        assert qrisp_circuit.num_qubits() >= 3

    def test_arvak_to_qrisp_qft(self):
        """Test converting QFT circuit."""
        arvak_circuit = arvak.Circuit.qft(4)

        integration = arvak.get_integration('qrisp')
        qrisp_circuit = integration.from_arvak(arvak_circuit)

        assert qrisp_circuit.num_qubits() >= 4


class TestQrispBackendProvider:
    """Tests for Arvak backend provider."""

    def test_get_backend_provider(self):
        """Test retrieving backend provider."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()

        assert provider is not None

    def test_provider_has_backends(self):
        """Test that provider has available backends."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()

        backends = provider.backends()
        assert len(backends) > 0

    def test_get_simulator_backend(self):
        """Test getting simulator backend."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()

        backend = provider.get_backend('sim')
        assert backend is not None
        assert backend.name is not None

    def test_backend_run(self, qrisp_bell_circuit):
        """Test that backend can run circuits."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()
        backend = provider.get_backend('sim')

        # Run circuit
        results = backend.run(qrisp_bell_circuit, shots=100)

        assert results is not None
        assert isinstance(results, dict)
        assert len(results) > 0

    def test_backend_run_with_quantum_variable(self, qrisp_quantum_variable):
        """Test running QuantumVariable on backend."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()
        backend = provider.get_backend('sim')

        # Get compiled circuit
        compiled = qrisp_quantum_variable.qs.compile()

        # Run circuit
        results = backend.run(compiled, shots=100)

        assert results is not None
        assert isinstance(results, dict)


class TestQrispSimulatorResults:
    """Tests that Qrisp backend returns correct quantum simulation results."""

    def test_bell_state_only_00_and_11(self, qrisp_bell_circuit):
        """Bell state should only produce 00 and 11 outcomes."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()
        backend = provider.get_backend('sim')

        results = backend.run(qrisp_bell_circuit, shots=1000)

        for bitstring in results.keys():
            assert bitstring in ('00', '11'), f"Unexpected outcome: {bitstring}"

    def test_bell_state_total_shots(self, qrisp_bell_circuit):
        """Bell state total counts should equal requested shots."""
        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()
        backend = provider.get_backend('sim')

        results = backend.run(qrisp_bell_circuit, shots=500)

        total = sum(results.values())
        assert total == 500, f"Expected 500 total shots, got {total}"

    def test_ghz3_outcomes(self):
        """GHZ-3 circuit should only produce 000 and 111."""
        qc = QuantumCircuit(3)
        qc.h(0)
        qc.cx(0, 1)
        qc.cx(1, 2)
        for i in range(3):
            qc.measure(qc.qubits[i])

        integration = arvak.get_integration('qrisp')
        provider = integration.get_backend_provider()
        backend = provider.get_backend('sim')

        results = backend.run(qc, shots=1000)

        for bitstring in results.keys():
            assert bitstring in ('000', '111'), f"Unexpected outcome: {bitstring}"


class TestQrispHighLevelAPI:
    """Tests for Qrisp's high-level API (QuantumVariable / get_measurement).

    Regression tests: the pre-2.0 backend client crashed on shots=None,
    which is what get_measurement passes to mean "backend default".
    """

    def test_backend_is_virtual_backend(self):
        """ArvakBackendClient must subclass Qrisp's VirtualBackend."""
        from qrisp.interface import VirtualBackend
        from arvak.integrations.qrisp import ArvakBackendClient

        backend = ArvakBackendClient('sim')
        assert isinstance(backend, VirtualBackend)

    def test_get_measurement_bell(self, qrisp_quantum_variable):
        """get_measurement (shots=None path) works and returns Bell stats."""
        from arvak.integrations.qrisp import ArvakBackendClient

        backend = ArvakBackendClient('sim')
        probs = qrisp_quantum_variable.get_measurement(backend=backend)

        assert set(probs.keys()) <= {'00', '11'}
        assert abs(sum(probs.values()) - 1.0) < 1e-9

    def test_get_measurement_quantum_float(self):
        """QuantumFloat arithmetic measured through the Arvak backend."""
        from qrisp import QuantumFloat
        from arvak.integrations.qrisp import ArvakBackendClient

        backend = ArvakBackendClient('sim')
        qf = QuantumFloat(3)
        qf[:] = 4
        probs = qf.get_measurement(backend=backend)

        assert probs == {4: 1.0}

    def test_get_measurement_quantum_float_addition(self):
        """QuantumFloat addition emits composite gates (QFT blocks) — these
        must be transpiled to elementary gates before hitting Arvak's parser."""
        from qrisp import QuantumFloat
        from arvak.integrations.qrisp import ArvakBackendClient

        backend = ArvakBackendClient('sim')
        a = QuantumFloat(3)
        a[:] = 3
        b = QuantumFloat(3)
        b[:] = 4
        c = a + b
        probs = c.get_measurement(backend=backend)

        assert probs == {7: 1.0}

    def test_run_with_explicit_shots_none(self, qrisp_bell_circuit):
        """run(qc, shots=None) falls back to DEFAULT_SHOTS instead of crashing."""
        from arvak.integrations.qrisp import ArvakBackendClient
        from arvak.integrations.qrisp.backend import DEFAULT_SHOTS

        backend = ArvakBackendClient('sim')
        counts = backend.run(qrisp_bell_circuit, shots=None)

        assert sum(counts.values()) == DEFAULT_SHOTS

    def test_run_circuit_with_global_phase(self):
        """Qrisp exports gphase as `gate gphase q0 { }` + `gphase q[i];`.
        That used to fail with 'Unknown gate: gphase'."""
        from arvak.integrations.qrisp import ArvakBackendClient

        qc = QuantumCircuit(2, 2)
        qc.h(0)
        qc.gphase(0.5, 0)
        qc.cx(0, 1)
        qc.measure([0, 1], [0, 1])

        counts = ArvakBackendClient('sim').run(qc, 200)

        assert set(counts) <= {'00', '11'}
        assert sum(counts.values()) == 200

    def test_qaoa_maxcut_runs(self):
        """Qrisp's QAOA circuits contain a global phase; QAOA through the
        Arvak backend must run end to end."""
        nx = pytest.importorskip('networkx')
        from qrisp.qaoa import (
            QAOAProblem,
            RX_mixer,
            create_maxcut_cl_cost_function,
            create_maxcut_cost_operator,
        )
        from arvak.integrations.qrisp import ArvakBackendClient

        G = nx.cycle_graph(4)
        problem = QAOAProblem(
            create_maxcut_cost_operator(G),
            RX_mixer,
            create_maxcut_cl_cost_function(G),
        )
        result = problem.run(
            QuantumVariable(4),
            depth=1,
            max_iter=5,
            mes_kwargs={'backend': ArvakBackendClient('sim'), 'shots': 500},
        )

        assert abs(sum(result.values()) - 1.0) < 1e-9


class TestQrispBackendRegistry:
    """Tests for the HAL-registry-backed provider."""

    def test_provider_exposes_native_registry(self):
        """Provider must offer every backend from arvak.list_backends()."""
        from arvak.integrations.qrisp import ArvakProvider

        available = ArvakProvider._available_backend_names()
        for name in arvak.list_backends():
            assert name in available

    def test_legacy_aliases_still_available(self):
        """The pre-2.0 alias names 'iqm' and 'scaleway' keep working."""
        from arvak.integrations.qrisp import ArvakProvider

        provider = ArvakProvider()
        for alias in ('iqm', 'scaleway'):
            backend = provider.get_backend(alias)
            assert backend is not None
            assert backend.backend_name == alias

    def test_hardware_client_constructs_without_credentials(self):
        """Constructing a hardware client must not require credentials."""
        from arvak.integrations.qrisp import ArvakBackendClient

        # No IBM_API_KEY in the test environment — construction stays cheap,
        # only run() touches the native adapter.
        backend = ArvakBackendClient('ibm_marrakesh')
        assert backend.name == 'arvak_ibm_marrakesh'

    def test_unknown_backend_rejected(self):
        """Unknown names raise ValueError listing available backends."""
        from arvak.integrations.qrisp import ArvakProvider

        provider = ArvakProvider()
        with pytest.raises(ValueError, match="Unknown backend"):
            provider.get_backend('nonexistent_qpu')


class TestQrispRoundTrip:
    """Tests for round-trip conversion (Qrisp -> Arvak -> Qrisp)."""

    def test_roundtrip_preserves_qubits(self, qrisp_bell_circuit):
        """Test that round-trip conversion preserves qubit count."""
        integration = arvak.get_integration('qrisp')

        # Qrisp -> Arvak
        arvak_circuit = integration.to_arvak(qrisp_bell_circuit)

        # Arvak -> Qrisp
        qrisp_circuit_back = integration.from_arvak(arvak_circuit)

        # May have additional qubits due to QASM conversion
        assert qrisp_circuit_back.num_qubits() >= qrisp_bell_circuit.num_qubits()

    def test_roundtrip_ghz(self):
        """Test round-trip with GHZ state."""
        # Create in Qrisp
        qc = QuantumCircuit(3)
        qc.h(0)
        qc.cx(0, 1)
        qc.cx(1, 2)

        integration = arvak.get_integration('qrisp')

        # Round-trip
        arvak_circuit = integration.to_arvak(qc)
        qc_back = integration.from_arvak(arvak_circuit)

        assert qc_back.num_qubits() >= qc.num_qubits()


class TestQrispConverter:
    """Tests for Qrisp converter functions."""

    def test_qrisp_to_arvak_function(self, qrisp_bell_circuit):
        """Test qrisp_to_arvak converter function."""
        from arvak.integrations.qrisp import qrisp_to_arvak

        arvak_circuit = qrisp_to_arvak(qrisp_bell_circuit)
        assert arvak_circuit is not None
        assert arvak_circuit.num_qubits >= 2

    def test_arvak_to_qrisp_function(self, arvak_bell_circuit):
        """Test arvak_to_qrisp converter function."""
        from arvak.integrations.qrisp import arvak_to_qrisp

        qrisp_circuit = arvak_to_qrisp(arvak_bell_circuit)
        assert qrisp_circuit is not None
        assert isinstance(qrisp_circuit, QuantumCircuit)


if __name__ == "__main__":
    pytest.main([__file__, "-v"])
