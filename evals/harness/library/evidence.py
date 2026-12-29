"""What the agent has seen and what it changed since it last checked."""
import os

from tools import effect


def record(state, event):
    """Call it in recover with every event."""
    seen = state.setdefault("read", [])
    unchecked = state.setdefault("unchecked", [])
    if event.get("is_error"):
        return
    given = event.get("input") or {}
    path = given.get("path")
    kind = effect(event.get("tool", ""), given)
    if path:
        path = os.path.normpath(os.path.join(event.get("cwd", ""), path))
    if kind == "read" and path and path not in seen:
        seen.append(path)
    elif kind == "write" and path and path not in unchecked:
        unchecked.append(path)
    elif kind == "test":
        unchecked.clear()


def was_read(state, event):
    path = os.path.normpath(os.path.join(event.get("cwd", ""), (event.get("input") or {}).get("path") or ""))
    return path in state.get("read", [])


def unchecked_text(state):
    """What was edited after the last test or build, or ''."""
    files = [os.path.basename(path) for path in state.get("unchecked", [])]
    return f"Changed since the last test or build: {', '.join(files[-8:])}." if files else ""
