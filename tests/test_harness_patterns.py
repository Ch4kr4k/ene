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


if __name__ == '__main__':
    unittest.main()
