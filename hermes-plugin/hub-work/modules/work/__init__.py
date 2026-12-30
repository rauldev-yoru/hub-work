"""work module: worktrees, validation, change sets, activity (hw_* tools), the active-worktree and
WSL-signing context lines, and the terminal activity hooks."""
from __future__ import annotations

from ...core.tools import Module, Piece
from .activity import _post_tool_call, _pre_tool_call
from .context import render_active, render_signing
from .tools import TOOLS


def _tools_piece(inp):  # "tools" pieces are assembled into the shared tools line (core.context)
    return None


MODULE = Module(
    "work",
    tools=TOOLS,
    pieces=(
        Piece("work.active", render_active, budget=800),
        Piece("work.signing", render_signing, budget=400),
        Piece("work.tools", _tools_piece, budget=120, kind="tools", source="plugin"),
    ),
    hooks={"pre_tool_call": _pre_tool_call, "post_tool_call": _post_tool_call},
)
