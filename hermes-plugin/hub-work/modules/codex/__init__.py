"""codex module (personal profiles): Raul's Codex desktop app through the hub (`/api/codex/*`).

cx_* tools (`tools.py`), the `codex.live` line with pending approvals and running turns
(`context.py`, Inline data from the hub's context file) and the `codex.tools` signatures.
Never loaded together with work context by a personal profile (docs/architecture.md §4.6).
"""
from __future__ import annotations

from ...core.tools import Module, Piece
from .context import render_live
from .tools import TOOLS


def _tools_piece(inp):  # assembled into the shared tools line (core.context)
    return None


MODULE = Module(
    "codex",
    tools=TOOLS,
    pieces=(
        Piece("codex.live", render_live, budget=700, source="inline", max_age_s=90),
        Piece("codex.tools", _tools_piece, budget=120, kind="tools", source="plugin"),
    ),
)
