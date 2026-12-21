"""Core bugs found while building the framework feed-forward integrations.

Strict xfails with minimal reproductions; they turn into failures (XPASS)
as soon as the core is fixed, so the marker must then be removed.
"""

from __future__ import annotations

import pytest

import arvak


@pytest.mark.xfail(strict=True, raises=RuntimeError,
                   reason="core: else_ of an if_test nested inside a block body raises "
                          "'else_ must directly follow its if_test block'")
def test_else_of_nested_if_test():
    qc = arvak.Circuit("r", num_qubits=2, num_clbits=1)
    qc.h(0).measure(0, 0)
    with qc.if_test((0, 1)):
        qc.x(1)
        with qc.if_test((0, 0)) as inner_else:
            qc.h(1)
        with inner_else:  # directly follows its block, inside the outer body
            qc.z(1)
    (outer,) = qc.if_else_blocks()
    (inner,) = outer.true_body.if_else_blocks()
    assert inner.false_body.size() == 1


@pytest.mark.xfail(strict=True, raises=RuntimeError,
                   reason="core: else_ of an if_test inside an else body raises")
def test_else_of_if_test_inside_else_body():
    qc = arvak.Circuit("r", num_qubits=2, num_clbits=1)
    with qc.if_test((0, 1)) as else_:
        qc.x(1)
    with else_:
        with qc.if_test((0, 0)) as inner_else:
            qc.h(1)
        with inner_else:
            qc.z(1)
