"""Failure patterns for --method activesaddler: what sessions record is
checked, and bad records fall back. No model, no network."""

from __future__ import annotations

import io
import json
import random
import shutil
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'scripts'))
import harness_evodag as evodag  # noqa: E402
import harness_patterns as patterns  # noqa: E402

JUNK = [None, 3, 'x', [], {}, [[]], {'a': []}, float('nan'), [None], [{'symptoms': 'x'}], {'a': {'check': 1}}]


def run_of(task: str, passed: bool, attempt: int = 1, calls: int = 2) -> dict:
    return {'task': task, 'attempt': attempt, 'passed': passed, 'check_output': f'{task} is wrong',
            'transcript': [{'tool': 'bash', 'input': 'x', 'output': 'y'}] * calls}


class SymptomTest(unittest.TestCase):
    def setUp(self) -> None:
        self.failed = patterns.failed_runs(
            [run_of('a', False), run_of('b', True), run_of('c', False, calls=0)], [run_of('a', False), run_of('b', False)])

    def test_failures_before_and_after_the_patch_count(self) -> None:
        self.assertEqual(list(self.failed), ['before-a-1', 'before-c-1', 'after-a-1', 'after-b-1'])

    def test_only_complete_symptoms_of_failed_runs_are_used(self) -> None:
        good = {'check': 'wrong sum', 'behavior': 'ends without a test', 'step': 2}
        said = {
            'before-a-1': good, 'before-b-1': good, 'nonsense': good,
            'after-a-1': {**good, 'step': 3}, 'after-b-1': {**good, 'behavior': ' '},
            'before-c-1': {**good, 'step': 0},
        }
        self.assertEqual(list(patterns.read_symptoms({'symptoms': said}, self.failed)), ['before-a-1', 'before-c-1'])
        for step in (True, '1', 1.0, None, -1, 0):
            self.assertEqual(patterns.read_symptoms({'symptoms': {'before-a-1': {**good, 'step': step}}}, self.failed), {})

    def test_junk_is_no_symptom_and_no_pattern(self) -> None:
        for junk in JUNK:
            self.assertEqual(patterns.read_symptoms({'symptoms': junk}, self.failed), {}, junk)
            self.assertEqual(patterns.read_assignments({'patterns': junk}, {'a': {}}, {'P1'}, ['t']), [], junk)

    def test_symptoms_match_combine_or_make_patterns(self) -> None:
        new = {'symptoms': ['s1'], 'name': 'ends untested', 'description': 'no test run'}
        said = [
            {'symptoms': ['s1', 'gone', []], 'patterns': ['P1', 'P9', {}]},
            {'symptoms': ['s2'], 'patterns': ['P1', 'P2']},
            {'symptoms': ['s2'], 'patterns': ['P9'], 'name': 'x', 'description': 'y'},
            new, {**new, 'not_fixable': True}, {**new, 'name': 'fails fix-it'}, {**new, 'description': ''},
        ]
        got = patterns.read_assignments({'patterns': said}, {'s1': {}, 's2': {}}, {'P1', 'P2'}, ['fix-it'])
        self.assertEqual(got, [
            {'symptoms': ['s1'], 'patterns': ['P1']},
            {'symptoms': ['s2'], 'patterns': ['P1', 'P2']},
            {**new, 'not_fixable': False}, {**new, 'not_fixable': True},
        ])


class EvoDagCase(unittest.TestCase):
    """What a session can do with its ./evo-dag."""

    def setUp(self) -> None:
        self.evo = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.evo, True)

    def ask(self, graph: dict, *args: str) -> str:
        (self.evo / 'dag.json').write_text(json.dumps({'nodes': [], 'current': {}, **graph}))
        out = io.StringIO()
        with redirect_stdout(out):
            evodag.main(['--dir', str(self.evo), *args])
        return out.getvalue()

    def recorded(self) -> dict:
        return json.loads((self.evo / 'session.json').read_text())


class RecordTest(EvoDagCase):
    def test_a_session_records_only_what_it_is_for(self) -> None:
        symptom = ['update-symptom', '--run', 'before-a-1', '--check', 'c', '--behavior', 'b', '--step', '1']
        with self.assertRaisesRegex(SystemExit, 'not for this session'):
            self.ask({}, *symptom)
        graph = {'may': ['update-symptom'], 'failed': {'before-a-1': 2}}
        self.ask(graph, *symptom)
        self.assertEqual(self.recorded(), {'symptoms': {'before-a-1': {'check': 'c', 'behavior': 'b', 'step': 1}}})
        for command in (['update-intent', '--target-scenarios', 'a', '--diagnosis', 'd', '--approach', 'x', '--patch-type', 't'],
                        ['update-pattern', '--symptoms', 'before-a-1', '--name', 'n', '--description', 'd']):
            with self.assertRaisesRegex(SystemExit, 'not for this session'):
                self.ask(graph, *command)
        with self.assertRaisesRegex(SystemExit, 'from 1 to 2'):
            self.ask(graph, *symptom[:-1], '3')

    def test_patterns_are_checked_when_recorded(self) -> None:
        graph = {'may': ['update-pattern'], 'symptoms': {'s1': {}, 's2': {}}, 'patterns': [{'id': 'P1'}],
                 'nodes': [{'before': {'fix-it': [0, 1]}}]}
        new = ['update-pattern', '--symptoms', 's1,s2', '--description', 'd', '--name']
        self.ask(graph, 'update-pattern', '--symptoms', 's1', '--pattern', 'P1')
        self.ask(graph, *new, 'ends untested', '--not-fixable')
        self.assertEqual([sorted(found) for found in self.recorded()['patterns']],
                         [['patterns', 'symptoms'], ['description', 'name', 'not_fixable', 'symptoms']])
        for bad in ([*new, 'fails fix-it'], ['update-pattern', '--symptoms', 's3', '--pattern', 'P1'],
                    ['update-pattern', '--symptoms', 's1', '--pattern', 'P2'], ['update-pattern', '--symptoms', 's1']):
            with self.assertRaises(SystemExit):
                self.ask(graph, *bad)


class RegistryTest(EvoDagCase):
    def setUp(self) -> None:
        super().setUp()
        self.registry = patterns.Registry(self.evo / 'patterns.json')
        self.failed = patterns.failed_runs([run_of('a', False), run_of('b', False)], [])
        self.symptom = {'check': 'c', 'behavior': 'ends untested', 'step': 1}

    def file(self, *assignments: dict, iteration: int = 1) -> None:
        self.registry.update(iteration, self.failed, {name: self.symptom for name in self.failed}, list(assignments))

    def test_one_pattern_covers_several_tasks_and_is_saved(self) -> None:
        self.file({'symptoms': ['before-a-1', 'before-b-1'], 'name': 'n', 'description': 'd', 'not_fixable': False})
        saved = json.loads((self.evo / 'patterns.json').read_text())['patterns']
        self.assertEqual([(p['id'], p['tasks'], p['status'], p['created']) for p in saved], [('P1', ['a', 'b'], 'open', 1)])
        self.assertEqual([path.name for path in self.evo.iterdir()], ['patterns.json'])

    def test_a_failed_task_without_a_record_gets_its_own_pattern_once(self) -> None:
        self.file({'symptoms': ['before-a-1'], 'name': 'n', 'description': 'd', 'not_fixable': True})
        self.file(iteration=2)
        found = [(p['name'], p['tasks'], p['status']) for p in self.registry.patterns]
        self.assertEqual(found, [('n', ['a'], 'not_fixable'), ('failures of b', ['b'], 'open'), ('failures of a', ['a'], 'open')])
        self.assertEqual(self.registry.open(), self.registry.patterns[1:])

    def test_a_pattern_resolves_when_its_batch_passes_and_reopens(self) -> None:
        self.file()
        pattern = self.registry.get('P1')
        node = {'id': 1, 'verdict': 'improved', 'intent': {}}
        self.registry.visited(pattern, 2, node, [run_of('a', False), run_of('a', False, 2)], [run_of('a', True), run_of('a', False, 2)])
        self.assertEqual((pattern['status'], pattern['visits']), ('open', 1))
        self.registry.visited(pattern, 3, None, [run_of('a', True)], [])
        self.assertEqual((pattern['status'], pattern['last_visit']), ('resolved', 3))
        self.file({'symptoms': ['before-a-1'], 'patterns': ['P1']}, iteration=4)
        self.assertEqual(pattern['status'], 'open')
        # An unusable patch was never run: nothing is resolved.
        self.registry.visited(pattern, 5, {**node, 'verdict': 'invalid'}, [run_of('a', False)], [])
        self.assertEqual(pattern['status'], 'open')

    def test_sessions_look_patterns_up_if_they_may(self) -> None:
        self.file()
        self.registry.visited(self.registry.get('P1'), 2, None, [run_of('a', True)], [])
        graph = {'patterns': self.registry.patterns}
        self.assertIn('P2 (open, 0 visits, since iteration 1): failures of b', self.ask(graph, 'show', 'patterns'))
        text = self.ask(graph, 'show', 'pattern', 'P1')
        self.assertIn('ends untested, at call 1; check: c', text)
        self.assertIn('visited in iteration 2: all passed, 1/1', text)
        with self.assertRaisesRegex(SystemExit, 'there are: P1, P2'):
            self.ask(graph, 'show', 'pattern', 'P7')
        with self.assertRaisesRegex(SystemExit, 'without the failure patterns'):
            self.ask({}, 'show', 'patterns')


class FakeRun:
    """A Search whose sessions record what the test says."""

    def __init__(self, *recorded) -> None:
        self.recorded = list(recorded)
        self.core = SimpleNamespace(ENGINEER_MARK='MARK')
        self.prompts = []

    def workspace(self, iteration, name, harness, current, extra=None):
        return extra

    def session(self, space, prompt):
        self.prompts.append(prompt)
        found = self.recorded.pop(0)
        return ({}, 'it failed') if found is None else (found, None)


class ScoreTest(unittest.TestCase):
    def setUp(self) -> None:
        folder = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, folder, True)
        self.registry = patterns.Registry(folder / 'patterns.json')
        for name in 'abc':
            self.registry.named(name, 'd', 1)['tasks'].append(name)

    def rating(self, severity: object, side_effects: object = 0.0) -> dict:
        return {'severity': severity, 'fixability': 1, 'breadth': 0.5, 'side_effects': side_effects}

    def pick(self, recorded, seed: int = 1, temperature: float = 0.15):
        return patterns.pick_pattern(FakeRun(recorded), self.registry, 1, None, temperature, random.Random(seed))

    def test_the_score_is_the_mean_with_side_effects_turned_round(self) -> None:
        self.assertEqual(patterns.read_scores({'ratings': {'P1': self.rating(0.5, 0.2)}}, ['P1']), {'P1': 0.7})

    def test_bad_ratings_give_equal_scores(self) -> None:
        good = {name: self.rating(0.5) for name in ('P1', 'P2', 'P3')}
        bad = [{'ratings': junk} for junk in JUNK]
        bad += [{'ratings': {**good, 'P2': self.rating(value)}} for value in (1.1, -1, '1', True, None, float('nan'), 10 ** 400)]
        bad += [None, {}, {'ratings': {'P1': good['P1']}}]
        for recorded in bad:
            _, choice = self.pick(recorded)
            self.assertFalse(choice['rated'], recorded)
            self.assertEqual(set(choice['probabilities'].values()), {0.3333}, recorded)
        self.assertTrue(self.pick({'ratings': good})[1]['rated'])

    def test_softmax_is_the_papers_and_cannot_overflow(self) -> None:
        chances = patterns.softmax({'a': 0.86, 'b': 0.11}, 0.15)
        self.assertAlmostEqual(chances['a'] / chances['b'], 2.718281828 ** (0.75 / 0.15), places=3)
        self.assertEqual(patterns.softmax({'a': 1.0, 'b': 0.0}, 1e-9), {'a': 1.0, 'b': 0.0})

    def test_the_same_seed_picks_the_same_and_high_scores_more_often(self) -> None:
        recorded = {'ratings': {'P1': self.rating(0), 'P2': self.rating(1), 'P3': self.rating(0, 1.0)}}
        picks = [self.pick(recorded, seed)[0]['id'] for seed in range(60)]
        self.assertEqual(picks, [self.pick(recorded, seed)[0]['id'] for seed in range(60)])
        self.assertGreater(picks.count('P2'), picks.count('P1'))
        self.assertGreater(picks.count('P1'), 0)

    def test_only_open_patterns_are_scored_and_one_needs_no_session(self) -> None:
        self.registry.get('P1')['status'] = 'resolved'
        run = FakeRun(None)
        patterns.pick_pattern(run, self.registry, 1, None, 0.15, random.Random(1))
        self.assertNotIn('P1 ', run.prompts[0])
        self.registry.get('P3')['status'] = 'not_fixable'
        picked, choice = patterns.pick_pattern(FakeRun(), self.registry, 1, None, 0.15, random.Random(1))
        self.assertEqual((picked['id'], choice['probabilities']), ('P2', {'P2': 1.0}))


class ExploreTest(unittest.TestCase):
    def setUp(self) -> None:
        folder = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, folder, True)
        self.registry = patterns.Registry(folder / 'patterns.json')
        self.pool = patterns.Pool('abcde')

    def open(self, name: str, *tasks: str) -> dict:
        pattern = self.registry.named(name, 'd', 1)
        pattern['tasks'] += tasks
        return pattern

    def decide(self, *recorded):
        return patterns.pull_or_draw(FakeRun(*recorded), self.registry, self.pool, 1, None)

    def test_the_session_decides_unless_only_one_is_possible(self) -> None:
        self.assertEqual(self.decide(), ('draw', 'forced'))
        self.open('n', 'a')
        self.assertEqual(self.decide({'decision': {'action': 'pull'}}), ('pull', 'decided'))
        for recorded in (None, {}, *({'decision': junk} for junk in [*JUNK, {'action': 'stop'}, {'action': ['pull']}])):
            self.assertEqual(self.decide(recorded), ('draw', 'fallback'), recorded)
        self.pool.unseen = []
        self.assertEqual(self.decide(), ('pull', 'forced'))
        self.registry.get('P1')['status'] = 'not_fixable'
        self.assertEqual(self.decide(), (None, 'forced'))

    def test_a_draw_takes_each_task_once(self) -> None:
        rng = random.Random(1)
        drawn = [self.pool.draw(3, at, rng) for at in (1, 2)]
        self.assertEqual([len(batch) for batch in drawn], [3, 2])
        self.assertEqual(sorted(sum(drawn, [])), list('abcde'))
        again = patterns.Pool('abcde')
        self.assertEqual([again.draw(3, at, rng) for rng in [random.Random(1)] for at in (1, 2)], drawn)

    def test_passing_tasks_return_once_every_open_pattern_was_visited(self) -> None:
        old, new = self.open('old', 'a'), self.open('new', 'b')
        self.open('hopeless', 'c')['status'] = 'not_fixable'
        self.open('solved', 'd')['status'] = 'resolved'
        self.assertFalse(self.pool.refill(self.registry), 'tasks are left')
        self.pool.draw(5, 4, random.Random(1))
        old['last_visit'], new['last_visit'] = 5, 3
        self.assertFalse(self.pool.refill(self.registry), 'one was last visited before the last draw')
        new['last_visit'] = 6
        self.assertTrue(self.pool.refill(self.registry))
        self.assertEqual(self.pool.unseen, ['d', 'e'])


if __name__ == '__main__':
    unittest.main()
