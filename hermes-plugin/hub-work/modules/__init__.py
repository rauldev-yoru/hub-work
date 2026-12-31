"""Plugin modules, compile-time list (docs/architecture.md §2.3). Order = registration order of
tools and hooks and render order of context pieces."""
from __future__ import annotations

from .codex import MODULE as CODEX
from .island import MODULE as ISLAND
from .opencode import MODULE as OPENCODE
from .work import MODULE as WORK

MODULES = (WORK, OPENCODE, CODEX, ISLAND)
