"""Working rules that are sent only when the prompt calls for them."""
import re


class SkillCatalog:
    def __init__(self, skills):
        """[(name, pattern found in prompts it is for, rules)]"""
        self.skills = skills

    def matching(self, prompt, limit=3):
        found = [(name, rules) for name, pattern, rules in self.skills if re.search(pattern, prompt, re.I)]
        return found[:limit]


EXAMPLES = SkillCatalog([
    ("fixing a bug", r"\b(fix|bug|fail(s|ing|ed)?|broken|wrong)\b",
     "Reproduce it first, find the cause, change that, then run the same command again."),
    ("adding a feature", r"\b(add|implement|support|option)\b",
     "Find where a similar feature is handled and follow every place it touches, documentation and tests included."),
    ("output in a set format", r"\b(json|csv|yaml|format|exactly)\b",
     "Read the written file back and compare it with the format asked for."),
])
