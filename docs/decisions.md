# Design decisions

Why the big choices were made, and what they cost. Add an entry when a choice
would be expensive to reverse; correct one when it no longer holds.

## The agent loop runs on Infinity (2026-11)

ene's own loop blocked: a 10-minute build held the turn for 10 minutes, and
each sub-agent took a thread of its own. The
[Infinity](https://github.com/hydro-project/infinity) runtime never blocks on
anything outside, so slow tools, sub-agents and queued messages run side by
side. ene depends on its crates instead of copying the idea; all glue is in
`ene-engine`.

*Cost:* a second `reqwest` in the build, and ene follows Infinity's model of
messages and threads. Details and history: [`infinity-engine.md`](./infinity-engine.md).

## Each turn builds a new engine

The session on disk is the only lasting state. An engine is made from it at
the start of a turn and dropped at the end, so a change of model, effort,
permission mode or settings applies to the next turn without any code to
update a running engine, and a failed turn cannot leave a broken one behind.

*Cost:* starting an engine per turn. That was measured and is small; what was
slow was opening new connections and waiting after the reply, so the HTTP
client is now shared between turns.

## Shell commands run under Bubblewrap

Rules on command text cannot confine a shell: a script, a variable or a
Makefile hides what runs. Bubblewrap confines what a command can *write*,
whatever it is, without root. An earlier `unshare` fallback was removed: when
the sandbox does not work, ene refuses rather than running unprotected.

*Cost:* Linux only, `bwrap` must be installed and user namespaces allowed.
Reads are not confined unless `sandbox.hideSecrets` is set.

## Checkpoints live in a private git repository

Undo has to cover changes made by any tool, shell commands included, and must
not touch the project's own `.git`. Git already stores and compares whole
trees well.

*Cost:* git must be installed, very large folders are skipped, and the
repository needs its own locking, repair and trimming (`runtime::snapshots`).

## A model name alone decides where a prompt goes (2026-12)

An unknown name used to go to whichever provider had a key set, so a prompt
meant for a local model could reach a cloud service. Now only the name
counts, and an unclear one is refused before anything is sent
(`api::check_model_route`). `OLLAMA_HOST` still takes every model.

*Cost:* old `qwen/` and `kimi/` settings must be changed to `dashscope/`.

## The chat lives in `ene-session`, apart from the terminal (2026-12)

The terminal and the web app's back end run the same turns. The code for them
reaches the user only through `ene_session::front_end`, which each side
implements, so neither has a copy and a fix reaches both.

*Cost:* anything new that a turn shows needs a `FrontEnd` method.

## Images are checked in one place before they are sent (2026-12)

An image stays in the conversation, so one that a provider refuses fails every
later request too. `runtime::tool_images` therefore decodes each one, shrinks
or converts it, and puts a line of text where a damaged one was.

*Cost:* the `image` crate in `runtime`, and the time to decode.
