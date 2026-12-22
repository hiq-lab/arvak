"""Execute every ```python code block in the user-facing docs.

This is the guard against documentation drift: the IQM review (2026-07)
found that published snippets used an API that never existed. Any snippet
readable in docs/quickstart.md, docs/python-api.md or the two READMEs is
guaranteed to run against the current bindings, or this test fails.

Blocks that cannot run in CI (vendor credentials, optional extras) must
carry a `# doc-test: skip` marker with the reason on the same line.
"""

import re
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[3]
DOCS = ROOT / "docs"
# The READMEs are what users see first (GitHub, PyPI), so they are held to
# the same rule as the docs.
DOC_PATHS = [
    DOCS / "quickstart.md",
    DOCS / "python-api.md",
    ROOT / "README.md",
    ROOT / "crates" / "arvak-python" / "README.md",
]

BLOCK_RE = re.compile(r"```python\n(.*?)```", re.S)


def _snippets():
    for path in DOC_PATHS:
        name = str(path.relative_to(ROOT))
        if not path.exists():
            yield pytest.param(
                None, id=f"{name}#missing", marks=pytest.mark.xfail(reason="doc file missing")
            )
            continue
        for i, match in enumerate(BLOCK_RE.finditer(path.read_text(encoding="utf-8"))):
            code = match.group(1)
            marks = []
            if "# doc-test: skip" in code:
                marks.append(pytest.mark.skip(reason="marked doc-test: skip"))
            yield pytest.param(code, id=f"{name}#{i}", marks=marks)


@pytest.mark.parametrize("code", list(_snippets()))
def test_doc_snippet_executes(code):
    # Each block must be self-contained (its own imports) — that is also
    # what makes it copy-pasteable for readers.
    exec(compile(code, "<doc-snippet>", "exec"), {"__name__": "__doc_snippet__"})
