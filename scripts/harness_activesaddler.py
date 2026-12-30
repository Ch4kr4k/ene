"""ActiveSaddler (arXiv 2610.00906) for ene's harness hooks;
`scripts/optimize-harness.py --method activesaddler` runs it.

AutoSaddler with another choice of batches. Instead of going over the train
tasks in random order, each iteration either draws tasks not run yet or goes
back to a failure pattern (scripts/harness_patterns.py): a weakness of the
harness that several tasks showed, drawn by how much a fix is expected to help.
Evolution, diagnosis, patch, reflection and the dev runs are AutoSaddler's.

Unlike there, and unlike in the paper, no session is told a dev score: they
judge by the batches, and only the choice of the winner uses the dev tasks.
"""

import random

import harness_patterns as patterns
from harness_autosaddler import Search


class ActiveSearch(Search):
    shows_dev = False
    about_scores = """Only results on the batches are known, and a batch is small: back differences
with the regressions and the code. "not improved" means the candidate passed
no more runs of its batch than its base."""
    worse, better = "a batch that did not improve", "gains in several batches"

    def __init__(self, core, opts, train, *args):
        super().__init__(core, opts, train, *args)
        self.batch_size = opts.active_batch_size
        self.rng = random.Random(opts.seed)
        self.pool = patterns.Pool([task["name"] for task in train])
        self.registry = patterns.Registry(self.out / "patterns.json")
        self.registry.save()

    def room(self):
        """How many tasks the next batch may have within the budget: each runs
        before and after the patch, and all dev tasks may follow."""
        if not self.opts.budget:
            return self.batch_size
        left = (self.opts.budget - self.executed) // self.opts.repeat - len(self.dev)
        return min(self.batch_size, left // 2)

    def next_batch(self, iteration, prepared):
        size = self.room()
        if size < 1:
            return self.end(f"budget: {self.executed} of {self.opts.budget} task runs used, too few left for an iteration")
        returned = self.pool.refill(self.registry)
        if not self.pool.unseen and not self.registry.open():
            return self.end("no task left to draw and no open pattern")
        # The sessions judge the harness that will run, so it comes first.
        prepared = prepared or self.evolve(iteration)
        action, how = patterns.pull_or_draw(self, self.registry, self.pool, iteration, prepared[0])
        self.choice = {"action": action, "how": how, "unseen": len(self.pool.unseen), "passed_tasks_returned": returned}
        self.pattern = None
        if action == "draw":
            names = self.pool.draw(size, iteration, self.rng)
        else:
            self.pattern, scored = patterns.pick_pattern(
                self, self.registry, iteration, prepared[0], self.opts.pattern_temperature, self.rng)
            self.choice.update(scored)
            tasks = self.pattern["tasks"]
            names = self.rng.sample(tasks, min(size, len(tasks)))
        print(f"== iteration {iteration}: {action} ({how})" + (f", {self.pattern['id']}: {self.pattern['name']}" if self.pattern else ""), flush=True)
        return [task for task in self.train if task["name"] in names], prepared

    def end(self, reason):
        self.result["ended"] = reason
        print(reason, flush=True)
        return None, None

    def learn(self, iteration, harness, node, before, after):
        patterns.learn(self, self.registry, iteration, harness, before, after)
        if self.pattern:
            self.registry.visited(self.pattern, iteration, node, before, after)
