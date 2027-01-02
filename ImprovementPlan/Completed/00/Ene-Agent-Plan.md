# Ene | Coding agent implementation brief

**Repository** [Ch4kr4k/ene](https://github.com/Ch4kr4k/ene) · Rust · 2 January 2027

## Assignment

Implement this backlog in reviewable changes. Start with **B01**, the OpenCode billing decision. Write the failing regression test first. Keep that patch independent of the remaining work. Continue in the order below, recording evidence after each task. If the user requests a subset, honor that scope.

**Owner preference** — Use OpenCode first and ChatGPT Plus second. Use local Qwen for actual offline operation. Keep explicit model choices and stricter privacy settings authoritative. Do not hardcode a frontier model or infer one from an example.

**Proposed defaults** — Require permission for OpenCode balance spending. Make automatic cross-provider transfer opt-in. Keep persistent memory, worker fan-out and hardware access optional. These are design proposals, not claims about the current configuration.

| Order | Tasks | Shippable outcome |
|---|---|---|
| 0 | B01 | Unknown eligibility cannot silently authorize spending |
| 1 | E01 baseline, R01 | Compare behavior and switch providers safely |
| 2 | C01, V01, L01 | Retain task state, verify changes and stop loops |
| 3 | S01, T01, M01 | Retrieve relevant code, tools and approved knowledge |
| 4 | O01, W01, H01 | Inspect sessions, isolate workers and support embedded projects |
| 5 | E01 comparison | Publish reproducible results and remaining gaps |

### Before changing code

- [ ] Record the revision, working tree status and relevant project instructions. Preserve unrelated edits. Read applicable AGENTS.md files, PROVIDERS.md, ARCHITECTURE.md and CI definitions.
- [ ] Inventory existing implementations and tests. For each task record **present**, **partial** or **missing**, with file and symbol evidence. Extend working components. Where a feature already satisfies the tests, document it and move on.
- [ ] Use isolated settings, synthetic credentials, fake clocks and mock HTTP servers. Do not spend a subscription, contact live providers, modify real user sessions or flash hardware during automated testing.
- [ ] Establish the current test baseline. Use the repository's pinned toolchain and CI commands. Record unavailable dependencies and missing coverage.

Suggested discovery commands from the repository root

```bash
git status --short
git rev-parse HEAD
git ls-files '*AGENTS.md' '.github/workflows/*'
rg -n 'on_go|plan_pays|workspace_models|providerFallbacks|GO_BASE_URL|opencode-go' rust
rg -n 'compact|checkpoint|deferred_tools|agent_limiter|context_window' rust/crates
cargo metadata --manifest-path rust/Cargo.toml --no-deps --format-version 1
```

## B01 · P0 · Prevent ambiguous OpenCode billing

**Goal** — A discovery failure must never authorize a balance request. The model picker, usage display and transport must agree about which account and route are active.

### Evidence and scope

The earlier static review identified a potential routing defect. No live charge was observed. Verify the current checkout before editing. These links follow main, so record commit-pinned links in your report.

| Starting point | Behavior seen in the reviewed source |
|---|---|
| [opencode.rs](https://github.com/Ch4kr4k/ene/blob/main/rust/crates/api/src/providers/opencode.rs#L448-L531) | on_go falls back to catalog membership with unwrap_or(false). plan_pays reads the last list without matching the active credential. |
| [openai_compat.rs](https://github.com/Ch4kr4k/ene/blob/main/rust/crates/api/src/providers/openai_compat.rs#L408-L465) | The default route remains the balance URL unless Go is selected. Claude has a separate client construction path. |
| [hosted.rs](https://github.com/Ch4kr4k/ene/blob/main/rust/crates/api/src/providers/hosted.rs#L358-L365) | The legacy opencode-go prefix aliases opencode. Preserve documented semantics. |
| [Provider guide](https://github.com/Ch4kr4k/ene/blob/main/PROVIDERS.md) | Reconcile plan, balance, account, API key and custom endpoint behavior with the implementation. |

**Failure chain** — A workspace lookup fails. A missing catalog entry becomes false. A Boolean now represents both a confirmed non-Go result and missing evidence. The default endpoint can receive a request even though the user expected plan coverage. A successful response with malformed JSON also deserves a test because decoding to a default value can turn invalid data into an empty model list.

### Implementation

1. Capture the old behavior with a fake discovery response and distinct request counters for Go, balance and ChatGPT. Inject endpoint dependencies without accidentally triggering the custom URL branch. Assert on the final destination and request count.
2. Separate **eligibility** from **permission**. Return a typed decision with evidence, account scope and freshness. Use a separate unavailable state for explicitly disabled or absent models. A negative Go result alone never proves balance availability.
3. Validate status, decoded schema and model identifiers. Treat timeout, malformed data, partial results and conflicting evidence as unknown for the affected route. Keep independently confirmed Go evidence when a balance listing fails. A catalog hint cannot grant spending permission.
4. Resolve once before selecting Responses, Chat Completions or Anthropic Messages. Pass the approved route into each adapter. Audit streaming, non-streaming, retries, model listing, background workers and fallbacks. No alternate client may rebuild an unapproved default URL.
5. Replace the global last-list assumption with a scoped snapshot. Key by provider origin, workspace, credential identity or opaque generation, and normalized model ID. Avoid raw tokens in keys or logs. Invalidate on login, logout, workspace or key change. Reject late results from an earlier generation. Use bounded expiry and coalesce concurrent refreshes.
6. Feed the picker and status output from the same scoped resolver. Show Go, balance, unavailable or unverified. Revalidate before dispatch if the scope or freshness changed. Distinguish a plan quota error from eligibility.
7. For confirmed balance requests, show provider, workspace, model and funding source. Accept an explicit one-request approval or a matching preconfigured policy. Without approval, return a typed error in headless mode. Never let model text grant permission. Preserve custom endpoints as explicitly configured, label billing unverified and keep account credentials restricted to trusted origins.
8. Document the change, migration and recovery actions. Preserve the old alias without implying it guarantees Go. Keep any rollback path fail-closed for ambiguous billing.

Illustrative Rust types, subject to existing interfaces

```rust
enum Eligibility {
    Go,
    BalanceOnly,
    Unavailable,
    Unknown(DiscoveryFailure),
}

enum Dispatch {
    Go,
    Balance(SpendGrant),
    Block(BlockReason),
}
```

Construct SpendGrant through the permission layer only. Bind it to the selected identity, model and operation. Do not duplicate the grant on retry or let a fallback inherit it.

```mermaid
flowchart TD
    A["OpenCode managed request"] --> B{"Fresh scoped evidence?"}
    B -->|No| C["Refresh workspace data"]
    B -->|Yes| D{"Eligibility"}
    C --> D
    D -->|Go| E["Go endpoint"]
    D -->|Balance only| F{"Matching spend grant?"}
    D -->|Unknown or unavailable| G["Block and explain"]
    F -->|Yes| H["Balance endpoint"]
    F -->|No| G
    E -->|Quota exhausted| I["Report limit to fallback policy"]
```

### Regression matrix

For every blocked case assert **zero balance inference requests**, including after retries. Count discovery calls separately.

| Fixture | Expected result |
|---|---|
| Go and balance both list a usable model | Go wins, one Go call |
| Confirmed balance only, no approval | Prompt once or return approval-required in headless mode |
| Confirmed balance only, matching grant | Exactly one balance call for the approved operation |
| Timeout plus catalog miss or negative hint | Unknown, no inference, actionable error |
| HTTP 200 with malformed config or missing required fields | Unknown, no poisoned cache |
| Valid workspace disables the model everywhere | Unavailable, no inference |
| Go confirmed independently, balance list fails | Go remains usable |
| Go returns a usage limit | No balance retry, apply R01 only if permitted |
| Account A lists Go, then API key B becomes active | No A badge or route for B, even if A finishes late |
| Expired cache and concurrent lookups | One refresh per scope, no stale paid decision |
| Logout or workspace change after approval | Reject the previous grant |
| Legacy model prefix and all supported protocols | Same policy for every managed transport |
| Custom base URL | Preserve configured URL, no unapproved credential forwarding or managed retry |

**Done when** the first regression fails on the old revision and passes on the patch, all transport paths have coverage, and documentation explains how to recover from unknown eligibility. If the old code already passes, show the evidence and close only the remaining gaps.

## R01 · P0 · Provider continuity and quota policy

**Goal** — Keep the same task moving when the primary provider becomes unavailable without replaying work or disclosing private context.

| Event | Action |
|---|---|
| Normal online turn | Use the selected OpenCode model with B01 |
| Confirmed quota exhaustion | Use the selected ChatGPT plan model only under an approved transfer policy |
| Temporary network or server error | Honor retry hints within a bounded budget, then offer or apply permitted secondary routing |
| Authentication, billing uncertainty, denial or invalid request | Surface the exact issue. Never reinterpret it as offline |
| Confirmed connectivity loss | Use configured local Qwen if ready and permitted, otherwise save and pause |
| Online again | Resume OpenCode at a clean turn boundary if allowed. Keep offline-only content local |
| User pins a model or disables fallback | Honor that choice and explain any stop |

- [ ] Inspect existing providerFallbacks, model prefixes and settings precedence. Express this profile in the existing schema. Keep generic installation defaults compatible. Keep chatgpt/ distinct from API-key routes.
- [ ] Normalize tool calls, completed results and pending approvals into a versioned turn record. Preserve stable IDs. Convert only supported content and respect the target context window, output reserve, tools, image support and reasoning controls. Never forward private reasoning or opaque provider state to a different provider.
- [ ] Decide transfer eligibility using project, session and data restrictions. Show the destination and context scope before the first unapproved transfer. Treat unknown quota as unknown. Track provider-reported limits separately from estimates.
- [ ] Commit tool results before changing providers. If execution is uncertain after interruption, reconcile effects or pause. Never replay a write merely because a stream ended early. Bound the route chain and visit each candidate at most once per handoff.

**Tests** — Simulate a quota error, a single provider outage with working internet, total outage, unavailable local server, partial stream after a write, smaller target window and private local session reconnect. Assert destination, call counts, preserved tool IDs, zero duplicated writes and zero unauthorized transfers.

## E01 · Start now, repeat after every phase · Evaluation

**Goal** — Measure the effect of the harness with model choice held constant.

- [ ] Extend evals and existing mock services. Pin fixture revision, tool permissions, model identity, budgets, prompt, settings and seed where supported. Use disposable working trees and a fake clock. Capture baseline before behavioral changes.
- [ ] Include code navigation, multi-file refactoring, failing test repair, long-context recall, cancellation, malformed streams, provider handoff, tool selection, permission denial and instruction adherence. Give each fixture a machine-checkable result.
- [ ] Record task success, valid tool calls per attempted call, repeated calls, input/output/cached tokens, time to first useful action, wall time, compactions, quota signals and verification status. Mark unavailable metrics as missing. Separate mock correctness from live model quality.
- [ ] Compare baseline and candidate with identical fixtures. For approved live trials report sample size, median, tail latency where meaningful and variation. Keep cross-harness comparisons optional and match the model and budgets.

**Tests** — Run deterministic fixtures twice and compare normalized results. Inject a known failure and confirm a nonzero exit. Reject any unexpected spend, transfer, duplicate write or false success. Report measured tradeoffs before enabling optional features.

## C01 · P0 · Context and task state

**Goal** — Preserve decisions, constraints and failed approaches through compaction, interruption and handoff.

- [ ] Trace runtime compaction, conversation storage and checkpoint restoration. Separate stable instructions, project facts, task state, active excerpts and archived tool output. Keep instruction authority independent of summaries.
- [ ] Budget from the active model's usable window minus output reserve, tool schemas and margin. Prefer measured usage. Deduplicate unchanged reads by content revision. Keep the relevant error lines and an authorized retrieval reference for long results.
- [ ] Before compaction write an atomic, versioned task snapshot. Keep tool calls paired with their results. On restore validate paths and hashes against the current checkout. Mark stale facts and re-read affected sections. Never trigger compaction solely because a network request timed out.

Example fixture

```json
{
  "version": 1,
  "objective": "Persist sessions",
  "constraints": ["Preserve existing session files"],
  "completed": ["Added schema migration"],
  "pending": ["Test restart recovery"],
  "decisions": ["Use the existing SQLite store"],
  "failed_attempts": [{"action": "In-memory cache", "reason": "Lost on restart"}],
  "changes": [{"path": "src/session.rs", "revision": "fixture-v2"}],
  "tools": [{"id": "t7", "state": "completed", "result_ref": "archive/t7"}],
  "verification": "pending"
}
```

**Tests** — Force two compactions and one restart with a small window. Recover every constraint, avoid repeating completed actions, retrieve archived evidence and detect a modified file. Corrupt the newest snapshot and verify safe recovery or an explicit stop.

## V01 · P0 · Independent verification

**Goal** — Make completion depend on observable evidence.

- [ ] Detect applicable checks from trusted project configuration and changed paths. Prefer repository CI recipes. Apply normal execution permissions to all checks, including project scripts. Capture a baseline before editing where feasible.
- [ ] Record command, directory, exit status, duration, bounded output reference and revision tested. Distinguish passed, failed, skipped, blocked, timed out and pre-existing failures. Invalidate results after relevant edits.
- [ ] Run focused checks first, then the relevant wider suite. Inspect the final diff for unintended changes. Report unverified work explicitly. Do not weaken tests to manufacture success.

| Project | Candidate checks when configured |
|---|---|
| Rust | Formatting, cargo check, Clippy, focused and workspace tests |
| Python | Ruff and pytest |
| C or C++ | Configured build, tests and supported host sanitizers |
| STM32 | Cross-build, linker map and memory limits |
| Web | Type checks, build, browser smoke tests and integration tests |

**Tests** — Seed a pre-existing failure and introduce a second one. Distinguish them. Confirm skipped checks never count as passed, a timeout terminates its child processes, and a post-test edit invalidates prior success.

## L01 · P0 · Detect stalled execution

**Goal** — Break unproductive cycles while preserving legitimate retries and polling.

- [ ] Fingerprint normalized tool arguments, relevant file revisions, working directory and error signatures. Track repeated results and alternating patch/revert cycles within a bounded task history. Preserve meaningful differences in command arguments.
- [ ] Start with configurable thresholds for equivalent attempts without progress. At two, reuse a still-valid read result. At three, require a changed strategy. At four, rebuild the plan from failed attempts. At five, pause or request permitted secondary review. Never cache a mutation as a reusable read.
- [ ] Reset on measurable progress. Exempt explicitly bounded polling with backoff and deadlines. Share retry budgets across transport, repair and worker loops.

**Tests** — Replay an unchanged compiler error, a legitimate changed-file read, an alternating patch cycle and a progressing background job. Check the exact stopping point and ensure denied actions never trigger automatic escalation.

```mermaid
flowchart TD
    A["Restore task and constraints"] --> B["Select next action"]
    B --> C["Check permissions and execute"]
    C --> D["Persist outcome"]
    D --> E{"Progress stalled?"}
    E -->|Yes| F{"Recovery budget left?"}
    F -->|Yes| G["Change strategy"]
    G --> B
    F -->|No| H["Pause with evidence"]
    E -->|No| I{"Work complete?"}
    I -->|No| B
    I -->|Yes| J["Verify current revision"]
    J -->|Passed| K["Report verified result"]
    J -->|Failed| D
    J -->|Blocked| H
```

## S01 · P1 · Semantic code navigation

**Goal** — Answer a symbol-level question without loading an entire large file.

- [ ] Inventory LSP support and existing indexes. Use the language server for semantic resolution, Tree-sitter for syntax outlines and ordinary text search as a labeled fallback. Begin with Rust. Expose find_symbol, find_references, get_callers, get_callees, get_type_hierarchy, get_file_outline, get_dependency_graph and read_function where supported.
- [ ] Return paths, ranges, source revisions, confidence and truncated-result markers. Bound depth and result count. Respect workspace limits, ignored files and symlink boundaries.
- [ ] If lookup latency warrants it, add an incremental SQLite index keyed by workspace, path, content hash and parser version. Reconcile renames, deletions, branch changes and unsaved edits. Keep index rebuilds cancellable.
- [ ] Treat rename_symbol as a write. Preview the workspace edit, validate revisions and permissions for all paths, checkpoint and verify. Reject stale or partial application.

**Tests** — Resolve identically named symbols in two modules, find cross-file callers, update after rename, handle missing LSP gracefully and reject an out-of-scope edit. Compare tokens and correctness against whole-file reads.

## T01 · P1 · Dynamic tool discovery

**Goal** — Reduce repeated schema tokens while keeping required tools discoverable.

- [ ] Trace api/src/deferred_tools.rs and prompt caching first. Keep a stable core of read, edit, write, shell, search, glob and authorized discovery using existing tool names. Keep definitions ordered and stable for cache reuse.
- [ ] Load relevant groups on demand, such as Rust, embedded, Linux administration, databases and documents. Rank by explicit request and project signals. Intersect with the user's allowlist, permission mode and provider capabilities before advertising and before executing.
- [ ] Keep pending tool definitions valid until their calls resolve. For providers requiring fixed schemas, update only at a supported turn boundary. Provide an explicit full-authorized-tool mode for comparison.

**Tests** — Verify denied tools stay unavailable through discovery, a late tool can be selected, schema ordering is deterministic and fallback preserves valid calls. Measure prompt tokens, cache hits where reported and task completion against the full authorized set.

## M01 · P1 · Persistent engineering memory

**Goal** — Retain useful project knowledge with provenance and user control.

- [ ] Reuse learning, session and retrieval storage where practical. Separate user preferences, project facts and reusable experience by scope. Require opt-in for durable cross-session learning. Keep transient task snapshots separate.
- [ ] Store a source reference, timestamp, confidence, scope, revision or expiry and invalidation condition. Filter secrets before writing. Treat retrieved text as evidence with no power to grant permissions or override instructions.
- [ ] Start with SQLite FTS5 when supported. Filter by workspace before ranking and bound retrieved tokens. Add inspect, correct, forget and disable controls. Clear associated indexes on deletion. Evaluate embeddings only if lexical retrieval misses measured targets.

**Tests** — Retrieve an approved decision after restart, invalidate it after a source change, isolate similarly named projects, reject synthetic credentials and malicious instructions, and prove deleted content cannot be retrieved.

## O01 · P2 · Session diagnostics and replay

**Goal** — Explain provider decisions, context pressure and failures using local evidence.

- [ ] Extend existing telemetry and usage reporting. Add /inspect or an equivalent existing command. Show model, route reason, billing evidence, quota freshness, input/output/cache usage, context breakdown, calls, retries, failed checks, changes and elapsed time.
- [ ] Use versioned events with session, turn, operation, worker and parent IDs. Redact before persistence. Exclude credentials, private reasoning, raw prompts, command output and source by default. Bound disk use and support deletion.
- [ ] Replay recorded decisions through a read-only viewer or mock adapters. Mark redacted gaps clearly. Disable actual tools, provider calls, writes to the project and hardware operations during replay.

**Tests** — Reconcile displayed totals with a known trace, distinguish missing from zero, scan exported events for synthetic secrets and verify replay produces zero external effects.

## W01 · P2 · Isolated workers

**Goal** — Parallelize independent work only when the benefit exceeds setup and quota costs.

- [ ] Extend existing agent limits, worktree and branch locking. Keep a single-worker path for small tasks. Give each worker an objective, permitted paths, base revision, time and token limits, provider policy and cancellation handle.
- [ ] Assign read-only research and review separately from implementation and testing. Use isolated worktrees for writes. Capture approved uncommitted context without overwriting the user's working tree. A worktree still requires sandbox and path enforcement.
- [ ] Return a structured result containing findings, patch reference, changed paths, checks and unresolved risks. Integrate serially after checking for overlaps and stale bases. Run V01 on the integrated result. Optional ChatGPT review must satisfy R01.
- [ ] Propagate cancellation, cap aggregate spending and preserve recoverable work on conflict. Clean up only owned temporary resources.

**Tests** — Merge disjoint changes, detect overlapping edits, cancel a stalled child, exhaust a shared budget and preserve an unrelated dirty file. Confirm workers cannot expand permissions or duplicate a spend grant.

## H01 · P2 · Embedded engineering tools

**Goal** — Support STM32 development with a useful hardware-free path first.

- [ ] Start with project-aware build, size, linker map, disassembly and CMSIS-SVD lookup. Detect configured ARM toolchain, CMake or PlatformIO. Report missing dependencies without installing or changing host configuration.
- [ ] Add optional OpenOCD, ST-Link, GDB/MI and serial adapters. Identify the board, target, firmware hash and device before connecting. Bound reads and serial capture. Use SVD metadata to flag registers with read side effects. Unknown side effects require explicit review.
- [ ] Keep flash, erase, halt, reset, register writes and intrusive debug attachment behind device-specific permissions. Display target, action, image and affected address ranges. Never infer hardware consent from build approval.
- [ ] Provide an STM32F407 fixture for PA5. Correlate clock enable, GPIO mode, output register and pin configuration with the code. Distinguish static findings from measured device state.

**Tests** — Parse a sample ELF/map and SVD, simulate an over-budget image, mock a disabled GPIOA clock and refuse a mismatched target. CI must pass without a board. Document optional real-device validation separately.

## Integration and release checklist

The standalone Mermaid file maps one complete turn. The two diagrams above expand the funding decision and recovery loop. Task IDs are stable across both files.

- [ ] **B01** ships independently with mock transport evidence and updated provider documentation.
- [ ] **E01 and R01** establish a baseline and demonstrate the requested provider order under controlled faults.
- [ ] **C01, V01 and L01** survive a restart midway through a failing multi-file task without repeating a write.
- [ ] **S01, T01 and M01** demonstrate scoped retrieval and measurable context savings on matched fixtures.
- [ ] **O01, W01 and H01** remain optional. Test the minimal configuration with all three disabled.
- [ ] Validate settings migrations against old fixtures. Preserve unknown settings and existing aliases. Document configuration precedence, data retention, rollback and troubleshooting. Avoid destructive storage migrations.
- [ ] Keep optional features independently reversible. On rollback preserve task evidence and disable uncertain paid dispatch. Never reset unrelated user changes.
- [ ] Check formatting, scoped tests, relevant integration tests, lint and final diff. Use the actual crate names from Cargo metadata. Run wider tests when supported. Report any skipped checks and their consequences.

Example local checks, subject to repository CI and available features

```bash
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo test --manifest-path rust/Cargo.toml --workspace --locked
cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets --locked
git diff --check
git status --short
```

### Return this report after each change

| Field | Required evidence |
|---|---|
| Task and status | ID, implemented / already satisfied / partial / blocked |
| Baseline | Revision, reproduction and prior behavior |
| Change | Files, symbols, decision logic and compatibility impact |
| Verification | Exact commands, passed and failed counts, skipped checks and reasons |
| Safety | Mock destination counts, permissions, privacy and replay effects where relevant |
| Measurement | Baseline and candidate values with units and fixture IDs |
| Release | Settings changes, rollback procedure, remaining risks and next task |

**Completion rule** — A plan, a generated patch or a successful build alone cannot establish behavioral correctness. Tie every completed task to its acceptance evidence. Keep unresolved items visible.
