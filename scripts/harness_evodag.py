#!/usr/bin/env python3
"""EvoDAG: what AutoSaddler (scripts/harness_autosaddler.py) remembers.

A node is a harness that was tried, with its patch, results and lessons; its
parents are the harness it was forked from and those it took parts of. The
optimizer keeps the graph; each agent session gets a copy in ./evo and this
file as ./evo-dag, to look things up instead of reading everything:

  evo-dag summary                       the graph, best candidate, dev scores
  evo-dag show history                  every patch: intent, results, lessons
  evo-dag show node <n>                 one candidate
  evo-dag show edge <parent> <child>    the code diff and what it changed
  evo-dag show scenario <task>          one task over all candidates
  evo-dag show current-batch            the tasks of this iteration
  evo-dag show lineage                  parents, with the kind of each edge
  evo-dag show lessons                  what helped, what broke, what is open

and to record what the session found (kept in ./evo/session.json, which the
optimizer reads; it takes the scores from its own files, never from here):

  evo-dag update-selection --base <n> [--cherry-pick 1,3] --reason TEXT
  evo-dag update-intent --target-scenarios a,b --diagnosis TEXT --approach TEXT
      --patch-type TYPE [--change-summary TEXT]
  evo-dag update-reflection --scenario <task> --cause true|stochastic|uncertain
      --root-cause TEXT --explanation TEXT [--prevention-or-next TEXT]
      [--generalization-note TEXT]
  evo-dag update-reflection --batch-still-passing a,b

Only in the sessions for failure patterns (scripts/harness_patterns.py); a
session may record no more than the optimizer lists for it in dag.json, and
sees the patterns only if they are in it:

  evo-dag show patterns                 every pattern: tasks, status, visits
  evo-dag show pattern <id>             one, with its evidence and attempts

  evo-dag update-symptom --run <name> --check TEXT --behavior TEXT --step <n>
  evo-dag update-pattern --symptoms a,b --pattern P1[,P2]
  evo-dag update-pattern --symptoms a,b --name TEXT --description TEXT
      [--not-fixable]
  evo-dag update-rating --pattern P1 --severity <0-1> --fixability <0-1>
      --breadth <0-1> --side-effects <0-1> --reason TEXT
  evo-dag update-decision --action pull|draw --reason TEXT
"""

import argparse
import difflib
import json
import sys
from pathlib import Path

CAUSES = ("true", "stochastic", "uncertain")
# What a session may record unless its graph says otherwise ("may").
RECORDS = ("update-selection", "update-intent", "update-reflection")


def outcome(before, after):
    """What became of a task, from its passes before and after the patch
    (`[passes, runs]`, with as many runs on both sides)."""
    if after[0] > before[0]:
        return "fixed"
    if after[0] < before[0]:
        return "regressed"
    return "still_passing" if after[0] == after[1] else "still_failing"


RATINGS = ("severity", "fixability", "breadth", "side_effects")


def is_share(value):
    # NaN is in no range.
    return type(value) in (int, float) and 0 <= value <= 1


def step_fits(step, calls):
    """Calls are numbered from 1; 0 is for a run without any."""
    return 1 <= step <= calls if calls else step == 0


def rate(score):
    return score["passes"] / score["runs"] if score and score["runs"] else None


def best_node(nodes):
    """The highest dev score; the earlier (simpler) one of equals."""
    scored = [node for node in nodes if node.get("dev")]
    return max(scored, key=lambda node: (rate(node["dev"]), -node["id"])) if scored else None


def read_files(folder):
    return {
        str(path.relative_to(folder)): path.read_text(encoding="utf-8", errors="replace")
        for path in sorted(folder.rglob("*"))
        if path.is_file() and "__pycache__" not in path.parts
    } if folder.is_dir() else {}


def code_diff(old, new):
    """The unified diff between two harness directories."""
    before, after = read_files(old) if old else {}, read_files(new)
    lines = []
    for name in sorted(before.keys() | after.keys()):
        lines += difflib.unified_diff(
            before.get(name, "").splitlines(), after.get(name, "").splitlines(),
            f"a/{name}" if name in before else "/dev/null",
            f"b/{name}" if name in after else "/dev/null", lineterm="",
        )
    return "\n".join(lines)


def dev_text(node):
    dev = node.get("dev")
    return f"dev {dev['passes']}/{dev['runs']} ({rate(dev):.0%})" if dev else "dev pending"


def dev_part(node):
    """Nothing in a graph without dev scores: this session may not know them."""
    return f", {dev_text(node)}" if "dev" in node else ""


def parents_text(node):
    if node.get("base") is None:
        return "root"
    text = f"from C{node['base']}"
    picked = node.get("cherry_pick") or []
    return text + (f", parts of {', '.join(f'C{n}' for n in picked)}" if picked else "")


def reflection_lines(task, reflection):
    head = f"  - {task}: {reflection.get('status')}"
    if reflection.get("cause"):
        head += f" ({reflection['cause']})"
    names = (("root_cause", "root cause"), ("explanation", "explanation"),
             ("prevention_or_next", "next"), ("generalization_note", "generalization"))
    return [head] + [f"      {label}: {reflection[key]}" for key, label in names if reflection.get(key)]


def node_text(node):
    lines = [f"C{node['id']} (iteration {node['iteration']}, {node.get('phase') or 'start'}): "
             f"{node['verdict']}, {parents_text(node)}{dev_part(node)}"]
    if node.get("reason"):
        lines.append(f"  {node['reason']}")
    for key, value in (node.get("intent") or {}).items():
        lines.append(f"  {key.replace('_', ' ')}: {value}")
    for task, before in (node.get("before") or {}).items():
        after = (node.get("after") or {}).get(task)
        lines.append(f"  {task}: {before[0]}/{before[1]} passed before"
                     + (f", {after[0]}/{after[1]} after" if after else ""))
    if node.get("reflections"):
        lines.append("  reflections:")
        for task, reflection in node["reflections"].items():
            lines += reflection_lines(task, reflection)
    return "\n".join(lines)


def lessons_text(nodes):
    """The lessons worth repeating. Changes that were luck are left out: they
    say nothing about the patch."""
    groups = {"fixed": [], "regressed": [], "still_failing": []}
    for node in nodes:
        for task, found in (node.get("reflections") or {}).items():
            if found.get("status") not in groups or found.get("cause") == "stochastic":
                continue
            text = " -> ".join(found[key] for key in ("root_cause", "explanation", "prevention_or_next") if found.get(key))
            doubt = " (cause uncertain)" if found.get("cause") == "uncertain" else ""
            groups[found["status"]].append(f"- C{node['id']}, {task}{doubt}: {text}")
    titles = {"fixed": "What helped", "regressed": "What broke something", "still_failing": "Still open"}
    return "\n\n".join(f"{titles[key]}:\n" + ("\n".join(lines) or "- nothing yet") for key, lines in groups.items())


def pattern_line(pattern):
    return (f"{pattern['id']} ({pattern['status']}, {pattern['visits']} visits, since iteration {pattern['created']}): "
            f"{pattern['name']}; tasks: {', '.join(pattern['tasks'])}")


def pattern_text(pattern):
    lines = [pattern_line(pattern), f"  {pattern['description']}"]
    if pattern["score"] is not None:
        lines.append(f"  last score: {pattern['score']}")
    for seen in pattern["evidence"]:
        lines.append(f"  iteration {seen['iteration']}, {seen['task']} (run {seen['attempt']}, {seen['side']} the patch): "
                     f"{seen['behavior'] or 'not described'}" + (f", at call {seen['step']}" if seen["step"] else "")
                     + f"; check: {seen['check']}")
    for visit in pattern["history"]:
        lines.append(f"  visited in iteration {visit['iteration']}: {visit['verdict']}, {visit['before'][0]}/{visit['before'][1]} passed before"
                     + (f", {visit['after'][0]}/{visit['after'][1]} after C{visit['candidate']}" if visit["after"][1] else "")
                     + (f"; {visit['approach']}" if visit["approach"] else ""))
    return "\n".join(lines)


def show(graph, evo, what, args):
    nodes = graph["nodes"]
    by_id = {str(node["id"]): node for node in nodes}

    def node_of(name):
        node = by_id.get(name.lstrip("C"))
        if node is None:
            raise SystemExit(f"no candidate {name}; there are: {', '.join(f'C{n}' for n in by_id)}")
        return node

    need = {"node": 1, "edge": 2, "scenario": 1, "pattern": 1}.get(what, 0)
    if len(args) != need:
        raise SystemExit(f"show {what} takes {need} argument(s)")
    if what in ("patterns", "pattern"):
        if "patterns" not in graph:
            raise SystemExit("this session works without the failure patterns")
        if what == "patterns":
            return "\n".join(map(pattern_line, graph["patterns"])) or "none yet"
        for pattern in graph["patterns"]:
            if pattern["id"] == args[0]:
                return pattern_text(pattern)
        raise SystemExit(f"no pattern {args[0]}; there are: {', '.join(p['id'] for p in graph['patterns']) or 'none'}")
    if what == "history":
        return "\n\n".join(node_text(node) for node in nodes)
    if what == "node":
        node = node_of(args[0])
        return node_text(node) + f"\n  code: evo/candidates/C{node['id']}/\n  runs: evo/runs/C{node['id']}/before, after"
    if what == "edge":
        old, new = node_of(args[0]), node_of(args[1])
        diff = code_diff(evo / "candidates" / f"C{old['id']}", evo / "candidates" / f"C{new['id']}")
        impacts = [f"{task}: {outcome(before, new['after'][task])}"
                   for task, before in (new.get("before") or {}).items() if task in (new.get("after") or {})]
        return (diff or "(no difference)") + "\n\nWhat C{}'s patch changed on its batch: {}".format(
            new["id"], "; ".join(impacts) or "not run")
    if what == "scenario":
        lines = []
        for node in nodes:
            if args[0] in (node.get("before") or {}):
                before, after = node["before"][args[0]], (node.get("after") or {}).get(args[0])
                lines.append(f"C{node['id']}: {before[0]}/{before[1]} before"
                             + (f", {after[0]}/{after[1]} after" if after else "")
                             + f"; {(node.get('intent') or {}).get('approach', '')}")
                found = (node.get("reflections") or {}).get(args[0])
                lines += reflection_lines(args[0], found) if found else []
        return "\n".join(lines) or f"{args[0]} was not in a batch before"
    if what == "current-batch":
        return "\n".join(f"{task}: {score[0]}/{score[1]} passed" for task, score in graph["current"].items()) or "none"
    if what == "lineage":
        lines = []
        for node in nodes:
            if node.get("base") is not None:
                lines.append(f"C{node['base']} --patch--> C{node['id']} ({node['verdict']})")
            lines += [f"C{n} --cherry-pick--> C{node['id']}" for n in node.get("cherry_pick") or []]
        return "\n".join(lines) or "only C0"
    return lessons_text(nodes)


def summary(graph):
    lines = [f"C{node['id']}: {node['verdict']}, {parents_text(node)}{dev_part(node)}" for node in graph["nodes"]]
    if not any("dev" in node for node in graph["nodes"]):
        return "\n".join(lines)
    best = best_node(graph["nodes"])
    return "\n".join(lines + [f"best: C{best['id']}" if best else "best: none scored yet"])


def checked_symptom(graph, opts):
    if opts.run not in graph["failed"]:
        raise SystemExit(f"no such run; there are: {', '.join(graph['failed'])}")
    calls = graph["failed"][opts.run]
    if not step_fits(opts.step, calls):
        raise SystemExit(f"--step is from 1 to {calls}" if calls else "the run has no calls: --step 0")
    return {"check": opts.check, "behavior": opts.behavior, "step": opts.step}


def checked_pattern(graph, opts):
    symptoms = names(opts.symptoms)
    if unknown := [name for name in symptoms if name not in graph["symptoms"]]:
        raise SystemExit(f"no such symptom: {', '.join(unknown)}; there are: {', '.join(graph['symptoms'])}")
    if chosen := names(opts.pattern):
        known = [pattern["id"] for pattern in graph["patterns"]]
        if unknown := [name for name in chosen if name not in known]:
            raise SystemExit(f"no such pattern: {', '.join(unknown)}; there are: {', '.join(known) or 'none'}")
        if opts.name or opts.description or opts.not_fixable:
            raise SystemExit("--pattern matches existing patterns; --name, --description and --not-fixable make a new one")
        return {"symptoms": symptoms, "patterns": chosen}
    if not opts.name.strip() or not opts.description.strip():
        raise SystemExit("give --pattern, or --name and --description for a new one")
    tasks = {task for node in graph["nodes"] for task in node.get("before") or {}}
    if named := [task for task in tasks if task in opts.name]:
        raise SystemExit(f"a pattern is a weakness that other tasks can show too, not {named[0]}")
    return {"symptoms": symptoms, "name": opts.name, "description": opts.description, "not_fixable": opts.not_fixable}


def names(text):
    return [name.strip() for name in (text or "").split(",") if name.strip()]


def main(argv=None):
    parser = argparse.ArgumentParser(prog="evo-dag", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--dir", default=str(Path(__file__).resolve().parent / "evo"), help=argparse.SUPPRESS)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("summary")
    shows = commands.add_parser("show")
    shows.add_argument("what", choices=["history", "node", "edge", "scenario", "current-batch", "lineage", "lessons",
                                          "patterns", "pattern"])
    shows.add_argument("args", nargs="*")
    selection = commands.add_parser("update-selection")
    selection.add_argument("--base", required=True)
    selection.add_argument("--cherry-pick", default="")
    selection.add_argument("--reason", required=True)
    intent = commands.add_parser("update-intent")
    for name in ("target-scenarios", "diagnosis", "approach", "patch-type"):
        intent.add_argument(f"--{name}", required=True)
    intent.add_argument("--change-summary", default="")
    reflection = commands.add_parser("update-reflection")
    reflection.add_argument("--scenario")
    reflection.add_argument("--batch-still-passing")
    reflection.add_argument("--cause", choices=CAUSES)
    for name in ("root-cause", "explanation", "prevention-or-next", "generalization-note"):
        reflection.add_argument(f"--{name}", default="")
    symptom = commands.add_parser("update-symptom")
    for name in ("run", "check", "behavior"):
        symptom.add_argument(f"--{name}", required=True)
    symptom.add_argument("--step", type=int, required=True)
    pattern = commands.add_parser("update-pattern")
    pattern.add_argument("--symptoms", required=True)
    for name in ("pattern", "name", "description"):
        pattern.add_argument(f"--{name}", default="")
    pattern.add_argument("--not-fixable", action="store_true")
    rating = commands.add_parser("update-rating")
    rating.add_argument("--pattern", required=True)
    for name in RATINGS:
        rating.add_argument(f"--{name.replace('_', '-')}", type=float, required=True)
    rating.add_argument("--reason", required=True)
    decision = commands.add_parser("update-decision")
    decision.add_argument("--action", choices=["pull", "draw"], required=True)
    decision.add_argument("--reason", required=True)
    opts = parser.parse_args(argv)

    evo = Path(opts.dir)
    graph = json.loads((evo / "dag.json").read_text(encoding="utf-8"))
    if opts.command == "summary":
        print(summary(graph))
        return 0
    if opts.command == "show":
        print(show(graph, evo, opts.what, opts.args))
        return 0

    if opts.command not in graph.get("may", RECORDS):
        raise SystemExit(f"{opts.command} is not for this session")
    path = evo / "session.json"
    session = json.loads(path.read_text(encoding="utf-8")) if path.is_file() else {}
    if opts.command == "update-selection":
        known = {str(node["id"]) for node in graph["nodes"]}
        chosen = [name.lstrip("C") for name in [opts.base, *names(opts.cherry_pick)]]
        if unknown := [name for name in chosen if name not in known]:
            raise SystemExit(f"no such candidate: {', '.join(unknown)}")
        session["selection"] = {"base": int(chosen[0]), "cherry_pick": [int(n) for n in chosen[1:]], "reason": opts.reason}
    elif opts.command == "update-intent":
        session["intent"] = {
            "target_scenarios": opts.target_scenarios, "diagnosis": opts.diagnosis, "approach": opts.approach,
            "patch_type": opts.patch_type, "change_summary": opts.change_summary,
        }
    elif opts.command == "update-symptom":
        session.setdefault("symptoms", {})[opts.run] = checked_symptom(graph, opts)
    elif opts.command == "update-pattern":
        session.setdefault("patterns", []).append(checked_pattern(graph, opts))
    elif opts.command == "update-decision":
        session["decision"] = {"action": opts.action, "reason": opts.reason}
    elif opts.command == "update-rating":
        if opts.pattern not in graph["rate"]:
            raise SystemExit(f"no open pattern {opts.pattern}; there are: {', '.join(graph['rate'])}")
        values = {name: getattr(opts, name) for name in RATINGS}
        if not all(map(is_share, values.values())):
            raise SystemExit("ratings are from 0 to 1")
        session.setdefault("ratings", {})[opts.pattern] = {**values, "reason": opts.reason}
    else:
        found = session.setdefault("reflections", {})
        tasks = names(opts.batch_still_passing) or names(opts.scenario)
        unknown = [task for task in tasks if task not in graph["current"]]
        if not tasks or unknown:
            raise SystemExit(f"name tasks of this batch ({', '.join(graph['current'])})")
        for task in tasks:
            found[task] = {} if opts.batch_still_passing else {
                "cause": opts.cause, "root_cause": opts.root_cause, "explanation": opts.explanation,
                "prevention_or_next": opts.prevention_or_next, "generalization_note": opts.generalization_note,
            }
    path.write_text(json.dumps(session, indent=2) + "\n", encoding="utf-8")
    print("recorded")
    return 0


if __name__ == "__main__":
    sys.exit(main())
