"""3.0 deprecations in the Cirq integration."""

from __future__ import annotations

import pytest

cirq = pytest.importorskip("cirq")

from arvak.integrations.cirq import (
    ArvakEngine,
    ArvakSampler,
    CirqIntegration,
)


def test_arvak_engine_warns_and_still_returns_a_sampler():
    with pytest.warns(DeprecationWarning, match="ArvakSampler"):
        engine = ArvakEngine("sim")
    assert isinstance(engine.get_sampler(), ArvakSampler)


def test_required_packages_name_cirq_core_and_ply():
    pkgs = CirqIntegration().required_packages
    assert any(p.startswith("cirq-core") for p in pkgs)
    assert any(p.startswith("ply") for p in pkgs)
    assert not any(p.split(">")[0] == "cirq" for p in pkgs)
