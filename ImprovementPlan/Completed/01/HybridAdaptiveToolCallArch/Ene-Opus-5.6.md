# Ene | Adaptive execution inside the infinity loop
**Implementation handoff for Opus 5.6** · Revision 2 · [Ch4kr4k/ene](https://github.com/Ch4kr4k/ene)

## Start here

Implement the following in small, independently testable changes. Preserve the existing primary agent loop. The primary owns the conversation, tools, steering, verification and final answer. At safe boundaries it may take advice from a small local classifier, request help, accept a result, or return to working alone. Ordinary turns must not require an extra model call.

**First deliverable** — Reproduce B01 using fake endpoints and fix it in isolation. Next establish a direct-mode benchmark, instrument the loop, then deliver tool discovery and the observer in shadow mode. Only activate workers after cancellation, permissions and write isolation pass. Keep a progress file with revision, task ID, implementation evidence, tests run, unresolved risks and the next action. Continue through unblocked tasks. Never claim that a proposed feature is already installed.

**Scope of this revision** — This replaces the earlier automatic provider handoff design. OpenCode is the preferred online choice. ChatGPT Plus is the manually selected alternative. Local Qwen is intended for offline use. Worker count is independent of provider selection. Leave explicit user configuration intact. Avoid binding the runtime to the two models used to prepare this project.

| Fixed requirement | Starting recommendation to measure |
|---|---|
| Ongoing primary loop, no new arbitrary iteration ceiling | Start direct, evaluate on meaningful state changes |
| One active model per session for this feature | Inherit the same model for children |
| No unapproved provider change, balance spend or transfer | No automatic provider switching in this profile |
| Preserve steering, cancellation, compaction and session resume | Start with one read-only assistant, maximum three concurrent children |
| Dynamic tools stay inside the permission boundary | Stable core plus a deferred catalog |
| Numeric strategy model has advisory authority only | Ship disabled or observing, enable auto after comparison |
| No historical session content in training by default | Use the supplied synthetic pack and isolated mock fixtures |

## 1 · Map the checkout

Read root, workspace and affected crate instructions before editing. The source pointers reflect a prior review of main. Locate the implementation by symbol at the revision you actually check out. Record where the outer user-turn loop ends and where the inner tool loop begins. Determine where an assistant message becomes durable and where tool results must be paired.

```bash
git status --short
git rev-parse HEAD
git ls-files '*AGENTS.md' '.github/workflows/*'
cargo metadata --manifest-path rust/Cargo.toml --no-deps --format-version 1
rg -n 'on_go|workspace_models|plan_pays|GO_BASE_URL|opencode-go|providerFallbacks' rust
rg -n 'deferred_tools|agent_limiter|child_wait|branch_lock|tool_use_id|compact|checkpoint|cancel' rust/crates
```

| Area | Inspect first | Decision to record |
|---|---|---|
| Providers | `rust/crates/api/src/providers/{opencode,openai_compat,hosted,chatgpt}.rs` | Account scope, route selection, request builders, pricing badge |
| Context | Runtime conversation, compact, context hints, session persistence | Atomic boundary for restoring a partial turn |
| Tool registry | API deferred tools, prompt cache, runtime permissions and MCP bridge | Existing names, schema lifetime and invocation checks |
| Workers | Agent limiter, child wait, background jobs, branch locking, worktrees | Existing limits, cancellation and ownership |
| Evaluation | `evals/`, tests, mock provider services, CI | Working baseline with synthetic credentials |
| Interface | CLI, TUI, engine and non-interactive surfaces | One shared implementation of mode settings and status |

Keep existing interfaces where they satisfy the contracts. Do not create a parallel runtime. Prefer a small pure Rust strategy module with no network, shell, async executor or ML dependency. Introduce a crate only if multiple consumers need it. Keep Python training outside the release binary.

## 2 · Architecture

```mermaid
flowchart TD
    A["User input or steering"] --> B["Primary infinity loop"]
    B --> C["Read committed observation"]
    C --> D["Rules or shadow MLP"]
    D --> E["Policy and resource checks"]
    E --> F["Build authorized tool set"]
    F --> G["One active provider"]
    G --> H{"Primary response"}
    H -->|Tools| I["Execute and journal results"]
    H -->|Helper request| J["Validate and schedule bounded work"]
    J --> I
    I --> B
    H -->|Candidate answer| K["Verify current revision"]
    K -->|Repair| B
    K -->|Ready| L["Report result and await input"]
    L --> A
```

The inference client still receives one ordinary message stream. Decisions are recorded on the turn. A recommendation may expose delegation tools. A concrete validated work order is required before a child starts. A classifier score cannot construct a task, resolve a permission, call a provider or complete a turn.

### Execution choices

| Requested mode | Meaning | Worker behavior |
|---|---|---|
| `direct` | Primary handles the entire task | None, ordinary parallel reads still allowed |
| `coordinated` | Primary retains implementation and requests bounded assistance | One helper at a time for a named question or check |
| `orchestrated` | Primary owns a small dependency graph and integration | Two or more ready independent units can run concurrently up to limits |
| `auto` | Select an eligible strategy at execution boundaries | Starts direct, may escalate or de-escalate |

Keep **requested mode**, **recommended strategy**, **allowed strategy** and **actual running workers** separate. Auto is a policy setting, never a fourth training label. A manual choice bypasses learned selection while keeping resource and permission checks. Explain a downgrade when an explicit request cannot be honored.

### Proposed configuration

Translate this illustrative fragment to the existing settings model. Do not overwrite user settings or silently enable new data collection.

```json
{
  "execution": {
    "mode": "direct",
    "advisor": "shadow",
    "maxConcurrentWorkers": 3,
    "maxTotalWorkersPerTask": 6,
    "maxChildDepth": 1,
    "childTimeoutSeconds": 180,
    "childMaxToolCalls": 16,
    "maxAggregateWorkerTokens": 24000,
    "workerWrites": false,
    "crossProviderWorkers": false,
    "autoProviderSwitch": false,
    "allowBalanceByDefault": false,
    "storeNumericExperience": false
  },
  "tools": {
    "discovery": "adaptive",
    "extraSchemaTokens": 2000
  }
}
```

Suggested controls are `/mode direct|coordinated|orchestrated|auto`, `/agents`, `/agents stop`, `/tools active`, `/inspect` and `/model`. Show actionable status in headless output too. Enforce user and workspace restrictions above all model-provided settings. Accept legacy configs. Use feature switches to isolate discovery, observation, worker writes and model activation. `advisor=shadow` never changes runtime decisions. In auto shadow runs, deterministic rules supply the live recommendation. In direct shadow runs, the primary stays direct.

## 3 · B01 | Resolve OpenCode funding before sending

**Observed risk** — In the previously inspected `opencode.rs`, discovery failure falls back to `catalog::lists_model(GO, id).unwrap_or(false)`. A missing answer can become false. In `openai_compat.rs` the default URL can then remain the balance endpoint. `plan_pays` also read the last model listing without checking the active credential. These are source-level findings. No real charge has been demonstrated.

1. Reproduce with a simulated workspace timeout and catalog miss. Substitute transports below URL selection so the test still enters managed routing. Count inference separately from discovery. Add a second test for a delayed account A response after a switch to key B.
2. Replace the Boolean at the managed dispatch boundary with `Go | BalanceOnly | Unavailable | Unknown(reason)`. Positive, fresh authorization and model availability are separate from an explicit spending grant. Missing Go evidence never establishes balance eligibility. Invalid success bodies, stale or contradictory evidence and partial discovery require explicit handling.
3. Key snapshots by origin, workspace, credential generation and normalized model. Never log or index raw tokens. Invalidate generations on identity changes. Coalesce refreshes and discard late results. The picker and request builder must consult the same scoped state. Show unknown distinctly from paid.
4. Resolve before selecting Chat Completions, Responses or Anthropic Messages. Apply to streams, ordinary calls, retries, compaction calls, workers and any existing fallback path. Bind grants to identity, operation, destination and amount or request limits. Atomically consume grants. An approval for one primary request never covers an extra child request.
5. Preserve custom endpoints and alias semantics. Display custom billing as unverified. Never send account credentials outside their trusted origin. For plan limits return the provider error with manual recovery options. A headless unapproved paid request must return a structured reason without prompting.
6. Test mocks only. Update PROVIDERS.md and explain migration for users who intentionally use balance. Preserve explicitly configured behavior outside this profile where safe.

```mermaid
flowchart TD
    A["Managed OpenCode operation"] --> B{"Fresh identity scoped evidence?"}
    B -->|No| C["Refresh once and validate"]
    B -->|Yes| D{"Eligibility"}
    C --> D
    D -->|Go| E["Use plan"]
    D -->|Balance only| F{"Matching spend grant?"}
    D -->|Unknown or disabled| G["Block with reason"]
    F -->|No| G
    F -->|Yes| H["Reserve grant and dispatch"]
    E -->|Quota reached| I["Pause and offer manual switch"]
```

| Fixture | Required assertion |
|---|---|
| Both plans support model | One Go inference, zero balance |
| Fresh balance-only plus approval | Exactly one approved request, reused grant denied |
| Discovery timeout and catalog miss, malformed HTTP 200, missing provider data | No unapproved paid request, unknown displayed |
| Disabled model | No inference, explicit unavailable result |
| Independent valid Go evidence, balance listing fails | Go remains usable |
| Go quota exhausted | No paid retry and no automatic transfer |
| Key change or logout during refresh | Stale badge, grant and response cannot affect new identity |
| Legacy prefix, Claude, streaming, child, custom origin | Applicable policy holds on every route |

**Exit** — Capture red and green tests for the original path or document proof that upstream already fixed it. Keep this patch independently releasable.

## 4 · O01 and C01 | Observe a continuous loop

Instrument the existing turn state machine. Emit events on task start, completed tool batch, verified progress, compaction, worker result, cancellation, mode change and verification. Snapshot only committed events. Avoid a timer or classification per streamed token. If an event is replayed after restart its ID must deduplicate it.

```rust
// Interface sketch. Adapt types and async boundaries to the checkout.
enum Strategy { Direct, Coordinated, Orchestrated }
enum Mode { Direct, Coordinated, Orchestrated, Auto }
struct Advice { scores: [f32; 3], preferred: Strategy }
trait Advisor {
    fn predict(&self, normalized: &[f32; 16]) -> Option<Advice>;
}
```

**Integrate at the top of the existing inference iteration**. Preserve pause, cancellation, permission and error branches exactly. The following describes ordering, not a replacement event loop.

```text
on committed boundary
    drain steering and cancellation before scheduling
    reconcile partial writes and child outcomes
    capture task revision, scope, available resources and features
    read requested mode and compute eligible strategies
    optionally score rules and shadow model without side effects
    apply manual choice or eligible auto recommendation
    keep or drain existing workers according to current plan
    expose authorized schemas and attach compact observations
    run existing provider and tool cycle
    journal results before next decision
    on candidate completion reconcile children and verify
    on genuine blockage persist state and explain what is needed
```

No arbitrary primary iteration cap. Bound individual retries, automatic repair cycles, worker resources and spending. A user interrupt preempts scheduling. A nonrecoverable failure pauses cleanly instead of cycling. Tool-only messages, queued steering, streaming and checkpoints must behave the same with the feature disabled.

### State to preserve

- Stable task and turn IDs, epoch for steering, base revision, owner of each change, requirements, completed steps, pending units, failed approaches, evidence references and verification revision.
- Active model, explicit provider restrictions, pending tool IDs, worker leases, cancellation state and budget reservations. Do not restore expired authorization. Reconcile uncertain side effects before retrying.
- Compact only after reserving output, system and tool space for the current model. Deduplicate unchanged reads. Archive large results with permissions and content revisions. Retain paired calls/results. Treat summaries and retrieved content as data with no authority over policy.
- A user-initiated model switch occurs at a clean boundary after resolving children. Preview permitted context transfer. Refit the destination window. Never forward provider-private reasoning, account secrets or restricted offline content. A dropped connection saves state and offers local execution.

**Test** — Force two compactions, disconnect just after an edit, restart and send new steering. Keep the edit exactly once, refuse a stale patch and preserve the user's new scope. A timeout alone must not trigger compaction.

## 5 · N01 | Numeric observer and neural advisor

The supplied pack contains `data/schema.json`, a synthetic teacher, split data and a CPU reference. Read **only the 16 named features** in schema index order. Task ID, scenario, step, scores, label and future outcomes are excluded. Natural-language input stays with the primary model. The network sees execution state, so it cannot infer task semantics from an unexamined prompt.

```mermaid
flowchart TD
    A["Committed numeric events"] --> B["Extract 16 features"]
    B --> C{"Valid snapshot?"}
    C -->|No| D["Conservative direct default"]
    C -->|Yes| E["Clip and normalize"]
    E --> F["Rust MLP"]
    E --> G["Deterministic teacher"]
    F --> H["Record shadow comparison"]
    G --> H
    G --> I["Initial auto recommendation"]
    F -.->|After promotion| I
    I --> J["Permissions and feasibility"]
    D --> J
```

Feature definitions and caps follow. For counts above a cap retain the raw value in the local observation, saturate the normalized input. Quota is the only nullable field.

| Index | Field | Cap | Measurement |
|---|---|---|---|
| 0 | `context_utilization` | 1 | Occupied input tokens / active usable input window after output reserve |
| 1 | `files_touched` | 64 | Distinct workspace paths successfully edited so far |
| 2 | `independent_subtasks` | 8 | Ready delegable units with distinct ownership and no unmet dependencies |
| 3 | `tool_calls` | 128 | Cumulative completed tool calls including failures |
| 4 | `repeated_calls` | 16 | Repeated equivalent calls without progress among last 16 completions |
| 5 | `compilation_failures` | 8 | Failed build attempts among last 16 tool completions |
| 6 | `error_recurrence` | 1 | Repeated error signatures / error events in last 16 completions, zero if none |
| 7 | `tokens_consumed` | 131072 | Cumulative input plus output tokens across task including workers |
| 8 | `remaining_quota` | 1 | Known remaining fraction of binding provider allowance, null when unavailable |
| 9 | `active_workers` | 3 | Running children at observation time, excluding primary |
| 10 | `dependency_depth` | 10 | Longest chain of remaining dependent work units, in edges |
| 11 | `execution_seconds` | 3600 | Elapsed active task seconds excluding pauses |
| 12 | `progress_rate` | 1 | Fraction of last 8 completions with new evidence, accepted edits or passed checks, zero if empty |
| 13 | `compactions` | 4 | Cumulative context compactions |
| 14 | `verification_failures` | 8 | Failed verification runs in last 16 completions, including failed builds |
| 15 | `estimated_complexity` | 1 | 0.45*min(planned_units/10,1)+0.35*min(modules/6,1)+0.20*min(required_checks/5,1) |

For each feature compute `min(raw / cap, 1)`, then cast to FP32. Map unknown quota to −1. Reject missing fields, negative raw values, non-finite values, invalid fractions and unsupported schema versions. An unobserved progress window means zero, not a failure. Derive complexity from an approved task plan or the primary's existing structured plan. If there is no plan, start direct with one provisional unit, one module, zero checks and zero delegable units. Re-evaluate when evidence arrives. Never parse a second prompt solely to populate features.

### Rust inference contract

| Layer | Weight array | Bias | Activation |
|---|---|---|---|
| Input to hidden 1 | `w1[32][16]` | `b1[32]` | ReLU |
| Hidden 1 to hidden 2 | `w2[16][32]` | `b2[16]` | ReLU |
| Hidden 2 to classes | `w3[3][16]` | `b3[3]` | Linear then stable softmax |

Use row-major output-by-input indexing. Sum bias plus dot product. Subtract the maximum logit before exponentiation. Class order is direct, coordinated, orchestrated. The 1,123 FP32 parameters occupy 4,492 bytes as raw floats. JSON and runtime buffers take additional space. Validate shapes, numeric bounds, class order, schema, file size and finite outputs before accepting a model. Load a trusted local version once, outside inference. Reject untrusted repository-provided weights. On error stay on rules or direct and record the reason once.

**Required parity test** — Decode `reference/golden.json` from raw fields. Match normalized vectors within 1e-6, logits within 1e-4, probabilities within 1e-5 and predicted classes exactly. Match `generate.py::teacher` independently for deterministic auto. Use FP64 and nearest-even rounding to six decimals for teacher scores, breaking ties in listed order. Preserve `shadow_only=true` in the supplied weights. Never interpret softmax as calibrated success probability.

### Transition policy

1. Snapshot allowed workers, remaining task budget, provider availability and trusted work ownership. Direct is always the baseline strategy when inference is authorized. A blocked provider still blocks direct inference.
2. Require at least one ready delegable unit for coordinated work and two independent units for parallel dispatch. Subtract busy slots and budget reservations before admission. Missing quota is no evidence of headroom. Respect explicit token ceilings even when provider usage is delayed. Never infer permission from context pressure.
3. In auto, use deterministic rules first. A provisional hysteresis rule requires the same higher recommendation at two consecutive meaningful boundaries. If neural advice is eventually promoted, also require a top-two probability gap of 0.20 as a starting threshold. Tune on validation data. Do not apply this probability threshold to teacher utility scores.
4. Escalate by one level per safe boundary. Do not start duplicate children for work already leased. Downgrade after two lower recommendations or immediately stop admitting work on a hard restriction. Let already authorized useful work drain unless cancelled or invalidated. Active children need not count as ready units.
5. Manual override takes precedence. On `/mode direct` halt new admissions, reconcile or cancel active children, report their state and stay direct. Stagnation may prompt a revised plan. It cannot confer extra permissions.

**Test** — Oscillating recommendations never create a spawn loop. A serial task with ten failing builds stays serial until independent work actually exists. An exhausted quota never selects a paid endpoint. Corrupt or missing weights cannot interrupt the primary.


## 6 · W01 | Bounded assistance and optional parallel work

Reuse existing child tools when available. The following are capability names. Do not duplicate tools already exposed under different names.

| Capability | Input | Result and invariant |
|---|---|---|
| `AgentSpawn` | Work ID, purpose, allowed scope, dependencies, acceptance conditions, requested budget | Existing or new lease ID, idempotent per task epoch and work ID |
| `AgentStatus` | Lease ID or task | Running state and consumed budget, bounded output |
| `AgentWait` | Lease IDs, deadline | Completion event, timeout or user interruption, no busy polling |
| `AgentMessage` | Lease ID and revised instructions | Acknowledged epoch, no expanded permissions |
| `AgentCancel` | Lease ID and reason | Idempotent stop, cleanup and reservation reconciliation |
| `AgentCollect` | Lease ID and result revision | Structured evidence, patch, checks and unresolved risks, apply at most once |

### Scheduling and integration

```mermaid
flowchart TD
    A["Primary proposes work units"] --> B{"Valid acyclic dependencies?"}
    B -->|No| C["Repair plan in primary"]
    B -->|Yes| D["Find ready units and ownership"]
    D --> E{"Reserve quota and worker slot?"}
    E -->|No| F["Continue direct or wait"]
    E -->|Yes| G["Isolated bounded child"]
    G --> H{"Same scope and base revision?"}
    H -->|No| I["Quarantine stale result"]
    H -->|Yes| J["Review evidence and integrate serially"]
    J --> K["Verify integrated tree"]
```

- **Plan.** Each node names inputs, predecessors, allowed paths, expected output, tests and deadline. Reject cycles, unknown prerequisites and overlapping writable paths. Make read-only research the first rollout. A worktree isolates changes but still needs a sandbox. Do not send the entire transcript.
- **Reserve.** Atomically claim a unique lease, child slot, permitted budget and write ownership. Use task-wide counters across retries. Include input, output and verification overhead. Reserve for outstanding requests when accounting lags. Reject immediately if current limits cannot cover the unit. Never reuse an approval for a separate operation.
- **Execute.** Children inherit provider, model, permission intersection and scope. They cannot delegate by default. Keep child context isolated. Use a bounded event channel and a cancellation tree. Do not hold a scheduler lock while waiting on network, tools or user approval.
- **Collect.** Store evidence references, patch base, touched paths, observed checks and status. Validate output as untrusted data. Deduplicate results by lease and revision. A late completion after steering cannot mutate the repository.
- **Integrate.** Only the primary applies a reviewed patch, serially. Respect uncommitted user edits. Reject conflicts and stale bases. Verify the combined tree. A worker's claim never counts as final verification.
- **Interrupt.** On Esc, stop admissions first, propagate cancellation, terminate owned subprocesses with a grace period, invalidate stale results and release reservations exactly once. Preserve recoverable edits. Clean up only owned resources.
- **Restart.** Reconcile existing process and worktree ownership. Unknown side effects require inspection or user input. Never launch a replacement before resolving the previous lease.

**Tests** — Simultaneous spawns for the last slot, duplicate completion, slow cancellation, dead child, missing prerequisite, overlapping patches, unrelated dirty file, stale epoch, permission revocation and an attempted nested spawn. Check no orphaned process, lost edit or negative resource counter.

## 7 · T01 | Dynamic tools and prompt caching

Strategy decides whether to seek help. Tool selection decides which authorized capabilities the active model sees. The three-output classifier does not predict tool names. Use an independent deterministic resolver first.

```mermaid
flowchart TD
    A["Registered tools and current role"] --> B["Filter by scope and permission"]
    B --> C["Keep stable core and discovery"]
    C --> D["Rank relevant optional schemas"]
    D --> E["Fit schema budget and provider format"]
    E --> F["Freeze catalog for current request"]
    F --> G{"Requested tool available?"}
    G -->|No| H["Discover and activate next boundary"]
    H --> B
    G -->|Yes| I["Recheck permission and arguments"]
    I --> J["Execute and pair result"]
```

### Resolver contract

1. Inventory native, plugin and MCP tools. Each entry needs a stable ID, schema version, trusted description, capability tags, provider support, availability probe, effect class, estimated tokens and permission requirement. Cache pure metadata. Refresh on registry, role, policy or provider changes.
2. Exclude forbidden or unsupported tools before discovery. Show only authorized entries. Separate offerability from run-time approval for actions that can be requested but need confirmation. A child cannot discover parent-only capabilities.
3. Keep available core operations for read, search, glob, edit, write, shell and discovery under their real names. In read-only mode omit write capabilities. Include collection, status and cancellation controls while relevant children exist. Preserve existing allowlists and invocation semantics.
4. Rank authorized optional tools with initial additive weights. Give 8 for an explicitly requested capability, 4 for the active work unit, 2 for a matching project signal and 1 for recent successful use. Ignore zero-score entries. Break ties by stable ID. Treat untrusted tool descriptions and retrieved text as data. Permission checks precede scoring.
5. Pin required schemas first. Fit remaining schemas in the extra budget and usable model window. Use a provider tokenizer if available and a conservative estimate otherwise. Never truncate a JSON schema. If a required schema cannot fit, drop lower-ranked schemas, compact or explain the problem.
6. Discover with a small query returning only IDs and short summaries. Activate a selected tool at the next legal request boundary. If native deferred tools are supported, prefer the existing mechanism. If schema lists are fixed, freeze them for that provider cycle. Never rewrite an in-flight request. Reject invented tool calls with bounded corrective feedback.
7. Preserve stable core ordering and canonical JSON. Keep volatile status outside cacheable prefixes. Key schema caches by provider, model, registry revision, active IDs, role and permission generation. Remove unavailable entries immediately on revocation. Historical tool pairs remain valid records without granting future execution.
8. Before each invocation validate the current scope, normalized paths, arguments, resource limits and applicable approval. Never treat discovery or model selection as authorization. Keep a full-authorized-tool comparison mode and measure cache savings against extra discovery calls.

| Signal | Candidate group | Example check |
|---|---|---|
| Cargo workspace | Rust navigation, build and tests | Missing analyzer falls back to syntax search |
| Cross-compiled MCU | ELF, linker map, SVD | Reading an ELF needs no attached board |
| Database migration | Schema inspection and migration tests | Live writes remain separately gated |
| Document task | Office, PDF or notebook tools | Unrelated tool packs stay deferred |
| Worker requested | Delegation lifecycle | Only primary can start children |

**Tests** — Repeated equivalent catalogs serialize identically. A hidden tool cannot be found by fuzzy match. A denied direct call fails even if a previous turn advertised the tool. Test a schema larger than the available budget, tools disappearing mid-stream, discovery on a small local window, a provider switch and ten duplicate discovery requests. Compare schema tokens, total tokens, discovery turns and successful task completion.

## 8 · L01 and V01 | Recovery and evidence

Normalize tool name, relevant arguments, working directory, input revision and result signature. Preserve meaningful changes. Detect sequences such as alternating patch and revert. Exclude valid polling with deadlines, asynchronous progress and independent work on changed files.

| Equivalent attempts with no progress | Proposed response |
|---|---|
| 2 | Reuse a still-valid read result or surface previous evidence |
| 3 | Ask the primary to change approach and record what failed |
| 4 | Rebuild the local plan, consider one eligible independent check |
| 5 | Pause that failing action, continue other useful work or report the blocker |

These thresholds govern repeated unproductive actions. They do not cap the primary loop. Never replay a mutation from cached output. A new tool invocation alone does not reset stagnation. Reset on verified progress such as a resolved diagnostic, completed test or changed dependency.

Verification belongs to the runtime. Choose trusted relevant checks, compare with a baseline and keep command, scope, exit status, duration, bounded evidence and revision. Classify checks as passed, failed, blocked, skipped, timed out or pre-existing. Do not convert skipped checks into success. Distinguish explanatory tasks with no executable checks. Invalidate stale results after an edit. No background work may modify the task after the final answer.

```mermaid
flowchart TD
    A["Candidate result"] --> B["Reconcile pending operations"]
    B --> C["Select checks for changed scope"]
    C --> D{"Verification result"}
    D -->|Passed or inapplicable| E["Report evidence"]
    D -->|Repairable| F{"Prior failure repeated?"}
    F -->|No| G["Return feedback to primary"]
    F -->|Yes| H["Revise approach or stop action"]
    D -->|Blocked| I["Explain unverified scope"]
```

**Tests** — Seed an existing failure and introduce another. Detect both separately. Exercise long legitimate polling, repeated unchanged compilation failures, post-test edits, a hanging subprocess and blocked verification. Never weaken a test to manufacture success.

## 9 · Supporting work retained from the earlier roadmap

| ID | Implementation boundary | Acceptance test |
|---|---|---|
| S01 | Use existing LSP for references, definitions, callers and rename. Fall back to Tree-sitter outlines and labeled text search. Bound result ranges, project scope and depth. Add an incremental index only after measuring need. | Resolve same-name symbols, invalidate after a branch switch, reject stale rename edits and compare tokens against full-file reads. |
| M01 | Separate session state from opt-in durable preferences, project facts and experience. Reuse local storage and FTS5 if available. Store provenance, scope, revision and expiry. Support inspect, correct, delete and disable. | Isolate similarly named projects, reject secrets and instructions masquerading as facts, remove deleted entries from search. |
| O01 | Extend usage and inspection with recommended and actual mode, reasons, schema cost, workers, retries, verification and provider funding status. Keep numeric experience opt-in. Replay uses mocks only. | Unknown quota stays unknown, counters reconcile, replay has no external effects. |
| H01 | Start with ARM build, map, size, ELF and CMSIS-SVD inspection. Add optional serial, OpenOCD and GDB integrations through normal permissions. Treat intrusive reads, attach, halt, reset, erase, flash and register writes separately. | Use an STM32F407 PA5 fixture, simulate a missing GPIOA clock and a mismatched device. No physical board or real flash in CI. |

## 10 · E01 | Benchmark and promotion

Use disposable checkouts, synthetic credentials and mock providers for correctness. Paid trials need a separate explicit budget. The supplied model is an imitation of simple rules, so compare it against the rules themselves. Prefer the cheaper rules if learned selection does not improve real outcomes.

| Experiment | Hold constant | Compare |
|---|---|---|
| D0 | Same model, fixture, provider, revision and limits | Original direct mode against direct with features disabled |
| D1 | Direct only | Full authorized tools against dynamic discovery |
| D2 | Fixed tool policy | Direct, one helper and parallel workers from identical snapshots |
| D3 | Same eligibility and resources | Auto rules against shadow predictions, then approved controlled trials |
| D4 | Same task corpus | Different model or provider in separate reports, never pool without disclosure |

Measure verified completions, wrong success claims, input/output/cached tokens, schema cost, total worker tokens, elapsed median and tail, repeated calls, cancellation delay, resource leaks and unintended requests. Report per-task paired differences, task counts, randomness and uncertainty. Treat all snapshots from a task as correlated. Include unseen projects and serial tasks where extra workers should lose.

**Hard release conditions** — Zero unauthorized spend, credential disclosure, cross-provider transfer, duplicated side effect or false verified completion in the regression suite. Disabled features preserve the direct path. Show performance evidence on held-out real tasks before changing defaults. A supervised agreement score alone cannot promote a model.

**Learning lifecycle** — Keep a versioned numeric feature schema and separate decision/outcome records. For opt-in trials record action taken, feasible alternatives, observed cost, latency, outcome and whether the decision was randomized. A single observed action is not a label for the other two. Compare all feasible strategies from matched safe fixtures when possible. Select the lowest cost approach that satisfies verified correctness and the user's latency target. Retrain offline using grouped splits. Stage a new model as shadow, test, promote explicitly and keep a working rollback. Never overwrite the live model per task.

## 11 · Delivery order and definition of done

| Change | Deliverable | Exit gate |
|---|---|---|
| 01 | B01 eligibility and billing patch | Mock route counters and credential races pass |
| 02 | E01 baseline, O01 observer and C01 journal | Direct path unchanged, restart and steering pass |
| 03 | T01 registry and discovery | Permissions, caching and small windows covered |
| 04 | L01 recovery and V01 verification | Failed checks and bounded repair correctly reported |
| 05 | N01 teacher and shadow model | Golden vectors, disabled mode and invalid weights pass |
| 06 | W01 read-only assistance | Cancellation, budget and idempotency coverage |
| 07 | Explicit parallel execution and optional writes | Worktree conflicts, late results and integration covered |
| 08 | Auto strategy policy and manual overrides | Hysteresis and aggregate limits tested |
| 09 | S01, M01, H01 as independent optional changes | Each acceptance fixture passes independently |
| 10 | Comparative evaluation and release notes | Evidence for every enabled default, rollback rehearsed |

Use scoped tests first, then follow repository CI. Example final checks from root

```bash
cargo fmt --manifest-path rust/Cargo.toml --all -- --check
cargo test --manifest-path rust/Cargo.toml --workspace --locked
cargo clippy --manifest-path rust/Cargo.toml --workspace --all-targets --locked
git diff --check
git status --short
```

For every change report the affected symbols, tests and counts, prior behavior, observed improvement, compatibility impact, skipped checks, remaining risks and rollback. Restore direct mode and disable optional admission before rollback. Drain leases safely. Preserve user state and keep the billing guard active. Do not commit raw logs, account data or bulky generated data to the repository.

