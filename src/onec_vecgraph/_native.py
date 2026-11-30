"""Optional native Rust accelerator (`onec_vecgraph_rust`, built via PyO3/maturin).

Every call site falls back transparently to pure Python when the extension is not
installed or when ``ONEC_RUST=0`` (useful for A/B benchmarking and differential tests).
"""

from __future__ import annotations

import os
from typing import Any

_DISABLED = frozenset({"0", "false", "off", "no"})

try:
    import onec_vecgraph_rust as _MOD  # type: ignore[import-not-found]
except Exception:  # noqa: BLE001 — missing binary or ABI mismatch degrades cleanly
    _MOD = None


def native() -> Any | None:
    """Return the loaded Rust module, or None if unavailable / disabled via ONEC_RUST=0."""
    if _MOD is None:
        return None
    flag = os.environ.get("ONEC_RUST", "").strip().lower()
    if flag in _DISABLED:
        return None
    return _MOD


def is_available() -> bool:
    """True when the compiled Rust module is installed and enabled."""
    return native() is not None
