"""Advice after a failed call: retry, change something, or stop."""
import re

KNOWN = [
    (r"command not found|not recognized as", "change", "The program is not installed under that name. Look for another one that does the job."),
    (r"no such file or directory|file not found", "change", "The path is wrong. List the directory or search for the name before trying again."),
    (r"old_string.*not found|string.*not found in", "change", "The file does not contain that text. Read the lines again and copy them exactly."),
    (r"permission denied|operation not permitted|read-only file system", "stop", "This is not allowed here. Do it inside the project directory or in another way."),
    (r"timed? ?out|temporar|connection (reset|refused)|rate limit|\b(429|502|503)\b", "retry", "This may pass: try it once more, not in a loop."),
    (r"(modulenotfound|import)error", "change", "A module is missing. Check the directory you run from and the module path before installing anything."),
    (r"syntaxerror|indentationerror|unexpected token", "change", "The code does not parse. Look at the line named and the ones before it."),
]


def advise(output, failed_before=0):
    """(what to do, text) for a failed call's output."""
    for pattern, action, text in KNOWN:
        if re.search(pattern, output, re.I):
            if action == "retry" and failed_before >= 2:
                return "stop", "It has failed several times now. Go on without it and say so in the end."
            return action, text
    if failed_before >= 2:
        return "change", "The same call has failed several times. Find out why before you run it again."
    return None, ""
