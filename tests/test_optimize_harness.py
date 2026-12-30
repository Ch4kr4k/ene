"""scripts/optimize-harness.py end to end with a fake ene: the engineer
turn writes a candidate harness, task runs succeed only when the harness
has a `recover` hook."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import shutil
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / 'scripts' / 'optimize-harness.py'

FAKE_ENE = r"""#!/bin/sh
case "$*" in
*HARNESS-ENGINEER*)
    mkdir -p candidate
    if grep -q '.eval_check' FAILURES.md; then echo 'hidden check path leaked' >&2; exit 9; fi
    case "$FAKE_ENGINEER" in
    good)
        printf '#!/bin/sh\ncat >/dev/null\necho %s\n' "'{\"note\":\"read the error first\"}'" > candidate/recover ;;
    overfit)
        printf '#!/bin/sh\ncat >/dev/null\n# special case for csv-answer\n' > candidate/hint ;;
    broken)
        printf '#!/bin/sh\ncat >/dev/null\necho not json\n' > candidate/hint ;;
    slow)
        printf '#!/bin/sh\ncat >/dev/null\necho %s\n' "'{\"note\":\"read the error first\"}'" > candidate/recover
        chmod +x candidate/recover
        sleep 30 ;;
    esac
    chmod +x candidate/* 2>/dev/null
    echo '{"message":"changed the harness","model":"fake/model","iterations":1,"tool_uses":[],"usage":{}}'
    exit 0 ;;
esac
task=$(basename "$PWD" | sed -e 's/^ene-eval-//' -e 's/-[^-]*$//')
if [ -n "$ENE_HARNESS_DIR" ] && [ -x "$ENE_HARNESS_DIR/recover" ]; then
    [ -d "$FAKE_TASKS/$task/solution" ] && cp -R "$FAKE_TASKS/$task/solution/." .
    [ -f "$FAKE_TASKS/$task/solution.sh" ] && sh "$FAKE_TASKS/$task/solution.sh"
fi
echo '{"message":"done","model":"fake/model","iterations":1,"tool_uses":[{"name":"bash","input":"{}"}],"usage":{"input_tokens":1,"output_tokens":1}}'
"""


def load():
    spec = importlib.util.spec_from_file_location('optimize_harness', SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class OptimizeHarnessTest(unittest.TestCase):
    def setUp(self) -> None:
        self.optimizer = load()
        self.tmp = tempfile.TemporaryDirectory()
        self.fake = Path(self.tmp.name) / 'fake-ene'
        self.fake.write_text(FAKE_ENE)
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IEXEC)
        os.environ['FAKE_TASKS'] = str(REPO_ROOT / 'evals' / 'tasks')

    def tearDown(self) -> None:
        os.environ.pop('FAKE_ENGINEER', None)
        self.tmp.cleanup()

    def optimize(self, engineer: str, *extra: str) -> dict:
        os.environ['FAKE_ENGINEER'] = engineer
        out = Path(self.tmp.name) / f'out-{engineer}'
        sandbox = 'on' if shutil.which('bwrap') else 'off'
        with redirect_stdout(io.StringIO()):
            code = self.optimizer.main([
                '--ene', str(self.fake), '--rounds', '1', '--repeat', '1',
                '--only', 'fix-off-by-one', '--only', 'csv-answer',
                '--out', str(out), '--sandbox', sandbox, *extra,
            ])
        self.assertEqual(code, 0)
        report = json.loads((out / 'report.json').read_text())
        report['out'] = out
        return report

    def test_a_better_candidate_becomes_the_best_harness(self) -> None:
        report = self.optimize('good')
        self.assertEqual(report['baseline']['passes'], 0)
        self.assertEqual(report['best']['passes'], 2)
        self.assertEqual(report['rounds'][0]['verdict'], 'accepted')
        self.assertTrue((report['out'] / 'best' / 'recover').is_file())
        failures = (report['out'] / 'round-1' / 'engineer' / 'FAILURES.md').read_text()
        self.assertIn('fix-off-by-one', failures)
        self.assertIn('What the check reported', failures)

    def test_holdout_failures_are_hidden_from_the_engineer(self) -> None:
        report = self.optimize('good', '--holdout', 'csv-answer')
        failures = (report['out'] / 'round-1' / 'engineer' / 'FAILURES.md').read_text()
        self.assertNotIn('csv-answer', failures)
        self.assertEqual(report['best']['holdout_passes'], 1)

    def test_the_engineer_gets_earlier_rounds_without_the_holdout(self) -> None:
        report = self.optimize('good', '--rounds', '2', '--holdout', 'csv-answer')
        workspace = report['out'] / 'round-2' / 'engineer'
        earlier = workspace / 'earlier' / 'round-1'
        self.assertTrue((earlier / 'candidate' / 'recover').is_file())
        self.assertEqual([path.name for path in (earlier / 'runs').iterdir()], ['fix-off-by-one-1.md'])
        self.assertEqual([path.name for path in (workspace / 'runs').iterdir()], ['fix-off-by-one-1.md'])
        history = (workspace / 'HISTORY.md').read_text()
        # Two runs, one of them the holdout's: only the other one counts.
        self.assertIn('(1/1 passed)', history)
        self.assertIn('1 pairs won', history)
        for path in workspace.rglob('*.md'):
            self.assertNotIn('csv-answer', path.read_text(), path)

    def test_a_rejected_candidate_is_shown_to_the_next_round(self) -> None:
        report = self.optimize('broken', '--rounds', '2')
        workspace = report['out'] / 'round-2' / 'engineer'
        self.assertTrue((workspace / 'earlier' / 'round-1' / 'candidate' / 'hint').is_file())
        self.assertIn('other than JSON', (workspace / 'HISTORY.md').read_text())

    def test_final_tasks_are_used_once_at_the_end(self) -> None:
        report = self.optimize('good', '--only', 'config-option-feature', '--final', 'config-option-feature')
        self.assertEqual(report['baseline']['runs'], 2)
        self.assertEqual((report['final_check']['wins'], report['final_check']['losses']), (1, 0))
        self.assertNotIn('accepted', report['final_check'])
        for path in (report['out'] / 'round-1').rglob('*'):
            if path.is_file():
                self.assertNotIn('config-option-feature', path.read_text(), path)

    def test_there_is_no_final_check_without_a_new_harness(self) -> None:
        report = self.optimize('broken', '--only', 'config-option-feature', '--final', 'config-option-feature')
        self.assertNotIn('final_check', report)

    def test_final_and_holdout_tasks_do_not_overlap(self) -> None:
        tasks = [{'name': f'task-{number}'} for number in range(22)]
        held = self.optimizer.pick_holdout(tasks, 0.25)
        final = self.optimizer.pick_final(tasks, 0.15, held)
        self.assertEqual(len(final), 3)
        self.assertFalse(held & final)
        self.assertEqual(self.optimizer.pick_final(tasks[:6], 0.15, set()), set())

    def test_a_run_report_shows_outputs_and_hides_check_paths(self) -> None:
        text = self.optimizer.run_report({
            'task': 't', 'attempt': 1, 'passed': False, 'final_message': 'done',
            'check_output': 'File ".eval_check/test_hidden.py", line 3',
            'transcript': [{'tool': 'bash', 'input': 'make', 'output': 'boom', 'is_error': True}],
        })
        self.assertIn('Error:\n```\nboom', text)
        self.assertNotIn('.eval_check', text)

    def test_a_candidate_naming_a_task_is_rejected(self) -> None:
        report = self.optimize('overfit')
        self.assertEqual(report['rounds'][0]['verdict'], 'rejected')
        self.assertIn('csv-answer', report['rounds'][0]['reason'])
        self.assertIsNone(report['best_harness'])

    def runs(self, *passed, calls=10, first=1):
        return [{'task': f't{at}', 'attempt': 1, 'passed': ok, 'seconds': 10, 'tool_calls': calls,
                 'input_tokens': calls * 100, 'output_tokens': 0} for at, ok in enumerate(passed, first)]

    def accepts(self, candidate, best, holdout=()):
        return self.optimizer.compare(candidate, best, holdout)['accepted']

    def test_with_equal_passes_the_cheaper_harness_wins(self) -> None:
        best = self.runs(True, True, True, False)
        self.assertTrue(self.accepts(self.runs(True, True, True, False, calls=6), best))
        self.assertFalse(self.accepts(self.runs(True, True, True, False, calls=9.9), best))
        # Fewer passes are not made up for by the cost.
        self.assertFalse(self.accepts(self.runs(True, True, False, False, calls=1), best))
        # Much cheaper in one pair of three is no pattern.
        mixed = self.runs(True, calls=1) + self.runs(True, True, calls=11, first=2) + self.runs(False, first=4)
        self.assertFalse(self.accepts(mixed, best))

    def test_a_hook_printing_non_json_is_rejected(self) -> None:
        report = self.optimize('broken')
        self.assertEqual(report['rounds'][0]['verdict'], 'rejected')
        self.assertIn('other than JSON', report['rounds'][0]['reason'])

    def test_relative_out_and_a_reused_baseline(self) -> None:
        first = self.optimize('good')
        os.environ['FAKE_ENGINEER'] = 'good'
        cwd = os.getcwd()
        os.chdir(self.tmp.name)
        try:
            with redirect_stdout(io.StringIO()):
                code = self.optimizer.main([
                    '--ene', str(self.fake), '--rounds', '1', '--repeat', '1',
                    '--only', 'fix-off-by-one', '--only', 'csv-answer',
                    '--out', 'relative-out', '--baseline', str(first['out'] / 'baseline.json'),
                    '--sandbox', 'on' if shutil.which('bwrap') else 'off',
                ])
        finally:
            os.chdir(cwd)
        self.assertEqual(code, 0)
        report = json.loads((Path(self.tmp.name) / 'relative-out' / 'report.json').read_text())
        self.assertEqual(report['baseline']['passes'], 0)
        self.assertEqual(report['rounds'][0]['verdict'], 'accepted')

    def test_a_timed_out_engineers_candidate_is_still_judged(self) -> None:
        report = self.optimize('slow', '--engineer-timeout', '3')
        entry = report['rounds'][0]
        self.assertIn('timed out', entry['note'])
        self.assertEqual(entry['verdict'], 'accepted')

    def test_skills_are_plain_text_from_their_own_folder(self) -> None:
        good = '---\nname: retest\ndescription: After a change.\n---\nRun the tests.\n'
        tasks = [{'name': 'csv-answer'}]

        def check(files: dict[str, str]) -> str | None:
            candidate = Path(tempfile.mkdtemp(dir=self.tmp.name))
            for name, text in files.items():
                (candidate / name).parent.mkdir(parents=True, exist_ok=True)
                (candidate / name).write_text(text)
            return self.optimizer.validate(candidate, tasks, False)

        own = 'skills/retest/SKILL.md'
        self.assertIsNone(check({own: good}), 'a harness of skills alone')
        self.assertIn('no hook', check({}))
        self.assertIn('run.sh: only skills/', check({own: good, 'skills/retest/run.sh': 'ls'}))
        self.assertIn('retest/b: only skills/', check({own: good, 'skills/retest/b/SKILL.md': good}))
        for name, text, problem in [
            (own, good + 'Now: !`git status`\n', 'inline shell'),
            (own, good.replace('name:', 'allowed-tools: Bash\nname:'), 'allowed-tools'),
            (own, good.replace('name:', 'allowed_tools:\n  - Bash\nname:'), 'allowed_tools'),
            (own, good.replace('name:', 'background: true\nname:'), 'background'),
            (own, '\n' + good, 'frontmatter'),
            (own, good.replace('retest', 'other'), 'not the folder'),
            (own, good.replace('After a change.', ''), 'no description'),
            (own, good + 'As in csv-answer.', 'task-specific'),
            (own, good + 'x' * self.optimizer.MAX_CANDIDATE_BYTES, 'larger than'),
            ('skills/a/b/SKILL.md', good, 'no SKILL.md'),
            ('skills/Re_test/SKILL.md', good, 'a-z'),
            ('skills/SKILL.md', good, 'only skills/'),
            ('skills', good, 'not a folder'),
        ]:
            self.assertIn(problem, check({name: text}) or '', (name, text[:80]))
        candidate = Path(tempfile.mkdtemp(dir=self.tmp.name))
        (candidate / 'skills' / 'retest').mkdir(parents=True)
        (candidate / 'skills' / 'retest' / 'SKILL.md').symlink_to('/etc/hostname')
        self.assertIn('only skills/', self.optimizer.validate(candidate, tasks, False))

    def smoke(self, hook: str, body: str) -> str | None:
        candidate = Path(self.tmp.name) / 'smoke' / hook
        shutil.rmtree(candidate, ignore_errors=True)
        candidate.mkdir(parents=True)
        (candidate / hook).write_text('#!/usr/bin/env python3\nimport json, sys\nevent = json.load(sys.stdin)\n' + body)
        return self.optimizer.validate(candidate, [{'name': 'fix-off-by-one'}], sandbox=False)

    def test_smoke_runs_hooks_on_the_first_request_of_a_turn_too(self) -> None:
        # Fine on the old single sample (request 2), fails with no calls yet.
        problem = self.smoke('hint', 'print(json.dumps({"hint": event["last_calls"][0]["name"]}))\n')
        self.assertIsNotNone(problem)
        self.assertIn('hint exited', problem)

    def test_smoke_checks_what_hooks_answer(self) -> None:
        self.assertIn("not text", self.smoke('hint', 'print(json.dumps({"hint": 3}))\n'))
        self.assertIn(
            'without an input object',
            self.smoke('check_action', 'print(json.dumps({"decision": "rewrite"}))\n'),
        )
        self.assertIsNone(self.smoke('hint', 'print(json.dumps({"hint": "read errors first"}))\n'))
        self.assertIsNone(self.smoke('recover', 'print("")\n'))
        for bad in ('{"decision": "hold"}', '{"decision": "hold", "reason": 3}', '{"decision": "deny", "reason": "x"}'):
            self.assertIn('pre_stop answered', self.smoke('pre_stop', f"print('{bad}')\n"))
        self.assertIsNone(self.smoke('pre_stop', 'if not event["holds"]: print(json.dumps({"decision": "hold", "reason": "test it"}))\n'))

    def test_a_win_must_be_more_than_luck(self) -> None:
        best = self.runs(False, False, False, True, True)
        self.assertFalse(self.accepts(self.runs(True, False, False, True, True), best), 'one lucky run')
        self.assertTrue(self.accepts(self.runs(True, True, False, True, True), best))
        self.assertFalse(self.accepts(self.runs(True, True, False, False, True), best), 'two won, one lost')
        self.assertFalse(self.accepts(self.runs(True, True, True, False, True), best, {'t4'}), 'loses the holdout')

    def test_a_win_on_one_side_does_not_pay_for_a_loss_on_the_other(self) -> None:
        held = {'t1', 't2', 't3'}
        best = self.runs(False, False, False, True, True)
        verdict = self.optimizer.compare(self.runs(True, True, True, False, True), best, held)
        self.assertFalse(verdict['accepted'], 'holdout +3, visible -1')
        self.assertIn('visible tasks', verdict['reason'])
        self.assertEqual([verdict[key] for key in ('holdout_wins', 'holdout_losses', 'visible_wins', 'visible_losses')],
                         [3, 0, 0, 1])
        self.assertTrue(self.accepts(self.runs(True, True, True, True, True), best, held))
        # As many passes on both sides, for less: still accepted.
        best = self.runs(True, True, True, True)
        self.assertTrue(self.accepts(self.runs(True, True, True, True, calls=5), best, {'t1'}))

    def test_both_harnesses_run_side_by_side(self) -> None:
        report = self.optimize('good')
        round_dir = report['out'] / 'round-1'
        for name in ('results.json', 'best-results.json'):
            results = json.loads((round_dir / name).read_text())['results']
            self.assertEqual(len(results), 2, name)
        self.assertEqual(report['rounds'][0]['comparison']['wins'], 2)

    def test_a_quarter_of_a_large_suite_is_held_out(self) -> None:
        tasks = [{'name': f'task-{number}'} for number in range(12)]
        held = self.optimizer.pick_holdout(tasks, 0.25)
        self.assertEqual(len(held), 3)
        self.assertEqual(held, self.optimizer.pick_holdout(tasks[::-1], 0.25))
        self.assertEqual(self.optimizer.pick_holdout(tasks[:6], 0.25), set())
        self.assertEqual(self.optimizer.pick_holdout(tasks, 0), set())


if __name__ == '__main__':
    unittest.main()
