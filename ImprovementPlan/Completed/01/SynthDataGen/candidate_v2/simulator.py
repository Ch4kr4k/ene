"""Synthetic plan DAGs. No worker execution, live tools or provider access."""
from dataclasses import dataclass
from random import Random

from generate import NAMES, PROFILES

HELD_OUT = ('serial_migration', 'integration')
RESERVE = 1024
SLOTS = 3


class Graph:
    """Unit index is its exclusive ownership key. Edges point to earlier units."""

    def __init__(self, parents, delegable):
        self.parents = parents
        self.delegable = delegable
        self.done = set()
        self.leases = {}
        self.generation = 0

    def available(self):
        return [i for i, deps in enumerate(self.parents)
                if i not in self.done and i not in self.leases and self.done.issuperset(deps)]

    def ready(self):
        return [i for i in self.available() if i in self.delegable]

    def depth(self):
        distances = {}
        for i, deps in enumerate(self.parents):
            if i not in self.done:
                distances[i] = max((distances[p] + 1 for p in deps if p not in self.done),
                                   default=0)
        return max(distances.values(), default=0)

    def lease(self, unit):
        if unit not in self.ready() or len(self.leases) >= SLOTS:
            raise ValueError('unit unavailable or no free slot')
        self.generation += 1
        self.leases[unit] = self.generation
        return self.generation

    def cancel(self, unit):
        return self.leases.pop(unit)

    def finish(self, unit, lease=None):
        if lease is None:
            if unit not in self.available():
                return False
        elif self.leases.get(unit) != lease:
            return False
        else:
            del self.leases[unit]
        self.done.add(unit)
        return True


def plan(r: Random, family):
    units, modules, checks, width, depth, difficulty = PROFILES[family]
    units = max(1, units + r.randint(-1, 3))
    modules = max(1, modules + r.randint(-1, 1))
    # Start with a spine and independent roots. Remaining units join branches.
    depth = min(units - 1, max(0, depth + r.randint(-1, 1)))
    roots = min(units - depth, max(1, width + r.randint(-1, 2)))
    parents = [()] * roots
    for _ in range(depth):
        parents.append((len(parents) - 1,))
    while len(parents) < units:
        count = r.randint(1, min(3, len(parents)))
        parents.append(tuple(r.sample(range(len(parents)), count)))
    delegable = {i for i in range(units) if width and r.random() < .9}
    complexity = .45 * min(units / 10, 1) + .35 * min(modules / 6, 1) + .2 * min(checks / 5, 1)
    return Graph(parents, delegable), round(complexity, 5), difficulty


@dataclass(frozen=True)
class Event:
    key: tuple
    error: int | None
    progress: bool


def window_stats(events):
    window = events[-16:]
    errors = [e.error for e in window if e.error is not None]
    repeats = 0
    seen = set()
    for event in window:
        if event.progress:
            seen.clear()
        else:
            repeats += event.key in seen
            seen.add(event.key)
    build = sum(e.error is not None and e.key[1] == 'build' for e in window)
    failed = sum(e.error is not None and e.key[1] in ('build', 'check') for e in window)
    recurrence = 1 - len(set(errors)) / len(errors) if errors else 0.
    progress = sum(e.progress for e in window[-8:]) / max(1, len(window[-8:]))
    return repeats, build, round(recurrence, 5), round(progress, 5), failed


def trajectory(r: Random, family):
    graph, complexity, difficulty = plan(r, family)
    balance = r.randint(60000, 360000)
    if family == 'limited_quota':
        balance = r.choice([0, 4, 512, r.randint(2000, 35000)])
    elif r.random() < .18:
        balance = None  # primary uses local tokens only
    tokens = r.randint(300, 4800)
    seconds = compactions = 0
    window_size = r.choice([32768, 65536, 131072])
    occupied = r.randint(26000, 32500) if family == 'context_pressure' else tokens
    if family == 'context_pressure':
        window_size = 32768
    files = set()
    events = []
    for step in range(4):
        if step:
            for _ in range(r.randint(2, 5) * len(graph.parents)):
                # A lease reserves one tool attempt. Revoked replies cannot commit.
                if graph.leases and r.random() < (.45 if family == 'worker_recovery' else .06):
                    unit = r.choice(list(graph.leases))
                    stale = graph.cancel(unit)
                    if graph.finish(unit, stale):
                        raise RuntimeError('stale write')
                ready = graph.ready()
                if (ready and balance is not None and len(graph.leases) < SLOTS
                        and balance >= RESERVE * (1 + len(graph.leases)) and r.random() < .45):
                    graph.lease(r.choice(ready))

                available = graph.available()
                worker = graph.leases and (not available or r.random() < .45)
                if worker:
                    unit = r.choice(list(graph.leases))
                elif available:
                    unit = r.choice(available)
                else:
                    break

                kind = r.choice(['build', 'check', 'edit', 'inspect'])
                if events and events[-1].key[0] == unit and not events[-1].progress:
                    if r.random() < difficulty:
                        kind = events[-1].key[1]
                error = r.randrange(3) if r.random() < difficulty * .72 else None
                progress = error is None and r.random() < .85
                events.append(Event((unit, kind), error, progress))
                if progress and kind == 'edit' and family not in ('review', 'explain_api'):
                    files.add((unit, r.randrange(4)))
                lease = graph.leases.get(unit)
                # Keep the final unit open for the last pre-decision observation.
                if progress and len(graph.done) + 1 < len(graph.parents) and r.random() < .18:
                    if not graph.finish(unit, lease):
                        raise RuntimeError('invalid completion')
                elif worker:
                    graph.cancel(unit)

                cost = r.randint(200, RESERVE if worker else 2800)
                if balance is not None:
                    cost = min(cost, balance - RESERVE * len(graph.leases))
                    balance -= cost
                tokens += cost
                seconds += r.randint(2, 66)
                occupied += cost + r.randint(50, 1200)
                if occupied > window_size:
                    occupied = r.randint(window_size // 5, window_size // 2)
                    compactions += 1

        rep, builds, recurrence, progress, failed = window_stats(events)
        values = [round(occupied / window_size, 5), len(files), len(graph.ready()),
                  len(events), rep, builds, recurrence, tokens,
                  None if balance is None else round(balance / 360000, 8),
                  len(graph.leases), graph.depth(), seconds, progress, compactions,
                  failed, complexity]
        yield dict(zip(NAMES, values, strict=True))
