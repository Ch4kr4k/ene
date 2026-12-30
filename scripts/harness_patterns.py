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
