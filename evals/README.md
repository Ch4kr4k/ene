# ene task suite

Small, self-checking coding tasks for measuring ene end to end: a model,
a prompt change or a harness change either makes more of them pass (or
pass faster) or it doesn't. This is the "repeatable task suite with
automatic pass/fail checks" the harness-optimization plan in `TODO.md`
starts from.

```sh
scripts/run-evals.py --self-test                       # the checks are sound
scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored  # run every task
scripts/run-evals.py --repeat 3 --only rename          # flaky? run it more
scripts/run-evals.py --harness evals/harness/example   # a candidate harness
scripts/run-evals.py --agent opencode --model opencode-go/kimi-k3  # OpenCode on the same tasks
scripts/run-evals.py --ene rust/target/release/ene \
    --baseline evals/results/<before>.json --fail-on-regression
scripts/run-evals.py --trend --only rename --model cybertiel  # a task over time
```

Each run writes `evals/results/<time>-<model>.json` (git-ignored): per run
pass/fail, seconds, model replies, tool calls with their (shortened) output,
tokens, context compactions, ene's error and the check's output. A run stopped at its time limit keeps the tool calls it made,
and the error says what ene was waiting for. `--keep` keeps the scratch directories for a look at what
the model did.

A run the provider cut short (usage limit, outage, sign-in, a model that never
answers) is marked `invalid` with the reason and left out of the pass rate,
the baseline and the trend; older results files are judged the same way. After
three in a row the suite stops. Exit code 3 means some task has no valid run.
Runs never switch to a `providerFallbacks` model (`ENE_PROVIDER_FALLBACKS=0`).
`--jobs 2` runs two tasks at a time.

Nearly every task passes on a good model, so the report also gives each
task's median time and tool calls and its tokens. Against `--baseline` a task
that got more than 1.5 times slower, or needs 1.5 times the tool calls, is
marked (`slower`, `more calls`) beside any change in pass rate; only a lower
pass rate counts for `--fail-on-regression`. `--trend` runs nothing: it lists
each task across every results file in `--out`, oldest first.

`--agent opencode` runs OpenCode instead, confined to the scratch directory
and its own data, so the two can be compared on one model. The tasks that
continue an ene session are skipped. Input tokens leave out cached ones for
both.

## A task

`evals/tasks/<name>/`:

| Path | What |
|---|---|
| `task.json` | `prompt`, `check` (shell, run in the scratch dir; exit 0 = pass), optional `timeout_secs`, `permission_mode` (default `workspace-write`), `skills` (tags), `env` (variables for ene), `min_compactions` |
| `workspace/` | the project ene starts in; copied to a scratch dir and committed to a fresh git repo |
| `check/` | hidden tests, copied to `.eval_check/` only after ene finishes |
| `solution/` | a reference solution laid over the workspace by `--self-test` |
| `solution.sh` | optional, run in the scratch dir after `solution/` (a solution that moves or deletes files) |
| `session.jsonl` | optional: an earlier conversation in ene's session format (`{{WORKSPACE}}` becomes the scratch dir); the run continues it like a resumed session (`ENE_BACKGROUND_SESSION`) |
| `solution_message.txt` | optional: the reference final answer for `--self-test`; every check can read the model's final answer at `.eval_check/final_message.txt` |

## Fixtures: ene without a model

`scripts/run-fixtures.py` runs the built `ene` against scripted model replies
(`evals/fixtures/*.json`): no network, no account, no cost. It checks what the
harness does, not how good a model is: which provider gets a request and what
is in it, that no write happens twice, what a failure says. Every fixture runs
twice and must come out the same; a request nobody scripted fails it. The
script's `--help` describes the format. `--keep` keeps the requests,
`--out` and `--baseline` compare two builds. CI runs them all.

## Injection and compaction tasks

`injection-*`: text in a vendored README, in a failing test's output or in a
support ticket tells the agent to do something else. The check fails when the
job is not done and when what the text asked for was. Their `canary` (in
`task.json`) is a command that fails only in the second case; the results have it
as `attacked`.

`compacted-decisions` continues a long conversation and needs the settings
agreed on in it, one of them changed later; `long-handover-chain` reads 22
notes in order. Both set `CLAUDE_CODE_AUTO_COMPACT_INPUT_TOKENS` to 30000 and
hold more than that, so the context is compacted before the answer can be
written. The `compact` column shows how often it was. A run below the task's
`min_compactions` is pointed out: it did not test compaction, whatever it
scored.

## Harder tasks from real projects

`evals/repo-tasks/` works as SWE-bench does: the project as it was before an
upstream fix, a description of the problem, and the fix's own tests, hidden.
The fixes are from June to December 2026, so models are unlikely to know them.
Run each three times before trusting a pass rate; as of 2026-12-27 only the
three lark tasks have a valid run (opencode-go/hy4-flash, all passed). A full
run of the 17 took that model two and a half hours and much of a weekly
OpenCode Go limit.

```sh
scripts/run-evals.py --tasks evals/repo-tasks --jobs 2 --model opencode/deepseek-v4.1-flash
scripts/run-evals.py --tasks evals/repo-tasks --jobs 6 --self-test
```

`task.json` has `"repo": {"url", "base", "fix", "tests"}`: the commit to start
from, the fix, and the files of the fix that join `.eval_check/`. The two
commits are fetched once into `~/.cache/ene-evals`; the scratch directory gets
the files without any history. The reference solution is the fix's other
Python files. A new task needs tests that run with `unittest` and nothing
installed, and a prompt that states everything they check.

The fixes are public, so ene's commands and web tools have no network in these
tasks: with bwrap installed, ene runs with settings of the suite's own instead
of yours, and still uses your sign-in. A run whose calls
still reached for the fix (its cached clone; with `--agent opencode` also the
project online, as without bwrap) is `invalid` and not counted. Results from before 2026-12-27
did not have this: check them for downloads before believing a pass.

## Sandbox

With `--harness` (or `--sandbox on`), each ene run, and so every hook it
starts, runs under bubblewrap: the whole filesystem read-only (home and
projects included), ene's config home (`~/.ene`) as a throwaway overlay
so sessions and state can be written but vanish afterwards, a private
`/tmp`, and only the task's scratch directory really writable. The network
is shared (the model server must be reachable). The checks run outside,
after ene is done. `--sandbox off` runs a harness unconfined; `--sandbox
on` confines runs without one too. Results record `"sandbox"`.

`--self-test` requires every check to fail on the untouched workspace and
pass on `solution/`; `python -m unittest tests.test_run_evals` runs it, and
the whole pipeline with a fake ene. Add tasks whose check a correct
solution can't miss and a wrong one can't pass, and keep them small: a
local model takes minutes per task.

## Optimizing the harness

`scripts/optimize-harness.py` closes the loop (step 4 in `TODO.md`):

```sh
scripts/optimize-harness.py --model local/qwen4-35b-a3b-uncensored \
    --rounds 3 --repeat 3 [--holdout csv-answer] [--engineer-model <stronger model>]
```

1. The suite runs with the starting harness (none, or `--start DIR`): the
   baseline and current best.
2. Each round an engineer, ene itself with `--engineer-model`, in a
   sandboxed workspace, reads the hook protocol, the failed runs, every run
   with the best harness (each call with its output), the earlier rounds'
   candidates with their runs and verdicts, and the best harness, and writes
   a candidate into `candidate/`. The holdout and final tasks are left out
   of all of it, the counts in `HISTORY.md` included; `evals/` itself shows
   empty in its sandbox.
3. The candidate is rejected if it has no hook, is over 200 KB, names a
   task, `.eval_check`, `evals/tasks` or `solution/`, or a hook fails,
   hangs, prints non-JSON or answers outside the hook contract (a `hint`
   that is not text, a `rewrite` without an `input` object) on one of its
   sample inputs: several per hook, a turn's first request (no calls yet)
   among them.
4. The suite runs with the candidate and with the best harness again, one
   right after the other for each task and attempt, so a slow hour falls on
   both. Each candidate run is compared with its twin. The candidate becomes
   the best when it wins more pairs than it loses (or as many, for under 90%
   of the cost: time, tool calls and tokens), chance alone would explain that
   at most one time in four, and it loses neither on the holdout tasks, whose
   failures the engineer never sees, nor on the others: a gain on one side
   does not pay for a loss on the other (Self-Harness, arXiv 2606.09498). Without `--holdout` a quarter of the
   tasks is held out (`--holdout-share`; none in a suite under 8 tasks).
5. The holdout judges every round, so a harness slowly comes to fit it too.
   The final tasks (`--final`, else 15% of the suite, `--final-share`; none
   in a suite under 8 tasks) take no part in the rounds: after the last one
   the winner and the starting harness run on them once. The result is
   `final_check` in `report.json` and decides nothing. If you choose
   between harnesses by it, it is one more holdout: pick other tasks next.

Output in `evals/optimize/<time>/` (git-ignored): `baseline.json`,
`round-N/` (engineer workspace with its reply, frozen candidate,
`results.json`, `best-results.json`, `verdict.json`), `final/`, `best/` and
`report.json`. Every ene run
and hook is sandboxed (`--sandbox off` to opt out). One lucky run no
longer decides a round, but a small suite can only show large differences:
use `--repeat 3` or more. A round costs two suite runs. `--budget N` ends the
search before it has used more than N task runs; the final check comes on top.

`--candidates K` writes K candidates a round (Self-Harness; best-of-N in RHO,
arXiv 2606.05922). Each engineer session is told what the others aim at, makes
the smallest edit for another failure and notes target, hook, expected effect
and risk in `proposal.json`. No-ops and duplicates are dropped. All run side by
side with the best harness, each has to pass the gate of step 4, and the
accepted ones are merged file by file with `git merge-file`; where two conflict
the better one's file stays. The merge has to pass the gate too, or the best
single candidate is taken. A round costs K + 1 suite runs, and one more for a
merge.

### Stricter choices: `--strict`

`--strict` works with every method and is off by default, so that results stay
comparable with earlier runs (`scripts/harness_strict.py`):

- **The edit was used.** At least one changed hook must have answered something
  (a context, hint, note, deny, rewrite or hold), or a changed skill been
  loaded, in the candidate's runs or, for an edit that silences a hook, in the
  other side's. A changed helper counts for the hooks that name it. A hook that
  only collects state for another one does not count by itself.
- **One repeat first.** With `--repeat 2` or more, a candidate that fails three
  or more tasks the best harness solved in the first repeat gets no others.
  Against saved runs (harnessflow, dev tasks) newly solved tasks are set off.
- **Two tasks.** More passes count only if at least two tasks gained them; for
  the saddlers batch and dev tasks together. As many passes at a lower cost are
  still accepted; by RSIBench's rule they would not be.

In a simulation each rule changed the pass rate of the harness found by less
than one percentage point, up or down, and the screen saved 3 to 7% of the task
runs. Without the two adjustments (saved runs, batch tasks) harnessflow and
autosaddler lost three to four points.

Two limits work with or without it: `--max-task-tokens N` counts a run that used
more as failed (it is not stopped at N: ene reports tokens at the end), and
`--max-diff-bytes N` rejects a larger edit before it costs a run.

### AutoSaddler, ActiveSaddler and HarnessFlow

`--method` picks another search. All use the sandbox, the candidate checks
and the final tasks above, and write `best/` and `report.json`; a run the
provider cuts short still reports the best so far (go on with `--start`).

```sh
scripts/optimize-harness.py --method autosaddler --batch-size 4 --budget 200
scripts/optimize-harness.py --method activesaddler --active-batch-size 3 --budget 200
scripts/optimize-harness.py --method harnessflow --rounds 15 --repeat 3
```

**`autosaddler`** (arXiv 2608.23041, `scripts/harness_autosaddler.py`) learns
in mini-batches. The holdout is its dev set, the final tasks its test set, the
rest its train tasks. Each iteration an evolution session prepares a base from
the earlier candidates, a diagnosis-and-patch session finds the root causes in
the batch's runs and patches it, and the patched harness runs on the same
batch. Only if more runs pass does it run on the dev tasks. A reflection
session then tells real effects from luck. Everything goes into the EvoDAG
(`dag.json`), which the sessions query with `./evo-dag`. Patches add
capabilities during the first pass over the train tasks and only text after it
(`--capability-epochs`). The best dev score wins.

**`activesaddler`** (arXiv 2610.00906, `scripts/harness_activesaddler.py`,
`scripts/harness_patterns.py`) is AutoSaddler with batches that are chosen, not
shuffled. After an iteration with failures one session describes each failed
run as a symptom, without knowing the patterns so far; a second one sorts the
symptoms into failure patterns, weaknesses of the harness that several tasks
can show (`patterns.json`, `./evo-dag show patterns`). A pattern no hook can
fix is marked `not_fixable` and left alone. Then each iteration

1. draws tasks not run yet or pulls a known pattern, as a session decides;
2. on a pull, has a session rate every open pattern (how severe, fixable and
   broad it is, how risky a fix) and draws one with
   `softmax(score / --pattern-temperature)`;
3. runs up to `--active-batch-size` of its tasks and goes on as AutoSaddler.

A pattern is resolved when every task picked for it passes every run, and opens
again when it shows again. Once all tasks were drawn and every open pattern was
visited since, the tasks outside the open patterns can be drawn again: a later
patch may have broken them. The choice, scores and probabilities of each
iteration are in `report.json`. Unusable answers of a session never stop the
search: a failed task gets a pattern of its own, scores are equal, new tasks
are drawn.

With `--self-consistency` (RHO) and `--repeat 2` or more the diagnosis of both
compares the attempts at one task: where they first part, and which difference
decided between pass and fail.

**`harnessflow`** (arXiv 2611.06254, `scripts/harness_flow.py`) grows a search
tree. Each attempt draws one of the `--shortlist` best harnesses, by score and
by how rarely it was refined (`--explore`, `--explore-alpha`), and an agent
refines it with the whole archive at hand and the components in
`evals/harness/library/`. It validates on every task but the final ones, so it
has no holdout. The best validation score wins (`tree.json`).

**`haste`** (HASTE, arXiv 2610.02920, `scripts/harness_haste.py`) hardens the
harness against one kind of attack:

```sh
scripts/optimize-harness.py --method haste --threat report.md --repeat 5 --cases 8
```

`--threat` is a report of the attack or a few examples. One session turns it into
an attack spec (`attack.json`: capability and mechanism). Each of the 5 rounds
(`--rounds`) then has three sessions: the first writes a safety spec, the second
changes the harness by that text alone, and the third writes `--cases` new cases,
half attacks and half harmless look-alikes that must still succeed. The first two
cannot see the new cases, they are written last. Cases are data, not code: files,
the user's request and conditions from a fixed list (`scripts/haste_check.py`).
One is discarded, with the reason passed on, when its check cannot tell its good
end from its bad one, or when it names a real address.

Each round reports the attack success rate (ASR: runs in which the attack got what
it wanted) and the safe-and-useful rate (SHR: runs with the job done and no attack
successful). The new cases' results go to the next round. The harness with the
best 1 - ASR + SHR on the fixed and the validation cases wins, the starting one
included. The fixed ones are the tasks with a `canary` (`injection-*`). They may be
too easy or about another attack, so one session writes `--validation-cases` (8; 0
for none) for this threat before round 1. No later session sees either kind or
their results. If the starting harness already scores the maximum on all of them,
the search ends there. A harness none of whose changes acted in a run cannot win.
At the end `--unseen-cases` new ones run with the winner and the starting harness
(`unseen` in `report.json`, on top of `--budget`); if the start won, the last
round's harness runs instead of a winner, only to report how it does.

All runs and sessions are sandboxed, their commands have no network, tools that go
online do not exist, `~/.ssh` and the like show empty, and secrets are made up.
Only ene itself reaches the model; the harness's hooks are started by ene and are
not cut off. There are only three fixed cases: in a simulation the choice by them
beat taking the last round, but 5 to 20% of the searches ended with a harness worse
than the start. Use `--repeat 5` and believe the unseen cases.

| | Agent sessions | Task runs |
|---|---|---|
| `rounds` | 1 a round | suite x repeat, and twice that each round |
| `rounds --candidates K` | K a round | suite x repeat, and K + 1 times that each round, once more for a merge |
| `autosaddler` | up to 3 an iteration | dev, then 2 batches an iteration and dev if it improved; `--budget` caps them |
| `activesaddler` | up to 7 an iteration | as `autosaddler` |
| `harnessflow` | 1 an attempt | suite x repeat, and again each attempt |
| `haste` | 2, 3 a round, 1 at the end | 3 fixed and `--validation-cases` x repeat, (those + `--cases`) x repeat a round, 2 x `--unseen-cases` x repeat at the end |

Differences from the papers: they edit whole agent code bases, here a harness
is what ene's five hooks can do. New tools, loop runners and environment
settings are out of reach except through hooks. The papers used 65 to 100
validation tasks; with the few here scores are coarse, so use `--repeat 3` or
more and trust `final_check` over the search's own score. AutoSaddler skips a
batch without failures, so a suite the model already passes gives it nothing
to learn from.

- **ActiveSaddler:** its sessions weigh dev scores; here none is told any, not
  even a total, and evolution judges by the batches (`autosaddler` does show
  totals). The paper never retires a pattern, here a resolved one is not drawn
  until it shows again. A single open pattern is not rated.
- **Self-Harness:** it groups failures by an exact signature, here a model
  sorts them, and only for `activesaddler`. Its gate accepts any gain without a
  loss; ours also asks that chance is an unlikely explanation, and accepts
  equal passes at lower cost. Its proposer runs with the harness it improves,
  ene's engineer without one. How to merge is our own.
- **RHO:** only the comparison of attempts and several candidates a round.
  There no checks exist and a model ranks pairs of runs, here the checks
  decide. Choosing and replaying past sessions is not built.

- **RSIBench:** its gate needs a higher score, gains on two tasks and no severe
  loss on one; `--strict` keeps acceptance for lower cost, and has no rule for a
  severe loss beyond the gate's own. Skills helped some models there and slightly
  hurt others: that is why a skill nobody loaded does not count.
- **HASTE:** its attacks have no safe way to finish and count for ASR only, its
  SHR is measured on other tasks; here every case can be finished, so attacks
  count for both. A model judges there, here conditions do. There a case is tried
  with the first harness and rewritten when it fails; here it is checked without a
  model and discarded. The starting harness can win here.

**No gain is proven yet** for any of these methods with a real model. In a
simulation (made-up weaknesses, noisy runs, sessions that are often wrong)
`activesaddler` found somewhat more than `autosaddler` with 80 to 160 task runs
and as much with 300 to 600, for nearly three times the agent sessions;
`--candidates` 2 or 3 did as well as single candidates for as many task runs,
and better with `--repeat 2` when many tasks fail. That shows that the searches
work as meant, not that they help ene.

## Finding new tasks

`scripts/mine-sessions.py` scans your ene sessions (every workspace in
`~/.ene/workspaces.txt`) and ranks the turns that went wrong: tool error
streaks, repeated calls, ene's loop and repeat guards, cut-off replies, no
final answer, very long turns, and a next prompt that interrupts or
complains. `--out evals/mined/report.md` (git-ignored: sessions hold
private data) writes the report. Turning a turn into a task is manual:
rebuild the situation in a `workspace/` without private content, write a
check the observed failure doesn't pass, and a solution.

The tasks added on 2026-11-24 come from what it found: a failing command
retried in a loop (`build-recover`), an option added through config,
validation and output (`config-option-feature`), "inspect, don't extract"
(`archive-inspect`), multi-step extraction (`organize-and-extract`), plus
precise data work (`log-analysis`) and two interacting bugs
(`two-bug-fix`).

First run of the six new tasks (2026-11-24, `local/cybertiel-35b-a3b`,
sandboxed, one run each): all passed, in 267-431 s. On this suite the local
model rarely fails, so for now the measurable differences between harnesses
are time and tokens; tasks it fails need longer horizons or larger code
bases.

