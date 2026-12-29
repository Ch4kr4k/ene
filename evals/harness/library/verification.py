"""Soft conditions before an action: say it once, then let it pass. A hard
veto can leave the agent stuck when the condition is wrong."""


def hold_once(state, name, reason):
    """The reason to deny a call the first time `name` comes up, else None."""
    held = state.setdefault("held", [])
    if name in held:
        return None
    held.append(name)
    return f"{reason} If you have a reason to go on anyway, repeat the call."
