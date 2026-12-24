# AGENTS.md — ene-session (one chat without a terminal)

Shared by the REPL (`ene-tui`), `ene desktop-agent` (the web app) and `ene acp serve` (editors). Nothing here may print, draw or read keys: what has to reach the user goes through `front()`, the `FrontEnd` the program `set` before it made a chat.

| File | What is there |
|---|---|
| `front_end.rs` | The `FrontEnd` trait, `set`, `front()`. Implemented by `terminal.rs` and `desktop_agent.rs` in `ene-tui`; without one, warnings go to stderr and requests to the user are declined |
| `chat.rs` | `Chat`: session, runtime, model, permissions, checkpoints; saving, recovery, `effective_system_prompt`, `with_job_notices`. The REPL's `LiveCli` derefs to it |
| `turns.rs` | `engine_config`, `engine_provider`, going on after a full context (`run_on`), `after_engine_turn`, quiet turns |
| `session_hooks.rs` | SessionStart/SessionEnd/Stop/PreCompact/Notification/PermissionRequest hooks, what goes in front of a prompt, messages from other sessions |
| `runtime_build.rs` | System prompt, plugins, `build_runtime`. The prompt's date is set by the binary (`set_prompt_date`) |
| `config.rs` | Model aliases, token budgets, compaction thresholds, permission policy |
| `model_routing.rs` | Session approvals, side tasks, `sent_tool_definitions`/`defer_tool_definitions`, reply budgets, fallbacks, API error wording |
| `provider_client.rs`, `provider_recovery.rs` | The provider client of a session and its compaction summaries; 402 budget retries and `visionModel` image descriptions |
| `tool_executor.rs`, `tool_results.rs` | `CliToolExecutor` (allowed list, `ToolSearch`, MCP/plugin tools); what the model gets back from each tool |
| `mcp_state.rs` | `RuntimeMcpState`, `BuiltRuntime`, MCP tool wrappers |
| `sessions.rs` | Finding, creating, loading and deleting saved sessions |
| `learning.rs`, `background.rs`, `side_questions.rs`, `turn_checks.rs`, `output_style.rs` | The learning review, background sessions, `/btw` answers and prompt reminders, image checks, output styles |
| `cost.rs`, `step_stats.rs`, `usage_log.rs` | Prices, step timings, the log of every model call |

Compile-time `env!`/`option_env!` values come from `ene-tui`'s `build.rs` and are not set here.
