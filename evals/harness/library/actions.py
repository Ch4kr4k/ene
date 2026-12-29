"""Recognizing calls that repeat."""
import hashlib
import json


def key(tool, given):
    """The same for calls that do the same: spacing and descriptions do not
    count."""
    given = {name: " ".join(value.split()) if name == "command" and isinstance(value, str) else value
             for name, value in given.items() if name != "description"}
    return hashlib.sha256(json.dumps([tool, given], sort_keys=True).encode()).hexdigest()[:16]


class AttemptLog:
    """How often a call failed or returned the same, over the turn."""

    def __init__(self, state):
        self.calls = state.setdefault("attempts", {})

    def record(self, event):
        """Call it in recover. Returns the call's record so far."""
        output = hashlib.sha256(str(event.get("output", "")).encode()).hexdigest()[:16]
        entry = self.calls.setdefault(key(event.get("tool", ""), event.get("input") or {}), {"runs": 0, "failed": 0, "same": 0})
        entry["runs"] += 1
        entry["failed"] = entry["failed"] + 1 if event.get("is_error") else 0
        entry["same"] = entry["same"] + 1 if entry.get("output") == output else 1
        entry["output"] = output
        return entry

    def of(self, tool, given):
        return self.calls.get(key(tool, given), {"runs": 0, "failed": 0, "same": 0})
