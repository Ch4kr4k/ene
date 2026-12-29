"""Reminders as a turn gets long, each given once."""


def reminder(state, event, stages=((25, "That is a lot of steps. Leave out what the task does not need."),
                                   (50, "Finish now: complete what is open, check it once, then answer."))):
    """Call it in hint. `stages` are (model request of the turn, text)."""
    given = state.setdefault("reminded", [])
    due = [(at, text) for at, text in stages if event.get("request", 0) >= at and at not in given]
    given += [at for at, _ in due]
    return due[-1][1] if due else ""
