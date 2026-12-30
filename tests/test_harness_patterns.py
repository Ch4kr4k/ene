"""Failure patterns for --method activesaddler: what sessions record is
checked, and bad records fall back. No model, no network."""

from __future__ import annotations

import io
import json
import shutil
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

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


if __name__ == '__main__':
    unittest.main()
