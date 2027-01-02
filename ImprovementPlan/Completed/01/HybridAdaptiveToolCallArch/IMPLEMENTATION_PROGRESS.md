# Implementation progress · plan 01

Baseline revision: `d9c819c`. Plan: `Ene-Opus-5.6.md`, revision 2.

| Change | Status |
|---|---|
| 01 B01 billing | Done in plan 00 (`7a80077`) |
| 02 E01, O01, C01 | Done in plan 00; the `decision`, `helper_refused` and `mode` events are new |
| 03 T01 tools on demand | Done in plan 00 |
| 04 L01, V01 | Done in plan 00 |
| 05 N01 rules and observed network | Done: `runtime/src/strategy.rs` |
| 06 W01 read-only helpers | Done: `runtime/src/execution.rs`, on top of the sub-agents of plan 00 |
| 07 Parallel helpers, optional writes | Done: `orchestrated`, `workerWrites`, `MergeWorktree` |
| 08 Auto and overrides | Done: `auto`, `/mode`, `ENE_EXECUTION_MODE` |
| 09 S01, M01, H01 | Done in plan 00 (H01 never on a real board) |
| 10 Comparison, release notes | Scripted replies only; **real tasks not compared**, so no default changed |

Evidence for plan 00 is in `ImprovementPlan/Completed/00/IMPLEMENTATION_PROGRESS.md`.

## What was built

- `runtime/src/strategy.rs`: the sixteen numbers, the rules, the network, hysteresis.
  Pure. The weights are compiled in; no file of a project is read.
- `runtime/src/execution.rs`: the setting, what the task did, admission and limits of
  helpers. It is told of calls, replies and tokens by `TurnGuards` and the provider
  wrapper, and asked by `execute_agent_with_spawn`. The loop itself is unchanged.
- `/mode`, `/agents stop`, `execution` in `-p --output-format json` when a mode is set,
  optional `id`, `after`, `paths` in `TodoWrite` and `work_id` in `Agent` (offered only
  in a mode with helpers).

## Where it differs from the plan

- **No `execution` setting means no mode, not `direct`.** `direct` as the default
  would take away the sub-agents ene has today.
- Token limit 200,000, not 24,000: ene's tool definitions alone are about 7,000
  tokens a request, so three helpers would be stopped after about one request each.
  Tokens the provider read from its cache do not count. An estimate, not measured.
- No `autoProviderSwitch`, `allowBalanceByDefault` or `tools.discovery`: the settings
  `providerFallbacks` and `opencodeBalance` and the existing `ToolSearch` do this.
- No new network was trained. It would imitate rules that cost nothing.
- No lease file for restarts: helpers are threads and end with ene; their worktrees stay.
- The user's `execution` replaces a project's, so a project cannot loosen it.

## The plan's tests

| Asked for | Evidence |
|---|---|
| Golden parity (1e-6, 1e-4, 1e-5, class) | `the_network_matches_its_reference`: 6 + 21 cases |
| Rules equal to the teacher | `the_rules_match_the_teacher`: run once over 7,221 rows (validation, test, challenge of both packages), every score equal to six places. Without `ENE_STRATEGY_DATA` it checks nothing, as the data is not in the repository |
| Corrupt weights, bad or missing numbers | `damaged_weights_are_refused`, `what_cannot_be_measured_is_refused` |
| Swinging advice starts no spawn loop | `swinging_advice_changes_nothing` |
| Ten failing builds stay serial | `auto_goes_up_step_by_step_and_only_with_parts_to_hand_on` |
| Exhausted quota | `a_limit_ends_auto_at_once`; paid endpoints: B01 tests of plan 00 |
| Spawns at once for the last place | `helpers_asking_at_once_share_the_last_places` |
| Duplicate work, missing prerequisite, nesting, other provider | `a_helper_gets_a_part_once_and_in_order`, fixture `mode-coordinated-helper-only-reads` |
| Cycles, unknown prerequisites | `a_plan_that_cannot_be_followed_is_refused` |
| Overlapping writers | `writers_need_paths_of_their_own`; merges: plan 00's `MergeWorktree` tests |
| Token and call limits | `helpers_share_their_limits`, fixture `mode-tokens-are-shared` |
| Slow helper, denied permission | plan 00 fixtures `agent-that-stalls-is-stopped`, `agent-keeps-the-deny-rules` |
| Stale epoch | **Not covered**: messages to a helper have no revision. Nothing a helper does late reaches the project, as only the primary merges |

The token fixture first failed: a stopped helper could send one more request before
the stop was noticed. It is now held at the gate before each request.

## Comparison

Scripted replies, debug build, 15 runs each. This shows overhead, not benefit.

| `edit-and-check` | Median | Requests | Tool definitions |
|---|---|---|---|
| no mode | 0.13 s | 4 | 27,825 characters, as before the change |
| `direct` | 0.14 s | 4 | 25,541 |
| `auto` | 0.14 s | 4 | 28,180 |
| all tools in full (D1) | 0.17 s | 4 | 78,744 |

The network agreed with the rules on 7,099 of the 7,221 rows (98.3%).
D2, D3 on real tasks and D4 were not run: they need real requests.

## Checks

2407 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 37 of 37 fixtures; clippy
`-D warnings`, `scripts/fmt.sh --check`, docs check and `git diff --check` clean.
Skipped: live providers, a real screen, HawkScan (no API key).

## Risks and rollback

Unresolved risks are in `TODO.md`, "Left from improvement plan 01". To go back: `/mode off`
and leave `execution` out; that path is the one tested by the 33 older fixtures. To remove
it: revert the commit; a setting left behind is then reported as an unknown key. Tried:
turning it off. Not tried: the revert.

Next action: compare the modes on real tasks, once the user agrees to the requests.
