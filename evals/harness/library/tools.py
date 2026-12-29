"""What a call does, and whether its arguments make sense."""
import re

READ = {"read_file", "grep_search", "glob_search"}
WRITE = {"edit_file", "write_file"}
REQUIRED = {
    "read_file": ("path",), "write_file": ("path", "content"),
    "edit_file": ("path", "old_string", "new_string"), "bash": ("command",),
    "grep_search": ("pattern",), "glob_search": ("pattern",),
}
TEST = re.compile(r"\b(pytest|unittest|(cargo|go|npm|yarn|pnpm|make|mvn|gradle|deno|bun|dotnet)\s+(run\s+)?(test|check|build)|tox|ctest|jest|vitest|tsc)\b")
CHANGES = re.compile(r"(^|[\s;&|])(rm|mv|cp|mkdir|touch|tee|dd|patch|ln|chmod|git\s+(add|commit|checkout|reset|apply|rm|mv|stash|restore))\b|sed\s+-i|>>?\s*[^&\s]")


def effect(tool, given):
    """read, write, test, or other"""
    if tool in READ:
        return "read"
    if tool in WRITE:
        return "write"
    command = str(given.get("command") or "")
    if TEST.search(command):
        return "test"
    return "write" if CHANGES.search(command.replace("2>&1", "").replace(">/dev/null", "")) else "other"


def missing_arguments(tool, given):
    return [name for name in REQUIRED.get(tool, ()) if given.get(name) is None]
