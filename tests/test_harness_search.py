"""The AutoSaddler and HarnessFlow searches of scripts/optimize-harness.py,
end to end with a fake ene, and the component library."""

from __future__ import annotations

import importlib.util
import io
import json
import os
import random
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
LIBRARY = ROOT / 'evals' / 'harness' / 'library'
TRAIN = ['fix-off-by-one', 'config-option-feature']
DEV = 'csv-answer'
FINAL = 'log-analysis'

# Tasks pass with a harness whose recover hook says "good". What each session
# does is in $FAKE_DIR/<session>.sh, if the test wrote one.
FAKE_ENE = r"""#!/bin/sh
case "$*" in
*HARNESS-ENGINEER*)
    session=$(printf '%s' "$*" | grep -o 'SESSION [a-z-]*' | head -1 | cut -d' ' -f2)
    echo "$session" >> "$FAKE_DIR/sessions"
    printf '%s\n' "$*" >> "$FAKE_DIR/prompts"
    if grep -rqE 'csv-answer|log-analysis' . 2>/dev/null; then echo "$session" >> "$FAKE_DIR/leaks"; fi
    [ -f "$FAKE_DIR/$session.sh" ] && . "$FAKE_DIR/$session.sh"
    echo '{"message":"what I changed","model":"fake/model"}'
    exit 0 ;;
esac
if [ -n "$FAKE_LIMIT" ] && [ "$(cat "$FAKE_DIR/runs" 2>/dev/null | wc -l)" -ge "$FAKE_LIMIT" ]; then
    echo '{"type":"error","error_kind":"x","error":"429 usage limit reached","message":"429 usage limit reached"}'
    exit 1
fi
echo run >> "$FAKE_DIR/runs"
task=$(basename "$PWD" | sed -e 's/^ene-eval-//' -e 's/-[^-]*$//')
if [ -n "$ENE_HARNESS_DIR" ] && grep -q good "$ENE_HARNESS_DIR/recover" 2>/dev/null; then
    [ -d "$FAKE_TASKS/$task/solution" ] && cp -R "$FAKE_TASKS/$task/solution/." .
fi
echo '{"message":"done","model":"fake/model","iterations":1,"tool_uses":[{"name":"bash","input":"{}"}],"usage":{"input_tokens":1,"output_tokens":1}}'
"""

HOOK = """printf '#!/bin/sh\\ncat >/dev/null\\necho %s\\n' "'{\\"note\\":\\"WORD\\"}'" > candidate/recover
chmod +x candidate/recover
"""
INTENT = """./evo-dag update-intent --target-scenarios fix-off-by-one --diagnosis "gives up" \
    --approach "a note" --patch-type implementation-fix >/dev/null
"""


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


class SearchCase(unittest.TestCase):
    def setUp(self) -> None:
        self.optimizer = load('optimize_harness', ROOT / 'scripts' / 'optimize-harness.py')
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.fake = self.tmp / 'fake-ene'
        self.fake.write_text(FAKE_ENE)
        self.fake.chmod(self.fake.stat().st_mode | stat.S_IEXEC)
        for key, value in {'FAKE_DIR': str(self.tmp), 'FAKE_TASKS': str(ROOT / 'evals' / 'tasks')}.items():
            os.environ[key] = value
            self.addCleanup(os.environ.pop, key, None)

    def on(self, session: str, script: str) -> None:
        (self.tmp / f'{session}.sh').write_text(script)

    def sessions(self) -> list[str]:
        path = self.tmp / 'sessions'
        return path.read_text().split() if path.is_file() else []

    def run_method(self, method: str, *args: str, code: int = 0) -> dict:
        self.out = self.tmp / 'out'
        only = [part for name in [*TRAIN, DEV, FINAL] for part in ('--only', name)]
        with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
            got = self.optimizer.main([
                '--method', method, '--ene', str(self.fake), '--repeat', '1', *only,
                '--final', FINAL, '--out', str(self.out), '--sandbox', 'off', *args,
            ])
        self.assertEqual(got, code)
        path = self.out / 'report.json'
        return json.loads(path.read_text()) if path.is_file() else {}


class AutoSaddlerTest(SearchCase):
    def saddle(self, *args: str, **kwargs) -> dict:
        return self.run_method('autosaddler', '--holdout', DEV, '--batch-size', '2', *args, **kwargs)

    def dag(self) -> list[dict]:
        return json.loads((self.out / 'dag.json').read_text())['nodes']

    def test_a_patch_is_verified_scored_and_remembered(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'good') + INTENT)
        self.on('reflection', """./evo-dag update-reflection --scenario fix-off-by-one --cause true \
            --root-cause "gave up" --explanation "the note" --prevention-or-next "keep it" >/dev/null
        ./evo-dag update-reflection --scenario config-option-feature --cause stochastic \
            --root-cause luck --explanation "not touched" >/dev/null
        """)
        report = self.saddle('--rounds', '1')
        self.assertEqual(self.sessions(), ['diagnosis-patch', 'reflection'])
        root, node = self.dag()
        self.assertEqual(root['dev']['passes'], 0)
        self.assertEqual((node['verdict'], node['base'], node['dev']['passes']), ('improved', 0, 1))
        self.assertEqual(node['intent']['patch_type'], 'implementation-fix')
        found = node['reflections']
        self.assertEqual((found['fix-off-by-one']['status'], found['fix-off-by-one']['cause']), ('fixed', 'true'))
        # Dev: start and candidate; the batch of two: before and after.
        self.assertEqual(report['task_runs'], 1 + 1 + 2 + 2)
        self.assertTrue((self.out / 'best' / 'recover').is_file())
        self.assertEqual(report['final_check']['wins'], 1)
        self.assertFalse((self.tmp / 'leaks').exists(), 'no session sees dev or final tasks')
        lessons = self.ask('show', 'lessons')
        self.assertIn('gave up -> the note -> keep it', lessons)
        self.assertNotIn('luck', lessons)

    def ask(self, *args: str) -> str:
        """evo-dag over the search's own graph."""
        evo = self.tmp / 'evo'
        shutil.rmtree(evo, ignore_errors=True)
        evo.mkdir()
        shutil.copy(self.out / 'dag.json', evo)
        shutil.copytree(self.out / 'candidates', evo / 'candidates')
        done = subprocess.run([sys.executable, str(ROOT / 'scripts' / 'harness_evodag.py'), '--dir', str(evo), *args],
                              capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def test_a_patch_that_fixes_nothing_never_reaches_the_dev_tasks(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless') + INTENT)
        report = self.saddle('--rounds', '1')
        node = self.dag()[1]
        self.assertEqual((node['verdict'], node['dev']), ('not improved', None))
        self.assertEqual(node['reflections']['fix-off-by-one']['status'], 'still_failing')
        self.assertFalse((self.out / 'dev' / 'C1.json').exists())
        self.assertIsNone(report['best_harness'])
        self.assertIn('+echo \'{"note":"useless"}\'', self.ask('show', 'edge', '0', '1'))
        for args in (['summary'], ['show', 'history'], ['show', 'node', 'C1'], ['show', 'scenario', 'fix-off-by-one'],
                     ['show', 'lineage'], ['show', 'current-batch']):
            self.assertTrue(self.ask(*args).strip(), args)

    def test_evolution_builds_the_next_base_and_steering_follows_capability(self) -> None:
        self.on('diagnosis-patch', 'grep -o "This is the [a-z]* phase" "$FAKE_DIR/prompt" >/dev/null 2>&1\n'
                + 'printf "%s" "$*" | grep -o "This is the [a-z]* phase" >> "$FAKE_DIR/phases"\n'
                + HOOK.replace('WORD', 'useless$(ls evo/candidates | wc -l)') + INTENT)
        self.on('evolution', HOOK.replace('WORD', 'merged')
                + './evo-dag update-selection --base 0 --cherry-pick 1 --reason "best of both" >/dev/null\n')
        self.saddle('--rounds', '2')
        self.assertEqual(self.sessions(), ['diagnosis-patch', 'reflection', 'evolution', 'diagnosis-patch', 'reflection'])
        node = self.dag()[2]
        self.assertEqual((node['base'], node['cherry_pick']), (0, [1]))
        self.assertEqual((self.tmp / 'phases').read_text().split('\n')[:2],
                         ['This is the capability phase', 'This is the steering phase'])

    def test_a_batch_without_failures_is_not_patched_and_keeps_its_base(self) -> None:
        start = self.tmp / 'start'
        start.mkdir()
        (start / 'recover').write_text('#!/bin/sh\ncat >/dev/null\n# good\n')
        (start / 'recover').chmod(0o755)
        report = self.saddle('--rounds', '2', '--start', str(start))
        self.assertEqual([entry['verdict'] for entry in report['rounds']], ['nothing to fix'] * 2)
        self.assertEqual(self.sessions(), [])

    def test_a_broken_patch_is_recorded_and_not_run(self) -> None:
        self.on('diagnosis-patch', "printf '#!/bin/sh\\necho nope\\n' > candidate/hint; chmod +x candidate/hint\n")
        self.saddle('--rounds', '1')
        node = self.dag()[1]
        self.assertEqual(node['verdict'], 'invalid')
        self.assertIn('other than JSON', node['reason'])
        self.assertEqual(self.sessions(), ['diagnosis-patch'])

    def test_the_budget_ends_the_search_before_it_is_overrun(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless$(date +%N)'))
        report = self.saddle('--rounds', '9', '--budget', '10')
        self.assertLessEqual(report['task_runs'], 10)
        self.assertGreaterEqual(len(report['rounds']), 1)

    def test_the_diagnosis_compares_attempts_only_when_asked(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless') + 'ls runs >> "$FAKE_DIR/listed"\n')
        for args, told in ((('--repeat', '2'), False), (('--repeat', '2', '--self-consistency'), True)):
            self.saddle('--rounds', '1', *args)
            self.assertEqual('first diverge' in (self.tmp / 'prompts').read_text(), told)
            shutil.rmtree(self.out)
        self.assertIn('Every task ran 2 times', (self.tmp / 'prompts').read_text())
        self.assertIn('fix-off-by-one-2.md', (self.tmp / 'listed').read_text())
        self.saddle('--self-consistency', code=2)
        self.run_method('rounds', '--repeat', '2', '--self-consistency', code=2)

    def test_it_needs_dev_tasks(self) -> None:
        self.run_method('autosaddler', code=2)

    def test_the_best_so_far_survives_an_outage(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'good') + INTENT)
        # Enough for the start and the first iteration, not for the final check.
        os.environ['FAKE_LIMIT'] = '6'
        self.addCleanup(os.environ.pop, 'FAKE_LIMIT', None)
        with self.assertRaises(SystemExit):
            self.saddle('--rounds', '1')
        self.assertTrue((self.out / 'best' / 'recover').is_file())
        self.assertEqual(json.loads((self.out / 'report.json').read_text())['best']['passes'], 1)

    def test_each_epoch_covers_every_task_once(self) -> None:
        saddler = sys.modules['harness_autosaddler']
        draws = saddler.batches(list('abcde'), 2, random.Random(1))
        epochs = [sum((next(draws) for _ in range(3)), []) for _ in range(2)]
        for epoch in epochs:
            self.assertEqual(sorted(epoch), list('abcde'))


class ActiveSaddlerTest(SearchCase):
    EXTRACT = """for file in failed/*.md; do
        ./evo-dag update-symptom --run "$(basename "$file" .md)" --check "wrong" --behavior "gives up" --step 0 >/dev/null
    done
    ls evo/dag.json >/dev/null; grep -q '"patterns"' evo/dag.json && echo seen >> "$FAKE_DIR/extract-saw-patterns"
    """
    NORMALIZE = """names=$(ls failed | sed 's/[.]md$//' | paste -sd,)
    ./evo-dag update-pattern --symptoms "$names" --pattern P1 >/dev/null 2>&1 ||
        ./evo-dag update-pattern --symptoms "$names" --name "gives up early" --description "stops after an error" >/dev/null
    """

    def saddle(self, *args: str, **kwargs) -> dict:
        return self.run_method('activesaddler', '--holdout', DEV, *args, **kwargs)

    def patterns(self) -> list[dict]:
        return json.loads((self.out / 'patterns.json').read_text())['patterns']

    def scripted(self, word: str = 'good') -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', word) + INTENT)
        self.on('extract', self.EXTRACT)
        self.on('normalize', self.NORMALIZE)

    def test_a_pattern_is_found_pulled_resolved_and_passing_tasks_return(self) -> None:
        self.scripted()
        report = self.saddle('--rounds', '4')
        rounds = report['rounds']
        self.assertEqual([entry['action'] for entry in rounds], ['draw', 'pull', 'draw', 'draw'])
        self.assertEqual([entry['verdict'] for entry in rounds], ['improved'] + ['nothing to fix'] * 3)
        self.assertEqual([entry['passed_tasks_returned'] for entry in rounds], [False, False, True, True])
        self.assertEqual((rounds[1]['pattern'], rounds[1]['probabilities']), ('P1', {'P1': 1.0}))
        for entry in rounds:
            self.assertEqual(sorted(entry['batch']), sorted(TRAIN))
        pattern, = self.patterns()
        self.assertEqual((pattern['name'], sorted(pattern['tasks']), pattern['status'], pattern['visits'], pattern['created']),
                         ('gives up early', sorted(TRAIN), 'resolved', 1, 1))
        self.assertEqual(pattern['evidence'][0]['step'], 0)
        self.assertEqual(report['best']['passes'], 1)
        # A passing batch gets no session at all, and no second run.
        self.assertEqual(self.sessions(), ['diagnosis-patch', 'reflection', 'extract', 'normalize', 'evolution'])
        self.assertEqual(report['task_runs'], (1 + 2 + 2 + 1) + 2 + 2 + 2)
        self.assertFalse((self.tmp / 'extract-saw-patterns').exists())

    def test_no_session_sees_dev_or_final_tasks_or_a_dev_score(self) -> None:
        self.scripted('good$(ls evo/candidates | wc -l)')
        self.on('evolution', HOOK.replace('WORD', 'bad') + './evo-dag summary >> "$FAKE_DIR/prompts"\n'
                './evo-dag show history >> "$FAKE_DIR/prompts"\n')
        self.on('explore', './evo-dag update-decision --action pull --reason x >/dev/null\n')
        self.saddle('--rounds', '4', '--active-batch-size', '1')
        self.assertIn('explore', self.sessions())
        self.assertFalse((self.tmp / 'leaks').exists())
        self.assertNotRegex((self.tmp / 'prompts').read_text(), r'dev (\d|pending|score)')
        graphs = list(self.out.glob('iteration-*/*/evo/dag.json'))
        self.assertGreater(len(graphs), 6)
        for path in graphs:
            for node in json.loads(path.read_text())['nodes']:
                self.assertNotIn('dev', node, path)
        # run_engineer hides the directory two above a session's.
        for path in graphs:
            self.assertEqual(path.parents[3], self.out)
        self.assertIn('dev', json.loads((self.out / 'dag.json').read_text())['nodes'][0])

    def test_junk_from_every_session_uses_the_fallbacks(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless$(date +%N)'))
        junk = """python3 -c 'import json; json.dump(dict.fromkeys(
            ["symptoms", "patterns", "ratings", "decision", "selection", "intent", "reflections"], [[1], None]), open("evo/session.json", "w"))'
        """
        for session in ('extract', 'normalize', 'score', 'explore', 'evolution', 'reflection'):
            self.on(session, junk)
        report = self.saddle('--rounds', '3', '--active-batch-size', '1')
        self.assertEqual([(entry['action'], entry['how']) for entry in report['rounds']],
                         [('draw', 'forced'), ('draw', 'fallback'), ('pull', 'forced')])
        self.assertEqual(report['rounds'][2]['probabilities'], {'P1': 0.5, 'P2': 0.5})
        self.assertFalse(report['rounds'][2]['rated'])
        self.assertEqual(sorted(p['name'] for p in self.patterns()), sorted(f'failures of {task}' for task in TRAIN))
        # Not JSON, and nested past what Python reads.
        for text in ('nonsense', '[' * 200_000):
            shutil.rmtree(self.out)
            (self.tmp / 'junk').write_text(text)
            for session in ('extract', 'explore', 'evolution'):
                self.on(session, 'cp "$FAKE_DIR/junk" evo/session.json\n')
            self.assertEqual(len(self.saddle('--rounds', '2', '--active-batch-size', '1')['rounds']), 2)

    def test_links_in_a_harness_are_not_followed(self) -> None:
        secret = self.tmp / 'secret'
        secret.write_text('hidden')
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless') + f'ln -s {secret} candidate/x; mkfifo candidate/y\n')
        self.on('evolution', f'rm -rf candidate; ln -s {self.tmp} candidate\n')
        self.saddle('--rounds', '2')
        self.assertEqual([path.name for path in (self.out / 'candidates' / 'C1').iterdir()], ['recover'])

    def test_the_same_seed_makes_the_same_choices(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless$(ls evo/candidates | wc -l)'))
        choices = []
        for _ in range(2):
            report = self.saddle('--rounds', '5', '--active-batch-size', '1', '--seed', '7')
            choices.append([{key: value for key, value in entry.items() if key != 'minutes'} for entry in report['rounds']])
            shutil.rmtree(self.out)
        self.assertEqual(*choices)
        self.assertEqual(len(choices[0]), 5)

    def test_the_budget_is_never_exceeded(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'useless$(date +%N)'))
        for budget in (2, 4, 7, 11):
            (self.tmp / 'runs').unlink(missing_ok=True)
            report = self.saddle('--rounds', '9', '--budget', str(budget))
            ran = len((self.tmp / 'runs').read_text().split())
            self.assertEqual(report['task_runs'], ran)
            self.assertLessEqual(ran, budget)
            self.assertIn('budget', report['ended'])
            shutil.rmtree(self.out)
        self.saddle('--budget', '1', '--repeat', '2', code=2)

    def test_it_stops_when_nothing_is_left_to_choose(self) -> None:
        self.scripted('useless')
        self.on('normalize', self.NORMALIZE.replace('--name', '--not-fixable --name'))
        report = self.saddle('--rounds', '5')
        self.assertEqual(len(report['rounds']), 1)
        self.assertIn('no open pattern', report['ended'])


class HarnessFlowTest(SearchCase):
    def test_a_refinement_joins_the_tree_and_wins(self) -> None:
        self.on('refinement', HOOK.replace('WORD', 'good$(ls archive | wc -l)')
                + 'test -f library/README.md && test -f TREE.md && echo ok >> "$FAKE_DIR/seen"\n')
        report = self.run_method('harnessflow', '--rounds', '2')
        tree = json.loads((self.out / 'tree.json').read_text())
        self.assertEqual([node['score']['passes'] for node in tree], [0, 3, 3])
        self.assertEqual(sum(node['children'] for node in tree), 2)
        # Of equals the first is kept.
        self.assertEqual(report['rounds'][0]['verdict'], 'best so far')
        self.assertEqual(report['rounds'][1]['verdict'], 'in the tree')
        self.assertIn('good1', (self.out / 'best' / 'recover').read_text())
        self.assertEqual((self.tmp / 'seen').read_text().split(), ['ok', 'ok'])
        archive = self.out / 'attempt-2' / 'engineer' / 'archive' / 'node-1'
        self.assertIn('+echo', (archive / 'changes.diff').read_text())
        self.assertEqual(len(list((archive / 'runs').iterdir())), 3)
        self.assertEqual(report['final_check']['wins'], 1)
        for path in (self.out / 'attempt-2').rglob('*'):
            if path.is_file():
                self.assertNotIn(FINAL, path.read_text(), path)

    def test_a_refinement_that_times_out_is_judged_without_its_cache_files(self) -> None:
        self.on('refinement', HOOK.replace('WORD', 'good') + 'mkdir candidate/__pycache__; echo x > candidate/__pycache__/a.pyc; exec sleep 30\n')
        report = self.run_method('harnessflow', '--rounds', '1', '--engineer-timeout', '2')
        self.assertIn('timed out', report['rounds'][0]['note'])
        self.assertEqual(report['best']['passes'], 3)
        self.assertEqual([path.name for path in (self.out / 'best').iterdir()], ['recover'])

    def test_an_unusable_candidate_costs_an_attempt_and_is_no_node(self) -> None:
        self.on('refinement', "printf '#!/bin/sh\\necho nope\\n' > candidate/hint; chmod +x candidate/hint\n")
        report = self.run_method('harnessflow', '--rounds', '2')
        self.assertEqual([entry['verdict'] for entry in report['rounds']], ['invalid'] * 2)
        tree = json.loads((self.out / 'tree.json').read_text())
        self.assertEqual([(node['id'], node['children']) for node in tree], [(0, 0)])
        self.assertIn('other than JSON', (self.out / 'attempt-2' / 'engineer' / 'TREE.md').read_text())

    def test_it_takes_no_holdout(self) -> None:
        self.run_method('harnessflow', '--holdout', DEV, code=2)

    def node(self, number: int, passes: int, children: int = 0) -> dict:
        return {'id': number, 'children': children, 'score': {'passes': passes, 'runs': 100}}

    def test_the_policy_is_the_papers(self) -> None:
        flow = sys.modules['harness_flow']
        nodes = [self.node(0, 50, 3), self.node(1, 60)]
        chances = {node['id']: chance for node, chance in flow.policy(nodes, 5, 0.35, 1)}
        tau = (0.5 * 0.5 / 100) ** 0.5  # the larger of the two standard errors
        good = 2.718281828 ** (-0.1 / tau)
        self.assertAlmostEqual(chances[0], 0.65 * good / (1 + good) + 0.35 * 0.25 / 1.25, places=5)
        self.assertAlmostEqual(sum(chances.values()), 1)
        # Only the K best can be chosen; ties go to the older node.
        self.assertEqual([node['id'] for node, _ in flow.policy([self.node(n, 50) for n in range(7)], 5, 0.35, 1)],
                         [0, 1, 2, 3, 4])
        # Nothing to estimate the noise from.
        self.assertEqual(flow.temperature([self.node(0, 100), self.node(1, 0)]), 0.08)


class LibraryTest(unittest.TestCase):
    def setUp(self) -> None:
        self.work = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.work, True)
        self.harness = self.work / 'harness'
        shutil.copytree(LIBRARY, self.harness, ignore=shutil.ignore_patterns('__pycache__'))
        self.project = self.work / 'project'
        self.project.mkdir()

    def hook(self, name: str, body: str) -> None:
        (self.harness / name).write_text('#!/usr/bin/env python3\n' + body)
        (self.harness / name).chmod(0o755)

    def call(self, stage: str, **event) -> dict:
        done = subprocess.run([str(self.harness / stage)], input=json.dumps({'stage': stage, 'cwd': str(self.project), **event}),
                              capture_output=True, text=True, env={**os.environ, 'TMPDIR': str(self.work)})
        self.assertEqual(done.returncode, 0, done.stderr)
        return json.loads(done.stdout) if done.stdout.strip() else {}

    def test_the_readmes_hook_works_and_every_module_is_listed(self) -> None:
        readme = (LIBRARY / 'README.md').read_text()
        listed = set(re.findall(r'^\| `(\w+\.py)`', readme, re.M))
        self.assertEqual(listed, {path.name for path in LIBRARY.glob('*.py')})
        body = re.search(r'```python\n#!.*?\n(.*?)```', readme, re.S)[1]
        self.hook('recover', body)
        event = {'tool': 'bash', 'input': {'command': 'foo'}, 'output': 'foo: command not found', 'is_error': True}
        self.assertIn('not installed', self.call('recover', **event)['note'])
        self.assertEqual(self.call('recover', **{**event, 'output': 'fine', 'is_error': False}), {})

    def test_the_readmes_pre_stop_asks_for_a_retest_after_a_change(self) -> None:
        bodies = re.findall(r'```python\n#!.*?\n(.*?)```', (LIBRARY / 'README.md').read_text(), re.S)
        self.hook('recover', bodies[0])
        self.hook('pre_stop', bodies[1])
        done = {'last_message': 'done', 'holds': 0}
        edit = {'tool': 'edit_file', 'input': {'path': 'a.py'}, 'output': 'ok', 'is_error': False}
        test = {'tool': 'bash', 'input': {'command': 'python3 -m unittest'}, 'output': 'OK', 'is_error': False}
        self.assertEqual(self.call('pre_stop', **done), {})
        self.call('recover', **edit)
        answer = self.call('pre_stop', **done)
        self.assertEqual(answer['decision'], 'hold')
        self.assertIn('a.py', answer['reason'])
        self.assertEqual(self.call('pre_stop', **{**done, 'holds': 1}), {}, 'asked once')
        self.call('recover', **{**test, 'is_error': True})
        self.assertEqual(self.call('pre_stop', **done)['decision'], 'hold', 'a failed run is no test')
        self.call('recover', **test)
        self.assertEqual(self.call('pre_stop', **done), {})

    def test_state_is_shared_between_hooks_and_reset_each_turn(self) -> None:
        self.hook('init_context', '''
from context import file_map, render
from hookio import answer, read_event
from requests import items, missing_files
from skills import EXAMPLES
from state import turn_state
event = read_event()
with turn_state(event, fresh=True):
    pass
prompt = event["prompt"]
answer(context=render([("Asked for", "\\n".join(items(prompt))), ("To create", ", ".join(missing_files(prompt, event["cwd"]))),
                       *EXAMPLES.matching(prompt), ("Files", file_map(event["cwd"]))]))
''')
        self.hook('recover', '''
from evidence import record
from hookio import read_event
from memory import note
from state import turn_state
event = read_event()
with turn_state(event) as state:
    record(state, event)
    note(state, "last", "ran " + event["tool"])
''')
        self.hook('check_action', '''
from evidence import unchecked_text, was_read
from hookio import deny, read_event
from state import turn_state
from tools import missing_arguments
from verification import hold_once
event = read_event()
with turn_state(event) as state:
    reason = None
    if missing_arguments(event["tool"], event["input"]):
        reason = "arguments are missing"
    elif event["tool"] == "edit_file" and not was_read(state, event):
        reason = hold_once(state, event["input"]["path"], "Read the file first.")
    elif "commit" in str(event["input"].get("command")):
        reason = unchecked_text(state)
if reason:
    deny(reason)
''')
        self.hook('hint', '''
from budget import reminder
from hookio import answer, read_event
from memory import notes_text
from state import turn_state
event = read_event()
with turn_state(event) as state:
    text = reminder(state, event)
    notes = notes_text(state)
answer(hint=text and text + "\\n" + notes)
''')
        (self.project / 'a.py').write_text('x = 1\n')
        context = self.call('init_context', prompt='Fix the bug in a.py. Write the result to out.json.')['context']
        for part in ('Write the result to out.json.', 'To create:\nout.json', 'Reproduce it first', 'a.py'):
            self.assertIn(part, context)
        edit = {'tool': 'edit_file', 'input': {'path': 'a.py', 'old_string': 'x', 'new_string': 'y'}}
        commit = {'tool': 'bash', 'input': {'command': 'git commit -am x'}}
        self.assertEqual(self.call('check_action', tool='edit_file', input={'path': 'a.py'})['decision'], 'deny')
        self.assertIn('Read the file first', self.call('check_action', **edit)['reason'])
        self.assertEqual(self.call('check_action', **edit), {}, 'held only once')
        self.call('recover', **edit, output='ok', is_error=False)
        self.assertIn('a.py', self.call('check_action', **commit)['reason'])
        self.call('recover', tool='bash', input={'command': 'python3 -m unittest'}, output='OK', is_error=False)
        self.assertEqual(self.call('check_action', **commit), {})
        self.assertEqual(self.call('hint', request=3), {})
        self.assertIn('ran bash', self.call('hint', request=30)['hint'])
        self.assertEqual(self.call('hint', request=31), {}, 'each reminder once')
        self.call('init_context', prompt='')
        self.assertIn('Read the file first', self.call('check_action', **edit)['reason'], 'a new turn')

    def test_repeated_calls_are_recognized(self) -> None:
        actions = load('actions', LIBRARY / 'actions.py')
        log = actions.AttemptLog({})
        event = {'tool': 'bash', 'input': {'command': 'make  all', 'description': 'a'}, 'output': 'no', 'is_error': True}
        log.record(event)
        self.assertEqual(log.record({**event, 'input': {'command': 'make all'}})['failed'], 2)
        self.assertEqual(log.of('bash', {'command': 'make all'})['same'], 2)
        self.assertEqual(log.record({**event, 'is_error': False, 'output': 'ok'})['failed'], 0)


if __name__ == '__main__':
    unittest.main()
