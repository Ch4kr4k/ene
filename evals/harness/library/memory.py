"""Short notes for the rest of the turn, kept in the turn's state."""


def note(state, key, text):
    """One note per key: a newer one replaces it and moves to the end."""
    notes = state.setdefault("notes", {})
    notes.pop(key, None)
    notes[key] = text


def forget(state, key):
    state.get("notes", {}).pop(key, None)


def notes_text(state, limit=8):
    return "\n".join(f"- {text}" for text in list(state.get("notes", {}).values())[-limit:])
