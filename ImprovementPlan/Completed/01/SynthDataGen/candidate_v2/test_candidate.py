import unittest
from random import Random

from generate import teacher, vector
from .fixtures import challenges
from .simulator import Graph, trajectory
from .checks import check_features, check_model, load_model


class CandidateTests(unittest.TestCase):
    def test_dependency_release_and_stale_result(self):
        g = Graph([(), (), (0, 1)], {0, 1, 2})
        self.assertEqual(g.ready(), [0, 1])
        self.assertEqual(g.depth(), 1)
        old = g.lease(0)
        self.assertEqual(g.ready(), [1])
        with self.assertRaises(ValueError):
            g.lease(2)
        g.cancel(0)
        new = g.lease(0)
        self.assertFalse(g.finish(0, old))
        self.assertTrue(g.finish(0, new))
        self.assertEqual(g.ready(), [1])
        g.finish(1)
        self.assertEqual(g.ready(), [2])
        self.assertEqual(g.depth(), 0)

    def test_serial_failures_and_boundary_pairs(self):
        cases = dict(challenges())
        self.assertEqual(teacher(cases['blocked'][0])[1], 'direct')
        self.assertEqual([teacher(f)[1] for f in cases['tie']],
                         ['direct', 'direct', 'coordinated'])
        scores = teacher(cases['tie'][1])[0]
        self.assertEqual(scores[0], scores[1])
        for key, field in [('tie', 'remaining_quota'), ('quota', 'remaining_quota'),
                           ('width', 'independent_subtasks'), ('context', 'context_utilization')]:
            rows = cases[key]
            self.assertEqual({k for f in rows for k in f if f[k] != rows[0][k]}, {field})
        self.assertEqual([vector(f)[8] for f in cases['quota'][:2]], [-1, 0])

    def test_inputs_fail_closed(self):
        raw = dict(challenges())['quota'][0]
        for key, value in [('files_touched', True), ('tool_calls', -1),
                           ('execution_seconds', None), ('remaining_quota', float('nan')),
                           ('progress_rate', 1.1), ('label', 'direct')]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                check_features(dict(raw, **{key: value}))
        model = load_model()
        model['w2'][0].pop()
        with self.assertRaises(ValueError):
            check_model(model)

    def test_no_spending_after_exhaustion(self):
        for seed in range(10):
            rows = list(trajectory(Random(seed), 'limited_quota'))
            for prev, cur in zip(rows, rows[1:]):
                if prev['remaining_quota'] == 0:
                    self.assertEqual(cur['tokens_consumed'], prev['tokens_consumed'])
                    self.assertEqual(cur['active_workers'], 0)

    def test_admission_branches_are_isolated(self):
        from .build import branch

        cases = dict(challenges())
        for f, reason in zip(cases['quota'], ['unknown_quota', 'insufficient_quota',
                                              'insufficient_quota']):
            self.assertEqual(branch(f, 2)['denied'], [reason])
            self.assertEqual(branch(f, 0)['denied'], [])
        raw = cases['quota'][-1]
        original = raw.copy()
        self.assertEqual(branch(raw, 2)['ready_after'], 6)
        self.assertEqual(branch(raw, 1)['ready_after'], 7)
        self.assertEqual(raw, original)
        self.assertIn('worker_limit', branch(dict(raw, active_workers=2), 2)['denied'])
        self.assertIn('context_reserve', branch(cases['context'][-1], 1)['denied'])
        self.assertIn('insufficient_ready_work', branch(cases['blocked'][0], 1)['denied'])

    def test_window_eviction_and_progress_reset(self):
        from .simulator import Event, window_stats

        error = Event((1, 'build'), 0, False)
        success = Event((1, 'edit'), None, True)
        self.assertEqual(window_stats([error] * 17), (15, 16, .9375, 0, 16))
        self.assertEqual(window_stats([error, success, error]), (0, 2, .5, .33333, 2))
        self.assertEqual(window_stats([error] * 16 + [success] * 16), (0, 0, 0, 1, 0))

    def test_replay_all_artifacts(self):
        from tempfile import TemporaryDirectory
        from pathlib import Path
        from .build import validate
        from .report import report

        here = Path(__file__).resolve().parent
        validate(here / 'data')
        with TemporaryDirectory() as tmp:
            out = Path(tmp) / 'report'
            report(out)
            for name in ['metrics.json', 'golden.json']:
                self.assertEqual((here / 'evidence' / name).read_bytes(), (out / name).read_bytes())
