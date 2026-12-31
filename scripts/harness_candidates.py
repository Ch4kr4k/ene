"""`--method rounds --candidates K`: several candidates in one round, as in
Self-Harness (arXiv 2606.09498) and RHO's best-of-N (arXiv 2606.05922).

K engineer sessions, one after the other so that each knows what the others
aim at, write one small edit each. No-ops and duplicates are dropped, the rest
go through the gate, all against the same runs of the best harness, and the
accepted ones are merged file by file. The merge is a harness nobody has run:
it has to pass the gate as well, or the best single candidate is taken. With a
fresh run of the best harness for each, K candidates found less in as many
task runs than K rounds of one (simulated).
"""

import json
import shutil
import subprocess
import tempfile
from pathlib import Path

import harness_evodag as evodag
from harness_autosaddler import tidy

FIELDS = ("target", "hook", "effect", "risk")

PROPOSAL = """
This round has {count} candidates, tested apart from each other; you write number
{number}. Choose one failure, one that recurs and that a hook can fix, and make
the smallest edit that fixes it: leave everything else in ./candidate/ as it is,
so that the accepted candidates can be merged. {taken}
Then write ./proposal.json, an object with four texts:
  "target": the failure and what in the agent's behaviour causes it
  "hook": the hook you edited
  "effect": what the agent will do differently
  "risk": what that could break in tasks that pass now
"""


def read_proposal(path):
    """What the engineer says of its edit. It decides nothing, so what is
    missing or unusable is only left out."""
    try:
        said = json.loads(path.read_text(encoding="utf-8")) if path.is_file() and not path.is_symlink() else {}
    except (OSError, ValueError, RecursionError):
        said = {}
    said = said if isinstance(said, dict) else {}
    return {key: said[key].strip()[:1000] for key in FIELDS if isinstance(said.get(key), str)}


def write_candidates(core, opts, round_dir, prepare, best_dir):
    """The K sessions. Returns one entry for each: {name, proposal, ...}, with
    a verdict if it will not be run."""
    entries, seen = [], [evodag.read_files(best_dir) if best_dir else {}]
    for number in range(1, opts.candidates + 1):
        name = f"candidate-{number}"
        print(f"== {round_dir.name}: the engineer writes candidate {number} of {opts.candidates}", flush=True)
        workspace = round_dir / f"engineer-{number}"
        prepare(workspace)
        targets = [f"- {entry['proposal']['target']}" for entry in entries if entry["proposal"].get("target")]
        taken = "Others aim at these already, choose another one:\n" + "\n".join(targets) if targets else ""
        ok, problem = core.run_engineer(opts, workspace, core.ENGINEER_PROMPT + PROPOSAL.format(
            count=opts.candidates, number=number, taken=taken) + core.limit_note(opts))
        tidy(workspace / "candidate")
        entry = {"name": name, "proposal": read_proposal(workspace / "proposal.json")}
        entries.append(entry)
        if ok and problem:
            entry["note"], problem = problem, None
        files = evodag.read_files(workspace / "candidate")
        entry["files"] = sorted(path for path in files.keys() | seen[0].keys() if files.get(path) != seen[0].get(path))
        shutil.copytree(workspace / "candidate", round_dir / name)
        if not problem and files in seen:
            entry.update(verdict="dropped", reason="changes nothing" if files == seen[0] else "the same as an earlier candidate")
        elif problem:
            entry.update(verdict="rejected", reason=problem)
        seen.append(files)
    return entries


def better_first(entries):
    """By pairs won over pairs lost, then by cost; the earlier of equals first."""
    return sorted(entries, key=lambda entry: (
        entry["comparison"]["losses"] - entry["comparison"]["wins"], entry["comparison"]["cost"]))


def merge_file(ours, base, theirs):
    """The three versions of a file (None: there is none) merged, ours where
    they conflict."""
    if theirs == base or ours == theirs:
        return ours
    if ours == base:
        return theirs
    if ours is None or theirs is None:
        return ours
    with tempfile.TemporaryDirectory(prefix="harness-merge-") as scratch:
        for name, content in (("ours", ours), ("base", base or b""), ("theirs", theirs)):
            (Path(scratch) / name).write_bytes(content)
        try:
            done = subprocess.run(["git", "merge-file", "-p", "ours", "base", "theirs"], cwd=scratch, capture_output=True)
        except OSError:
            return ours
    # The number of conflicts, or an error (a binary file).
    return done.stdout if done.returncode == 0 else ours


def merge(base, candidates, target):
    """Merges the harnesses, the best first, into `target`."""
    shutil.copytree(candidates[0], target)

    def content(folder, name):
        path = folder / name if folder else None
        return path.read_bytes() if path and path.is_file() else None

    for theirs in candidates[1:]:
        names = {path.relative_to(folder) for folder in (base, target, theirs) if folder
                 for path in folder.rglob("*") if path.is_file()}
        for name in sorted(names):
            ours = content(target, name)
            merged = merge_file(ours, content(base, name), content(theirs, name))
            if merged == ours:
                continue
            if merged is None:
                (target / name).unlink()
                continue
            (target / name).parent.mkdir(parents=True, exist_ok=True)
            (target / name).write_bytes(merged)
            source = theirs / name
            if source.is_file():
                shutil.copymode(source, target / name)


def play_round(core, opts, tasks, every_task, holdout, best_dir, round_dir, prepare, result, room):
    """One round. Returns (its entry, the chosen harness or None, its results,
    the best harness's latest results or None). `room()` is how many times the
    suite can still run."""
    entries = write_candidates(core, opts, round_dir, prepare, best_dir)
    runs = {}

    def usable(entry):
        # The merge is as large as its parts.
        problem = "of" not in entry and core.limit_problem(opts, best_dir, round_dir / entry["name"])
        problem = problem or core.validate(round_dir / entry["name"], every_task, opts.sandbox)
        if problem:
            entry.update(verdict="rejected", reason=problem)
        return not problem

    def run(chosen, others):
        """Runs the suite with the chosen candidates, and with `others`, side by side."""
        print(f"== {round_dir.name}: running the suite with {', '.join([*others, *(entry['name'] for entry in chosen)])}", flush=True)
        for entry in chosen:
            (round_dir / f"judge-{entry['name']}").mkdir()
        found = core.evaluate_sides(opts, tasks, {
            **others, **{entry["name"]: (round_dir / entry["name"], round_dir / f"judge-{entry['name']}" / "results.json") for entry in chosen}})
        result["task_runs"] += sum(map(len, found.values()))
        runs.update(found)
        for entry in chosen:
            results = found[entry["name"]]
            # What the next round's engineers compare it with.
            if (round_dir / "best-results.json").is_file():
                shutil.copy(round_dir / "best-results.json", round_dir / f"judge-{entry['name']}")
            verdict = core.judge(opts, best_dir, round_dir / entry["name"], results, runs["best"], holdout)
            entry.update(core.unused_note(opts, best_dir, round_dir / entry["name"], results, runs["best"], holdout))
            entry.update(verdict="accepted" if verdict["accepted"] else "not better", reason=verdict["reason"],
                         score=core.score(results, holdout), best_score=core.score(runs["best"], holdout), comparison=verdict)
            print(f"{round_dir.name}: {entry['name']} {entry['verdict']} ({entry['reason']})", flush=True)

    ready = [entry for entry in entries if "verdict" not in entry and usable(entry)]
    # One of the suite runs is the best harness's.
    for entry in ready[int(min(len(ready), room() - 1)):]:
        entry.update(verdict="not run", reason="too little of the budget is left")
    if ready := [entry for entry in ready if "verdict" not in entry]:
        run(ready, {"best": (best_dir, round_dir / "best-results.json")})
    accepted = better_first([entry for entry in entries if entry["verdict"] == "accepted"])
    if len(accepted) > 1:
        merge(best_dir, [round_dir / entry["name"] for entry in accepted], round_dir / "merged")
        merged = {"name": "merged", "proposal": {}, "of": [entry["name"] for entry in accepted]}
        entries.append(merged)
        if evodag.read_files(round_dir / "merged") == evodag.read_files(round_dir / accepted[0]["name"]):
            merged.update(verdict="dropped", reason=f"the same as {accepted[0]['name']}: the others conflict with it")
        elif usable(merged):
            if room() < 1:
                merged.update(verdict="not run", reason="too little of the budget is left")
            else:
                run([merged], {})
                if merged["verdict"] == "accepted":
                    accepted.insert(0, merged)
    outcome = {"verdict": "not better", "reason": "; ".join(f"{entry['name']}: {entry['reason']}" for entry in entries)}
    if not accepted:
        return {**outcome, "candidates": entries}, None, None, runs.get("best")
    chosen = accepted[0]
    outcome = {"verdict": "accepted", "chosen": chosen["name"], **{key: chosen[key] for key in ("reason", "score", "best_score", "comparison")}}
    return {**outcome, "candidates": entries}, round_dir / chosen["name"], runs[chosen["name"]], runs["best"]
