# AGENTS.md — claw-web (`claw --web`)

## OVERVIEW

Library linked into the `claw` binary (`CliAction::Web` → `claw_web::run`).
Serves the chat app to a browser; the old iced window's non-GUI core
(`claw-desktop` as a library: agents, sessions, store, Settings, scheduled
tasks) does the real work. See `../../../ARCHITECTURE.md` ("Web app") and
`../../../MANUAL.md` ("Web app").

| File | What is there |
|---|---|
| `lib.rs` | `run`/`serve`: token, bind (8787+, reuse a running instance), background loops (agent events, 80 ms flush, 8 s refresh, 30 s scheduled tasks), shutdown; `run_due_tasks` for the systemd timer |
| `state.rs` | `Web` and `Chat`: every action and agent event; emits JSON events (`state`, `chat`, `item`, `truncate`, `closed`, `notice`, `notify`) with per-chat `seq` |
| `server.rs` | axum routes, the `guard` middleware (token cookie, Host, `X-Claw` + Origin, CSP), file serving and uploads |
| `render.rs` | Markdown → sanitized HTML, syntect classes, mermaid `<img>`s, caches |
| `assets/` | `index.html`, `app.css`, `app.js` (embedded with `include_str!`; rebuild claw after editing) |

## CONVENTIONS

- Model text is untrusted: never emit it as HTML except through `render::markdown`
  (raw HTML escaped, link/image targets filtered). In `app.js` build DOM with
  `h()`/text nodes; `innerHTML` only for server-rendered `item.html`.
- Anything that changes state is a POST under `/api` and goes through `guard`;
  don't add unauthenticated routes. `/api/file` must keep serving non-media as
  `text/plain` with the sandbox CSP.
- Hold the `Web` mutex briefly. Dropping an `Agent` blocks (up to 3 s): take
  agents out (`Retired`) and end them with `drop_agents` after unlocking.
- No JS/CSS libraries or CDNs: the page must work offline.
- User-visible behavior is documented in `MANUAL.md`; keep it in sync.

## TESTS

`cargo test -p claw-web` (render sanitization, mermaid, CSS scoping, auth
helpers). For the page, run `claw --web --no-open` against the mock service
(`mock-anthropic-service`, `ANTHROPIC_BASE_URL`, prompts with
`PARITY_SCENARIO:<name>`) and drive a headless browser.
