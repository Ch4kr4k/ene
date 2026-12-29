"""The separate things a prompt asks for. Heuristic: use it to remind, not to
decide."""
import os
import re


def items(prompt, limit=12):
    """List entries of the prompt, or else its sentences that ask."""
    listed = re.findall(r"^\s*(?:[-*]|\d+[.)])\s+(.+)$", prompt, re.M)
    if not listed:
        sentences = re.split(r"(?<=[.!?])\s+", " ".join(prompt.split()))
        listed = [text for text in sentences if re.match(
            r"(?:then |also |please |and )?(add|write|create|fix|make|update|remove|run|find|change|implement|rename|move|return|keep|do not|don't)\b",
            text, re.I)]
    return [text.strip() for text in listed[:limit]]


def named_files(prompt):
    return list(dict.fromkeys(re.findall(r"(?<![\w/.])[\w][\w./-]*\.[A-Za-z]\w{0,5}\b", prompt)))


def missing_files(prompt, cwd):
    """Files the prompt names that do not exist (yet)."""
    return [name for name in named_files(prompt) if not os.path.exists(os.path.join(cwd, name))]
