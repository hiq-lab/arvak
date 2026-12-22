"""Exception types of the QECX integration."""

from __future__ import annotations

__all__ = [
    "QecxError",
    "QecxValidationError",
    "QecxUnsupportedError",
    "QecxEmbeddingError",
    "require",
]


class QecxError(ValueError):
    """Base class for every error raised by ``arvak.integrations.qecx``."""


class QecxValidationError(QecxError):
    """The QECX document is malformed or failed python-qecx validation."""


class QecxUnsupportedError(QecxError):
    """The document uses a feature this integration (or Arvak) cannot express yet.

    Example: operation variants with classical feed-forward (``if (c[i]) {...}``),
    which ``arvak.from_qasm`` does not parse.
    """


class QecxEmbeddingError(QecxError):
    """No SWAP-free placement exists and routing was not allowed (or failed)."""


_INSTALL_HINTS = {
    "qecx": "pip install 'arvak[qecx]'  (python-qecx, needs Python >= 3.12)",
    "stim": "pip install stim",
    "pymatching": "pip install pymatching",
}


def require(module: str):
    """Import an optional dependency or raise an ImportError with an install hint."""
    import importlib

    try:
        return importlib.import_module(module)
    except ImportError as exc:  # pragma: no cover - exercised only without the dep
        hint = _INSTALL_HINTS.get(module, f"pip install {module}")
        raise ImportError(
            f"arvak.integrations.qecx needs the optional package '{module}' for this "
            f"function. Install it with: {hint}"
        ) from exc


def has_module(module: str) -> bool:
    """Return True when an optional dependency can be imported."""
    import importlib.util

    return importlib.util.find_spec(module) is not None
