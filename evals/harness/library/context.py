"""Building context text within a budget."""
import os

SKIP = {".git", ".ene", "node_modules", "target", "__pycache__", ".venv", "dist", "build"}


def compact(text, limit):
    """`text` cut to about `limit` characters; the end, where errors are,
    keeps more than the start."""
    if len(text) <= limit:
        return text
    head = limit // 3
    return f"{text[:head]}\n[… {len(text) - limit} characters left out …]\n{text[head - limit:]}"


def render(blocks, budget=4000):
    """[(title, text)] in order of importance, as many as fit."""
    parts, used = [], 0
    for title, text in blocks:
        if not text:
            continue
        part = f"{title}:\n{text}"
        if used + len(part) > budget:
            part = compact(part, max(budget - used, 0)) if budget - used > 300 else ""
        if not part:
            break
        parts.append(part)
        used += len(part)
    return "\n\n".join(parts)


def file_map(cwd, limit=80):
    """The project's files, top levels first."""
    found = []
    for folder, names, files in os.walk(cwd):
        names[:] = sorted(name for name in names if name not in SKIP)
        found += [os.path.relpath(os.path.join(folder, name), cwd) for name in sorted(files)]
        if len(found) > limit * 20:
            break
    found.sort(key=lambda path: (path.count(os.sep), path))
    more = f"\n… and {len(found) - limit} more" if len(found) > limit else ""
    return "\n".join(found[:limit]) + more
