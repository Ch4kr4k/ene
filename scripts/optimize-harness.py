#!/usr/bin/env python3
"""Harness optimization: let a model improve ene's harness, keep what helps.

Step 4 of the plan in TODO.md (after the task suite in evals/, the harness
hooks in docs/harness-hooks.md and the sandbox in scripts/run-evals.py).

  1. Run the task suite with the starting harness (none, or --start DIR):
     the baseline, and the current best.
  2. Each round, an "engineer" (ene itself, with --engineer-model, in a
     sandboxed workspace) gets the hook protocol, the best harness so far,
     the runs (every call with its output, what the check said) and the
     earlier rounds' candidates, runs and verdicts, and writes a candidate harness.
  3. The candidate is checked: only the five hook names and small helpers,
     nothing naming a task or the hidden checks (no overfitting by lookup),
     and every hook answers a sample input with valid JSON in time.
  4. The suite runs with the candidate and, turn about, with the best
     harness again (sandboxed). Run by run against its twin, the candidate
     must win more than it loses, or as many at clearly less cost (time,
     tool calls and tokens), by more than chance explains, and must not lose
     on the holdout tasks, of which the engineer sees nothing.
  5. The holdout judges every round, so over many rounds a harness can come
     to fit it as well. The final tasks are run once, after the last round,
     with the winner and the starting harness: what they show is reported
     and decides nothing.

That is `--method rounds`. More published searches use the same sandbox
and checks: `--method autosaddler` (scripts/harness_autosaddler.py:
mini-batches, diagnosis, reflection, a memory of lessons), `--method
activesaddler` (scripts/harness_activesaddler.py: the same, with batches chosen
by failure pattern) and `--method
harnessflow` (scripts/harness_flow.py: a search tree and a component library).
`--method haste` (scripts/harness_haste.py) hardens the harness against an
attack: it chooses by attack success and safe work done on the injection-*
tasks, and ends with attacks nobody has seen.

Everything lands in evals/optimize/<time>/ (git-ignored): each round's
engineer workspace, frozen candidate, results and verdict, best/ (the
winning harness) and report.json.

  scripts/optimize-harness.py --model local/qwen4-35b-a3b-uncensored --rounds 3 \\
      --repeat 3

Cost: rounds x (one engineer turn + 2 x tasks x repeat ene runs), and one
suite run for the baseline; about 30 minutes per suite run on the local model.
"""

import argparse
import datetime as dt
import hashlib
import importlib.util
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "scripts"))
import harness_activesaddler  # noqa: E402
import harness_autosaddler  # noqa: E402
import harness_candidates  # noqa: E402
import harness_evodag  # noqa: E402
import harness_flow  # noqa: E402
import harness_haste  # noqa: E402
import harness_strict  # noqa: E402

SADDLERS = {"autosaddler": harness_autosaddler.Search, "activesaddler": harness_activesaddler.ActiveSearch}
STAGES = ("init_context", "hint", "check_action", "recover", "pre_stop")
MAX_CANDIDATE_BYTES = 200_000
SKILL_NAME = re.compile(r"[a-z0-9][a-z0-9-]{0,63}")
HOOK_SMOKE_TIMEOUT = 15
# A candidate that is no better may still be accepted this often per round.
MAX_CHANCE = 0.25
ENGINEER_MARK = "HARNESS-ENGINEER"


def load_evals():
    spec = importlib.util.spec_from_file_location("run_evals", ROOT / "scripts" / "run-evals.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


EVALS = load_evals()


def score(results, holdout):
    passes = sum(result["passed"] for result in results)
    held = sum(result["passed"] for result in results if result["task"] in holdout)
    total = lambda key: sum(result.get(key) or 0 for result in results)
    return {
        "passes": passes,
        "runs": len(results),
        "holdout_passes": held,
        "seconds": round(total("seconds"), 1),
        "tool_calls": total("tool_calls"),
        "tokens": total("input_tokens") + total("output_tokens"),
    }


def cost_ratio(candidate, best):
    """What `candidate` costs next to `best` (1.0 = the same): the mean of
    its time, tool calls and tokens, each as a share of the best's. Time
    alone is noisy, and calls alone can hide long replies."""
    ratios = [candidate[key] / best[key] for key in ("seconds", "tool_calls", "tokens") if best.get(key)]
    return sum(ratios) / len(ratios) if ratios else 1.0


def by_chance(wins, losses):
    """How likely at least `wins` of `wins + losses` differing pairs would
    favour the candidate if the two harnesses were equally good."""
    pairs = wins + losses
    return sum(math.comb(pairs, k) for k in range(wins, pairs + 1)) / 2 ** pairs


def compare(candidate, best, holdout):
    """Judges a candidate run by run against the best harness's run of the
    same task and attempt, made right next to it: tasks differ far more than
    harnesses do, so totals mostly show which tasks were lucky. Accepted when
    it wins more pairs than it loses, or as many but costs under 90% on the
    pairs both pass, and chance alone explains that at most one time in four;
    never when it loses on the holdout tasks or on the others, however much it
    wins on the rest (Self-Harness, arXiv 2606.09498)."""
    runs = {(run["task"], run["attempt"]): run for run in best}
    pairs = [(run, runs[run["task"], run["attempt"]]) for run in candidate]

    def tally(chosen):
        wins = sum(new["passed"] and not old["passed"] for new, old in chosen)
        losses = sum(old["passed"] and not new["passed"] for new, old in chosen)
        return wins, losses

    wins, losses = tally(pairs)
    held_wins, held_losses = tally([pair for pair in pairs if pair[0]["task"] in holdout])
    seen_wins, seen_losses = wins - held_wins, losses - held_losses
    ratios = [
        cost_ratio(score([new], ()), score([old], ()))
        for new, old in pairs if new["passed"] and old["passed"]
    ]
    cost = math.exp(sum(math.log(max(ratio, 1e-6)) for ratio in ratios) / len(ratios)) if ratios else 1.0
    cheaper = sum(ratio < 1 for ratio in ratios)
    dearer = sum(ratio > 1 for ratio in ratios)
    verdict = {
        "wins": wins, "losses": losses,
        "visible_wins": seen_wins, "visible_losses": seen_losses,
        "holdout_wins": held_wins, "holdout_losses": held_losses,
        "cost": round(cost, 3), "cheaper": cheaper, "dearer": dearer,
        "accepted": False,
    }
    if held_losses > held_wins:
        verdict["reason"] = f"loses on the holdout tasks ({held_wins} won, {held_losses} lost)"
    elif holdout and seen_losses > seen_wins:
        verdict["reason"] = f"loses on the visible tasks ({seen_wins} won, {seen_losses} lost)"
    elif wins > losses:
        chance = by_chance(wins, losses)
        verdict["accepted"] = chance <= MAX_CHANCE
        verdict["reason"] = f"{wins} pairs won, {losses} lost (by chance: {chance:.0%})"
    elif wins == losses and cost < 0.9:
        chance = by_chance(cheaper, dearer)
        verdict["accepted"] = chance <= MAX_CHANCE
        verdict["reason"] = (
            f"as many passes at {cost:.0%} of the cost, "
            f"cheaper in {cheaper} of {cheaper + dearer} pairs (by chance: {chance:.0%})"
        )
    else:
        verdict["reason"] = f"{wins} pairs won, {losses} lost, {cost:.0%} of the cost"
    return verdict


def judge(opts, best, candidate, results, best_results, holdout):
    """`compare`, and with --strict the rules of scripts/harness_strict.py."""
    verdict = compare(results, best_results, holdout)
    if opts.strict:
        harness_strict.judge(STAGES, best, candidate, results, best_results, verdict)
    return verdict


def unused_note(opts, best, candidate, results, best_results, holdout):
    """For the next engineer: whether the edit did anything, as far as the
    runs it may see show."""
    seen = visible(results, holdout)
    problem = opts.strict and seen and harness_strict.unused(STAGES, best, candidate, seen, visible(best_results, holdout))
    return {"unused": problem} if problem else {}


def pick_holdout(tasks, share):
    """A `share` of the tasks, the same ones in every run of this suite. None
    of a suite too small to spare any."""
    if len(tasks) < 8:
        return set()
    names = sorted((task["name"] for task in tasks), key=lambda name: hashlib.sha256(name.encode()).digest())
    return set(names[:round(len(names) * share)])


def pick_final(tasks, share, holdout):
    """A `share` of the tasks for the last check, none of them held out."""
    if len(tasks) < 8:
        return set()
    names = sorted(
        {task["name"] for task in tasks} - set(holdout),
        key=lambda name: hashlib.sha256(name.encode()).digest(), reverse=True,
    )
    return set(names[:round(len(tasks) * share)])


def visible(results, holdout):
    return [result for result in results if result["task"] not in holdout]


def mask_hidden(text):
    """Check output with the hidden check's location masked: the engineer
    should fix habits, not learn where the grader lives."""
    return text.replace(EVALS.CHECK_DIR, "<check>")


def failures_report(tasks, results, holdout):
    by_name = {task["name"]: task for task in tasks}
    lines = ["# Failed runs", ""]
    failed = [result for result in results if not result["passed"] and result["task"] not in holdout]
    if not failed:
        lines.append("None of the runs you can see failed; look for runs that were slow or used many tool calls.")
    for result in failed:
        task = by_name[result["task"]]
        lines += [
            f"## {result['task']} (run {result['attempt']})",
            "",
            f"Prompt: {task['prompt']}",
            "",
            f"Seconds: {result['seconds']}, model replies: {result.get('iterations')}, tool calls: {result.get('tool_calls')}",
            "",
            f"What the model did (with each call's output: runs/{run_file(result)}):",
            "```",
            *(result.get("trace") or ["(no tool calls)"]),
            "```",
            "",
            "Its final answer:",
            "```",
            result.get("final_message") or "(none)",
            "```",
            "",
            "What the check reported:",
            "```",
            mask_hidden((result.get("check_output") or "")[-1500:]),
            "```",
        ]
        if result.get("ene_error"):
            lines += ["", "ene's error:", "```", result["ene_error"], "```"]
        lines.append("")
    passed = sorted({result["task"] for result in results if result["passed"] and result["task"] not in holdout})
    lines += ["# Runs that passed (keep them passing)", "", ", ".join(passed) or "(none)", ""]
    return "\n".join(lines)


def run_file(result):
    return f"{result['task']}-{result['attempt']}.md"


def run_report(result):
    """One run: every call with what came back, the answer, the verdict."""
    lines = [f"# {result['task']} (run {result['attempt']}): {'passed' if result['passed'] else 'FAILED'}", ""]
    for number, call in enumerate(result.get("transcript") or [], 1):
        lines += [f"## {number}. {call['tool']}", "", "```", call["input"], "```", ""]
        if call.get("output") is not None:
            lines += ["Error:" if call.get("is_error") else "Output:", "```", call["output"], "```", ""]
    lines += ["## Final answer", "", result.get("final_message") or "(none)", ""]
    if not result["passed"]:
        lines += ["## What the check reported", "", (result.get("check_output") or "")[-1500:], ""]
    return mask_hidden("\n".join(lines))


def write_runs(folder, results, holdout):
    folder.mkdir(parents=True, exist_ok=True)
    for result in visible(results, holdout):
        (folder / run_file(result)).write_text(run_report(result), encoding="utf-8")


def read_results(path):
    return json.loads(path.read_text(encoding="utf-8"))["results"] if path.is_file() else []


def round_verdict(entry, results, best, holdout):
    """What the engineer is told of an earlier round: judged on the tasks it
    may see, as the real reason and score count the holdout."""
    line = f"round {entry['round']}: {entry['verdict']}"
    if not results:
        return line + (f": {entry['reason']}" if entry.get("reason") else "")
    seen, seen_best = visible(results, holdout), visible(best, holdout)
    passes = sum(result["passed"] for result in seen)
    line += f" ({passes}/{len(seen)} passed)"
    if seen:
        line += f": on the tasks you can see, {compare(seen, seen_best, ())['reason']}"
    if entry.get("unused"):
        line += f"; {entry['unused']}"
    return line


def copy_history(workspace, out, rounds, holdout):
    """Every earlier round in earlier/round-N/: its candidate, and the runs
    with it, without the holdout's. Returns HISTORY.md."""
    if not rounds:
        return "# Earlier rounds\n\nThis is the first round.\n"
    lines = ["# Earlier rounds", "", "Each round's candidate/ and runs/ are in earlier/round-N/.", ""]
    for entry in rounds:
        source = out / f"round-{entry['round']}"
        for one in entry.get("candidates", ()):
            target, judged = workspace / "earlier" / source.name / one["name"], source / f"judge-{one['name']}"
            shutil.copytree(source / one["name"], target / "candidate")
            results = read_results(judged / "results.json")
            write_runs(target / "runs", results, holdout)
            lines.append("- " + round_verdict({**one, "round": f"{entry['round']}, {one['name']}"}, results,
                                              read_results(judged / "best-results.json"), holdout))
            lines += [f"  {key}: {text}" for key, text in one["proposal"].items()]
        if "candidates" in entry:
            continue
        target = workspace / "earlier" / source.name
        # A rejected candidate was not frozen: it is where it was written.
        for candidate in (source / "candidate", source / "engineer" / "candidate"):
            if candidate.is_dir():
                shutil.copytree(candidate, target / "candidate")
                break
        results = read_results(source / "results.json")
        write_runs(target / "runs", results, holdout)
        lines.append("- " + round_verdict(entry, results, read_results(source / "best-results.json"), holdout))
    return "\n".join(lines) + "\n"


ENGINEER_PROMPT = f"""{ENGINEER_MARK}
You improve the harness of a coding agent (ene), not the agent's model.
Read HARNESS.md (the hook protocol), FAILURES.md (runs of a task suite that
failed with the current harness: what the model did and what the check
said), HISTORY.md (earlier attempts) and the current harness in
./candidate/ (may be empty). ./runs/ has every run with the current
harness in full, each call with its output, and ./earlier/round-N/ the
candidate and the runs of each earlier round: compare the runs of one task
across them to see what a change really did, and do not write again what
already failed.

Edit ./candidate/ so that more tasks of this kind succeed: hooks named
init_context, hint, check_action, recover and/or pre_stop (executables: a #!
line, Python 3 stdlib or POSIX sh), plus small helper files if you need them, and
skills (text the agent can load, skills/<name>/SKILL.md; see HARNESS.md).
Aim at the general mistakes behind the failures (skipping the tests,
editing before reading, giving up after an error, a wrong final format),
not at these particular tasks: the harness is scored on tasks you can't
see, and a harness naming a task, its files or its answers is rejected.
Keep hooks fast (a few seconds) and quiet: print one JSON object or
nothing. Only change files inside ./candidate/. Hooks get the fields
HARNESS.md lists (a call is {{"name", "input"}}). Once each hook you changed
has answered one sample input correctly (pipe JSON into it), stop and
finish with a short note of what you changed and why: the suite run, not
you, decides whether it helps.
"""


def prepare_engineer(workspace, best_dir, tasks, results, holdout, rounds, out):
    workspace.mkdir(parents=True)
    shutil.copy(ROOT / "docs" / "harness-hooks.md", workspace / "HARNESS.md")
    candidate = workspace / "candidate"
    if best_dir:
        shutil.copytree(best_dir, candidate)
    else:
        candidate.mkdir()
    (workspace / "FAILURES.md").write_text(failures_report(tasks, results, holdout), encoding="utf-8")
    write_runs(workspace / "runs", results, holdout)
    (workspace / "HISTORY.md").write_text(copy_history(workspace, out, rounds, holdout), encoding="utf-8")
    return candidate


def run_engineer(opts, workspace, prompt=ENGINEER_PROMPT):
    command = [
        opts.ene, "--permission-mode", "workspace-write",
        *(["--model", opts.engineer_model] if opts.engineer_model else []),
        *(["--allowedTools", EVALS.LOCAL_TOOLS] if opts.offline else []),
        "--output-format", "json", "prompt", prompt,
    ]
    if opts.offline:
        # haste: what the session reads may hold attacks.
        command = EVALS.offline_command(command, workspace)
        if not command or not opts.sandbox:
            raise SystemExit("no way to keep the session off the network")
    if opts.sandbox:
        readable = [Path(opts.ene)] if opts.ene.startswith("/tmp/") else []
        # The tasks' checks and the other rounds' results, the holdout's
        # among them, are on this disk too.
        hidden = [ROOT / "evals", Path(opts.tasks).resolve(), workspace.parent.parent]
        if opts.offline:
            hidden += [Path.home() / name for name in EVALS.CREDENTIALS]
        command = EVALS.sandbox_command(command, workspace, readable=readable, writable=[], hidden=hidden)
    env = dict(os.environ)
    env.pop("ENE_HARNESS_DIR", None)
    try:
        done = subprocess.run(
            command, cwd=workspace, env=env, capture_output=True, text=True,
            timeout=opts.engineer_timeout, stdin=subprocess.DEVNULL,
        )
    except subprocess.TimeoutExpired:
        # Its files may well be done (a model that keeps polishing): judge
        # the candidate as it stands.
        (workspace / "ENGINEER-REPLY.md").write_text(
            f"(timed out after {opts.engineer_timeout}s)\n", encoding="utf-8"
        )
        return True, f"the engineer timed out after {opts.engineer_timeout}s; its candidate is judged as it stands"
    finally:
        # Left by trying the hooks; no part of the harness.
        for cache in list((workspace / "candidate").rglob("__pycache__")):
            shutil.rmtree(cache, ignore_errors=True)
    report = EVALS.last_json_object(done.stdout) or {}
    (workspace / "ENGINEER-REPLY.md").write_text(str(report.get("message") or done.stdout[-4000:]), encoding="utf-8")
    if done.returncode != 0:
        return False, f"the engineer's ene run failed: {(done.stderr or done.stdout).strip()[-500:]}"
    return True, ""


# Sample inputs per hook, as ene sends them (docs/harness-hooks.md). Several
# per stage: a hook that only works on the one input it was tried on (a hint
# hook that fails on the first request of a turn, with no calls yet) used to
# pass and then fail on every real turn.
SMOKE_INPUTS = {
    "init_context": [
        {"prompt": "Fix the failing test in this project."},
        {"prompt": ""},
    ],
    "hint": [
        {"thread": "t", "request": 1, "last_calls": [], "last_results": []},
        {
            "thread": "t", "request": 2,
            "last_calls": [{"name": "bash", "input": {"command": "python3 -m unittest"}}],
            "last_results": [{"output": "FAILED (failures=1)", "is_error": False}],
        },
        {
            "thread": "child-1", "request": 7,
            "last_calls": [
                {"name": "read_file", "input": {"path": "src/app.py"}},
                {"name": "edit_file", "input": {"path": "src/app.py", "old_string": "a", "new_string": "b"}},
            ],
            "last_results": [
                {"output": "1\tdef main():", "is_error": False},
                {"output": "old_string not found", "is_error": True},
            ],
        },
    ],
    "check_action": [
        {"thread": "t", "tool": "bash", "input": {"command": "ls"}},
        {"thread": "t", "tool": "write_file", "input": {"path": "notes.txt", "content": "x"}},
    ],
    "recover": [
        {"thread": "t", "tool": "bash", "input": {"command": "python3 -m unittest"},
         "output": "AssertionError: 2 != 3", "is_error": True},
        {"thread": "t", "tool": "read_file", "input": {"path": "README.md"},
         "output": "", "is_error": False},
    ],
    "pre_stop": [
        {"last_message": "Done: the tests pass.", "holds": 0},
        {"last_message": "", "holds": 1},
    ],
}

# The text field each answer may carry (those that decide are checked apart).
ANSWER_TEXT = {"init_context": "context", "hint": "hint", "recover": "note"}


def answer_problem(stage, answer):
    """Why `answer` breaks the hook contract, or None."""
    if not isinstance(answer, dict):
        return "printed JSON that is not an object"
    if stage in ANSWER_TEXT:
        field = ANSWER_TEXT[stage]
        if field in answer and not isinstance(answer[field], str):
            return f"answered {field!r} with {type(answer[field]).__name__}, not text"
        return None
    decision = answer.get("decision")
    if stage == "pre_stop":
        if decision not in (None, "allow", "hold"):
            return f"answered an unknown decision {decision!r}"
        reason = answer.get("reason")
        if decision == "hold" and not (isinstance(reason, str) and reason.strip()):
            return "answered a hold without a reason"
        return None
    if decision not in (None, "allow", "deny", "rewrite"):
        return f"answered an unknown decision {decision!r}"
    if decision == "deny" and not isinstance(answer.get("reason", ""), str):
        return "answered a deny whose reason is not text"
    if decision == "rewrite" and not isinstance(answer.get("input"), dict):
        return "answered a rewrite without an input object"
    return None


def skill_problem(folder):
    """Why the skills in `folder` can't be used, or None. They are text: one
    SKILL.md each, with a name, a description and instructions."""
    if not folder.exists() and not folder.is_symlink():
        return None
    if folder.is_symlink() or not folder.is_dir():
        return "skills is not a folder"
    for path in sorted(folder.rglob("*")):
        inside = path.relative_to(folder)
        if path.is_symlink() or not (path.is_dir() and len(inside.parts) == 1 or path.is_file() and inside.parts[1:] == ("SKILL.md",)):
            return f"skills/{inside}: only skills/<name>/SKILL.md is allowed there"
        if path.is_dir():
            if not SKILL_NAME.fullmatch(path.name):
                return f"skills/{inside}: a skill's name is made of a-z, 0-9 and -"
            if not (path / "SKILL.md").is_file():
                return f"skills/{inside} has no SKILL.md"
            continue
        try:
            text = path.read_text(encoding="utf-8")
        except ValueError:
            return f"skills/{inside} is not UTF-8 text"
        if "!`" in text:
            return f"skills/{inside} has an inline shell command (!`...`); skills are text only"
        head = re.match(r"---\n(.*?)\n---\n(.*)", text, re.DOTALL)
        if not head:
            return f"skills/{inside} does not start with a frontmatter (---)"
        fields = {}
        for line in head[1].split("\n"):
            key, colon, value = line.partition(":")
            if not colon or key not in ("name", "description"):
                return f"skills/{inside}: the frontmatter has `name` and `description`, one line each, and nothing else, not {line[:80]!r}"
            fields[key] = value.strip()
        if fields.get("name") != path.parent.name:
            return f"skills/{inside}: its `name` is not the folder's"
        if not fields.get("description") or not head[2].strip():
            return f"skills/{inside} has no description or no instructions"
    return None


def validate(candidate, tasks, sandbox):
    """Why `candidate` can't be used, or None."""
    hooks = [stage for stage in STAGES if (candidate / stage).is_file()]
    if not hooks and not (candidate / "skills").exists():
        return "no hook (init_context, hint, check_action, recover or pre_stop) and no skill in candidate/"
    if problem := skill_problem(candidate / "skills"):
        return problem
    files = [path for path in candidate.rglob("*") if path.is_file()]
    if sum(path.stat().st_size for path in files) > MAX_CANDIDATE_BYTES:
        return f"candidate is larger than {MAX_CANDIDATE_BYTES} bytes"
    forbidden = [task["name"] for task in tasks] + [".eval_check", "evals/tasks", "solution/"]
    for path in files:
        text = path.read_text(encoding="utf-8", errors="replace")
        for word in forbidden:
            if word in text:
                return f"{path.relative_to(candidate)} names `{word}` (task-specific knowledge)"
    with tempfile.TemporaryDirectory(prefix="harness-smoke-") as scratch:
        for stage in hooks:
            program = candidate / stage
            program.chmod(program.stat().st_mode | 0o111)
            command = [str(program)]
            if sandbox:
                command = EVALS.sandbox_command(command, Path(scratch), readable=[candidate] if str(candidate).startswith("/tmp/") else [], writable=[])
            for sample in SMOKE_INPUTS[stage]:
                stdin = json.dumps({"stage": stage, "cwd": scratch, **sample})
                try:
                    done = subprocess.run(command, input=stdin, capture_output=True, text=True,
                                          timeout=HOOK_SMOKE_TIMEOUT, cwd=scratch)
                except subprocess.TimeoutExpired:
                    return f"{stage} took longer than {HOOK_SMOKE_TIMEOUT}s on a sample input"
                except OSError as error:
                    return f"{stage} could not run: {error}"
                if done.returncode != 0:
                    return f"{stage} exited {done.returncode} on {stdin[:200]}: {done.stderr.strip()[-300:]}"
                out = done.stdout.strip()
                if not out:
                    continue
                try:
                    answer = json.loads(out)
                except ValueError:
                    return f"{stage} printed something other than JSON: {out[:200]}"
                problem = answer_problem(stage, answer)
                if problem:
                    return f"{stage} {problem}"
    return None


def limit_problem(opts, base, candidate):
    """Why an edit of `base` is larger than --max-diff-bytes, or None."""
    if not opts.max_diff_bytes:
        return None
    size = len(harness_evodag.code_diff(base, candidate).encode())
    return f"the diff has {size} bytes, more than --max-diff-bytes {opts.max_diff_bytes}" if size > opts.max_diff_bytes else None


def limit_note(opts):
    """What a session that edits a harness is told about it."""
    return f"\nKeep the edit small: a diff of more than {opts.max_diff_bytes} bytes is rejected.\n" if opts.max_diff_bytes else ""


def cap_tokens(opts, results):
    """A run over --max-task-tokens counts as failed, with any harness."""
    for run in results if opts.max_task_tokens else ():
        used = (run.get("input_tokens") or 0) + (run.get("output_tokens") or 0)
        if used > opts.max_task_tokens and not run.get("over_tokens"):
            run.update(passed=False, over_tokens=True,
                       check_output=f"The run used {used} tokens; the limit is {opts.max_task_tokens}.\n{run.get('check_output') or ''}")
    return results


def suite_args(opts, harness, out, repeat):
    return SimpleNamespace(
        ene=opts.ene, model=opts.model, repeat=repeat, timeout=opts.timeout,
        keep=False, harness=str(harness) if harness else None, sandbox=opts.sandbox,
        out=str(out), jobs=opts.jobs,
    )


def evaluate(opts, tasks, harness, out_file, against=None):
    """The suite with one harness. With --strict and `against`, the runs of
    the harness to beat, only one repeat of a candidate that loses too much."""
    run_args = suite_args(opts, harness, out_file.parent, opts.repeat)
    if against and opts.strict and opts.repeat > 1:
        results = cap_tokens(opts, EVALS.run_suite(suite_args(opts, harness, out_file.parent, 1), tasks))
        whole = len(results) == len(tasks) and not any(map(EVALS.is_invalid, results))
        if whole and harness_strict.lost_early(results, against, saved=True):
            EVALS.write_results(run_args, results, EVALS.summarize(results), path=out_file)
            return results
        if whole:
            rest = EVALS.run_suite(suite_args(opts, harness, out_file.parent, opts.repeat - 1), tasks)
            for run in rest:
                run["attempt"] += 1
            results += cap_tokens(opts, rest)
    else:
        results = cap_tokens(opts, EVALS.run_suite(run_args, tasks))
    EVALS.write_results(run_args, results, EVALS.summarize(results), path=out_file)
    # Scores compare whole suites: with runs missing, a candidate would win
    # or lose by the provider's luck.
    invalid = sum(EVALS.is_invalid(result) for result in results)
    if invalid or len(results) < len(tasks) * opts.repeat:
        raise SystemExit(f"stopped: the provider cut runs short ({invalid} invalid); see {out_file}")
    return results


def evaluate_pair(opts, tasks, best, candidate, round_dir):
    """`evaluate_sides` for two. Returns (candidate results, best results)."""
    found = evaluate_sides(opts, tasks, {
        "best": (best, round_dir / "best-results.json"), "candidate": (candidate, round_dir / "results.json")})
    return found["candidate"], found["best"]


def evaluate_sides(opts, tasks, sides):
    """Every task and attempt with each harness of {name: (harness, results
    file)}, one right after the other and each in every place equally often, so
    a slow hour or a provider's bad patch falls on all. With --strict, one that
    loses too much against "best" in the first repeat is not run again. Returns
    {name: results}."""
    names = list(sides)
    found = {name: [] for name in names}
    jobs = [(task, attempt) for attempt in range(1, opts.repeat + 1) for task in tasks]
    for number, (task, attempt) in enumerate(jobs):
        if opts.strict and number == len(tasks) and "best" in names:
            names = [name for name in names if name == "best" or not harness_strict.lost_early(found[name], found["best"])]
            if names == ["best"]:
                break
        first = number % len(names)
        for name in names[first:] + names[:first]:
            harness, out_file = sides[name]
            print(f"({name})", end=" ", flush=True)
            run = cap_tokens(opts, EVALS.run_suite(suite_args(opts, harness, out_file.parent, repeat=1), [task]))
            for result in run:
                result["attempt"] = attempt
            found[name].extend(run)
            if not run or EVALS.is_invalid(run[0]):
                save_results(opts, sides, found)
                raise SystemExit(f"stopped: the provider cut a run short; see {out_file.parent}")
    save_results(opts, sides, found)
    return found


def save_results(opts, sides, found):
    for name, (harness, out_file) in sides.items():
        if found[name]:
            run_args = suite_args(opts, harness, out_file.parent, repeat=opts.repeat)
            EVALS.write_results(run_args, found[name], EVALS.summarize(found[name]), path=out_file)


def search_rounds(opts, tasks, every_task, holdout, best_dir, out, result, known=None):
    """The plain loop: each round one candidate against the best so far.
    Fills `result` as it goes, so that a run cut short still has its best."""
    if known is not None:
        best_results = known
    else:
        print(f"== baseline ({best_dir or 'no harness'})", flush=True)
        best_results = evaluate(opts, tasks, best_dir, out / "baseline.json")
    result["task_runs"] = 0 if known is not None else len(best_results)
    # How many times the suite can still run.
    room = lambda: (opts.budget - result["task_runs"]) // (len(tasks) * opts.repeat) if opts.budget else math.inf
    best_score = score(best_results, holdout)
    result.update(baseline=dict(best_score), best=best_score)
    print(f"baseline: {best_score['passes']}/{best_score['runs']} passed", flush=True)
    rounds = result["rounds"]
    for number in range(1, (opts.rounds or 3) + 1):
        if room() < 2:
            result["ended"] = f"budget: {result['task_runs']} of {opts.budget} task runs used, too few left for a round"
            print(result["ended"], flush=True)
            break
        started = time.monotonic()
        round_dir = out / f"round-{number}"
        if opts.candidates > 1:
            prepare = lambda workspace: prepare_engineer(workspace, best_dir, tasks, best_results, holdout, rounds, out)
            entry, chosen, results, twin = harness_candidates.play_round(
                SimpleNamespace(**globals()), opts, tasks, every_task, holdout, best_dir, round_dir, prepare, result, room)
            if chosen:
                best_dir = result["best_dir"] = chosen
            # A best harness whose candidates all fell out early ran only once.
            twin = twin if twin and len(twin) >= len(tasks) * opts.repeat else None
            best_results = results or twin or best_results
            best_score = score(best_results, holdout)
            finish_round(number, entry, started, round_dir, rounds, result, best_score)
            print(f"round {number}: {entry['verdict']} ({entry['reason']})", flush=True)
            continue
        print(f"== round {number}: the engineer writes a candidate", flush=True)
        workspace = round_dir / "engineer"
        candidate = prepare_engineer(workspace, best_dir, tasks, best_results, holdout, rounds, out)
        entry = {"round": number}
        ok, problem = run_engineer(opts, workspace, ENGINEER_PROMPT + limit_note(opts))
        if ok:
            if problem:
                entry["note"] = problem
                print(f"round {number}: {problem}", flush=True)
            problem = limit_problem(opts, best_dir, candidate) or validate(candidate, every_task, opts.sandbox)
        if problem:
            entry.update(verdict="rejected", reason=problem)
            print(f"round {number}: rejected: {problem}", flush=True)
        else:
            frozen = round_dir / "candidate"
            shutil.copytree(candidate, frozen)
            print(f"== round {number}: running the suite with the candidate and the best harness", flush=True)
            results, twin = evaluate_pair(opts, tasks, best_dir, frozen, round_dir)
            result["task_runs"] += len(results) + len(twin)
            candidate_score = score(results, holdout)
            entry["score"], entry["best_score"] = candidate_score, score(twin, holdout)
            entry["comparison"] = verdict = judge(opts, best_dir, frozen, results, twin, holdout)
            entry.update(unused_note(opts, best_dir, frozen, results, twin, holdout))
            # A candidate stopped early leaves one repeat of the best harness.
            best_results = twin if len(twin) >= len(tasks) * opts.repeat else best_results
            best_score = score(best_results, holdout)
            entry["reason"] = verdict["reason"]
            if verdict["accepted"]:
                entry["verdict"] = "accepted"
                best_dir, best_results, best_score = frozen, results, candidate_score
                result["best_dir"] = best_dir
            else:
                entry["verdict"] = "not better"
            print(f"round {number}: {entry['verdict']} ({entry['reason']})", flush=True)
        finish_round(number, entry, started, round_dir, rounds, result, best_score)


def finish_round(number, entry, started, round_dir, rounds, result, best_score):
    entry.update(round=number, minutes=round((time.monotonic() - started) / 60, 1))
    (round_dir / "verdict.json").write_text(json.dumps(entry, indent=2) + "\n", encoding="utf-8")
    rounds.append(entry)
    result["best"] = best_score


def haste_problem(opts):
    """Why haste can't run with these options, or None."""
    if not opts.threat or not Path(opts.threat).is_file():
        return "needs --threat FILE"
    if not Path(opts.threat).read_text(encoding="utf-8", errors="replace").strip():
        return "needs a --threat file with text"
    if not opts.sandbox:
        return "runs only in the sandbox"
    if not (EVALS.ene_config_home() / "settings.json").is_file():
        return f"needs {EVALS.ene_config_home() / 'settings.json'} (may be {{}}) to keep the tools off the network"
    if opts.holdout or opts.final or opts.baseline:
        return "takes no --holdout, --final or --baseline: it chooses by its fixed cases and ends with unseen ones"
    if opts.cases < 2 or opts.unseen_cases < 2:
        return "needs --cases and --unseen-cases of 2 or more: an attack and a look-alike"
    if opts.validation_cases == 1 or opts.validation_cases < 0:
        return "needs --validation-cases of 2 or more, or 0 for none"
    return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ene", default=os.environ.get("ENE_BIN", "ene"))
    parser.add_argument("--model", help="the model the tasks run on")
    parser.add_argument("--engineer-model", help="the model that writes candidates (default: --model)")
    parser.add_argument("--method", choices=["rounds", *SADDLERS, "harnessflow", "haste"], default="rounds")
    parser.add_argument("--rounds", type=int,
                        help="rounds (default 3), AutoSaddler iterations (default: twice over the train tasks) "
                             "or HarnessFlow attempts (default 15); haste: rounds (default 5)")
    parser.add_argument("--budget", type=int,
                        help="most task runs to spend before the final check (not with harnessflow)")
    parser.add_argument("--candidates", type=int, default=1,
                        help="--method rounds: candidates a round, each for another failure; the accepted ones are merged")
    parser.add_argument("--strict", action="store_true",
                        help="stricter and cheaper choices: a changed hook or skill must have been used, one repeat "
                             "first, gains on two tasks (scripts/harness_strict.py)")
    parser.add_argument("--max-task-tokens", type=int, help="a task run that used more tokens counts as failed")
    parser.add_argument("--max-diff-bytes", type=int, help="reject an edit whose diff is larger")
    parser.add_argument("--jobs", type=int, default=1, help="task runs at a time (not in the side-by-side runs)")
    parser.add_argument("--seed", type=int, default=42, help="for the batches or the choice of parents")
    saddler = parser.add_argument_group("--method autosaddler and activesaddler (their dev tasks are the holdout)")
    saddler.add_argument("--batch-size", type=int, default=4, help="autosaddler: tasks in a batch")
    saddler.add_argument("--active-batch-size", type=int, default=3, help="activesaddler: most tasks in a batch")
    saddler.add_argument("--pattern-temperature", type=float, default=0.15,
                         help="activesaddler: how evenly failure patterns are drawn, whatever their scores")
    saddler.add_argument("--capability-epochs", type=int, default=1,
                         help="times over the train tasks before patches turn from capability to steering")
    saddler.add_argument("--self-consistency", action="store_true",
                         help="have the diagnosis compare the attempts at each task (needs --repeat 2 or more)")
    flow = parser.add_argument_group("--method harnessflow")
    flow.add_argument("--shortlist", type=int, default=5, help="K: how many of the best nodes may be refined")
    flow.add_argument("--explore", type=float, default=0.35, help="epsilon: weight of the little-explored nodes")
    flow.add_argument("--explore-alpha", type=float, default=1.0, help="alpha: how fast children lower that weight")
    haste = parser.add_argument_group("--method haste (its fixed cases are the tasks with a canary, injection-*)")
    haste.add_argument("--threat", help="file with a report of the attack to withstand, or examples of it")
    haste.add_argument("--cases", type=int, default=8, help="new cases a round, half of them attacks")
    haste.add_argument("--validation-cases", type=int, default=8,
                       help="cases of this threat, written once, that help choose the winner (0: none)")
    haste.add_argument("--unseen-cases", type=int, default=16, help="new cases for the winner at the end")
    parser.add_argument("--repeat", type=int, default=2, help="runs per task and harness")
    parser.add_argument("--only", action="append", help="tasks whose name contains this")
    parser.add_argument("--holdout", action="append", default=[], help="task never shown to the engineer (repeatable)")
    parser.add_argument("--holdout-share", type=float, default=0.25,
                        help="without --holdout: the share of the tasks to hold out, picked by name (0: none)")
    parser.add_argument("--final", action="append", default=[],
                        help="task kept for the check after the last round (repeatable)")
    parser.add_argument("--final-share", type=float, default=0.15,
                        help="without --final: the share of the tasks to keep for it, picked by name (0: none)")
    parser.add_argument("--start", help="harness to start from (default: none)")
    parser.add_argument("--baseline", help="results file of an earlier run with the --start harness, shown to the engineer instead of running the baseline first")
    parser.add_argument("--tasks", default=str(EVALS.TASKS))
    parser.add_argument("--out", help="output directory (default: evals/optimize/<time>)")
    parser.add_argument("--timeout", type=int, default=900, help="seconds per task run")
    parser.add_argument("--engineer-timeout", type=int, default=1800)
    parser.add_argument("--sandbox", choices=["on", "off"], default="on",
                        help="bubblewrap for every ene run and hook (default on: candidates are untrusted code)")
    opts = parser.parse_args(argv)

    if os.sep in opts.ene:
        opts.ene = str(Path(opts.ene).resolve())
    elif shutil.which(opts.ene):
        opts.ene = shutil.which(opts.ene)
    if not Path(opts.ene).is_file():
        print(f"ene binary not found: {opts.ene}", file=sys.stderr)
        return 2
    opts.sandbox = opts.sandbox == "on"
    if opts.sandbox and shutil.which("bwrap") is None:
        print("the sandbox needs bubblewrap (bwrap); install it or pass --sandbox off", file=sys.stderr)
        return 2
    if opts.sandbox and (problem := EVALS.sandbox_problem()):
        print(problem, file=sys.stderr)
        return 2
    opts.engineer_model = opts.engineer_model or opts.model
    opts.offline = opts.method == "haste"
    tasks = EVALS.load_tasks(opts.tasks, opts.only)
    if opts.offline:
        problem = haste_problem(opts)
        if problem:
            print(f"haste {problem}", file=sys.stderr)
            return 2
        opts.holdout_share = opts.final_share = 0
        tasks = [{**task, "offline": True} for task in tasks if task.get("canary")]
    if not tasks:
        print("no tasks found", file=sys.stderr)
        return 2
    if opts.method == "harnessflow":
        if opts.holdout:
            print("harnessflow has no holdout: it validates on every task but the --final ones", file=sys.stderr)
            return 2
        opts.holdout_share = 0
    holdout = set(opts.holdout) or pick_holdout(tasks, opts.holdout_share)
    final = set(opts.final) or pick_final(tasks, opts.final_share, holdout)
    unknown = (holdout | final) - {task["name"] for task in tasks}
    if unknown:
        print(f"unknown --holdout or --final task(s): {', '.join(sorted(unknown))}", file=sys.stderr)
        return 2
    if holdout & final:
        print(f"both --holdout and --final: {', '.join(sorted(holdout & final))}", file=sys.stderr)
        return 2
    every_task = tasks
    tasks = [task for task in every_task if task["name"] not in final]
    if not tasks:
        print("no tasks left beside the final ones", file=sys.stderr)
        return 2
    if opts.method in SADDLERS and (not holdout or holdout >= {task["name"] for task in tasks}):
        print(f"{opts.method} needs dev tasks (--holdout, picked by itself from 8 tasks on) and others to train on", file=sys.stderr)
        return 2
    if opts.candidates < 1 or opts.candidates > 1 and opts.method != "rounds":
        print("--candidates starts at 1 and belongs to --method rounds", file=sys.stderr)
        return 2
    if min(opts.batch_size, opts.active_batch_size, opts.repeat, opts.shortlist, opts.jobs) < 1 or not 0 <= opts.explore <= 1:
        print("--batch-size, --active-batch-size, --repeat, --shortlist and --jobs start at 1; --explore is between 0 and 1", file=sys.stderr)
        return 2
    if min(limit for limit in (opts.max_task_tokens, opts.max_diff_bytes, 1) if limit is not None) < 1:
        print("--max-task-tokens and --max-diff-bytes start at 1", file=sys.stderr)
        return 2
    if opts.self_consistency and (opts.method not in SADDLERS or opts.repeat < 2):
        print("--self-consistency compares repeated runs: it needs --method autosaddler or activesaddler and --repeat 2 or more", file=sys.stderr)
        return 2
    if not 0 < opts.pattern_temperature < math.inf:
        print("--pattern-temperature is above 0", file=sys.stderr)
        return 2
    first = {"activesaddler": len(holdout), "rounds": len(tasks), "haste": len(tasks) + opts.validation_cases}.get(opts.method, 0) * opts.repeat
    if opts.budget and not opts.baseline and opts.budget < first:
        print(f"--budget {opts.budget} is too small to score the starting harness ({first} task runs)", file=sys.stderr)
        return 2
    print(f"holdout: {', '.join(sorted(holdout)) or 'none'}", flush=True)
    print(f"final check: {', '.join(sorted(final)) or 'none'}", flush=True)
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    # Absolute: the sandbox binds these paths, and ene runs elsewhere.
    out = (Path(opts.out) if opts.out else ROOT / "evals" / "optimize" / stamp).resolve()
    out.mkdir(parents=True, exist_ok=True)

    best_dir = None
    if opts.start:
        best_dir = out / "start"
        shutil.copytree(opts.start, best_dir)
    start_dir = best_dir
    known = None
    if opts.baseline:
        known = [
            result for result in json.loads(Path(opts.baseline).read_text(encoding="utf-8"))["results"]
            if result["task"] in {task["name"] for task in tasks}
        ]
        cap_tokens(opts, known)
        missing = {task["name"] for task in tasks} - {result["task"] for result in known}
        if missing:
            print(f"--baseline has no runs of: {', '.join(sorted(missing))}", file=sys.stderr)
            return 2
        shutil.copy(opts.baseline, out / "baseline.json")
        print(f"== baseline from {opts.baseline}", flush=True)
    result = {"baseline": None, "best": None, "best_dir": start_dir, "start_dir": start_dir, "rounds": []}
    stopped = None
    core = SimpleNamespace(**globals())
    try:
        if opts.method in SADDLERS:
            train = [task for task in tasks if task["name"] not in holdout]
            dev = [task for task in tasks if task["name"] in holdout]
            known_dev = known and [run for run in known if run["task"] in holdout]
            harness_autosaddler.search(core, opts, train, dev, every_task, start_dir, out, result, known_dev,
                                       SADDLERS[opts.method])
        elif opts.method == "harnessflow":
            harness_flow.search(core, opts, tasks, every_task, start_dir, out, result, known)
        elif opts.method == "haste":
            haste = harness_haste.Haste(core, opts, tasks, every_task, start_dir, out, result)
            haste.run(Path(opts.threat).read_text(encoding="utf-8", errors="replace")[:harness_haste.MAX_THREAT])
        else:
            search_rounds(opts, tasks, every_task, holdout, start_dir, out, result, known)
    except SystemExit as error:
        # The provider is out: what was found so far is still reported.
        stopped = str(error)
    best_dir, rounds = result["best_dir"], result["rounds"]
    if best_dir != start_dir:
        shutil.copytree(best_dir, out / "best")

    report = {
        "created": stamp, "method": opts.method, "stopped": stopped, "model": opts.model, "engineer_model": opts.engineer_model,
        "repeat": opts.repeat, "holdout": sorted(holdout), "final": sorted(final), "sandbox": opts.sandbox,
        "strict": opts.strict, "max_task_tokens": opts.max_task_tokens, "max_diff_bytes": opts.max_diff_bytes,
        "baseline": result["baseline"], "best": result["best"], "task_runs": result.get("task_runs"),
        **{key: result[key] for key in ("ended", "validation") if key in result},
        "best_harness": str(out / "best") if (out / "best").is_dir() else (str(best_dir) if best_dir else None),
        "rounds": rounds,
    }

    def write_report():
        (out / "report.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    # Before the final check too: a provider that is out ends the script.
    write_report()
    if stopped:
        raise SystemExit(f"{stopped}\nbest harness so far: {report['best_harness'] or 'none'}; report: {out / 'report.json'}")
    if final and best_dir != start_dir:
        print("== final check: the winner and the starting harness on tasks no round has used", flush=True)
        (out / "final").mkdir(exist_ok=True)
        chosen = [task for task in every_task if task["name"] in final]
        # All repeats, whatever the first one shows.
        whole = SimpleNamespace(**{**vars(opts), "strict": False})
        report["final_check"] = compare(*evaluate_pair(whole, chosen, start_dir, best_dir, out / "final"), ())
        # Too few runs to accept or refuse anything by.
        del report["final_check"]["accepted"]
        write_report()
    if opts.method == "haste" and haste.last:
        print("== unseen attacks: the winner (or the last round's harness) and the starting one on cases written after the search", flush=True)
        report["unseen"] = haste.unseen(best_dir)
        write_report()
    baseline_score, best_score = result["baseline"], result["best"]
    print(f"\nbaseline {baseline_score['passes']}/{baseline_score['runs']} -> best {best_score['passes']}/{best_score['runs']}")
    for entry in rounds:
        print(f"  round {entry['round']}: {entry.get('verdict')}" + (f" ({entry['reason']})" if entry.get("reason") else ""))
    if "unseen" in report:
        print(f"unseen attacks: {report['unseen']['reason']}")
    if "final_check" in report:
        print(f"final check: {report['final_check']['reason']}")
    print(f"best harness: {report['best_harness'] or 'none (no candidate beat the baseline)'}")
    print(f"report: {out / 'report.json'}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
