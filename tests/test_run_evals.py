"""scripts/run-evals.py end to end, with a fake ene that applies each
task's reference solution (or does nothing)."""

from __future__ import annotations

import importlib.util
import shutil
import io
import json
import os
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
SCRIPT = REPO_ROOT / 'scripts' / 'run-evals.py'
TASKS = REPO_ROOT / 'evals' / 'tasks'

FAKE_ENE = """#!/bin/sh
# Lays the task's solution over the scratch dir (named ene-eval-<task>-*)
# unless FAKE_ENE_LAZY is set, then prints ene's JSON report.
if [ -n "$FAKE_ENE_ERROR" ]; then
    echo "$PWD" >> "$FAKE_ENE_CALLS"
    printf '{"type":"error","error_kind":"x","error":"%s","message":"%s"}\\n' "$FAKE_ENE_ERROR" "$FAKE_ENE_ERROR"
    exit 1
fi
task=$(basename "$PWD" | sed -e 's/^ene-eval-//' -e 's/-[^-]*$//')
if [ -z "$FAKE_ENE_LAZY" ]; then
    [ -d "$FAKE_TASKS/$task/solution" ] && cp -R "$FAKE_TASKS/$task/solution/." .
    [ -f "$FAKE_TASKS/$task/solution.sh" ] && sh "$FAKE_TASKS/$task/solution.sh"
fi
for target in $FAKE_ENE_ESCAPE; do
    echo escaped > "$target" 2>/dev/null
done
if [ -n "$ENE_HARNESS_LOG" ]; then
    printf '{"stage":"init_context"}\\n' >> "$ENE_HARNESS_LOG"
fi
seeded=no
if [ -n "$ENE_BACKGROUND_SESSION" ] && grep -q "$PWD" "$ENE_BACKGROUND_SESSION" && ! grep -q '{{WORKSPACE}}' "$ENE_BACKGROUND_SESSION"; then
    seeded=yes
fi
echo 'note: not JSON'
# The task's reference answer, if it has one (checks may read the answer).
answer=$(cat "$FAKE_TASKS/$task/solution_message.txt" 2>/dev/null | tr '\\n"' '  ')
echo '{"message":"'"$answer"' seeded:'$seeded'","model":"fake/model","iterations":2,"tool_uses":[{}],"usage":{"input_tokens":10,"output_tokens":5}}'
"""


def load_runner():
    spec = importlib.util.spec_from_file_location('run_evals', SCRIPT)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class RunEvalsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.runner = load_runner()
        self.tmp = tempfile.TemporaryDirectory()
        self.fake = Path(self.tmp.name) / 'fake-ene'
        self.fake.write_text(FAKE_ENE)
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IEXEC)
        self.out = Path(self.tmp.name) / 'results'
        os.environ['FAKE_TASKS'] = str(TASKS)
        os.environ.pop('FAKE_ENE_LAZY', None)

    def tearDown(self) -> None:
        os.environ.pop('FAKE_ENE_LAZY', None)
        self.tmp.cleanup()

    def run_main(self, *args: str) -> tuple[int, str]:
        buffer = io.StringIO()
        with redirect_stdout(buffer):
            code = self.runner.main(['--ene', str(self.fake), '--out', str(self.out), *args])
        return code, buffer.getvalue()

    def results(self) -> dict:
        files = sorted(self.out.glob('*.json'))
        self.assertTrue(files, 'a results file is written')
        return json.loads(files[-1].read_text())

    def test_the_suite_checks_its_checks(self) -> None:
        code, _ = self.run_main('--self-test')
        self.assertEqual(code, 0)

    def test_the_transcript_pairs_calls_with_their_output(self) -> None:
        events = [
            {'type': 'system'},
            {'type': 'assistant', 'message': {'content': [
                {'type': 'tool_use', 'id': 'a', 'name': 'bash', 'input': {'command': 'make'}}]}},
            {'type': 'user', 'message': {'content': [
                {'type': 'tool_result', 'tool_use_id': 'a', 'content': 'x' * 5000 + 'the error', 'is_error': True}]}},
            {'type': 'assistant', 'message': {'content': [
                {'type': 'tool_use', 'id': 'b', 'name': 'read_file', 'input': '{"path":"f"}'}]}},
            {'type': 'result', 'message': 'done', 'auto_compaction': {'count': 2}},
        ]
        report = self.runner.ene_report('\n'.join(json.dumps(event) for event in events))
        make, read = report['transcript']
        self.assertEqual((make['tool'], make['is_error']), ('bash', True))
        self.assertTrue(make['output'].endswith('the error'))
        self.assertLess(len(make['output']), 2100)
        # Stopped while it ran: no output.
        self.assertIsNone(read['output'])
        self.assertEqual(self.runner.compactions(report), 2)
        self.assertEqual(self.runner.compactions({'auto_compaction': None}), 0)
        self.assertIsNone(self.runner.compactions({}))

    def test_a_long_task_that_never_compacted_is_pointed_out(self) -> None:
        self.fake.write_text(FAKE_ENE.replace(
            '"iterations":2', '"auto_compaction":null,"iterations":2'))
        _, output = self.run_main('--only', 'compacted-decisions')
        self.assertIn('1 never compacted', output)
        self.assertEqual(self.results()['results'][0]['compactions'], 0)

    def test_solutions_pass_and_the_report_is_parsed(self) -> None:
        code, output = self.run_main()
        self.assertEqual(code, 0)
        data = self.results()
        self.assertEqual(data['model'], 'fake/model')
        self.assertTrue(all(result['passed'] for result in data['results']), output)
        first = data['results'][0]
        self.assertEqual((first['iterations'], first['tool_calls'], first['output_tokens']), (2, 1, 5))
        self.assertIn('passed', output)

    def test_a_run_that_is_stopped_shows_what_it_did(self) -> None:
        self.fake.write_text(
            '#!/bin/sh\n'
            """echo '{"type":"system","subtype":"init"}'\n"""
            """echo '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"bash","input":{"command":"xxd a"}}]}}'\n"""
            """echo '{"type":"user","message":{"content":[]}}'\n"""
            'echo "ene: 60s: running bash" >&2\n'
            'exec sleep 30\n'
        )
        tasks = Path(self.tmp.name) / 'tasks'
        (tasks / 'slow').mkdir(parents=True)
        (tasks / 'slow' / 'task.json').write_text('{"prompt": "x", "check": "false", "timeout_secs": 1}')
        self.run_main('--tasks', str(tasks))
        result = self.results()['results'][0]
        self.assertEqual(result['tool_calls'], 1)
        self.assertIn('xxd a', result['trace'][0])
        self.assertEqual(result['ene_error'], 'timed out after 1s (60s: running bash)')
        self.assertIsNone(result['invalid'])

    def test_the_summary_counts_tool_calls_and_tokens(self) -> None:
        self.run_main('--only', 'fix-off-by-one', '--repeat', '3')
        row = self.results()['summary'][0]
        self.assertEqual((row['median_tool_calls'], row['input_tokens']), (1, 30))

    def test_a_slower_busier_task_is_noted_against_its_baseline(self) -> None:
        before = {'passed': 1, 'runs': 1, 'median_seconds': 100, 'median_tool_calls': 4}
        same = {**before, 'median_seconds': 120, 'median_tool_calls': 5}
        worse = {**before, 'median_seconds': 300, 'median_tool_calls': 12}
        self.assertEqual(self.runner.cost_change(same, before), '')
        self.assertEqual(
            self.runner.cost_change(worse, before), 'slower (100 -> 300), more calls (4 -> 12)'
        )

    def test_trend_lists_each_task_across_results_files(self) -> None:
        self.run_main('--only', 'fix-off-by-one')
        self.run_main('--only', 'fix-off-by-one')
        code, output = self.run_main('--trend', '--only', 'fix-off-by-one')
        self.assertEqual(code, 0)
        lines = [line for line in output.splitlines() if 'fake/model' in line]
        self.assertEqual(len(lines), 2, output)
        self.assertIn('1 calls', lines[0])

    def test_doing_nothing_fails_and_counts_as_a_regression(self) -> None:
        self.run_main('--only', 'fix-off-by-one')
        baseline = sorted(self.out.glob('*.json'))[-1]
        os.environ['FAKE_ENE_LAZY'] = '1'
        code, output = self.run_main(
            '--only', 'fix-off-by-one', '--baseline', str(baseline), '--fail-on-regression',
        )
        self.assertEqual(code, 1)
        self.assertIn('WORSE', output)

    def test_a_harness_is_passed_on_and_its_calls_counted(self) -> None:
        harness = Path(self.tmp.name) / 'candidate'
        harness.mkdir()
        os.environ['ENE_HARNESS_DIR'] = '/somewhere/else'
        try:
            code, _ = self.run_main('--only', 'csv-answer', '--harness', str(harness))
        finally:
            os.environ.pop('ENE_HARNESS_DIR', None)
        self.assertEqual(code, 0)
        data = self.results()
        self.assertEqual(data['harness'], str(harness.resolve()))
        self.assertEqual(data['results'][0]['harness_calls'], {'init_context': 1})

    def test_without_harness_none_is_inherited(self) -> None:
        os.environ['ENE_HARNESS_DIR'] = '/somewhere/else'
        try:
            self.run_main('--only', 'csv-answer')
        finally:
            os.environ.pop('ENE_HARNESS_DIR', None)
        self.assertEqual(self.results()['results'][0]['harness_calls'], {})

    def run_failing(self, error: str, *args: str) -> tuple[int, str, int]:
        calls = Path(self.tmp.name) / 'calls'
        calls.write_text('')
        os.environ.update(FAKE_ENE_ERROR=error, FAKE_ENE_CALLS=str(calls))
        try:
            code, output = self.run_main(*args)
        finally:
            del os.environ['FAKE_ENE_ERROR'], os.environ['FAKE_ENE_CALLS']
        return code, output, len(calls.read_text().splitlines())

    def test_a_usage_limit_is_not_a_failure_and_stops_the_suite(self) -> None:
        self.run_main('--only', 'csv-answer')
        baseline = Path(self.tmp.name) / 'baseline.json'
        sorted(self.out.glob('*.json'))[-1].rename(baseline)
        code, output, calls = self.run_failing(
            'api returned 429 Too Many Requests: 5 hour usage limit reached',
            '--only', 'csv-answer', '--repeat', '6', '--baseline', str(baseline), '--fail-on-regression',
        )
        self.assertEqual((code, calls), (3, 3), output)
        self.assertIn('no valid run (3 invalid)', output)
        self.assertNotIn('WORSE', output)
        row = self.results()['summary'][0]
        self.assertEqual((row['passed'], row['runs'], row['invalid']), (0, 0, 3))

    def test_errors_of_the_agent_itself_stay_failures(self) -> None:
        for error in ('context window exceeded', 'api returned 400 Bad Request: orphaned tool result'):
            code, output, calls = self.run_failing(error, '--only', 'csv-answer', '--repeat', '4')
            self.assertEqual((code, calls), (0, 4), output)
            self.assertIn('0/4', output)

    def test_runs_in_older_files_are_judged_by_what_they_kept(self) -> None:
        silent = {'passed': False, 'claw_exit': 0, 'claw_error': None, 'iterations': 2,
                  'tool_calls': 0, 'output_tokens': 0, 'final_message': ''}
        limit = {**silent, 'claw_exit': 1, 'claw_error': '"message":"Go 5 hour usage limit reached","status":429'}
        wrong = {**silent, 'tool_calls': 4, 'output_tokens': 387, 'final_message': 'Done.'}
        self.assertEqual(
            [self.runner.is_invalid(run) for run in (silent, limit, wrong, {**limit, 'passed': True})],
            [True, True, False, False],
        )

    def test_opencode_errors_are_read_from_its_events_only(self) -> None:
        tool = json.dumps({'type': 'tool_use', 'part': {'state': {'output': 'status 503 in access.log'}}})
        self.assertIsNone(self.runner.opencode_error(tool))
        error = json.dumps({'type': 'error', 'error': {'message': 'usage limit reached', 'status': 429}})
        self.assertIn('429', self.runner.opencode_error(tool + '\n' + error))

    def test_parallel_runs_keep_their_order(self) -> None:
        code, output = self.run_main('--only', 'csv-answer', '--only', 'two-bug-fix', '--repeat', '2', '--jobs', '4')
        self.assertEqual(code, 0, output)
        self.assertEqual(
            [(run['task'], run['attempt'], run['passed']) for run in self.results()['results']],
            [('csv-answer', 1, True), ('csv-answer', 2, True), ('two-bug-fix', 1, True), ('two-bug-fix', 2, True)],
        )

    def test_a_task_from_a_repository(self) -> None:
        # A small upstream project: the fix changes code and its test.
        upstream = Path(self.tmp.name) / 'upstream'
        (upstream / 'tests').mkdir(parents=True)
        test = "import calc, unittest\nclass T(unittest.TestCase):\n    def test(self):\n        self.assertEqual(calc.add(1, 2), %d)\n"
        commits = []
        self.runner.git(upstream, 'init', '-q')
        for code, expected in (('a - b', -1), ('a + b', 3)):
            (upstream / 'calc.py').write_text(f'def add(a, b):\n    return {code}\n')
            (upstream / 'tests' / 'test_calc.py').write_text(test % expected)
            self.runner.git(upstream, 'add', '-A')
            self.runner.git(upstream, 'commit', '-q', '-m', 'step')
            head = self.runner.subprocess.run(
                ['git', 'rev-parse', 'HEAD'], cwd=upstream, capture_output=True, text=True, check=True)
            commits.append(head.stdout.strip())
        self.runner.git(upstream, 'config', 'uploadpack.allowAnySHA1InWant', 'true')
        tasks = Path(self.tmp.name) / 'tasks'
        (tasks / 'add').mkdir(parents=True)
        (tasks / 'add' / 'task.json').write_text(json.dumps({
            'prompt': 'fix add',
            'check': 'cp .eval_check/tests/test_calc.py tests/ && PYTHONPATH=. python3 -m unittest -q tests/test_calc.py',
            'repo': {'url': f'file://{upstream}', 'base': commits[0], 'fix': commits[1], 'tests': ['tests/test_calc.py']},
        }))
        os.environ['XDG_CACHE_HOME'] = str(Path(self.tmp.name) / 'cache')
        try:
            code, output = self.run_main('--tasks', str(tasks), '--self-test')
            self.assertEqual(code, 0, output)
            # Without a change the hidden test fails; the model never sees it.
            self.run_main('--tasks', str(tasks))
            self.assertFalse(self.results()['results'][0]['passed'])
        finally:
            del os.environ['XDG_CACHE_HOME']

    def test_a_repo_task_cannot_look_up_its_fix(self) -> None:
        task = {'repo': {'url': 'https://github.com/tornadoweb/tornado'}}
        look = self.runner.looked_up
        fetch = 'bash: curl https://raw.githubusercontent.com/tornadoweb/tornado/master/tornado/httputil.py'
        self.assertIn('seen the fix', look(task, ['read_file: x', fetch], offline=False))
        self.assertIsNone(look(task, [fetch], offline=True), 'it had no network')
        self.assertIsNotNone(look(task, ['bash: ls ~/.cache/ene-evals'], offline=True))
        self.assertIsNone(look(task, ['bash: cd /tmp/ene-evals-x/ene-eval-y && ls'], offline=False))
        self.assertIsNone(look({}, [fetch], offline=False), 'only repo tasks have a public fix')

    def escape_targets(self) -> list[Path]:
        tag = f'.ene-eval-escape-{os.getpid()}'
        return [
            REPO_ROOT / 'evals' / 'results' / tag,
            Path.home() / '.ene' / tag,
            Path(self.tmp.name) / tag,
        ]

    def run_escaping(self, sandbox: str, targets: list[Path]) -> None:
        (REPO_ROOT / 'evals' / 'results').mkdir(parents=True, exist_ok=True)
        os.environ['FAKE_ENE_ESCAPE'] = ' '.join(str(target) for target in targets)
        try:
            code, output = self.run_main('--only', 'csv-answer', '--sandbox', sandbox)
        finally:
            os.environ.pop('FAKE_ENE_ESCAPE', None)
        self.assertEqual(code, 0, output)
        self.assertTrue(self.results()['results'][0]['passed'], 'the work dir stays writable')

    @unittest.skipUnless(shutil.which('bwrap'), 'needs bubblewrap')
    def test_the_sandbox_keeps_ene_inside_its_scratch_dir(self) -> None:
        targets = self.escape_targets()
        try:
            self.run_escaping('on', targets)
            for target in targets:
                self.assertFalse(target.exists(), f'{target} was written from the sandbox')
            self.assertTrue(self.results()['sandbox'])
        finally:
            for target in targets:
                target.unlink(missing_ok=True)

    def test_without_the_sandbox_the_same_writes_land(self) -> None:
        # The check above means something: these paths are writable.
        targets = [self.escape_targets()[0], self.escape_targets()[2]]
        try:
            self.run_escaping('off', targets)
            for target in targets:
                self.assertTrue(target.exists(), f'{target} not written without a sandbox')
        finally:
            for target in targets:
                target.unlink(missing_ok=True)

    def test_a_task_with_history_continues_it(self) -> None:
        os.environ['ENE_BACKGROUND_SESSION'] = '/not/this/one'
        try:
            self.run_main('--only', 'stale-background-job', '--only', 'csv-answer')
        finally:
            os.environ.pop('ENE_BACKGROUND_SESSION', None)
        seeded = {result['task']: result['final_message'].strip() for result in self.results()['results']}
        self.assertEqual(seeded, {'stale-background-job': 'seeded:yes', 'csv-answer': 'seeded:no'})

    def test_opencode_events_read_like_a_ene_report(self) -> None:
        events = [
            {'type': 'text', 'part': {'text': 'Looking.'}},
            {'type': 'tool_use', 'part': {'tool': 'read', 'state': {'input': {'path': 'a'}}}},
            {'type': 'step_finish', 'part': {'tokens': {'input': 10, 'output': 5}}},
            {'type': 'text', 'part': {'text': 'Done.'}},
            {'type': 'step_finish', 'part': {'tokens': {'input': 1, 'output': 2}}},
        ]
        report = self.runner.read_opencode_events('note\n' + '\n'.join(map(json.dumps, events)))
        self.assertEqual(report['final_message'], 'Done.')
        self.assertEqual(report['trace'], ["read: {'path': 'a'}"])
        self.assertEqual((report['iterations'], report['tool_calls']), (2, 1))
        self.assertEqual((report['input_tokens'], report['output_tokens']), (11, 7))

    def test_last_json_object_skips_notes(self) -> None:
        text = 'warming up {not json}\n{"a": 1}\n{"b": {"c": 2}}\ntrailing'
        self.assertEqual(self.runner.last_json_object(text), {'b': {'c': 2}})


if __name__ == '__main__':
    unittest.main()
