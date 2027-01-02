"""Hand-specified probes, independent of the random trajectory generator."""
from generate import NAMES
from .simulator import Graph


def snapshot(base, graph, seconds=900):
    return dict(base, independent_subtasks=len(graph.ready()), dependency_depth=graph.depth(),
                active_workers=len(graph.leases), execution_seconds=seconds)


def challenges():
    # Ten units, six modules, five checks. Four edits precede these decisions.
    base = dict(zip(NAMES, [.5, 4, 2, 16, 0, 0, 0., 18000, .4, 0,
                            1, 900, .5, 0, 0, 1.], strict=True))
    serial = Graph([()] + [(i,) for i in range(8)] + [(0,)], set(range(10)))
    parallel = Graph([()] * 8 + [tuple(range(8)), (0,)], set(range(10)))
    yield 'same_files', [snapshot(base, g) for g in [serial, parallel]]
    yield 'blocked', [dict(base, independent_subtasks=0, repeated_calls=15,
                           compilation_failures=16, verification_failures=16,
                           error_recurrence=.9375, progress_rate=0., tool_calls=24)]
    yield 'quota', [dict(base, independent_subtasks=8, remaining_quota=q)
                    for q in [None, 0., .00001, .01, .4]]
    yield 'width', [dict(base, independent_subtasks=w) for w in [0, 1, 2, 3]]
    yield 'context', [dict(base, context_utilization=c) for c in [.85, .99999, 1.]]
    yield 'healthy_long', [dict(base, execution_seconds=7300, tokens_consumed=190000,
                                tool_calls=160, progress_rate=1., compactions=5)]
    yield 'tie', [dict(base, remaining_quota=q) for q in [.29274, .292753, .29276]]
    # Before cancellation and after rejection of the cancelled lease's reply.
    graph = Graph([()] * 5 + [(i,) for i in range(5)], set(range(10)))
    ticket = graph.lease(0)
    before = snapshot(base, graph, 905)
    graph.cancel(0)
    if graph.finish(0, ticket):
        raise RuntimeError('cancelled worker committed a late reply')
    yield 'late_result', [before, snapshot(base, graph, 910)]


# Each entry mutates a fresh valid fixture. NaN stays a string until injection.
INVALID = [
    ('features', 'drop', 'remaining_quota'),
    ('features', 'nan', 'context_utilization'),
    ('features', 'negative', 'tokens_consumed'),
    ('features', 'null', 'tool_calls'),
    ('features', 'fraction', 'progress_rate'),
    ('features', 'extra', 'scenario'),
    ('features', 'boolean', 'active_workers'),
    ('schema', 'unknown', 'version'),
    ('weights', 'unknown', 'version'),
    ('weights', 'nan', 'b1'),
    ('weights', 'short', 'w2'),
    ('weights', 'drop', 'b3'),
    ('weights', 'enable', 'shadow_only'),
]
