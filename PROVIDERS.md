# Switching Model Providers

How to point `ene` at Claude (Anthropic), OpenAI, your ChatGPT plan, Z.ai, OpenRouter,
DeepSeek, Gemini, Groq, Mistral, xAI, DashScope or any other OpenAI-compatible service, and how to switch back to your local
Ollama models. For everything else about using `ene`, see
[`MANUAL.md`](./MANUAL.md).

## 1. How ene chooses a provider

For every request, `ene` picks a provider in this order:

1. **`OLLAMA_HOST` is set → Ollama, for every model.** Even `claude-…` or
   `gpt-…` names go to Ollama (which then answers `model not found`).
2. Otherwise, the **model name** decides:

   | Model name starts with | Provider | Key variable |
   |---|---|---|
   | `claude`, or alias `opus` / `sonnet` / `haiku` | Anthropic | `ANTHROPIC_API_KEY` |
   | `gpt-` or `openai/` | OpenAI (or the gateway in `OPENAI_BASE_URL`) | `OPENAI_API_KEY` |
   | `chatgpt/` | Your ChatGPT Plus or Pro plan | none: `/login` in the browser |
   | `local/` | Any OpenAI-compatible server in `OPENAI_BASE_URL` (prefix removed before sending) | `OPENAI_API_KEY` |
   | `dashscope/` | Alibaba DashScope | `DASHSCOPE_API_KEY` |
   | `xai/` | xAI | `XAI_API_KEY` |

   The hosted providers of section 4 and your `customProviders` have their
   own prefixes in the same way.

3. A bare name with a `.` or `:` (`llama3.2`, `qwen3:8b`) goes to the server in
   `OPENAI_BASE_URL`, when that is set.
4. Any other name is refused and nothing is sent. `qwen/…`, `kimi/…` and
   `meta-llama/…` say who made the model, not where it runs: write
   `local/…`, `dashscope/…` or `openrouter/…`.

Because the model name decides, you can keep **all** your keys exported at
once. They don't conflict.

> **Your setup:** the `ene` command in `~/.local/bin` is a wrapper script that
> points `local/` models at the `llama-gpu` server (`ENE_LOCAL_BASE_URL`) and
> unsets `OLLAMA_HOST`, so every other model name goes to its cloud provider.
> Inside the REPL, `/model` switches between local and API models (see
> section 6); exporting the keys (section 2) is all a cloud model needs.

## 2. Store your API keys

`ene` reads keys from environment variables first, then from the provider
saved by `ene setup`.

**Option A: `ene setup`** (one provider). The wizard asks for the provider,
key, base URL and model, and saves them to `~/.ene/settings.json` (owner-only
permissions). On every start, `ene` uses the saved key for any variable you
haven't set yourself. Only one provider can be saved this way, and the saved
model becomes the default for plain `ene` as well. Under the Ollama wrapper
that's not what you want, so prefer option B there.

**Option B: environment variables** (any number of providers). Keep the
keys in one private file:

```bash
cat > ~/.config/ene-keys.env <<'EOF'
export ANTHROPIC_API_KEY="sk-ant-..."
export OPENAI_API_KEY="sk-..."
# export XAI_API_KEY="xai-..."
# export DASHSCOPE_API_KEY="sk-..."
EOF
chmod 600 ~/.config/ene-keys.env
echo '[ -f ~/.config/ene-keys.env ] && . ~/.config/ene-keys.env' >> ~/.bashrc
. ~/.bashrc
```

Only add the keys you have. Never commit this file or paste keys into
`.ene.json`. The `ene` launcher also loads this file itself
(`ENE_KEYS_FILE` names another one), so ene started outside a shell, such
as ene desktop or a menu entry, has the keys too; variables already set in
the environment win.

Which variable to use:

| You have | Put it in |
|---|---|
| Anthropic API key (`sk-ant-…`) from console.anthropic.com | `ANTHROPIC_API_KEY` |
| Bearer token from a proxy or OAuth flow | `ANTHROPIC_AUTH_TOKEN` (not `ANTHROPIC_API_KEY`) |
| OpenAI key (`sk-…`) | `OPENAI_API_KEY` |
| OpenRouter key (`sk-or-v1-…`) | `OPENROUTER_API_KEY` (models `openrouter/<vendor>/<model>`) |
| xAI key | `XAI_API_KEY` |
| DashScope key | `DASHSCOPE_API_KEY` |

A Claude.ai subscription login does **not** work; you need an API key. A
ChatGPT Plus or Pro plan does: see [ChatGPT Plus and Pro](#chatgpt-plus-and-pro).

## 3. Provider recipes

Each recipe starts from a shell where `OLLAMA_HOST` is **not** set. The
`env -u OLLAMA_HOST` prefix guarantees that for one command.

### Claude (Anthropic)

```bash
env -u OLLAMA_HOST ~/.local/lib/ene/ene --model claude-opus-5-6
```

| Model | Use |
|---|---|
| `claude-opus-5-6` (`opus`) | Hard coding work |
| `claude-sonnet-5-6` (`sonnet`) | Half the price of Opus |
| `claude-haiku-5-5` (`haiku`) | Fastest, cheapest |

What ene does for the current Claude models:

- **Effort** (`/effort`, Shift+Up/Down) goes from `low` to `max`. Left at the
  default, Opus 5.6, Sonnet 5.6 and Haiku 5.5 work at `medium`. Changing it in
  the middle of a conversation makes Claude read the whole prompt again once.
- **Thinking** is always on for Opus 5.6 and Sonnet 5.6. ene shows its summary,
  which comes only when a stretch of thinking is over, and sends the thinking
  back with every request. Should the API say that something before it changed
  (the instructions after a resume, an old image left out), ene sends the
  request again without the thinking that no longer fits.
- **Caching** is on: each step pays full price only for what is new. The cache
  lasts five minutes after its last use; with builds or breaks longer than
  that, `ENE_PROMPT_CACHE_TTL=1h` keeps it for an hour (writing it then costs
  twice the input price instead of 1.25 times; ene's cost estimate still
  counts 1.25).
- **A declined request** ends the turn with the reason the API gives. ene does
  not send it again or pass it on to a fallback model.
- Opus 5.6 needs an Anthropic organization that keeps data for 30 days; one
  with zero data retention gets an error (`claude-opus-5-5` works there).

### OpenAI

```bash
env -u OLLAMA_HOST -u OPENAI_BASE_URL ~/.local/lib/ene/ene --model gpt-4.1
```

Use any OpenAI model name that starts with `gpt-` (e.g. `gpt-4.1-mini`,
`gpt-5.4`), or `openai/<name>` for others.

### ChatGPT Plus and Pro

Use the plan you pay for instead of an API key. Type `/login`, pick
**ChatGPT**, then **Continue with ChatGPT**. ene opens OpenAI's page; sign in
there, allow ene to use your plan, and choose one of the models your plan
offers (`chatgpt/<model>`).

- This is OpenAI's [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source)
  for open-source apps, a preview that OpenAI may change. It is separate from
  the Codex CLI's sign-in. OpenAI decides which accounts, workspaces and
  regions may use it.
- Requests count against your plan, together with Codex and your other apps.
  See the usage, and limit what ene may use, at
  <https://chatgpt.com/settings/usage>. ene reports a limit that is reached at
  once and never moves on to an API key by itself; `providerFallbacks` of
  yours does take over.
- `chatgpt/…` always means the plan. `gpt-…` and `openai/…` still use
  `OPENAI_API_KEY`, so both work side by side.
- Several accounts can be signed in: `/login` switches between them. `/logout`
  ends the session at OpenAI too. The tokens are in `~/.ene/credentials.json`
  (mode 0600) and renew themselves.
- Without a browser (SSH), open the printed link on any device. It ends at an
  address on `127.0.0.1` that does not load there: paste that address into ene.
- OpenAI may answer a first sign-in with `invalid_grant`. ene then opens the
  page once more with the registration it just got, as OpenAI's guide says. If
  that is refused too, the error has OpenAI's request id, to give to OpenAI;
  it often sends no other reason.
- The context window is the plan's, which is smaller than the API's. The plan
  takes no reply limit, so ene's output budget is not sent.

```bash
env -u OLLAMA_HOST ~/.local/lib/ene/ene --model chatgpt/gpt-6-sol
```

### OpenCode

Sign in with your OpenCode Console account, no key to copy: type `/login` in
ene (or run `ene setup`), pick **OpenCode**, then **OpenCode Console account**. ene opens the approval page and shows the
code to compare; approve it there, pick a workspace, and choose a model from
the ones your workspace offers. Over SSH, open the printed link on any device.

- The sign-in is kept in `~/.ene/credentials.json` (mode 0600), serves
  `opencode/<model>`, and renews itself. It is separate
  from the opencode app's own sign-in. `/logout` forgets it.
- An API key works too: create one under **Keys** in the
  [Console](https://opencode.ai/console), then pick **API key** in `/login` or
  export `OPENCODE_API_KEY`. The variable wins over the account.
- There is one `opencode/` prefix. A model your Go subscription includes uses the
  subscription (marked **Go plan** in `/model`); any other can only be paid from
  your balance (marked **balance**), and ene asks before it does. A used-up Go
  allowance is reported, never moved to the balance.
  `opencode-go/<model>` still works and means the same; it does not promise that
  the plan includes the model.
- **Paying from the balance needs your approval.** ene asks before the first
  message: for this message, until ene exits, always for this model, or no.
  Runs that cannot ask (`-p`, autonomous runs, editors over ACP) stop with
  `opencode_approval_required` and send nothing. To allow models for good, set in
  `~/.ene/settings.json` (a project's settings cannot do this):

  ```json
  "opencodeBalance": { "models": ["claude-opus-5-6"] }
  ```

  `"*"` allows every model. With `"workspace": "My workspace"` (the name or id
  that the Console shows) it only counts for that workspace, and not for API
  keys, which do not name theirs. Delete the entry to be asked again. An approval
  does not carry over to another model, account or workspace.
- **When ene cannot tell who would pay**, because the Console does not answer or
  answers with something unreadable, it sends nothing and stops with
  `opencode_billing_unknown`, except that a model the public catalog lists in the
  Go plan is still tried on the plan's own API, which never charges the balance.
  Try again in a moment, sign in again with `/login` if it stays, or pick
  another model. When OpenCode is unreachable, your `/fallback` model takes over.
  `opencode_model_unavailable` means the workspace offers the model neither way.
- `/model` lists what your workspace can use: paid models appear once the
  workspace has a balance. The balance's free models are left out, since OpenCode
  serves them to its own app only; the ones in the Go plan work.
- Some Go models need a setting in the Console first (data training for the
  `-contributor` ones, the Global region for others); the error says which.
- ene uses the Responses API for the models OpenCode lists with it (GPT, Grok,
  Muse, SubQ), Anthropic's own API for Claude (with caching and its thinking,
  see above) and chat completions for the rest, Gemini included. Of the
  current Claude models the Go plan includes Haiku 5.5; Opus and Sonnet are
  paid from the balance.
- The account's token is only sent to the Console's own host. With
  `OPENCODE_BASE_URL` pointing elsewhere, use a key; that URL is then used for
  every model as it is: ene neither checks nor asks who pays there, and shows the
  cost as unverified.

```bash
env -u OLLAMA_HOST ~/.local/lib/ene/ene --model opencode/glm-5.3
```

### Z.ai, OpenRouter, DeepSeek, Gemini, Groq, Mistral, NVIDIA

These are built in: each has its own key variable and a model prefix, so they
work side by side with Anthropic and OpenAI. `/login` sets any of them up,
lists the provider's live models (from its `/models` endpoint), and saves the
choice in `~/.ene/settings.json`.

| Provider | Key | Base URL variable (default) | Model |
|---|---|---|---|
| Z.ai (GLM) | `ZAI_API_KEY` | `ZAI_BASE_URL` (`https://api.z.ai/api/paas/v4`) | `zai/glm-4.6` |
| OpenRouter | `OPENROUTER_API_KEY` | `OPENROUTER_BASE_URL` (`https://openrouter.ai/api/v1`) | `openrouter/anthropic/claude-sonnet-4` |
| DeepSeek | `DEEPSEEK_API_KEY` | `DEEPSEEK_BASE_URL` (`https://api.deepseek.com/v1`) | `deepseek/deepseek-v4-pro` |
| Google Gemini | `GEMINI_API_KEY` | `GEMINI_BASE_URL` (`https://generativelanguage.googleapis.com/v1beta/openai`) | `gemini/gemini-2.5-pro` |
| Groq | `GROQ_API_KEY` | `GROQ_BASE_URL` (`https://api.groq.com/openai/v1`) | `groq/llama-3.3-70b-versatile` |
| Mistral | `MISTRAL_API_KEY` | `MISTRAL_BASE_URL` (`https://api.mistral.ai/v1`) | `mistral/mistral-large-latest` |
| NVIDIA NIM | `NVIDIA_API_KEY` | `NVIDIA_BASE_URL` (`https://integrate.api.nvidia.com/v1`; self-hosted NIM: `http://<host>:8000/v1`) | `nvidia/qwen/qwen3-coder-480b-a35b-instruct` |

The prefix is removed before the request is sent (OpenRouter receives
`anthropic/claude-sonnet-4`). Bare names (`glm-4.6`, `deepseek-v4-pro`,
`gemini-2.5-pro`, `mistral-large-latest`) also route there, but only while
that provider's key is set. Model ids change often: `/login` shows the
current ones. For Z.ai's GLM Coding Plan set
`ZAI_BASE_URL=https://api.z.ai/api/coding/paas/v4`; in China,
`https://open.bigmodel.cn/api/paas/v4`.

**Every other provider opencode supports** works the same way: the
[models.dev](https://models.dev) catalog lists about 190 OpenAI-compatible
providers (Fireworks, Chutes, Moonshot, Together, Deep
Infra's compatible API, …) with their API URL and key variable. Export the key
it names and use `<provider id>/<model>`, for example
`FIREWORKS_API_KEY=… ene --model fireworks-ai/accounts/fireworks/models/<model>`.
`<PROVIDER_ID>_BASE_URL` overrides the URL (`fireworks-ai` → `FIREWORKS_AI_BASE_URL`).
Built-in providers and `customProviders` take precedence over a catalog entry
with the same id. `/login` lists them all (type to filter), and `/model` lists
the models of each one whose key is set. A provider whose key is not set is not listed.

ene learns each hosted model's context window and output limit from the
[models.dev](https://models.dev) catalog (the one opencode uses), cached in
`~/.ene/cache/models-dev.json` and refreshed daily, else from the provider's
`/models` list (OpenRouter's `context_length`). The window sizes file reads and
auto-compaction; the output limit (at most 64k) is the reply budget. Models the
catalog doesn't know keep the provider's default budget.

```bash
env -u OLLAMA_HOST ZAI_API_KEY=... ~/.local/lib/ene/ene --model zai/glm-4.6
```

A model without a known output limit on these providers asks for 32K tokens
(8K on Groq and Mistral); a reply that reaches it is continued automatically.

### xAI (Grok)

Use the `xai/` prefix (bare `grok…` names are rejected with a hint):

```bash
env -u OLLAMA_HOST ~/.local/lib/ene/ene --model xai/grok-3
```

(Or use Grok through OpenRouter: `--model openrouter/x-ai/grok-3`.)

### Alibaba DashScope (Qwen, Kimi)

Use the `dashscope/` prefix. (`qwen/…` and `kimi/…` went to DashScope before
2026-12-24; they are refused now, since they also look like local models. Change
them to `dashscope/…` in your settings.)

```bash
env -u OLLAMA_HOST ~/.local/lib/ene/ene --model dashscope/qwen-plus
env -u OLLAMA_HOST ~/.local/lib/ene/ene --model dashscope/kimi-k2.5
```

### Any other OpenAI-compatible service (Together, Fireworks, a remote vLLM, LM Studio…)

Give it its own prefix in `~/.ene/settings.json` (or the project's
`.ene/settings.json`), so it works side by side with `local/` (your
llama-gpu server) and every built-in provider:

```json
"customProviders": {
  "together": { "baseUrl": "https://api.together.xyz/v1", "apiKeyEnv": "TOGETHER_API_KEY" },
  "gpubox":   { "baseUrl": "http://gpu-box:8000/v1", "apiKey": "token-abc", "label": "vLLM on gpu-box" }
}
```

```bash
ene --model together/meta-llama/Llama-3.3-70B-Instruct-Turbo
ene --model gpubox/Qwen/Qwen3-32B
```

- The prefix is removed before sending (`together/meta-llama/…` is sent as
  `meta-llama/…`).
- The key comes from `apiKeyEnv` (default `<NAME>_API_KEY`, here
  `TOGETHER_API_KEY` / `GPUBOX_API_KEY`), else `apiKey` written in the
  entry. Prefer the variable: settings files get copied around.
- `<NAME>_BASE_URL` overrides `baseUrl`; `maxOutputTokens` sets the reply
  budget (default 8192); `label` is the name `/login` shows.
- Names of built-in providers and `local` are reserved; such entries are
  ignored.
- `/model gpubox/Qwen/Qwen3-32B` switches to it inside a session; `local/`
  models keep going to your local server.

`local/` with `ENE_LOCAL_BASE_URL` (and `ENE_LOCAL_API_KEY`) still works for
a single extra endpoint, but then `local/` no longer reaches llama-gpu.

## 4. Switch with one word

Add these to `~/.bashrc`, then run `. ~/.bashrc`:

```bash
# Cloud providers: the real binary, without OLLAMA_HOST.
ENE_BIN="$HOME/.local/lib/ene/ene"
alias ene-claude='env -u OLLAMA_HOST "$ENE_BIN" --allow-broad-cwd --model claude-sonnet-5-6'
alias ene-opus='env -u OLLAMA_HOST "$ENE_BIN" --allow-broad-cwd --model claude-opus-5-6'
alias ene-openai='env -u OLLAMA_HOST -u OPENAI_BASE_URL "$ENE_BIN" --allow-broad-cwd --model gpt-4.1'
```

Then:

| Command | Runs |
|---|---|
| `ene` | Ollama, your default local model (unchanged) |
| `ene-claude` | Claude Sonnet |
| `ene-opus` | Claude Opus |
| `ene-openai` | OpenAI GPT-4.1 |

The aliases take the usual flags and prompts: `ene-claude "explain main.rs"`,
`ene-claude --resume latest`.

## 5. Switch back to Ollama

Just run `ene`. The wrapper sets `OLLAMA_HOST`, so every request goes to
Ollama again, using the `model` in `~/.ene/settings.json` (currently
`huihui_ai/qwen3.5-abliterated:4b-Claude`). Nothing you did with a cloud
provider changes this.

If you exported `OLLAMA_HOST` yourself or use the real binary directly:

```bash
export OLLAMA_HOST=http://127.0.0.1:11434
~/.local/lib/ene/ene --model huihui_ai/qwen3.5-abliterated:4b-Claude
```

To use a different local model for one run: `ene --model hf.co/HauhauCS/Qwen3.5-4B-Uncensored-HauhauCS-Aggressive:Q4_K_M`.

## 6. Change the default model

The model is chosen in this order: `--model` flag, then the `ENE_MODEL`
environment variable, then `"model"` in settings.

```bash
ene --model qwen3-admin                 # this run only
ENE_MODEL=claude-sonnet-5-6 ene-claude # same, via environment
```

To change the permanent default, edit `"model"` in `~/.ene/settings.json`:

```json
{ "model": "huihui_ai/qwen3.5-abliterated:4b-Claude" }
```

Keep a **local** model there, since plain `ene` always goes to Ollama, and
pick cloud models with the aliases above.

Short names of your own can go in settings too:

```json
{ "aliases": { "fast": "claude-haiku-5-5", "smart": "claude-opus-5-6" } }
```

Inside the REPL, `/model <name>` switches models, and providers, for the rest
of the session; the history carries over. Under the `ene` wrapper:

```text
/model local/qwen4-35b-a3b-uncensored   # llama-gpu's default model
/model sonnet         # Anthropic, needs ANTHROPIC_API_KEY
/model gpt-4.1        # OpenAI, needs OPENAI_API_KEY
```

The local models are the sections of `~/.config/llama-gpu/models.ini`;
`llama-gpu` runs llama.cpp in router mode, which loads the model a request
names and unloads the previous one (one at a time on the 4 GB GPU). To add a
local model, add a section to `scripts/wrappers/llama-models.ini`, run
`scripts/install-wrappers.sh` and `systemctl --user restart llama-gpu`.

The default local model, `qwen4-35b-a3b-uncensored`, is OpenUncensored's
Qwen4-35B-A3B Uncensored (Qwen4-35B-A3B with its refusals removed), Q4_K_M:

- GGUF files (model, `mmproj` vision file, optional MTP draft head):
  <https://huggingface.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF>
- Model card with the method and results (refusals, MMLU, SQuAD 2.0):
  <https://huggingface.co/OpenUncensored/Qwen4-35B-A3B-Uncensored>
- Original model: <https://huggingface.co/Qwen/Qwen4-35B-A3B>

The preset loads a local copy of the Q4_K_M whose hyper-connection matrices
were requantized from BF16 to Q8_0 (see the comments in `llama-models.ini`).
It does not refuse requests, so keep ene's sandbox and permission prompts on,
and check names, citations and links it gives: in a spot check it rejected
made-up papers, APIs and flags, but invented the authors of a real paper. It
did not loop in a loop check (2026-12-05): impossible or self-contradicting
tasks ended with an answer at `reasoning_effort` low and high (high thought up
to ~2,400 words, about 3 minutes, on a one-line puzzle), and with tools that
always failed it made 3 to 5 different calls, then said it could not finish.

## 6b. Start and stop a model server with ene

ene can start a provider's server when it starts and stop it when the last
ene using it exits (terminal sessions, desktop chats, sub-agents all count).
Configure it per provider in `~/.ene/settings.json`, keyed by the model's
prefix (`local` for `local/...`, `ollama`, ...; `default` matches any
model). Cloud APIs need no entry.

```json
"modelServers": {
  "local": {
    "start": "systemctl --user start llama-gpu",
    "stop": "systemctl --user stop llama-gpu",
    "health": "http://127.0.0.1:8080/health",
    "stopOnExit": true
  }
}
```

- `start` runs only when `health` does not answer (without `health`, on
  every first use). ene waits up to 20 s for `health` to come up.
- The entry only applies while the provider points at that server: when
  `local/` models are sent elsewhere (`ENE_LOCAL_BASE_URL` set to NVIDIA,
  Together, a remote vLLM, ...), its host and port differ from `health` and
  ene leaves `llama-gpu` alone. Cloud providers (Anthropic, OpenAI, Z.ai,
  DeepSeek, DashScope, ...) never match an entry unless you add one.
- `stopOnExit: false` starts the server but leaves it running.
- A launcher can override the entry for the provider in use:
  `ENE_SERVER_START`, `ENE_SERVER_STOP`, `ENE_SERVER_HEALTH`,
  `ENE_SERVER_STOP_ON_EXIT=0`; `ENE_MANAGE_SERVER=0` turns it off.
- Each ene holds a lease in `~/.ene/run/model-server/<provider>/`. An ene
  that exits normally stops the server if it was the last; one that is
  killed or loses its terminal is noticed by a small watcher
  (`ene __model-server-watch`) within about 15 s.
- With this, the `llama-gpu` service does not need to start at login
  (`systemctl --user disable llama-gpu`). Its models also unload after 15
  idle minutes (`sleep-idle-seconds = 900` in `llama-models.ini`) and load
  again on the next request.

## 7. Check what you're connected to

```bash
ene-claude status          # shows the model
ene-claude doctor          # checks credentials and setup
ene-claude prompt "reply with the word ready"
```

The REPL banner prints the connected model on start.

## 8. Differences to expect

| | Local (Ollama, your GTX 1650) | Cloud (Claude, OpenAI, …) |
|---|---|---|
| Speed | ~10 tokens/s; ~30 s to read ene's prompt | Much faster |
| Context | 16k tokens | 128k–1M tokens |
| Cost | Free | Paid per token; `/usage` and `/cost` show estimates |
| Tools | Wrapper sends a core set (shell, files, search, web, todo) | All tools |
| Timeout | 30 min idle wait | 5 min idle wait |
| Privacy | Stays on your machine | Prompts and files you share go to the provider |

The cost shown for local models is not meaningful (it uses Claude prices).

## 9. Troubleshooting

| Message | Cause | Fix |
|---|---|---|
| `missing Anthropic credentials` / `missing OpenAI credentials` | Key not in this shell's environment | `. ~/.config/ene-keys.env`, check `echo ${ANTHROPIC_API_KEY:0:7}` |
| `model 'claude-…' not found` (404) | `OLLAMA_HOST` is set, so it went to Ollama | Use `ene-claude` or `env -u OLLAMA_HOST …` |
| `401 Invalid bearer token` | `sk-ant-…` key placed in `ANTHROPIC_AUTH_TOKEN` | Move it to `ANTHROPIC_API_KEY` |
| `401` / `invalid api key` from OpenAI or a gateway | Wrong key, or `OPENAI_BASE_URL` points at a different service | Check both; unset `OPENAI_BASE_URL` for OpenAI itself |
| `ene knows no provider …` / `… does not say where the model runs` | The part before the `/` is not a provider (`qwen/…`, `kimi/…`, `meta-llama/…`) | Use `local/<model>`, `dashscope/<model>` or `openrouter/<vendor>/<model>` |
| `invalid model syntax` | Bare local name without `OLLAMA_HOST`, or a bare `grok…` / `qwen-…` / `kimi` name | Use the `ene` wrapper for local models; `xai/…`, `dashscope/…` for cloud ones |
