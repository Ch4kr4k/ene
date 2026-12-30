# Harness component library

Parts for ene harnesses (`docs/harness-hooks.md`), Python standard library
only. Nothing here runs by itself. Copy the modules you use, and those they
import, next to your hooks and change them as you like: a harness has to be
complete in its own directory.

| Module | For | Imports |
|---|---|---|
| `hookio.py` | read the event, print the answer | |
| `state.py` | a dict that lasts over the turn, shared by all hooks | |
| `context.py` | file map, context blocks within a budget, shortening output | |
| `skills.py` | working rules sent only for prompts they fit | |
| `memory.py` | notes for the rest of the turn | (state) |
| `evidence.py` | files read, files changed since the last test | `tools.py` (state) |
| `requests.py` | the separate things a prompt asks for, files it names | |
| `tools.py` | what a call does (read, write, test), missing arguments | |
| `actions.py` | the same call again, failing or with the same result | (state) |
| `verification.py` | hold an action once with a reason, then let it pass | (state) |
| `recovery.py` | after an error: retry, change something, or stop | |
| `budget.py` | reminders when a turn gets long | (state) |

(state): takes the dict from `state.py`.

A `recover` hook that remembers changes and notices repeated failures:

```python
#!/usr/bin/env python3
from actions import AttemptLog
from evidence import record
from hookio import answer, read_event
from recovery import advise
from state import turn_state

event = read_event()
with turn_state(event) as state:
    record(state, event)
    attempt = AttemptLog(state).record(event)
if event.get("is_error"):
    answer(note=advise(event.get("output", ""), attempt["failed"])[1])
```

With that `recover` hook, a `pre_stop` hook that asks for a new test run when
files changed since the last one (add `fresh=True` in `init_context`):

```python
#!/usr/bin/env python3
from evidence import unchecked_text
from hookio import hold, read_event
from state import turn_state

event = read_event()
with turn_state(event) as state:
    changed = unchecked_text(state)
if changed and not event["holds"]:
    hold(f"{changed} Run the tests that cover it, and fix what fails.")
```

- `pre_stop` can hold a turn twice; the third time ene does not ask. A held
  turn is still the same one: `init_context` does not run again, and the state
  is kept.
- Start hooks with `#!/usr/bin/env python3`. With `python3 -I` they cannot
  import their neighbours.
- `init_context` runs once a turn: open the state there with `fresh=True`.
- Hooks cannot replace ene's own loop or call the model, so there are no loop
  runners or model reviewers here; `state.py` with `hint` and `check_action`
  covers what can be steered from outside.
