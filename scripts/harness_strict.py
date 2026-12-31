"""The stricter selection of `scripts/optimize-harness.py --strict`.

  - An edit nobody saw work is not accepted: at least one changed hook must
    have answered something, or a changed skill been loaded, in the runs (a
    runtime check as in arXiv 2611.22299). Answers of the old version count
    too: an edit may be there to silence a hook.
  - One repeat first: when three or more tasks that the best harness solved in
    its first repeat fail with the candidate, the other repeats are not run
    (RSIBench; there against saved runs, see `lost_early`).
  - More passes count only when at least two tasks gained them (RSIBench). As
    many passes for less stay a reason to accept; that is ours.
"""

import re

import harness_evodag as evodag

MAX_LOST = 3
MIN_GAINED = 2


def changed_files(base, candidate):
    old, new = (evodag.read_files(folder) if folder else {} for folder in (base, candidate))
    return old, new, {name for name in old.keys() | new.keys() if old.get(name) != new.get(name)}


def reached(stage, files):
    """The files a hook is made of: itself and the helpers it names, directly
    or through one another."""
    found, todo = set(), [stage] if stage in files else []
    while todo:
        name = todo.pop()
        found.add(name)
        for other in files.keys() - found:
            stem = other.rsplit("/", 1)[-1].split(".")[0]
            if not other.startswith("skills/") and stem and re.search(rf"\b{re.escape(stem)}\b", files[name]):
                todo.append(other)
    return found


def unused(stages, base, candidate, results, base_results):
    """Why the change can have had no part in the results, or None."""
    old, new, changed = changed_files(base, candidate)
    for files, runs in ((new, results), (old, base_results)):
        for stage in stages:
            if reached(stage, files) & changed and any((run.get("harness_answers") or {}).get(stage) for run in runs):
                return None
        for run in runs:
            if any(f"skills/{name}/SKILL.md" in changed for name in run.get("harness_skills") or {}):
                return None
    return "no changed hook answered anything and no changed skill was loaded in any run"


def passes_by_task(results):
    counts = {}
    for run in results:
        counts[run["task"]] = counts.get(run["task"], 0) + bool(run["passed"])
    return counts


def gained(results, base_results):
    """The tasks that pass more often than before."""
    before = passes_by_task(base_results)
    return sorted(task for task, count in passes_by_task(results).items() if count > before.get(task, 0))


def lost_early(results, base_results, saved=False):
    """Why the first repeat is enough to turn a candidate down, or None.
    `saved`: the other harness's runs are from earlier, when they made it the
    one to beat, so in part they were lucky. Tasks gained then make up for tasks
    lost: without that, good candidates of harnessflow fell out (simulated)."""
    solved = {run["task"] for run in base_results if run["attempt"] == 1 and run["passed"]}
    lost = [run["task"] for run in results if run["attempt"] == 1 and not run["passed"] and run["task"] in solved]
    won = [run["task"] for run in results if run["attempt"] == 1 and run["passed"] and run["task"] not in solved]
    if len(lost) - (len(won) if saved else 0) < MAX_LOST:
        return None
    return f"stopped after one repeat: {len(lost)} tasks the best harness solved fail"


def judge(stages, base, candidate, results, base_results, verdict):
    """Takes back an acceptance that breaks a rule. Changes `verdict`, which
    is core.compare's of the two results."""
    if problem := lost_early(results, base_results):
        verdict.update(accepted=False, reason=problem)
    if not verdict["accepted"]:
        return verdict
    tasks = gained(results, base_results)
    problem = unused(stages, base, candidate, results, base_results)
    if not problem and verdict["wins"] > verdict["losses"] and len(tasks) < MIN_GAINED:
        problem = f"only {len(tasks)} task gained passes, {MIN_GAINED} are needed"
    if problem:
        verdict.update(accepted=False, reason=f"{problem} ({verdict['reason']})")
    return verdict
