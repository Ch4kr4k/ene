"""--strict, --max-task-tokens and --max-diff-bytes of
scripts/optimize-harness.py."""

from __future__ import annotations

import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace

from tests.test_harness_search import DEV, HOOK, INTENT, ROOT, SearchCase, load

sys.path.insert(0, str(ROOT / 'scripts'))
import harness_strict as strict  # noqa: E402

STAGES = ('init_context', 'hint', 'check_action', 'recover', 'pre_stop')


def run(task: str, passed: bool, attempt: int = 1, **more) -> dict:
    return {'task': task, 'attempt': attempt, 'passed': passed, 'seconds': 1, 'tool_calls': 1,
            'input_tokens': 5, 'output_tokens': 5, **more}


class StrictTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def harness(self, name: str, files: dict[str, str]) -> Path:
        for path, text in files.items():
            (self.tmp / name / path).parent.mkdir(parents=True, exist_ok=True)
            (self.tmp / name / path).write_text(text)
        return self.tmp / name

    def test_an_edit_counts_as_used_only_if_it_acted(self) -> None:
        base = self.harness('base', {'hint': 'import advice', 'advice.py': 'a', 'recover': 'r'})
        both = {'harness_answers': {'hint': 1, 'recover': 2}}
        quiet = [run('a', True, harness_answers={}, harness_skills={})]
        acted = lambda **answers: [run('a', True, harness_answers=answers)]
        new = self.harness('new-hook', {'hint': 'import advice', 'advice.py': 'a', 'recover': 'r', 'pre_stop': 'p'})
        self.assertIn('no changed hook', strict.unused(STAGES, base, new, [run('a', True, **both)], quiet))
        self.assertIsNone(strict.unused(STAGES, base, new, acted(pre_stop=1), quiet))
        helper = self.harness('helper', {'hint': 'import advice', 'advice.py': 'b', 'recover': 'r'})
        self.assertIsNone(strict.unused(STAGES, base, helper, acted(hint=1), quiet))
        self.assertIsNotNone(strict.unused(STAGES, base, helper, acted(recover=1), quiet), 'recover does not use it')
        silenced = self.harness('silenced', {'hint': 'import advice', 'advice.py': 'a', 'recover': 'nothing'})
        self.assertIsNone(strict.unused(STAGES, base, silenced, quiet, acted(recover=3)), 'an edit that stops a hook')
        skill = self.harness('skill', {'hint': 'import advice', 'advice.py': 'a', 'recover': 'r', 'skills/retest/SKILL.md': 's'})
        self.assertIsNotNone(strict.unused(STAGES, base, skill, [run('a', True, harness_skills={'other': 1})], quiet))
        self.assertIsNone(strict.unused(STAGES, base, skill, [run('a', True, harness_skills={'retest': 1})], quiet))
        self.assertIsNone(strict.unused(STAGES, None, new, acted(pre_stop=1), quiet), 'from no harness')

    def test_two_tasks_have_to_gain_but_a_cheaper_harness_need_not(self) -> None:
        optimizer = load('optimize_harness', ROOT / 'scripts' / 'optimize-harness.py')
        base, new = self.harness('base', {'hint': 'a'}), self.harness('new', {'hint': 'b'})
        opts = SimpleNamespace(strict=True)
        used = {'harness_answers': {'hint': 1}}
        old = [run(task, False, attempt) for task in 'ab' for attempt in (1, 2, 3)]

        def judge(better: str, **changes) -> dict:
            return optimizer.judge(SimpleNamespace(**{**vars(opts), **changes}), base, new,
                                   [run(r['task'], r['task'] in better, r['attempt'], **used) for r in old], old, ())

        self.assertFalse(judge('a')['accepted'])
        self.assertIn('only 1 task', judge('a')['reason'])
        self.assertTrue(judge('a', strict=False)['accepted'])
        self.assertTrue(judge('ab')['accepted'])
        old = [run(task, True, seconds=10) for task in 'abc']
        cheap = [run(task, True, **used, seconds=1) for task in 'abc']
        self.assertTrue(optimizer.judge(opts, base, new, cheap, old, ())['accepted'])

    def test_three_lost_tasks_end_it_after_one_repeat(self) -> None:
        optimizer = load('optimize_harness', ROOT / 'scripts' / 'optimize-harness.py')
        tasks = [{'name': name} for name in 'abcd']
        calls = []

        def suite(args, chosen):
            calls.extend((args.harness, task['name']) for task in chosen for _ in range(args.repeat))
            fails = {'/bad': 'abc', '/fair': 'ab'}.get(args.harness, '')
            return [run(task['name'], task['name'] not in fails, attempt)
                    for task in chosen for attempt in range(1, args.repeat + 1)]

        optimizer.EVALS = SimpleNamespace(run_suite=suite, is_invalid=lambda result: False,
                                          summarize=lambda results: [], write_results=lambda *args, **kwargs: None)
        opts = SimpleNamespace(strict=True, repeat=3, max_task_tokens=None, ene='', model='', timeout=1, sandbox=False, jobs=1)
        sides = {name: (Path(f'/{name}'), self.tmp / 'x.json') for name in ('best', 'bad', 'fair')}
        found = optimizer.evaluate_sides(opts, tasks, sides)
        self.assertEqual({name: len(runs) for name, runs in found.items()}, {'best': 12, 'bad': 4, 'fair': 12})
        self.assertEqual(len(calls), 28)
        found = optimizer.evaluate_sides(opts, tasks, {name: sides[name] for name in ('best', 'bad')})
        self.assertEqual({name: len(runs) for name, runs in found.items()}, {'best': 4, 'bad': 4})
        best = found['best']
        self.assertEqual(len(optimizer.evaluate(opts, tasks, Path('/bad'), self.tmp / 'x.json', best)), 4)
        results = optimizer.evaluate(opts, tasks, Path('/fair'), self.tmp / 'x.json', best)
        self.assertEqual(sorted({r['attempt'] for r in results}), [1, 2, 3])
        opts.strict = False
        self.assertEqual(len(optimizer.evaluate(opts, tasks, Path('/bad'), self.tmp / 'x.json', best)), 12)

    def test_against_saved_runs_gains_make_up_for_losses(self) -> None:
        old = [run(task, task in 'abc') for task in 'abcd']
        new = [run(task, task == 'd') for task in 'abcd']
        self.assertIn('3 tasks', strict.lost_early(new, old))
        self.assertIsNone(strict.lost_early(new, old, saved=True))

    def test_the_harness_log_is_read_for_what_acted(self) -> None:
        evals = load('run_evals', ROOT / 'scripts' / 'run-evals.py')
        for answer in (None, {}, {'decision': 'allow'}, {'hint': ' '}, 'text', {'decision': 'allow', 'reason': 'x'}):
            self.assertFalse(evals.acts(answer), answer)
        for answer in ({'hint': 'x'}, {'decision': 'deny'}, {'decision': 'hold', 'reason': 'x'}):
            self.assertTrue(evals.acts(answer), answer)


# A hook the runs never see act: this fake ene writes no harness log.
class StrictSearchTest(SearchCase):
    def test_every_method_turns_an_unused_edit_down(self) -> None:
        for session in ('diagnosis-patch', 'refinement'):
            self.on(session, HOOK.replace('WORD', 'good') + (INTENT if session == 'diagnosis-patch' else ''))
        fake = self.fake.read_text()
        logging = fake.replace("echo run >>", """[ -z "$ENE_HARNESS_LOG" ] || echo '{"stage":"recover","answer":{"note":"good"}}' >> "$ENE_HARNESS_LOG"
echo run >>""")
        for method, args in (('autosaddler', ('--holdout', DEV, '--batch-size', '2')),
                             ('activesaddler', ('--holdout', DEV)), ('harnessflow', ())):
            for text, accepted in ((fake, False), (logging, True)):
                with self.subTest(method=method, acted=accepted):
                    self.fake.write_text(text)
                    shutil.rmtree(self.tmp / 'out', True)
                    report = self.run_method(method, '--rounds', '1', '--strict', *args)
                    self.assertEqual((self.out / 'best').is_dir(), accepted, report['rounds'])
                    if not accepted:
                        self.assertIn('no changed hook', json.dumps(report['rounds']))

    def test_limits_on_the_diff_and_the_tokens(self) -> None:
        self.on('diagnosis-patch', HOOK.replace('WORD', 'good') + INTENT)
        args = ('--holdout', DEV, '--batch-size', '2', '--rounds', '1')
        report = self.run_method('autosaddler', *args, '--max-diff-bytes', '20')
        self.assertIn('--max-diff-bytes 20', report['rounds'][0]['reason'])
        self.assertIn('more than 20 bytes', (self.tmp / 'prompts').read_text())
        shutil.rmtree(self.out)
        # Every fake run uses two tokens.
        report = self.run_method('autosaddler', *args, '--max-task-tokens', '1')
        self.assertEqual(report['rounds'][0]['verdict'], 'not improved')
        run = json.loads((self.out / 'iteration-1' / 'after.json').read_text())['results'][0]
        self.assertTrue(run['over_tokens'])
        self.assertIn('used 2 tokens', run['check_output'])
        shutil.rmtree(self.out)
        self.assertEqual(self.run_method('autosaddler', *args, '--max-task-tokens', '2')['rounds'][0]['verdict'], 'improved')
        shutil.rmtree(self.out)
        self.run_method('autosaddler', *args, '--max-diff-bytes', '0', code=2)


if __name__ == '__main__':
    unittest.main()
