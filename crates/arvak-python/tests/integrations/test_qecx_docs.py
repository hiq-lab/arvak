"""Every ```python block in docs/qecx.md must run against the current code."""

from __future__ import annotations

import re
from pathlib import Path

import pytest

pytest.importorskip("qecx")
pytest.importorskip("stim")
pytest.importorskip("pymatching")

DOC = Path(__file__).resolve().parents[4] / "docs" / "qecx.md"
BLOCKS = re.findall(r"```python\n(.*?)```", DOC.read_text(encoding="utf-8"), re.S) if DOC.exists() else []


def test_doc_exists_and_has_examples():
    assert DOC.exists(), DOC
    assert len(BLOCKS) >= 4


@pytest.mark.parametrize("code", BLOCKS, ids=[f"block{i}" for i in range(len(BLOCKS))])
def test_doc_block_runs(code):
    exec(compile(code, str(DOC), "exec"), {"__name__": "__qecx_doc__"})
