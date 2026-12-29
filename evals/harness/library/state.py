"""State that lasts over one turn. Each hook call is a new process, so it is
kept in a file, one per ene process and directory, locked while in use (tool
calls can run at the same time)."""
import contextlib
import fcntl
import hashlib
import json
import os
import tempfile


@contextlib.contextmanager
def turn_state(event, fresh=False):
    """A dict that is saved when the block ends. Pass fresh=True in
    init_context, which runs once at the start of a turn. The hook must be
    started by ene itself (not by a wrapper script), whose process id is in
    the file name. Do not print or run commands inside the block."""
    folder = os.path.join(tempfile.gettempdir(), f"ene-harness-{os.getuid()}")
    os.makedirs(folder, mode=0o700, exist_ok=True)
    if os.stat(folder).st_uid != os.getuid():
        raise PermissionError(f"{folder} belongs to someone else")
    key = hashlib.sha256(f"{os.getppid()}:{event.get('cwd', '')}".encode()).hexdigest()[:24]
    with open(os.path.join(folder, key + ".json"), "a+", encoding="utf-8") as file:
        fcntl.flock(file, fcntl.LOCK_EX)
        file.seek(0)
        try:
            state = {} if fresh else json.load(file)
        except ValueError:
            state = {}
        yield state
        file.seek(0)
        file.truncate()
        json.dump(state, file)
