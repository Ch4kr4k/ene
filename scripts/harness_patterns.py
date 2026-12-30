"""Failure patterns: what `--method activesaddler` aims at (ActiveSaddler,
arXiv 2610.00906; failure signatures as in Self-Harness, arXiv 2606.09498).

A pattern is a weakness of the harness that shows in several tasks. After an
iteration with failures two agent sessions update them. The first writes one
symptom for each failed run and is not told which patterns exist, so that it
describes what it sees. The second matches the symptoms to the patterns.

What a session records is untrusted: everything here is checked for type,
range and names, and a failed task that no usable record covers gets a
pattern of its own.
"""

import json
import math
import os

import harness_evodag as evodag

TEXT_LIMIT = 2000
NAME_LIMIT = 120

EXTRACT_PROMPT = """{mark} SESSION extract
Runs of a coding agent (ene) failed. Describe what went wrong in each one.
./failed/ has the failed runs, each call numbered, with its output and what the
check reported: before-* ran before this iteration's patch, after-* with it.
./evo-dag looks up what earlier sessions found out about these tasks
(`./evo-dag show scenario <task>`). ./candidate/ is the harness, HARNESS.md its
hook protocol.

{runs}

For every run on its own, whatever the others look like:
1. What did the check reject? Quote its point, not its whole output.
2. Which behaviour of the agent led there? Name the behaviour ("ends without
   running the tests"), not the bug in the task's code.
3. At which numbered call did it go wrong? 0 if the run has no calls.

Record each one: `./evo-dag update-symptom --run <name> --check TEXT --behavior
TEXT --step <number>`. A run that is not recorded is lost. Change nothing else.
"""

NORMALIZE_PROMPT = """{mark} SESSION normalize
Sort the symptoms of failed runs of a coding agent (ene) into failure patterns.
A pattern is one weakness of the agent's harness that one patch could fix and
that shows in different tasks. ./symptoms.json has the new symptoms;
`./evo-dag show patterns` and `show pattern <id>` have the patterns so far;
HARNESS.md is what a harness can do; ./failed/ has the runs.

For each symptom decide:
- it is a pattern that exists: `./evo-dag update-pattern --symptoms a,b
  --pattern P1`. A resolved pattern that shows again is matched too.
- it is several of them at once: `--pattern P1,P2`.
- it is new: `./evo-dag update-pattern --symptoms a,b --name "short name"
  --description "the weakness, when it shows and what it leads to"`. The name
  says what the agent does wrong, in words that fit other tasks: never a task.

Different causes are different patterns, even if the check says the same. The
same behaviour with other files or commands is one pattern. Add --not-fixable
to a new pattern when no hook could prevent it, because the model lacks the
ability or the task is too hard or unclear: nobody will work on it then.
Record every symptom. Change nothing else.
"""


def text_of(value, limit=TEXT_LIMIT):
    return value.strip()[:limit] if isinstance(value, str) else ""


def failed_runs(before, after):
    """{name: {side, task, attempt, calls, result}} of an iteration's failures."""
    return {
        f"{side}-{result['task']}-{result['attempt']}": {
            "side": side, "task": result["task"], "attempt": result["attempt"],
            "calls": len(result.get("transcript") or []), "result": result,
        }
        for side, results in (("before", before), ("after", after))
        for result in results if not result["passed"]
    }


def read_symptoms(recorded, failed):
    """The usable symptoms a session recorded: {run: {check, behavior, step}}."""
    said = recorded.get("symptoms")
    symptoms = {}
    for name, found in said.items() if isinstance(said, dict) else ():
        if name not in failed or not isinstance(found, dict):
            continue
        check, behavior, step = text_of(found.get("check")), text_of(found.get("behavior")), found.get("step")
        if check and behavior and type(step) is int and evodag.step_fits(step, failed[name]["calls"]):
            symptoms[name] = {"check": check, "behavior": behavior, "step": step}
    return symptoms


def read_assignments(recorded, symptoms, known, task_names):
    """The usable part of what the second session recorded, as a list of
    {symptoms, patterns} (ids that exist) or {symptoms, name, description,
    not_fixable} (a new one)."""
    said = recorded.get("patterns")
    usable = []
    for found in said if isinstance(said, list) else ():
        if not isinstance(found, dict) or not isinstance(found.get("symptoms"), list):
            continue
        covered = [name for name in found["symptoms"] if isinstance(name, str) and name in symptoms]
        if not covered:
            continue
        if "patterns" in found:
            ids = found["patterns"] if isinstance(found["patterns"], list) else []
            ids = [name for name in ids if isinstance(name, str) and name in known]
            if ids:
                usable.append({"symptoms": covered, "patterns": ids})
            continue
        name, description = text_of(found.get("name"), NAME_LIMIT), text_of(found.get("description"))
        if name and description and not any(task in name for task in task_names):
            usable.append({"symptoms": covered, "name": name, "description": description,
                           "not_fixable": found.get("not_fixable") is True})
    return usable


def extract(run, iteration, harness, failed):
    """The first session. It gets no patterns, and is not told of any."""
    print(f"== iteration {iteration}: symptoms of {len(failed)} failed runs", flush=True)
    space = run.workspace(iteration, "extract", harness, {}, {
        "may": ["update-symptom"], "failed": {name: found["calls"] for name, found in failed.items()}})
    write_failed(run, space, failed)
    prompt = EXTRACT_PROMPT.format(mark=run.core.ENGINEER_MARK, runs="\n".join(
        f"- {name}: {found['calls']} calls" for name, found in failed.items()))
    recorded, problem = run.session(space, prompt)
    return {} if problem else read_symptoms(recorded, failed)


def write_failed(run, space, failed):
    (space / "failed").mkdir()
    for name, found in failed.items():
        (space / "failed" / f"{name}.md").write_text(run.core.run_report(found["result"]), encoding="utf-8")


class Registry:
    """The patterns, kept in out/patterns.json. A pattern is open until every
    task picked for it passes every run, and open again when it shows again."""

    def __init__(self, path):
        self.path = path
        self.patterns = []

    def save(self):
        # In one step: a run cut short leaves the old file or the new one.
        fresh = self.path.with_suffix(".tmp")
        fresh.write_text(json.dumps({"patterns": self.patterns}, indent=2) + "\n", encoding="utf-8")
        os.replace(fresh, self.path)

    def open(self):
        return [pattern for pattern in self.patterns if pattern["status"] == "open"]

    def get(self, name):
        return next(pattern for pattern in self.patterns if pattern["id"] == name)

    def named(self, name, description, iteration, not_fixable=False):
        """The pattern of that name, made if there is none."""
        for pattern in self.patterns:
            if pattern["name"] == name:
                return pattern
        self.patterns.append({
            "id": f"P{len(self.patterns) + 1}", "name": name, "description": description, "tasks": [], "evidence": [],
            "score": None, "visits": 0, "last_visit": None, "history": [],
            "status": "not_fixable" if not_fixable else "open", "created": iteration,
        })
        return self.patterns[-1]

    def add(self, pattern, iteration, found, symptom):
        """One failed run that shows the pattern."""
        if found["task"] not in pattern["tasks"]:
            pattern["tasks"].append(found["task"])
        pattern["evidence"].append({"iteration": iteration, **{key: found[key] for key in ("side", "task", "attempt")}, **symptom})
        if pattern["status"] == "resolved":
            pattern["status"] = "open"

    def update(self, iteration, failed, symptoms, assignments, mask=str):
        """Files the symptoms. A failed task that none of them put into a
        pattern gets one of its own."""
        covered = set()
        for item in assignments:
            targets = [self.get(name) for name in item["patterns"]] if "patterns" in item else [
                self.named(item["name"], item["description"], iteration, item["not_fixable"])]
            for name in item["symptoms"]:
                covered.add(failed[name]["task"])
                for pattern in targets:
                    self.add(pattern, iteration, failed[name], symptoms[name])
        for name, found in failed.items():
            if found["task"] not in covered:
                pattern = self.named(f"failures of {found['task']}", "Not described: what this task's runs have in common.", iteration)
                check = mask((found["result"].get("check_output") or "")[-500:])
                self.add(pattern, iteration, found, symptoms.get(name) or {"check": check, "behavior": "", "step": None})
        self.save()

    def visited(self, pattern, iteration, node, before, after):
        """The outcome of a batch run on the pattern's tasks. `node` is the
        patched candidate, None when the batch passed without a patch."""
        last = before if node is None else after
        pattern["visits"] += 1
        pattern["last_visit"] = iteration
        pattern["history"].append({
            "iteration": iteration, "candidate": node and node["id"], "verdict": node["verdict"] if node else "all passed",
            "approach": node["intent"].get("approach", "") if node else "",
            **{side: [sum(run["passed"] for run in runs), len(runs)] for side, runs in (("before", before), ("after", after))},
        })
        if last and all(run["passed"] for run in last):
            pattern["status"] = "resolved"
        self.save()


def learn(run, registry, iteration, harness, before, after):
    """Turns an iteration's failures into patterns."""
    failed = failed_runs(before, after)
    if not failed:
        return
    symptoms = extract(run, iteration, harness, failed)
    assignments = normalize(run, registry, iteration, harness, failed, symptoms) if symptoms else []
    registry.update(iteration, failed, symptoms, assignments, run.core.mask_hidden)


def normalize(run, registry, iteration, harness, failed, symptoms):
    """The second session."""
    print(f"== iteration {iteration}: patterns of {len(symptoms)} symptoms", flush=True)
    space = run.workspace(iteration, "normalize", harness, {}, {
        "may": ["update-pattern"], "symptoms": symptoms, "patterns": registry.patterns})
    write_failed(run, space, failed)
    (space / "symptoms.json").write_text(json.dumps(symptoms, indent=2) + "\n", encoding="utf-8")
    recorded, problem = run.session(space, NORMALIZE_PROMPT.format(mark=run.core.ENGINEER_MARK))
    known = {pattern["id"] for pattern in registry.patterns}
    return [] if problem else read_assignments(recorded, symptoms, known, [task["name"] for task in run.every_task])


SCORE_PROMPT = """{mark} SESSION score
One failure pattern of a coding agent's harness (ene) will be worked on next.
Estimate for each open one how much better the agent would get, on tasks nobody
has seen, if the next patch went to it. HARNESS.md is what a harness can do;
./candidate/ is the harness now.

{patterns}

1. Read `./evo-dag show history`, `show lessons` and `show pattern <id>` for
   each: what was tried, and what came of it. Passing once can be luck.
2. Rate each from 0 to 1:
   - severity: does the harness as it is now still have the weakness, and how
     much does it cost?
   - fixability: could a hook fix it? Lower after attempts that changed nothing.
   - breadth: how many other tasks would gain?
   - side effects: how likely would a fix break what passes? 1 is the worst.
3. Record each: `./evo-dag update-rating --pattern <id> --severity <n>
   --fixability <n> --breadth <n> --side-effects <n> --reason TEXT`. If one is
   missing, no rating counts. Change nothing else.
"""


def read_scores(recorded, wanted):
    """{pattern id: score}, or None unless every wanted pattern has a usable
    rating. The score is the mean of the four, side effects turned round."""
    said = recorded.get("ratings")
    scores = {}
    for name in wanted:
        found = said.get(name) if isinstance(said, dict) else None
        values = [found.get(key) for key in evodag.RATINGS] if isinstance(found, dict) else [None]
        if not all(evodag.is_share(value) for value in values):
            return None
        scores[name] = round((sum(values[:3]) + 1 - values[3]) / 4, 4)
    return scores


def softmax(scores, temperature):
    """{name: probability}. The maximum goes first, so that no exponent is
    above 0 however small the temperature is."""
    top = max(scores.values())
    weights = {name: math.exp((value - top) / temperature) for name, value in scores.items()}
    total = sum(weights.values())
    return {name: weight / total for name, weight in weights.items()}


def pick_pattern(run, registry, iteration, harness, temperature, rng):
    """(the pattern to work on, what to report of the choice)."""
    patterns = registry.open()
    names = [pattern["id"] for pattern in patterns]
    scores = None
    # One pattern needs no comparison.
    if len(names) > 1:
        print(f"== iteration {iteration}: scoring {len(names)} patterns", flush=True)
        space = run.workspace(iteration, "score", harness, {}, {
            "may": ["update-rating"], "patterns": registry.patterns, "rate": names})
        recorded, problem = run.session(space, SCORE_PROMPT.format(
            mark=run.core.ENGINEER_MARK, patterns="\n".join("- " + evodag.pattern_line(pattern) for pattern in patterns)))
        scores = None if problem else read_scores(recorded, names)
    rated = scores is not None
    scores = scores or dict.fromkeys(names, 1.0)
    chances = softmax(scores, temperature)
    for pattern in patterns:
        pattern["score"] = scores[pattern["id"]] if rated else None
    registry.save()
    chosen = rng.choices(names, [chances[name] for name in names])[0]
    return registry.get(chosen), {
        "pattern": chosen, "rated": rated, "scores": scores,
        "probabilities": {name: round(chance, 4) for name, chance in chances.items()},
    }


EXPLORE_PROMPT = """{mark} SESSION explore
Decide what the next patch to the harness of a coding agent (ene) learns from:
- pull: the tasks of a failure pattern that is known. Which one is chosen next.
- draw: tasks that have not been run yet, or passed long ago. They may show a
  weakness that no pattern describes, or nothing.

{unseen} of {tasks} tasks are left to draw. The open patterns:
{patterns}

Look at `./evo-dag show history` and `show pattern <id>`; ./candidate/ is the
harness now. Pull if a pattern is severe, a hook could fix it and it is not
worn out by attempts that changed nothing. Draw if few patterns are known and
many tasks are left, or if the known ones look solved or out of reach. No
single number decides it.

Record one decision: `./evo-dag update-decision --action pull|draw --reason
TEXT`. Change nothing else.
"""


class Pool:
    """The train tasks still to draw. Once all were drawn and every open
    pattern was visited since, the tasks outside the open patterns come back:
    a later patch may have broken them."""

    def __init__(self, tasks):
        self.tasks = list(tasks)
        self.unseen = list(tasks)
        self.emptied = None

    def refill(self, registry):
        if self.unseen or any((pattern["last_visit"] or 0) <= self.emptied for pattern in registry.open()):
            return False
        # A resolved pattern's tasks passed: they count as the others do.
        kept = {task for pattern in registry.patterns if pattern["status"] != "resolved" for task in pattern["tasks"]}
        self.unseen = [task for task in self.tasks if task not in kept]
        return bool(self.unseen)

    def draw(self, size, iteration, rng):
        batch = rng.sample(self.unseen, min(size, len(self.unseen)))
        self.unseen = [task for task in self.unseen if task not in batch]
        if not self.unseen:
            self.emptied = iteration
        return batch


def read_decision(recorded):
    said = recorded.get("decision")
    action = said.get("action") if isinstance(said, dict) else None
    return action if action in ("pull", "draw") else None


def pull_or_draw(run, registry, pool, iteration, harness):
    """(action, how it came about), or (None, ...) when neither is possible."""
    patterns = registry.open()
    if not patterns or not pool.unseen:
        return ("draw" if pool.unseen else "pull" if patterns else None), "forced"
    print(f"== iteration {iteration}: a known pattern or new tasks?", flush=True)
    space = run.workspace(iteration, "explore", harness, {}, {"may": ["update-decision"], "patterns": registry.patterns})
    recorded, problem = run.session(space, EXPLORE_PROMPT.format(
        mark=run.core.ENGINEER_MARK, unseen=len(pool.unseen), tasks=len(pool.tasks),
        patterns="\n".join("- " + evodag.pattern_line(pattern) for pattern in patterns)))
    action = None if problem else read_decision(recorded)
    return (action, "decided") if action else ("draw", "fallback")
