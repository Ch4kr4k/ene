"""--method rounds --candidates K: proposals, the gate for each, the merge.
End to end with the fake ene of test_harness_search."""

from __future__ import annotations

import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path

from tests.test_harness_search import DEV, FINAL, HOOK, ROOT, SearchCase

sys.path.insert(0, str(ROOT / 'scripts'))
import harness_candidates as candidates  # noqa: E402


class MergeTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def harness(self, name: str, **files: str) -> Path:
        folder = self.tmp / name
        folder.mkdir()
        for path, text in files.items():
            (folder / path).write_text(text)
            (folder / path).chmod(0o755)
        return folder

    def merged(self, base, *folders) -> dict:
        candidates.merge(base, folders, self.tmp / 'merged')
        return {path.name: path.read_text() for path in (self.tmp / 'merged').iterdir()}

    def test_edits_in_different_places_are_both_kept(self) -> None:
        lines = [f'line {n}\n' for n in range(9)]
        base = self.harness('base', hint=''.join(lines), old='x', both='x')
        one = self.harness('one', hint='ONE\n' + ''.join(lines[1:]), old='x', both='x', recover='r')
        two = self.harness('two', hint=''.join(lines[:-1]) + 'TWO\n', check_action='c')
        got = self.merged(base, one, two)
        self.assertEqual(got, {'hint': 'ONE\n' + ''.join(lines[1:-1]) + 'TWO\n', 'recover': 'r', 'check_action': 'c'})
        self.assertTrue((self.tmp / 'merged' / 'check_action').stat().st_mode & 0o100)

    def test_on_a_conflict_the_better_candidate_stays(self) -> None:
        base = self.harness('base', hint='a\n', gone='g\n')
        one, two = self.harness('one', hint='b\n'), self.harness('two', hint='c\n', gone='changed\n')
        self.assertEqual(self.merged(base, one, two), {'hint': 'b\n'})
        shutil.rmtree(self.tmp / 'merged')
        # Both wrote a hook that was not there.
        self.assertEqual(self.merged(None, two, one), {'hint': 'c\n', 'gone': 'changed\n'})

    def test_a_binary_file_is_a_conflict(self) -> None:
        self.assertEqual(candidates.merge_file(b'\0a', b'\0b', b'\0c'), b'\0a')

    def test_the_better_candidate_wins_more_or_costs_less(self) -> None:
        def entry(wins, losses, cost):
            return {'comparison': {'wins': wins, 'losses': losses, 'cost': cost}}
        entries = [entry(3, 1, 1.0), entry(3, 0, 1.2), entry(2, 0, 0.8), entry(4, 1, 1.1)]
        self.assertEqual(candidates.better_first(entries), [entries[3], entries[1], entries[2], entries[0]])

    def test_bad_proposals_are_left_out(self) -> None:
        path = self.tmp / 'proposal.json'
        self.assertEqual(candidates.read_proposal(path), {})
        for text in ('x', '[' * 200_000, '[1]', '{"target": 3, "hook": ["a"]}', 'NaN'):
            path.write_text(text)
            self.assertEqual(candidates.read_proposal(path), {}, text[:20])
        path.write_text('{"target": " t ", "risk": null, "other": "x"}')
        self.assertEqual(candidates.read_proposal(path), {'target': 't'})


class CandidatesTest(SearchCase):
    # The engineer of these rounds names no session.
    NUMBER = 'number=$(printf \'%s\' "$*" | sed -n \'s/^\\([0-9]*\\)[.] Choose one failure.*/\\1/p\')\n'

    def engineer(self, *scripts: str) -> None:
        body = ''.join(f'{number}) {script}\n;;\n' for number, script in enumerate(scripts, 1))
        text = self.fake.read_text().replace(
            '    [ -f "$FAKE_DIR/$session.sh" ]', f'    {self.NUMBER}case "$number" in\n{body}esac\n    [ -f "$FAKE_DIR/$session.sh" ]')
        self.fake.write_text(text)

    def play(self, count: int, *args: str, **kwargs) -> dict:
        return self.run_method('rounds', '--candidates', str(count), '--rounds', '1', *args, **kwargs)

    def test_accepted_candidates_are_merged_and_the_merge_is_run(self) -> None:
        proposal = """printf '{"target":"gives up","hook":"recover","effect":"goes on","risk":"none"}' > proposal.json\n"""
        self.engineer(HOOK.replace('WORD', 'good') + proposal,
                      HOOK.replace('WORD', 'good') + 'cp candidate/recover candidate/hint; sed -i s/note/hint/ candidate/hint\n')
        report = self.play(2, '--holdout', DEV, '--rounds', '2')
        entry = report['rounds'][0]
        self.assertEqual([one['verdict'] for one in entry['candidates']], ['accepted'] * 3)
        self.assertEqual((entry['chosen'], entry['candidates'][2]['of']), ('merged', ['candidate-1', 'candidate-2']))
        self.assertEqual(entry['candidates'][0]['proposal']['target'], 'gives up')
        self.assertEqual(entry['candidates'][0]['files'], ['recover'])
        self.assertEqual(sorted(path.name for path in (self.out / 'best').iterdir()), ['hint', 'recover'])
        self.assertIn('choose another one:\n- gives up', (self.tmp / 'prompts').read_text())
        # Three tasks: the baseline, the best harness with both, the merge.
        self.assertEqual(report['task_runs'], 3 + 3 * 3 + 3)
        # The second round: nothing new to try, and it sees the first.
        self.assertEqual([one['reason'] for one in report['rounds'][1]['candidates']], ['changes nothing'] * 2)
        history = (self.out / 'round-2' / 'engineer-1' / 'HISTORY.md').read_text()
        self.assertIn('round 1, candidate-1: accepted (2/2 passed)', history)
        self.assertIn('target: gives up', history)
        self.assertFalse((self.tmp / 'leaks').exists())
        for path in self.out.glob('round-*/engineer-*/**/*'):
            if path.is_file():
                self.assertNotIn(DEV, path.read_text(), path)
                self.assertNotIn(FINAL, path.read_text(), path)

    def test_no_ops_and_duplicates_are_not_run(self) -> None:
        self.engineer('true', HOOK.replace('WORD', 'useless'), HOOK.replace('WORD', 'useless'))
        report = self.play(3)
        self.assertEqual([one['reason'] for one in report['rounds'][0]['candidates']][::2],
                         ['changes nothing', 'the same as an earlier candidate'])
        self.assertEqual(report['rounds'][0]['verdict'], 'not better')
        self.assertIsNone(report['best_harness'])
        self.assertEqual(report['task_runs'], 3 + 6)

    def test_conflicting_candidates_leave_the_better_one(self) -> None:
        self.engineer(HOOK.replace('WORD', 'good one'), HOOK.replace('WORD', 'good two'))
        report = self.play(2)
        self.assertEqual([one['verdict'] for one in report['rounds'][0]['candidates']], ['accepted', 'accepted', 'dropped'])
        self.assertIn(report['rounds'][0]['chosen'], ('candidate-1', 'candidate-2'))
        self.assertEqual(report['task_runs'], 3 + 9)

    def test_a_merge_that_fails_leaves_the_best_single_candidate(self) -> None:
        # Together the two are too large.
        big = 'head -c 150000 /dev/zero | tr "\\\\0" x > candidate/FILE\n'
        self.engineer(*(HOOK.replace('WORD', 'good') + big.replace('FILE', name) for name in ('a', 'b')))
        report = self.play(2)
        entry = report['rounds'][0]
        self.assertEqual([one['verdict'] for one in entry['candidates']], ['accepted', 'accepted', 'rejected'])
        self.assertIn('larger than', entry['candidates'][2]['reason'])
        self.assertIn(entry['chosen'], ('candidate-1', 'candidate-2'))

    def test_the_budget_covers_every_run_before_the_final_check(self) -> None:
        self.engineer(HOOK.replace('WORD', 'good'), HOOK.replace('WORD', 'good') + 'echo x > candidate/more\n')
        for budget, verdicts in ((11, ['accepted', 'not run']), (14, ['accepted', 'accepted', 'not run'])):
            report = self.play(2, '--budget', str(budget))
            self.assertEqual([one['verdict'] for one in report['rounds'][0]['candidates']], verdicts)
            self.assertLessEqual(report['task_runs'], budget)
            self.assertEqual(report['rounds'][0]['chosen'], 'candidate-1')
            shutil.rmtree(self.out)
        self.play(1, '--budget', '2', code=2)
        self.run_method('harnessflow', '--candidates', '2', code=2)

    def test_one_candidate_is_the_plain_round(self) -> None:
        report = self.play(1)
        self.assertNotIn('candidates', report['rounds'][0])
        self.assertTrue((self.out / 'round-1' / 'engineer' / 'FAILURES.md').is_file())
        self.assertNotIn('proposal.json', (self.tmp / 'prompts').read_text())


if __name__ == '__main__':
    unittest.main()
