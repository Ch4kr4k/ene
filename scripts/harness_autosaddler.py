"""AutoSaddler (Park et al., arXiv 2608.23041) for ene's harness hooks;
`scripts/optimize-harness.py --method autosaddler` runs it.

Mini-batch learning over a harness. The tasks are split into train, dev and
the final set. Each iteration:

  1. Evolution: an agent reads the EvoDAG and prepares the base harness, from
     one earlier candidate or from parts of several.
  2. The base runs on the next mini-batch of the train tasks.
  3. Diagnosis and patch: one agent session finds the root causes in the
     traces and patches the harness; first capability patches (what the
     agent can do), after `--capability-epochs` steering patches (text).
  4. The patched harness runs on the same batch. Only if it passes more does
     it run on the dev tasks, whose traces no agent sees.
  5. Reflection: an agent compares the runs before and after, tells what the
     patch caused from luck, and the lessons go into the EvoDAG.

The candidate with the best dev score wins. In the paper evolution closes an
iteration; here it opens the next one, which is the same order without a last
evolution nobody uses. Two savings of our own: a batch with no failure is not
patched (nothing could be accepted), and the base goes on to the next batch.
"""

import json
import math
import random
import shutil
import time
from pathlib import Path

import harness_evodag as evodag
import harness_strict

CAPABILITY, STEERING = "capability", "steering"

PATCH_TYPES = {
    CAPABILITY: """- new-tool: a helper program in candidate/ for something the agent cannot do
  well with its tools. init_context tells the agent its absolute path and use.
- argument-modification: check_action rewrites a call's input so that it works.
- implementation-fix: recover computes something the tool's result leaves out
  (say, a syntax check of the file just edited) and appends it.
- loop-logic: hint, check_action, recover or pre_stop keep state over the turn
  and act on it: budget reminders, repeated calls. pre_stop can hold a turn that
  ends without a check.""",
    STEERING: """- rule-addition, rule-modification: the working rules init_context sends.
  Prefer to replace or merge rules: every added one weakens the others.
- tool-description: init_context text on how one tool is meant to be used.
- skill: instructions for one kind of work, candidate/skills/<name>/SKILL.md. The
  agent sees its description and loads the rest when it decides to.
- pre-tool-reminder: a short text at the right moment, before one kind of call.
Leave what the hooks compute and decide as it is.""",
}

SESSION_FILES = """HARNESS.md is the hook protocol. ./candidate/ is the harness. ./evo-dag looks up
the history of all candidates (`./evo-dag --help`); their code is in
./evo/candidates/, their runs in ./evo/runs/."""

HARNESS_RULES = """Hooks are named init_context, hint, check_action, recover, pre_stop: executables
with a #! line, Python 3 stdlib or POSIX sh, plus helper files; fast, quiet, printing
one JSON object or nothing. Skills are text (see HARNESS.md). A harness that names a task, its files or its
answers is rejected."""

PATCH_PROMPT = """{mark} SESSION diagnosis-patch
You improve the harness of a coding agent (ene), not the agent's model.
""" + SESSION_FILES + """
./runs/ has the runs of this iteration's batch, each call with its output:

{batch}

This is the {phase} phase. Patch types to use:
{types}

Work in this order.
1. History: read all of `./evo-dag show history` and `show lessons`, and
   `show scenario` for each failing task. Do not repeat what failed.
2. Diagnose each failing run before you change anything: find the step where
   the agent went wrong and why it decided so. Weigh at least one other
   explanation against the trace and the harness code.{consistency}
3. Patch the root cause in ./candidate/, not the symptom. The aim is a better
   agent on tasks you cannot see; what passes now must keep passing.
4. Verify: pipe a sample input into every hook you changed. A harness that
   crashes is worse than none.
5. Record it: `./evo-dag update-intent` with the target tasks, the diagnosis,
   the approach and the patch type.

""" + HARNESS_RULES + """ Change files only inside ./candidate/.
Your patch counts if the batch passes more runs than before.
"""

# With --self-consistency (RHO, arXiv 2606.05922). There the attempts have no
# verdict; here the check says which of them passed.
CONSISTENCY = """
   Every task ran {repeat} times with the same harness (./runs/<task>-1.md, -2, ...).
   Compare the attempts at one task side by side: where do they first diverge,
   in the plan, in a tool call or in the answer? Which divergence decided that
   one passed and the other failed, and which made no difference? If all
   attempts failed, is it at the same step or at different ones? A harness
   that makes the good turn reliable is worth more than one for a slip that
   happened once. Name the deciding divergence in the diagnosis."""

REFLECT_PROMPT = """{mark} SESSION reflection
A patch to the harness of a coding agent (ene) was tested. Work out what it
really did, for the sessions that come after you.
""" + SESSION_FILES + """ ./before/ and ./after/ have the batch's runs without and with the
patch; ./patch.diff is the patch.

What it was meant to do:
{intent}

Results:
{batch}
{dev}

Read the runs before and after of every regressed task, then of the fixed and
still failing ones; still passing ones only if they touch what was patched.
The same harness can pass once and fail once. So for each fixed or regressed
task find the step where the runs part, and see whether the patch acts there:
- true: the patch acts at that step and explains the change
- stochastic: it touches nothing the run uses, or the runs part elsewhere
- uncertain: it touches it, but the link is unclear

Record every task of the batch with `./evo-dag update-reflection`: the root
cause, an explanation naming the calls and steps, and what to do or avoid next
(not "try harder"). For a still failing task say why the patch was not enough.
If there is a dev result, add how far the patch generalized. Unaffected
passing tasks go together in `--batch-still-passing`. Do not change
./candidate/.
"""

EVOLVE_PROMPT = """{mark} SESSION evolution
Prepare the harness of a coding agent (ene) that the next patch will build on.
""" + SESSION_FILES + """ ./candidate/ starts as a copy of C{base}.

{summary}

{scores}

1. Read all of `./evo-dag show history`. Sort the patches: which to revert
   (true regressions, {worse}) and which to keep (true fixes that
   lasted, {better}).
2. Compare the code of the two or three best candidates.
3. Choose: go on from C{base} with its harmful lines reverted; or switch to a
   better candidate (replace all of ./candidate/ with its code); or combine
   candidates that are strong in different places. Take over single changes
   (`./evo-dag show edge <parent> <child>`), not whole files. The work put
   into a line of candidates is no reason to stay on it.
4. Pipe a sample input into every hook you changed.
5. Record it: `./evo-dag update-selection --base <n> [--cherry-pick ...]
   --reason ...`.

""" + HARNESS_RULES + """ Change files only inside ./candidate/, and add no new ideas:
the next session patches.
"""


def tally(results):
    """{task: [passes, runs]}"""
    counts = {}
    for result in results:
        count = counts.setdefault(result["task"], [0, 0])
        count[0] += bool(result["passed"])
        count[1] += 1
    return counts


def batches(tasks, size, rng):
    """Mini-batches without end: each epoch goes over all tasks once, in a
    new order."""
    while True:
        order = list(tasks)
        rng.shuffle(order)
        for start in range(0, len(order), size):
            yield order[start:start + size]


def text_of(value, limit=2000):
    return value[:limit] if isinstance(value, str) else ""


def tidy(folder):
    """Leaves only plain files in a harness an agent wrote: a link could point
    at files its sandbox hid, and copying the harness would follow it."""
    if folder.is_symlink() or not folder.is_dir():
        folder.unlink(missing_ok=True)
        folder.mkdir()
    for path in list(folder.rglob("*")):
        if path.is_symlink() or not (path.is_dir() or path.is_file()):
            path.unlink()


class Search:
    # What the sessions are told of the dev tasks: the scores, or nothing.
    shows_dev = True
    about_scores = """The dev score stands for tasks nobody sees. It is noisy: back small
differences with the regressions and the code. "pending" means the candidate
did not improve its batch and was not scored."""
    worse, better = "a lower dev score", "a higher dev score"

    def __init__(self, core, opts, train, dev, every_task, out, result):
        self.core, self.opts = core, opts
        self.train, self.dev, self.every_task = train, dev, every_task
        self.out, self.result = out, result
        self.nodes = []
        self.executed = 0
        self.batch_size = opts.batch_size
        self.draws = batches(train, opts.batch_size, random.Random(opts.seed))
        self.choice = {}
        # --strict: the dev runs of each candidate and the best so far. Not in
        # the nodes, which the sessions see.
        self.dev_runs, self.best_id = {}, 0

    # -- files --------------------------------------------------------------

    def code(self, node_id):
        return self.out / "candidates" / f"C{node_id}"

    def runs(self, node_id, side):
        return self.out / "runs" / f"C{node_id}" / side

    def save(self):
        graph = {"nodes": self.nodes, "current": {}}
        (self.out / "dag.json").write_text(json.dumps(graph, indent=2) + "\n", encoding="utf-8")

    def shown(self):
        """The nodes as the sessions see them."""
        if self.shows_dev:
            return self.nodes
        return [{key: value for key, value in node.items() if key != "dev"} for node in self.nodes]

    def workspace(self, iteration, name, harness, current, extra=None):
        """A session's directory: the harness to work on and the EvoDAG, with
        what else this session may see or record in `extra`."""
        space = self.out / f"iteration-{iteration}" / name
        space.mkdir(parents=True)
        shutil.copy(self.core.ROOT / "docs" / "harness-hooks.md", space / "HARNESS.md")
        shutil.copytree(harness, space / "candidate")
        evo = space / "evo"
        evo.mkdir()
        for folder in ("candidates", "runs"):
            if (self.out / folder).is_dir():
                shutil.copytree(self.out / folder, evo / folder)
        graph = {"nodes": self.shown(), "current": current, **(extra or {})}
        (evo / "dag.json").write_text(json.dumps(graph, indent=2), encoding="utf-8")
        shutil.copy(evodag.__file__, space / "evo-dag")
        (space / "evo-dag").chmod(0o755)
        return space

    def session(self, space, prompt):
        """Runs an agent session. Returns (what it recorded, problem)."""
        ok, note = self.core.run_engineer(self.opts, space, prompt)
        tidy(space / "candidate")
        if note:
            print(f"  {space.name}: {note}", flush=True)
        try:
            recorded = json.loads((space / "evo" / "session.json").read_text(encoding="utf-8"))
        except (OSError, ValueError, RecursionError):
            recorded = {}
        return (recorded if isinstance(recorded, dict) else {}), (None if ok else note)

    # -- runs ---------------------------------------------------------------

    def evaluate(self, tasks, harness, out_file, against=None):
        out_file.parent.mkdir(parents=True, exist_ok=True)
        used = harness if any(harness.iterdir()) else None
        # Counted first: a run cut short has been paid for as well.
        self.executed += len(tasks) * self.opts.repeat
        results = self.core.evaluate(self.opts, tasks, used, out_file, against)
        self.executed -= len(tasks) * self.opts.repeat - len(results)
        return results

    def dev_score(self, node_id, known=None):
        """None for a candidate that --strict stopped after one repeat."""
        against = self.dev_runs.get(self.best_id)
        results = known if known is not None else self.evaluate(
            self.dev, self.code(node_id), self.out / "dev" / f"C{node_id}.json", against)
        self.dev_runs[node_id] = results
        if self.opts.strict and against and harness_strict.lost_early(results, against, saved=True):
            return None
        return self.core.score(results, ())

    # -- the sessions ---------------------------------------------------------

    def evolve(self, iteration):
        """The next base: (its code, parent, candidates it took parts of)."""
        parent = max(node["id"] for node in self.nodes if node["verdict"] in ("start", "improved"))
        fallback = (self.code(parent), parent, [])
        if len(self.nodes) == 1:
            return fallback
        print(f"== iteration {iteration}: evolution", flush=True)
        space = self.workspace(iteration, "evolution", self.code(parent), {})
        prompt = EVOLVE_PROMPT.format(
            mark=self.core.ENGINEER_MARK, base=parent, summary=evodag.summary({"nodes": self.shown()}),
            scores=self.about_scores, worse=self.worse, better=self.better)
        recorded, problem = self.session(space, prompt)
        base = space / "candidate"
        # An empty harness is the start without one: nothing to check.
        if not problem and any(base.iterdir()):
            problem = self.core.validate(base, self.every_task, self.opts.sandbox)
        if problem:
            print(f"  evolution not used: {problem}", flush=True)
            return fallback
        selection = recorded.get("selection") if isinstance(recorded.get("selection"), dict) else {}
        known = [node["id"] for node in self.nodes]
        chosen = selection.get("base")
        picked = selection.get("cherry_pick")
        picked = picked if isinstance(picked, list) else []
        return base, chosen if chosen in known else parent, [n for n in picked if n in known]

    def patch(self, iteration, base, phase, before):
        print(f"== iteration {iteration}: diagnosis and patch ({phase})", flush=True)
        counts = tally(before)
        space = self.workspace(iteration, "diagnosis-patch", base, counts)
        self.core.write_runs(space / "runs", before, ())
        prompts = {task["name"]: task["prompt"] for task in self.train}
        listing = "\n".join(f"- {task}: {passed}/{runs} passed. Prompt: {prompts[task]}"
                            for task, (passed, runs) in counts.items())
        prompt = PATCH_PROMPT.format(
            mark=self.core.ENGINEER_MARK, batch=listing, phase=phase, types=PATCH_TYPES[phase],
            consistency=CONSISTENCY.format(repeat=self.opts.repeat) if self.opts.self_consistency else "") + self.core.limit_note(self.opts)
        recorded, problem = self.session(space, prompt)
        candidate = space / "candidate"
        if not problem and not evodag.code_diff(base, candidate):
            problem = "the session changed nothing"
        problem = problem or self.core.limit_problem(self.opts, base, candidate)
        problem = problem or self.core.validate(candidate, self.every_task, self.opts.sandbox)
        intent = recorded.get("intent") if isinstance(recorded.get("intent"), dict) else {}
        return candidate, {key: text_of(value) for key, value in intent.items()}, problem

    def reflect(self, iteration, base, node, before, after):
        print(f"== iteration {iteration}: reflection", flush=True)
        space = self.workspace(iteration, "reflection", self.code(node["id"]), node["before"])
        self.core.write_runs(space / "before", before, ())
        self.core.write_runs(space / "after", after, ())
        (space / "patch.diff").write_text(evodag.code_diff(base, self.code(node["id"])) + "\n", encoding="utf-8")
        statuses = {task: evodag.outcome(count, node["after"][task]) for task, count in node["before"].items()}
        listing = "\n".join(
            f"- {task}: {statuses[task]} ({count[0]}/{count[1]} before, {node['after'][task][0]}/{node['after'][task][1]} after)"
            for task, count in node["before"].items())
        parent = next(other for other in self.nodes if other["id"] == node["base"])
        dev = f"\n{evodag.dev_text(node)}; its parent C{parent['id']}: {evodag.dev_text(parent)}" if node["dev"] and self.shows_dev else ""
        prompt = REFLECT_PROMPT.format(
            mark=self.core.ENGINEER_MARK, batch=listing, dev=dev, intent=json.dumps(node["intent"], indent=2))
        recorded, _ = self.session(space, prompt)
        found = recorded.get("reflections") if isinstance(recorded.get("reflections"), dict) else {}
        # The status is ours, the reasons are the agent's.
        reflections = {}
        for task, status in statuses.items():
            said = found.get(task) if isinstance(found.get(task), dict) else {}
            cause = said.get("cause")
            reflections[task] = {
                "status": status, "cause": cause if cause in evodag.CAUSES else None,
                **{key: text_of(said.get(key)) for key in
                   ("root_cause", "explanation", "prevention_or_next", "generalization_note")},
            }
        return reflections

    # -- the loop -------------------------------------------------------------

    def next_batch(self, iteration, prepared):
        """(the tasks to run next, the base if it is prepared by now), or
        (None, None) to end the search."""
        batch = next(self.draws)
        most = (2 * len(batch) + len(self.dev)) * self.opts.repeat
        if self.opts.budget and self.executed + most > self.opts.budget:
            print(f"budget: {self.executed} of {self.opts.budget} task runs used, too few left for an iteration", flush=True)
            return None, None
        return batch, prepared

    def learn(self, iteration, harness, node, before, after):
        """After each iteration; `node` is None when nothing was patched."""

    def update_best(self):
        best = evodag.best_node(self.nodes)
        if self.opts.strict:
            # The newest one takes over with a better score that two tasks
            # share in, those of its batch included: the dev set alone is so
            # small that a real gain often shows on one task (simulated).
            old, new = self.nodes[self.best_id], self.nodes[-1]
            better = new["dev"] and evodag.rate(new["dev"]) > evodag.rate(old["dev"])
            if better:
                tasks = harness_strict.gained(self.dev_runs[new["id"]], self.dev_runs[old["id"]])
                tasks += [task for task, count in new["after"].items() if count[0] > new["before"][task][0]]
                if len(tasks) >= harness_strict.MIN_GAINED:
                    self.best_id = new["id"]
            best = self.nodes[self.best_id]
        self.result.update(best=best["dev"], best_dir=self.code(best["id"]) if best["id"] else self.result["start_dir"])
        return best

    def start(self, start_dir, known_dev):
        root = self.code(0)
        root.parent.mkdir(parents=True)
        if start_dir:
            shutil.copytree(start_dir, root)
        else:
            root.mkdir()
        print("== the starting harness on the dev tasks", flush=True)
        dev = self.dev_score(0, known_dev)
        self.nodes.append({
            "id": 0, "iteration": 0, "phase": None, "base": None, "cherry_pick": [], "verdict": "start",
            "before": {}, "after": {}, "dev": dev, "intent": {}, "reflections": {},
        })
        self.result["baseline"] = dev
        self.result["task_runs"] = self.executed
        self.update_best()
        self.save()
        print(f"dev: {dev['passes']}/{dev['runs']} passed", flush=True)

    def iterate(self, iteration, phase, batch, prepared):
        """One iteration. Returns the base to go on with, or None when the
        next iteration has to evolve one."""
        base, parent, picked = prepared or self.evolve(iteration)
        folder = self.out / f"iteration-{iteration}"
        entry = {"round": iteration, "phase": phase, "batch": [task["name"] for task in batch], **self.choice}
        self.result["rounds"].append(entry)
        print(f"== iteration {iteration}: C{parent}'s successor on {', '.join(entry['batch'])}", flush=True)
        before = self.evaluate(batch, base, folder / "before.json")
        if all(result["passed"] for result in before):
            entry.update(verdict="nothing to fix", reason="the whole batch passed")
            self.learn(iteration, base, None, before, [])
            return base, parent, picked
        node = {
            "id": len(self.nodes), "iteration": iteration, "phase": phase, "base": parent, "cherry_pick": picked,
            "before": tally(before), "after": {}, "dev": None, "reflections": {},
        }
        candidate, node["intent"], problem = self.patch(iteration, base, phase, before)
        shutil.copytree(candidate, self.code(node["id"]))
        self.core.write_runs(self.runs(node["id"], "before"), before, ())
        entry["candidate"] = node["id"]
        after = []
        if problem:
            node.update(verdict="invalid", reason=problem)
        else:
            print(f"== iteration {iteration}: C{node['id']} on the same batch", flush=True)
            after = self.evaluate(batch, self.code(node["id"]), folder / "after.json", before)
            self.core.write_runs(self.runs(node["id"], "after"), after, ())
            node["after"] = tally(after)
            passed = [sum(result["passed"] for result in results) for results in (before, after)]
            unused = self.opts.strict and harness_strict.unused(self.core.STAGES, base, self.code(node["id"]), after, before)
            node.update(verdict="improved" if passed[1] > passed[0] and not unused else "not improved",
                        reason=f"{passed[0]} -> {passed[1]} of {len(after)} runs of the batch passed" + (f"; {unused}" if unused else ""))
            if node["verdict"] == "improved":
                print(f"== iteration {iteration}: C{node['id']} on the dev tasks", flush=True)
                node["dev"] = self.dev_score(node["id"])
            node["reflections"] = self.reflect(iteration, base, node, before, after)
        self.nodes.append(node)
        self.save()
        best = self.update_best()
        entry.update(verdict=node["verdict"], reason=node["reason"] + (f"; {evodag.dev_text(node)}" if node["dev"] else ""))
        print(f"iteration {iteration}: C{node['id']} {entry['verdict']} ({entry['reason']}); best: C{best['id']}", flush=True)
        self.learn(iteration, base if problem else self.code(node["id"]), node, before, after)
        return None


def search(core, opts, train, dev, every_task, start_dir, out, result, known_dev=None, method=Search):
    """Fills `result` as it goes, so that a run cut short still has its best."""
    run = method(core, opts, train, dev, every_task, out, result)
    per_epoch = math.ceil(len(train) / run.batch_size)
    rounds = opts.rounds or 2 * per_epoch
    run.start(start_dir, known_dev)
    prepared = None
    for iteration in range(1, rounds + 1):
        started = time.monotonic()
        batch, prepared = run.next_batch(iteration, prepared)
        if batch is None:
            break
        phase = CAPABILITY if iteration <= opts.capability_epochs * per_epoch else STEERING
        prepared = run.iterate(iteration, phase, batch, prepared)
        result["task_runs"] = run.executed
        result["rounds"][-1]["minutes"] = round((time.monotonic() - started) / 60, 1)
