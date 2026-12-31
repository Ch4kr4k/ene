"""HarnessFlow (Hong et al., arXiv 2611.06254) for ene's harness hooks;
`scripts/optimize-harness.py --method harnessflow` runs it.

A search tree of complete harnesses. Each attempt:

  Selection        a parent is drawn from the K best nodes, with probability
                   (1 - eps) * softmax(score / tau) + eps * (1 + children)^-alpha
                   (each normalized), so good harnesses are refined further and
                   little-explored ones still get their turn.
  Expansion        a coding agent refines a copy of the parent. It can read
                   the archive (all earlier harnesses, their diffs, scores and
                   runs) and copy from the component library
                   (evals/harness/library).
  Evaluation       the new harness runs on the validation tasks.
  Backpropagation  it joins the tree under its parent, whose child count
                   grows; its result joins the archive, better or not.

A candidate that fails the checks uses up its attempt and is archived, but
is no node. The node with the highest validation score wins, and the final
tasks, which the agent never sees, tell how good it is.
"""

import json
import math
import random
import shutil
import time

import harness_evodag as evodag
import harness_strict

PROMPT = """{mark} SESSION refinement
You improve the harness of a coding agent (ene), not the agent's model.
HARNESS.md is the hook protocol. ./candidate/ is a copy of node {parent}, the
harness to refine. TREE.md shows all harnesses so far with their scores.
./archive/node-N/ has the code of each, changes.diff against its parent and
runs/, every task run with each call's output. ./library/ has components to
copy: start with ./library/README.md.

1. Read TREE.md, then the runs of node {parent}, the failed ones first. Compare
   runs of one task between nodes to see what a change did.
2. Decide on one refinement that should raise the score on tasks of this kind.
   It may be small, or change several hooks that work together (say, state
   that recover collects and check_action uses). If everything passes, make the
   runs shorter without losing any.
3. Build it in ./candidate/. Copy library code you use, with what it imports,
   into ./candidate/: ./library/ is not there when the harness runs. Adapt it
   freely, or write your own.
4. Pipe a sample input into every hook you changed.

Ideas from any node may be reused; do not repeat a change that did not help.
Hooks are named init_context, hint, check_action, recover, pre_stop: executables
with a #! line, Python 3 stdlib or POSIX sh, plus helper files; fast, quiet,
printing one JSON object or nothing. Skills are text (see HARNESS.md). The harness will be judged on tasks you cannot
see, and one that names a task, its files or its answers is rejected. Change
files only inside ./candidate/. Finish with a short note: what you changed, why.
"""


def rate(node):
    return node["score"]["passes"] / node["score"]["runs"]


def temperature(shortlist):
    """One standard error of the validation score among the shortlisted, so
    that differences within the noise hardly count."""
    errors = [
        math.sqrt(rate(node) * (1 - rate(node)) / node["score"]["runs"])
        for node in shortlist if 0 < rate(node) < 1
    ]
    return min(max(max(errors), 0.005), 0.1) if errors else 0.08


def policy(nodes, size, epsilon, alpha):
    """[(node, probability to be refined next)]"""
    shortlist = sorted(nodes, key=lambda node: (-rate(node), node["id"]))[:size]
    tau = temperature(shortlist)
    top = max(rate(node) for node in shortlist)
    exploit = [math.exp((rate(node) - top) / tau) for node in shortlist]
    explore = [(1 + node["children"]) ** -alpha for node in shortlist]
    return [
        (node, (1 - epsilon) * good / sum(exploit) + epsilon * new / sum(explore))
        for node, good, new in zip(shortlist, exploit, explore)
    ]


def tree_text(nodes, failed):
    lines = ["# Search tree", "", "Passed runs on the validation tasks; the change is against the parent.", ""]

    def add(node, depth):
        score = node["score"]
        change = "" if node["parent"] is None else f", {rate(node) - rate(nodes[node['parent']]):+.1%}"
        lines.append(f"{'  ' * depth}- node {node['id']}: {score['passes']}/{score['runs']} ({rate(node):.1%}{change}); "
                     f"{score['tool_calls']} tool calls, {score['tokens']} tokens")
        if node["note"]:
            lines.append(f"{'  ' * depth}  {' '.join(node['note'].split())[:600]}")
        for child in nodes.values():
            if child["parent"] == node["id"]:
                add(child, depth + 1)

    add(nodes[0], 0)
    if failed:
        lines += ["", "Attempts that could not be used (code in archive/attempt-N/):", ""]
        lines += [f"- attempt {entry['round']} from node {entry['parent']}: {entry['reason']}" for entry in failed]
    return "\n".join(lines) + "\n"


def search(core, opts, tasks, every_task, start_dir, out, result, known=None):
    """Fills `result` as it goes, so that a run cut short still has its best."""
    rng = random.Random(opts.seed)
    archive = out / "archive"
    nodes, failed = {}, []

    kept = {}

    def evaluate(harness, name, against=None):
        used = harness if any(harness.iterdir()) else None
        return core.evaluate(opts, tasks, used, out / "scores" / f"{name}.json", against)

    def best_node(node_id):
        if not opts.strict:
            return max(nodes.values(), key=lambda node: (rate(node), -node["id"]))
        best = nodes[kept.get("best", 0)]
        if rate(nodes[node_id]) > rate(best) and len(harness_strict.gained(kept[node_id], kept[best["id"]])) >= harness_strict.MIN_GAINED:
            best = nodes[node_id]
        kept["best"] = best["id"]
        return best

    def add(node_id, parent, results, note):
        """A new node: into the archive, the tree and its parent's count."""
        folder = archive / f"node-{node_id}"
        core.write_runs(folder / "runs", results, ())
        nodes[node_id] = {"id": node_id, "parent": parent, "children": 0, "score": core.score(results, ()), "note": note}
        if parent is not None:
            nodes[parent]["children"] += 1
            diff = evodag.code_diff(archive / f"node-{parent}" / "candidate", folder / "candidate")
            (folder / "changes.diff").write_text(diff + "\n", encoding="utf-8")
        kept[node_id] = results
        best = best_node(node_id)
        result.update(best=best["score"],
                      best_dir=archive / f"node-{best['id']}" / "candidate" if best["id"] else start_dir)
        (out / "tree.json").write_text(json.dumps(list(nodes.values()), indent=2) + "\n", encoding="utf-8")
        return best

    (out / "scores").mkdir()
    root = archive / "node-0" / "candidate"
    if start_dir:
        shutil.copytree(start_dir, root)
    else:
        root.mkdir(parents=True)
    print("== the starting harness", flush=True)
    add(0, None, known if known is not None else evaluate(root, "node-0"), "the starting harness")
    result["baseline"] = nodes[0]["score"]
    print(f"node 0: {nodes[0]['score']['passes']}/{nodes[0]['score']['runs']} passed", flush=True)

    for attempt in range(1, (opts.rounds or 15) + 1):
        started = time.monotonic()
        choices = policy(nodes.values(), opts.shortlist, opts.explore, opts.explore_alpha)
        parent = rng.choices([node for node, _ in choices], [chance for _, chance in choices])[0]["id"]
        entry = {"round": attempt, "parent": parent,
                 "policy": {node["id"]: round(chance, 3) for node, chance in choices}}
        result["rounds"].append(entry)
        print(f"== attempt {attempt}: refining node {parent}", flush=True)
        space = out / f"attempt-{attempt}" / "engineer"
        space.mkdir(parents=True)
        shutil.copy(core.ROOT / "docs" / "harness-hooks.md", space / "HARNESS.md")
        shutil.copytree(archive / f"node-{parent}" / "candidate", space / "candidate")
        shutil.copytree(archive, space / "archive")
        shutil.copytree(core.ROOT / "evals" / "harness" / "library", space / "library",
                        ignore=shutil.ignore_patterns("__pycache__"))
        (space / "TREE.md").write_text(tree_text(nodes, failed), encoding="utf-8")
        ok, note = core.run_engineer(opts, space, PROMPT.format(mark=core.ENGINEER_MARK, parent=parent) + core.limit_note(opts))
        candidate = space / "candidate"
        if ok and note:
            entry["note"] = note
            print(f"attempt {attempt}: {note}", flush=True)
        problem = None if ok else note
        if not problem and not evodag.code_diff(archive / f"node-{parent}" / "candidate", candidate):
            problem = "the refinement changed nothing"
        problem = problem or core.limit_problem(opts, archive / f"node-{parent}" / "candidate", candidate)
        problem = problem or core.validate(candidate, every_task, opts.sandbox)
        results = []
        if not problem:
            frozen = archive / f"node-{attempt}" / "candidate"
            shutil.copytree(candidate, frozen)
            results = evaluate(frozen, f"node-{attempt}", kept[parent])
            if opts.strict:
                problem = harness_strict.lost_early(results, kept[parent], saved=True) or harness_strict.unused(
                    core.STAGES, archive / f"node-{parent}" / "candidate", frozen, results, kept[parent])
            if problem:
                # No node: archived as an attempt below.
                shutil.rmtree(frozen.parent)
        if problem:
            entry.update(verdict="invalid", reason=problem)
            failed.append(entry)
            shutil.copytree(candidate, archive / f"attempt-{attempt}" / "candidate")
        else:
            reply = (space / "ENGINEER-REPLY.md").read_text(encoding="utf-8")
            before = result["best"]
            best = add(attempt, parent, results, reply)
            score = nodes[attempt]["score"]
            entry.update(verdict="best so far" if best["id"] == attempt else "in the tree",
                         reason=f"{score['passes']}/{score['runs']} passed, {rate(nodes[attempt]) - rate(nodes[parent]):+.1%} "
                                f"against node {parent}; best before: {before['passes']}/{before['runs']}")
        entry["minutes"] = round((time.monotonic() - started) / 60, 1)
        print(f"attempt {attempt}: {entry['verdict']} ({entry['reason']})", flush=True)
