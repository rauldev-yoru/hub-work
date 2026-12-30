"""Module contract (docs/architecture.md §2.3): Tool, Piece, Module + the signature formatter."""
from __future__ import annotations

import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable, NamedTuple


PROJECT_PROP = {"type": "string", "description": "Project name (default: active project)."}


class Tool(NamedTuple):
    """A plugin tool. A NamedTuple (not a dataclass) so `TOOLS` entries still unpack and index like
    the historical `(name, handler, description, props, required)` tuples."""
    name: str
    handler: Callable
    description: str
    props: dict
    required: list


@dataclass(frozen=True)
class PieceInput:
    now: float
    state_dir: Path
    tools: tuple = ()  # Tool entries of the module, for "tools" pieces
    data: Any = None  # Inline pieces: the hub's data from the context file
    data_at: float | None = None  # ... and when the hub module produced it


@dataclass(frozen=True)
class Piece:
    id: str  # "<module>.<name>", e.g. "work.active"
    render: Callable[[PieceInput], "str | None"]
    budget: int  # chars of the line (tools pieces: per signature); longer → cut with "…"
    kind: str = "state"  # "state" = one line of its own | "tools" = signatures in the shared tools line
    source: str = "state_file"  # "state_file" | "inline" | "plugin" (= hub catalog PieceSource)
    max_age_s: int | None = None  # inline data older than this is dropped (never stale approvals)


@dataclass(frozen=True)
class Module:
    id: str
    tools: tuple = ()
    pieces: tuple = ()
    hooks: dict = field(default_factory=dict)
    setup: Callable[[Any, str], None] | None = None  # (ctx, profile) → extra registration


def signatures(tools) -> list[str]:
    """Compact `name(arg, opt?)` per tool so the agent can tool_call them directly
    (plugin tools are always deferred by Hermes tool_search; no eager pin exists)."""
    sigs = []
    for name, _h, _d, props, req in tools:
        args = [a if a in req else f"{a}?" for a in props]
        sigs.append(f"{name}({', '.join(args)})")
    return sigs


def schema(t: Tool) -> dict:
    return {"name": t.name, "description": t.description,
            "parameters": {"type": "object", "properties": t.props, "required": t.required}}


def now() -> float:
    return time.time()
