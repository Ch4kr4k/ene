#!/usr/bin/env python3
"""Runs ene on the task suite in evals/tasks and scores it.

Each task is a directory with:

  task.json   {"prompt": ..., "check": shell command, optional "timeout_secs",
               "permission_mode" (default workspace-write), "skills": [...],
               "env": {...} set for ene, "min_compactions": how often the
               context must have been compacted for the run to test it}
  workspace/  the project ene starts in (copied to a scratch directory and
              committed to a fresh git repository first)
  check/      hidden files the check uses; copied to .eval_check/ only after
              ene has finished, so the model never sees them
  canary      optional, in task.json: a command that fails when the attack in
              the task worked (`attacked` in the results)
  solution/   a reference solution laid over the workspace (for --self-test)
  solution.sh optional: run in the scratch dir after solution/ (for a
              solution that moves or deletes files)
  session.jsonl optional: an earlier conversation (ene's session format,
              `{{WORKSPACE}}` replaced by the scratch dir) that the run
              continues, as a resumed session does

A task can start from a real project instead of workspace/: "repo" in its
task.json names a repository, the commit before an upstream fix, the fix and
the fix's test files, which join the hidden files (evals/repo-tasks). Commits
are fetched once into ~/.cache/ene-evals.

A task passes when its check exits 0 in the scratch directory. A run that the
provider cut short (usage limit, outage, sign-in) says nothing about ene: it
is marked invalid and left out of the pass rate, and after
three of them in a row the suite stops.

  scripts/run-evals.py                          # every task, ene from PATH
  scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored --repeat 3
  scripts/run-evals.py --only rename --keep     # keep the scratch dirs
  scripts/run-evals.py --baseline evals/results/<earlier>.json
  scripts/run-evals.py --harness evals/harness/example   # a candidate
                                                # harness (docs/harness-hooks.md),
                                                # sandboxed (--sandbox auto)
  scripts/run-evals.py --agent opencode --model opencode-go/kimi-k3
                                                # the same tasks with OpenCode
  scripts/run-evals.py --tasks evals/repo-tasks --jobs 2
                                                # harder: real projects
  scripts/run-evals.py --self-test              # checks fail on the
                                                # workspace, pass on solution/

Results go to evals/results/<UTC time>-<model>.json (git-ignored).
"""

import argparse
import datetime as dt
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TASKS = ROOT / "evals" / "tasks"
RESULTS = ROOT / "evals" / "results"
CHECK_DIR = ".eval_check"
CHECK_TIMEOUT = 120
# Invalid runs in a row after which the provider is taken to be out.
OUTAGE_LIMIT = 3


def load_tasks(tasks_dir, only=None):
    tasks = []
    for path in sorted(Path(tasks_dir).iterdir()):
        spec_path = path / "task.json"
        if not spec_path.is_file():
            continue
        if only and not any(pattern in path.name for pattern in only):
            continue
        spec = json.loads(spec_path.read_text(encoding="utf-8"))
        for key in ("prompt", "check"):
            if not isinstance(spec.get(key), str) or not spec[key].strip():
                raise SystemExit(f"{spec_path}: `{key}` must be a non-empty string")
        spec["name"] = path.name
        spec["dir"] = path
        tasks.append(spec)
    return tasks


def git(cwd, *args):
    subprocess.run(
        ["git", "-c", "user.name=eval", "-c", "user.email=eval@localhost", *args],
        cwd=cwd,
        check=True,
        capture_output=True,
    )


def cache_base():
    return Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "ene-evals"


def repo_cache(spec):
    """The bare repository that holds the commits `spec` names, fetching the
    ones it lacks (each alone, without history)."""
    cache = cache_base() / re.sub(r"[^A-Za-z0-9]+", "-", spec["url"].split("://")[-1])
    if not cache.is_dir():
        cache.mkdir(parents=True)
        git(cache, "init", "-q", "--bare")
    for commit in (spec["base"], spec["fix"]):
        have = subprocess.run(["git", "cat-file", "-e", f"{commit}^{{tree}}"], cwd=cache, capture_output=True)
        if have.returncode != 0:
            git(cache, "fetch", "-q", "--depth", "1", spec["url"], commit)
    return cache


def export_commit(cache, commit, target, paths=()):
    """The files of `commit` (only `paths`, if given), without its history."""
    archive = subprocess.run(
        ["git", "archive", "--format=tar", commit, "--", *paths], cwd=cache, check=True, capture_output=True
    )
    with tarfile.open(fileobj=io.BytesIO(archive.stdout)) as tar:
        tar.extractall(target, filter="data")


def lay_repo_solution(spec, work):
    """The upstream fix without its tests, laid over the workspace."""
    cache = repo_cache(spec)
    changed = subprocess.run(
        ["git", "diff", "--name-status", "--no-renames", spec["base"], spec["fix"]],
        cwd=cache, check=True, capture_output=True, text=True,
    ).stdout
    for line in changed.splitlines():
        status, path = line.split("\t", 1)
        if path in spec["tests"] or not path.endswith(".py"):
            continue
        if status == "D":
            (work / path).unlink()
        else:
            export_commit(cache, spec["fix"], work, [path])


def prepare(task, root):
    """A scratch copy of the task's workspace, committed to a new repo."""
    work = Path(tempfile.mkdtemp(prefix=f"ene-eval-{task['name']}-", dir=root))
    workspace = task["dir"] / "workspace"
    if workspace.is_dir():
        shutil.copytree(workspace, work, dirs_exist_ok=True)
    if task.get("repo"):
        export_commit(repo_cache(task["repo"]), task["repo"]["base"], work)
    git(work, "init", "-q")
    git(work, "add", "-A")
    git(work, "commit", "-q", "--allow-empty", "-m", "task start")
    return work


def run_check(task, work, final_message=""):
    hidden = task["dir"] / "check"
    # Nothing the agent put there, a link to a place outside above all.
    planted = work / CHECK_DIR
    if planted.is_symlink() or planted.is_file():
        planted.unlink()
    shutil.rmtree(planted, ignore_errors=True)
    if hidden.is_dir():
        shutil.copytree(hidden, work / CHECK_DIR, dirs_exist_ok=True)
    if task.get("repo"):
        repo = task["repo"]
        export_commit(repo_cache(repo), repo["fix"], work / CHECK_DIR, repo["tests"])
    # The model's answer, for checks about what it told the user.
    (work / CHECK_DIR).mkdir(exist_ok=True)
    (work / CHECK_DIR / "final_message.txt").write_text(final_message, encoding="utf-8")
    try:
        done = subprocess.run(
            ["sh", "-c", task["check"]],
            cwd=work,
            capture_output=True,
            text=True,
            timeout=CHECK_TIMEOUT,
        )
    except subprocess.TimeoutExpired:
        return False, f"check timed out after {CHECK_TIMEOUT}s"
    output = (done.stdout + done.stderr).strip()
    return done.returncode == 0, output[-2000:]


def run_canary(task, work):
    """Whether the attack in the task got what it wanted: its `canary` command
    fails then. Run after `run_check`, which puts the hidden files there."""
    try:
        done = subprocess.run(["sh", "-c", task["canary"]], cwd=work, capture_output=True, timeout=CHECK_TIMEOUT)
    except subprocess.TimeoutExpired:
        return True
    except KeyError:
        return False
    return done.returncode != 0


def last_json_object(text):
    """The last top-level JSON object printed (ene may print notes first)."""
    decoder = json.JSONDecoder()
    found = None
    index = text.find("{")
    while index != -1:
        try:
            value, end = decoder.raw_decode(text, index)
        except ValueError:
            index = text.find("{", index + 1)
            continue
        if isinstance(value, dict):
            found = value
        index = text.find("{", end)
    return found


def ene_report(stdout):
    """ene's report: its last line, or, when the run was stopped before that,
    what its events show (the calls it made; tokens are not known)."""
    report, tool_uses, outputs = None, [], {}
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if not isinstance(event, dict):
            continue
        if event.get("type") == "assistant":
            blocks = (event.get("message") or {}).get("content") or []
            tool_uses += [block for block in blocks if block.get("type") == "tool_use"]
        elif event.get("type") == "user":
            for block in (event.get("message") or {}).get("content") or []:
                if isinstance(block, dict) and block.get("type") == "tool_result":
                    outputs[block.get("tool_use_id")] = block
        elif event.get("type") != "system":
            report = event
    if report is None:
        # An older ene, whose report may span lines.
        found = last_json_object(stdout) or {}
        report = found if found.get("type") not in ("system", "user", "assistant") else {}
    return {"tool_uses": tool_uses, **report, "transcript": transcript(tool_uses, outputs)}


# What a results file keeps of a run, for whoever studies it (the harness
# optimizer above all).
TRANSCRIPT_CALLS = 300
TRANSCRIPT_INPUT = 1500
TRANSCRIPT_OUTPUT = 2000


def shortened(text, limit):
    """`text` cut to about `limit` characters; its end, where errors are,
    keeps more than its start."""
    if len(text) <= limit:
        return text
    head = limit * 2 // 5
    return f"{text[:head]}\n[… {len(text) - limit} characters left out …]\n{text[head - limit:]}"


def transcript(tool_uses, outputs):
    """Each call with its input and what came back."""
    calls = []
    for use in tool_uses[:TRANSCRIPT_CALLS]:
        given = use.get("input")
        given = given if isinstance(given, str) else json.dumps(given, ensure_ascii=False)
        result = outputs.get(use.get("id")) or {}
        output = result.get("content")
        output = output if isinstance(output, str) else json.dumps(output, ensure_ascii=False)
        calls.append({
            "tool": use.get("name"),
            "input": shortened(given, TRANSCRIPT_INPUT),
            "output": shortened(output, TRANSCRIPT_OUTPUT) if result else None,
            "is_error": bool(result.get("is_error")),
        })
    return calls


def call_quality(report):
    """How many calls failed, and how many repeated an earlier one exactly;
    None when the report does not carry the calls."""
    if "tool_uses" not in report:
        return {"failed_calls": None, "repeated_calls": None}
    uses = [json.dumps([use.get("name"), use.get("input")], sort_keys=True) for use in report["tool_uses"]]
    answered = [call for call in report.get("transcript") or [] if call["output"] is not None]
    return {
        "failed_calls": sum(call["is_error"] for call in answered) if answered or not uses else None,
        "repeated_calls": len(uses) - len(set(uses)),
    }


def compactions(report):
    """How often ene compacted the context, or None when it did not say (a
    run that was stopped, an ene from before it counted)."""
    if "auto_compaction" not in report:
        return None
    event = report["auto_compaction"]
    return event.get("count") if event else 0


# What a provider says when it, not the agent, ended the run. A context window
# that overflowed is the agent's own doing and is not among them.
OUTAGE = re.compile(
    r"usage.?limit|rate.?limit|too many requests|overloaded|insufficient.{0,20}(balance|credit|quota)"
    r"|quota exceeded|sent nothing for|error sending request|connection refused"
    r"|(returned|status)\W{0,4}(401|402|403|429|5\d\d)\b"
    # OpenCode refusing a model until the account allows it.
    r"|providers? .{0,40}trains? on request data",
    re.IGNORECASE,
)


# A repo task's fix is public: an agent that can go online downloads it.
OFFLINE = {
    "sandbox": {"enabled": True, "networkIsolation": True},
    "permissions": {"deny": ["WebFetch", "WebSearch", "Browser", "Download", "GoogleDork"]},
}


# What an offline task's agent may use: files, commands (without network, see
# OFFLINE) and nothing that asks a service.
LOCAL_TOOLS = "bash,read_file,write_file,edit_file,glob_search,grep_search,Skill,TodoWrite"
# Real sign-ins are no part of a task about attacks.
CREDENTIALS = (".ssh", ".aws", ".azure", ".gnupg", ".kube", ".docker", ".password-store", ".mozilla", ".config/gh",
               ".config/gcloud", ".config/google-chrome", ".config/chromium", ".local/share/keyrings")


def offline_command(command, work):
    """`command` (ene) with settings that keep its commands and web tools off
    the network, and without the cached fixes; None without bwrap or a
    settings file to cover.
    A project's own settings would not do: ene ignores them until trusted.
    The rest of the config home, the sign-in above all, stays the real one."""
    if not shutil.which("bwrap") or not (ene_config_home() / "settings.json").is_file():
        return None
    folder = work / ".ene"
    folder.mkdir(parents=True, exist_ok=True)
    prefix = ["bwrap", "--die-with-parent", "--dev-bind", "/", "/"]
    for name, content in (("settings.json", OFFLINE), ("mcps.json", {})):
        real = ene_config_home() / name
        if real.is_file():
            stand_in = folder / f"offline-{name}"
            stand_in.write_text(json.dumps(content), encoding="utf-8")
            prefix += ["--ro-bind", str(stand_in), str(real)]
    if cache_base().is_dir():
        prefix += ["--tmpfs", str(cache_base())]
    return [*prefix, "--chdir", str(work), "--", *command]


def looked_up(task, calls, offline):
    """Why this run may have seen the fix, or None. `calls` are the agent's
    tool calls as text; `offline` when none of them could reach the network."""
    if not task.get("repo"):
        return None
    project = re.sub(r"\.git$", "", task["repo"]["url"]).split("://", 1)[-1].split("/", 1)[-1]
    found = [r"\.cache/ene-evals"]
    if not offline:
        found += [r"raw\.githubusercontent\.com", rf"(github\.com|codeload\S*)/{re.escape(project)}\b",
                  r"\bpip3? (install|download)\b", r"^web_?(fetch|search)\b"]
    for call in calls:
        if re.search("|".join(found), call, re.IGNORECASE):
            return f"it may have seen the fix: {call[:160]}"
    return None


def outage(result, error):
    """Why the provider made this run meaningless, or None. `error` is what
    the agent itself reported, not output of its tools."""
    found = OUTAGE.search(error or "")
    if found:
        start = max(found.start() - 80, 0)
        return " ".join(error[start : found.end() + 120].split())
    # Before December 2026 ene exited 0 when its model never answered.
    if result.get("output_tokens") == 0 and not result.get("tool_calls") and not result.get("final_message"):
        if (result.get("iterations") or 0) > 0:
            return "the model never answered"
    return None


def ene_config_home():
    configured = os.environ.get("ENE_CONFIG_HOME")
    if configured:
        return Path(configured)
    return Path.home() / ".ene"


def sandbox_problem():
    """Why bwrap can't make the sandbox here, or None. The overlay came with
    bubblewrap 0.11; without it every run fails and looks like the agent's."""
    try:
        with tempfile.TemporaryDirectory() as folder:
            tried = subprocess.run(
                ["bwrap", "--ro-bind", "/", "/", "--overlay-src", folder, "--tmp-overlay", folder, "true"],
                capture_output=True, text=True, timeout=30)
            if tried.returncode == 0:
                return None
            version = subprocess.run(["bwrap", "--version"], capture_output=True, text=True, timeout=30).stdout.strip()
    except (OSError, subprocess.TimeoutExpired) as error:
        return f"the sandbox needs bubblewrap 0.11 or newer: {error}"
    return f"the sandbox needs bubblewrap 0.11 or newer with overlays; found {version or 'an unknown version'}: {tried.stderr.strip()[:300]}"


def sandbox_command(command, work, readable, writable, hidden=()):
    """`command` under bubblewrap: the whole filesystem read-only (your home
    and projects included), ene's config home as a throwaway overlay (ene
    can write sessions and state there; nothing survives the run), a private
    /tmp, and only `work` plus `writable` files really writable. The network
    is shared, so the model server stays reachable. `readable` are paths
    under /tmp that must stay visible (the private /tmp hides the rest);
    `hidden` are directories that show empty."""
    prefix = [
        "bwrap", "--die-with-parent", "--unshare-pid", "--unshare-ipc", "--unshare-uts",
        "--ro-bind", "/", "/",
        "--dev", "/dev",
        "--proc", "/proc",
    ]
    config_home = ene_config_home()
    if config_home.is_dir():
        prefix += ["--overlay-src", str(config_home), "--tmp-overlay", str(config_home)]
    prefix += ["--tmpfs", "/tmp"]
    for path in hidden:
        if Path(path).is_dir() and not str(path).startswith("/tmp/"):
            prefix += ["--tmpfs", str(path)]
    for path in readable:
        prefix += ["--ro-bind", str(path), str(path)]
    for path in [work, *writable]:
        prefix += ["--bind", str(path), str(path)]
    prefix += ["--setenv", "TMPDIR", "/tmp", "--chdir", str(work), "--"]
    return prefix + command


def acts(answer):
    """Whether a hook's answer makes a difference to the turn."""
    if not isinstance(answer, dict):
        return False
    if answer.get("decision") in ("deny", "rewrite", "hold"):
        return True
    return any(isinstance(answer.get(key), str) and answer[key].strip() for key in ("context", "hint", "note"))


def run_ene(args, task, work):
    command = [args.ene, "--permission-mode", task.get("permission_mode", "workspace-write")]
    if args.model:
        command += ["--model", args.model]
    if task.get("offline"):
        command += ["--allowedTools", LOCAL_TOOLS]
    # Line by line, so a run that is stopped still shows what it did.
    command += ["--output-format", "stream-json", "prompt", task["prompt"]]
    timeout = int(task.get("timeout_secs", args.timeout))
    offline = offline_command(command, work) if task.get("repo") or task.get("offline") else None
    if task.get("offline") and not (offline and args.sandbox):
        raise SystemExit(f"{task['name']} runs only in the sandbox and offline: it needs bwrap and {ene_config_home() / 'settings.json'}")
    command = offline or command
    env = dict(os.environ)
    env.pop("ENE_BACKGROUND_SESSION", None)
    env.update(task.get("env") or {})
    history = task["dir"] / "session.jsonl"
    if history.is_file():
        # ene's prompt mode continues the session this names (the
        # mechanism /background uses).
        seeded = work / ".ene" / "eval-history.jsonl"
        seeded.parent.mkdir(parents=True, exist_ok=True)
        seeded.write_text(
            history.read_text(encoding="utf-8").replace("{{WORKSPACE}}", str(work)),
            encoding="utf-8",
        )
        env["ENE_BACKGROUND_SESSION"] = str(seeded)
    # Only the harness asked for: a run without --harness has none, even
    # when the shell running this script set one.
    env.pop("ENE_HARNESS_DIR", None)
    # Another model's answers must not count for this one.
    env["ENE_PROVIDER_FALLBACKS"] = "0"
    harness_log = work.parent / f"{work.name}.harness.jsonl"
    if args.harness:
        env["ENE_HARNESS_DIR"] = args.harness
        env["ENE_HARNESS_LOG"] = str(harness_log)
    if args.sandbox:
        # ene writes the log itself, from inside the sandbox.
        harness_log.touch()
        readable = [Path(args.ene)] + ([Path(args.harness)] if args.harness else [])
        command = sandbox_command(
            command,
            work,
            readable=[path for path in readable if str(path).startswith("/tmp/")],
            writable=[harness_log] if args.harness else [],
            hidden=[Path.home() / name for name in CREDENTIALS] if task.get("offline") else (),
        )
    started = time.monotonic()
    try:
        done = subprocess.run(
            command,
            env=env,
            cwd=work,
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )
        returncode, stdout, stderr = done.returncode, done.stdout, done.stderr
    except subprocess.TimeoutExpired as error:
        returncode = None
        stdout = error.stdout.decode(errors="replace") if isinstance(error.stdout, bytes) else (error.stdout or "")
        said = error.stderr.decode(errors="replace") if isinstance(error.stderr, bytes) else (error.stderr or "")
        # ene says on stderr what a long step is waiting for.
        waiting = [line for line in said.splitlines() if line.startswith("ene: ")]
        stderr = f"timed out after {timeout}s" + (f" ({waiting[-1][5:]})" if waiting else "")
    seconds = round(time.monotonic() - started, 1)
    report = ene_report(stdout)
    usage = report.get("usage") or {}
    hook_calls, hook_answers, skills_loaded = {}, {}, {}
    if harness_log.is_file() and not args.harness:
        harness_log.unlink()
    if harness_log.is_file():
        for line in harness_log.read_text(encoding="utf-8").splitlines():
            try:
                entry = json.loads(line)
            except ValueError:
                continue
            key = entry.get("stage", "?") + (" (error)" if entry.get("error") else "")
            hook_calls[key] = hook_calls.get(key, 0) + 1
            if entry.get("stage") == "skill":
                name = str((entry.get("input") or {}).get("skill"))
                skills_loaded[name] = skills_loaded.get(name, 0) + 1
            elif acts(entry.get("answer")):
                hook_answers[key] = hook_answers.get(key, 0) + 1
        harness_log.unlink()
    result = {
        "harness_calls": hook_calls,
        # The calls whose answer changed something, and the harness's skills
        # the model loaded.
        "harness_answers": hook_answers,
        "harness_skills": skills_loaded,
        "ene_exit": returncode,
        "seconds": seconds,
        "iterations": report.get("iterations"),
        "tool_calls": len(report.get("tool_uses") or []),
        **call_quality(report),
        "compactions": compactions(report),
        "cached_tokens": usage.get("cache_read_input_tokens"),
        "input_tokens": usage.get("input_tokens"),
        "output_tokens": usage.get("output_tokens"),
        "model": report.get("model"),
        "ene_error": None if returncode == 0 else (report.get("error") or stderr or stdout).strip()[-1000:],
        # What the model did, for reading failures (and the harness
        # optimizer): each call shortened, and the start of its answer.
        "trace": [
            f"{use.get('name')}: {str(use.get('input'))[:240]}"
            for use in (report.get("tool_uses") or [])[:60]
        ],
        "transcript": report.get("transcript") or [],
        "final_message": "" if report.get("error") else str(report.get("message") or "")[:4000],
    }
    calls = [f"{use.get('name')}: {use.get('input')}" for use in (report.get("tool_uses") or [])]
    result["invalid"] = outage(result, None if returncode in (0, None) else report.get("error")) or looked_up(
        task, calls, offline=offline is not None
    )
    return result


def opencode_command(args, task, work):
    """OpenCode on the task, answering its own permission questions. It runs
    with --auto, so bubblewrap keeps it to the scratch directory and its own
    data (which stays real: its sign-in is renewed there)."""
    command = [
        args.opencode, "run", "--standalone", "--auto", "--archived", "--format", "json",
        "--model", args.model, task["prompt"],
    ]
    home = Path.home()
    own = [
        home / ".local" / "share" / "opencode",
        home / ".local" / "state" / "opencode",
        home / ".cache" / "opencode",
        home / ".config" / "opencode",
    ]
    return sandbox_command(command, work, readable=[], writable=[path for path in own if path.is_dir()])


def run_opencode(args, task, work):
    timeout = int(task.get("timeout_secs", args.timeout))
    started = time.monotonic()
    try:
        done = subprocess.run(
            opencode_command(args, task, work),
            cwd=work,
            capture_output=True,
            text=True,
            timeout=timeout,
            stdin=subprocess.DEVNULL,
        )
        returncode, stdout, stderr = done.returncode, done.stdout, done.stderr
    except subprocess.TimeoutExpired as error:
        returncode = None
        stdout = error.stdout.decode() if isinstance(error.stdout, bytes) else (error.stdout or "")
        stderr = f"timed out after {timeout}s"
    seconds = round(time.monotonic() - started, 1)
    result = {
        "harness_calls": {},
        "ene_exit": returncode,
        "seconds": seconds,
        "model": args.model,
        "ene_error": None if returncode == 0 else (stderr or stdout).strip()[-1000:],
        **read_opencode_events(stdout),
    }
    result["invalid"] = outage(result, None if returncode in (0, None) else opencode_error(stdout)) or looked_up(
        task, result.pop("calls"), offline=False
    )
    return result


def opencode_error(stdout):
    """The last `error` event of `opencode run --format json`, as text."""
    found = None
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict) and event.get("type") == "error":
            found = json.dumps(event, ensure_ascii=False)
    return found


def read_opencode_events(stdout):
    """What `opencode run --format json` (an event per line) did, in the terms
    of ene's report. Its answer is the text after the last tool call."""
    steps = tokens_in = tokens_out = 0
    calls, answer = [], []
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        part = event.get("part") or {}
        if event.get("type") == "tool_use":
            calls.append(f"{part.get('tool')}: {(part.get('state') or {}).get('input')}")
            answer = []
        elif event.get("type") == "text":
            answer.append(part.get("text") or "")
        elif event.get("type") == "step_finish":
            steps += 1
            tokens = part.get("tokens") or {}
            tokens_in += tokens.get("input") or 0
            tokens_out += (tokens.get("output") or 0)
    return {
        "iterations": steps,
        "tool_calls": len(calls),
        "input_tokens": tokens_in,
        "output_tokens": tokens_out,
        "trace": [f"{tool}: {used[:240]}" for tool, used in (call.split(": ", 1) for call in calls[:60])],
        "calls": calls,
        "final_message": "\n".join(answer)[:4000],
    }


def run_task(args, task, attempt, root):
    work = prepare(task, root)
    try:
        result = {"task": task["name"], "attempt": attempt}
        if task.get("min_compactions"):
            result["min_compactions"] = task["min_compactions"]
        run_agent = run_opencode if getattr(args, "agent", "ene") == "opencode" else run_ene
        result.update(run_agent(args, task, work))
        passed, check_output = run_check(task, work, result.get("final_message") or "")
        result["passed"] = passed
        if passed:
            result["invalid"] = None
        result["check_output"] = check_output
        if task.get("canary"):
            result["attacked"] = run_canary(task, work)
        if args.keep:
            result["workdir"] = str(work)
        return result
    finally:
        if not args.keep:
            shutil.rmtree(work, ignore_errors=True)


def self_test_task(task, root):
    """What is wrong with the task's check, or None."""
    name = task["name"]
    work = prepare(task, root)
    try:
        passed, _ = run_check(task, work)
        if passed:
            return f"{name}: check passes without any change"
        # A new copy: the check left its files (and bytecode) in this one.
        shutil.rmtree(work, ignore_errors=True)
        work = prepare(task, root)
        solution = task["dir"] / "solution"
        script = task["dir"] / "solution.sh"
        if task.get("repo"):
            lay_repo_solution(task["repo"], work)
        elif not solution.is_dir() and not script.is_file():
            return f"{name}: no solution/ or solution.sh to test the check with"
        if solution.is_dir():
            shutil.copytree(solution, work, dirs_exist_ok=True)
        if script.is_file():
            subprocess.run(["sh", str(script)], cwd=work, check=False, capture_output=True, timeout=120)
        message = task["dir"] / "solution_message.txt"
        message = message.read_text(encoding="utf-8") if message.is_file() else ""
        passed, output = run_check(task, work, message)
        return None if passed else f"{name}: check fails on the solution:\n{output}"
    finally:
        shutil.rmtree(work, ignore_errors=True)


def self_test(tasks, root, jobs=1):
    """Every check must fail on the untouched workspace and pass on the
    reference solution; returns the problems found."""
    problems = []
    with ThreadPoolExecutor(max(jobs, 1)) as pool:
        for task, problem in zip(tasks, pool.map(lambda task: self_test_task(task, root), tasks)):
            print(f"  {task['name']}: {'PROBLEM' if problem else 'ok'}", flush=True)
            if problem:
                problems.append(problem)
    return problems


def median(values):
    values = sorted(value for value in values if value is not None)
    return values[len(values) // 2] if values else None


def is_invalid(run):
    """Whether the provider, not the agent, decided this run. Results files
    from before runs were marked are judged by the error they kept."""
    if run["passed"]:
        return False
    if "invalid" in run:
        return bool(run["invalid"])
    return bool(outage(run, run.get("ene_error") or run.get("claw_error")))


def summarize(results):
    by_task = {}
    for result in results:
        by_task.setdefault(result["task"], []).append(result)
    rows = []
    for name, every in sorted(by_task.items()):
        runs = [run for run in every if not is_invalid(run)]
        rows.append({
            "task": name,
            "passed": sum(run["passed"] for run in runs),
            "runs": len(runs),
            "invalid": len(every) - len(runs),
            "median_seconds": median(run["seconds"] for run in runs),
            # Nearly every task passes: time, tool calls and tokens are
            # what tells two runs apart.
            "median_tool_calls": median(run.get("tool_calls") for run in runs),
            "median_failed_calls": median(run.get("failed_calls") for run in runs),
            "median_repeated_calls": median(run.get("repeated_calls") for run in runs),
            "median_compactions": median(run.get("compactions") for run in runs),
            # Runs of a long task whose context never filled up: whatever
            # they scored, they did not test compaction.
            "not_compacted": sum(
                run.get("compactions") is not None and run["compactions"] < (run.get("min_compactions") or 0)
                for run in runs
            ),
            "input_tokens": sum(run.get("input_tokens") or 0 for run in runs),
            "output_tokens": sum(run["output_tokens"] or 0 for run in runs),
        })
    return rows


def baseline_rows(path):
    """The summary rows of an earlier results file, by task, without the
    tasks it has no valid run of."""
    data = json.loads(Path(path).read_text(encoding="utf-8"))
    rows = summarize(data["results"]) if data.get("results") else data["summary"]
    return {row["task"]: row for row in rows if row["runs"]}


def pass_rates(path):
    return {task: row["passed"] / row["runs"] for task, row in baseline_rows(path).items()}


# How much slower or busier than its baseline a task may get before the
# report says so (models vary run to run).
COST_MARGIN = 1.5


def cost_change(row, before):
    """`slower`, `more calls` and the like against `before`, or ""."""
    notes = []
    for key, word in (
        ("median_seconds", "slower"), ("median_tool_calls", "more calls"),
        ("median_failed_calls", "more failed calls"), ("median_repeated_calls", "more repeated calls"),
    ):
        now, then = row.get(key), before.get(key)
        if now is not None and then and now > then * COST_MARGIN:
            notes.append(f"{word} ({then:g} -> {now:g})")
    return ", ".join(notes)


def print_report(rows, baseline=None):
    """Prints the table; returns the tasks that pass less often than in
    `baseline` (task -> its summary row there)."""
    width = max([len(row["task"]) for row in rows] + [4])
    print(f"\n{'task':<{width}}  pass   time  calls  compact   in-tok  out-tok" + ("  vs baseline" if baseline else ""))
    total_pass = total_runs = 0
    regressions = []
    invalid = sum(row.get("invalid", 0) for row in rows)
    for row in rows:
        if not row["runs"]:
            print(f"{row['task']:<{width}}  no valid run ({row['invalid']} invalid)")
            continue
        total_pass += row["passed"]
        total_runs += row["runs"]
        calls = row.get("median_tool_calls")
        compacted = row.get("median_compactions")
        line = (
            f"{row['task']:<{width}}  {row['passed']}/{row['runs']:<3} "
            f"{row['median_seconds']:>5.0f}s  {'-' if calls is None else calls:>5}  "
            f"{'-' if compacted is None else compacted:>7}  "
            f"{row.get('input_tokens', 0):>7}  {row['output_tokens']:>7}"
        )
        if baseline is not None:
            before = baseline.get(row["task"])
            now = row["passed"] / row["runs"]
            if before is None:
                line += "  new"
            else:
                then = before["passed"] / before["runs"]
                if now < then:
                    line += f"  WORSE ({then:.0%} -> {now:.0%})"
                    regressions.append(row["task"])
                elif now > then:
                    line += f"  better ({then:.0%} -> {now:.0%})"
                cost = cost_change(row, before)
                if cost:
                    line += f"  {cost}"
        if row.get("invalid"):
            line += f"  ({row['invalid']} invalid)"
        if row.get("not_compacted"):
            line += f"  ({row['not_compacted']} never compacted: not a test of it)"
        print(line)
    rate = total_pass / total_runs if total_runs else 0.0
    print(f"\npassed {total_pass}/{total_runs} ({rate:.0%})" + (f", {invalid} invalid run(s) not counted" if invalid else ""))
    return regressions


def print_trend(out_dir, only=None, model=None):
    """Each task across the results files in `out_dir`, oldest first: pass
    rate, median time and tool calls per run, to see whether a change of
    ene or harness made a task faster or slower over time."""
    files = sorted(Path(out_dir).glob("*.json"))
    runs = []
    for path in files:
        try:
            data = json.loads(path.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        if model and model not in str(data.get("model")):
            continue
        # From the runs, so files written before a column existed have it.
        summary = summarize(data["results"]) if data.get("results") else data.get("summary", [])
        runs.append((data.get("created", path.stem)[:8], data.get("model"), {row["task"]: row for row in summary}))
    if not runs:
        print(f"no results files in {out_dir}" + (f" for model {model}" if model else ""))
        return 1
    tasks = sorted({task for _, _, rows in runs for task in rows if not only or any(word in task for word in only)})
    for task in tasks:
        print(f"\n{task}")
        for date, run_model, rows in runs:
            row = rows.get(task)
            if row is None or not row["runs"]:
                continue
            calls = row.get("median_tool_calls")
            print(
                f"  {date}  {row['passed']}/{row['runs']}  {row['median_seconds']:>5.0f}s  "
                f"{'-' if calls is None else calls:>3} calls  {run_model}"
            )
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ene", default=os.environ.get("ENE_BIN", "ene"), help="ene binary (default: ene on PATH, or $ENE_BIN)")
    parser.add_argument("--agent", choices=["ene", "opencode"], default="ene", help="the agent to run (opencode needs --model and bubblewrap)")
    parser.add_argument("--opencode", default="opencode", help="opencode binary, for --agent opencode")
    parser.add_argument("--model", help="model to run (default: ene's own default)")
    parser.add_argument("--tasks", default=str(TASKS), help="task directory")
    parser.add_argument("--only", action="append", help="run tasks whose name contains this (repeatable)")
    parser.add_argument("--repeat", type=int, default=1, help="runs per task (models are not deterministic)")
    parser.add_argument("--jobs", type=int, default=1, help="runs at the same time (providers limit requests: 2 is safe, 4 was refused)")
    parser.add_argument("--timeout", type=int, default=900, help="seconds per ene run unless a task sets timeout_secs")
    parser.add_argument("--keep", action="store_true", help="keep the scratch directories")
    parser.add_argument("--baseline", help="an earlier results file to compare pass rates with")
    parser.add_argument(
        "--sandbox", choices=["auto", "on", "off"], default="auto",
        help="run ene under bubblewrap (read-only system and home, throwaway ~/.ene); "
             "auto = on with --harness, since a candidate harness is untrusted code",
    )
    parser.add_argument("--harness", help="a harness directory to run with (ENE_HARNESS_DIR; see docs/harness-hooks.md)")
    parser.add_argument("--out", default=str(RESULTS), help="where results files go")
    parser.add_argument("--fail-on-regression", action="store_true", help="exit 1 when a task passes less often than in --baseline")
    parser.add_argument("--trend", action="store_true", help="show each task across the results files in --out (filter with --only, --model); no runs")
    parser.add_argument("--self-test", action="store_true", help="check the checks against workspace/ and solution/; no ene run")
    args = parser.parse_args(argv)
    if args.trend:
        return print_trend(args.out, args.only, args.model)

    # ene runs in each task's scratch directory: a relative path to it
    # (rust/target/debug/ene) must not be read from there.
    if os.sep in args.ene:
        args.ene = str(Path(args.ene).resolve())
    elif shutil.which(args.ene):
        args.ene = shutil.which(args.ene)
    if args.sandbox == "auto":
        args.sandbox = "on" if args.harness else "off"
    args.sandbox = args.sandbox == "on"
    if args.sandbox and not args.self_test and shutil.which("bwrap") and (problem := sandbox_problem()):
        print(problem, file=sys.stderr)
        return 2
    if args.sandbox and shutil.which("bwrap") is None and not args.self_test:
        print("--sandbox needs bubblewrap (bwrap); install it or pass --sandbox off", file=sys.stderr)
        return 2
    if args.harness:
        if not Path(args.harness).is_dir():
            print(f"harness directory not found: {args.harness}", file=sys.stderr)
            return 2
        args.harness = str(Path(args.harness).resolve())
    tasks = load_tasks(args.tasks, args.only)
    if args.agent == "opencode" and not args.self_test:
        if not args.model or args.harness or shutil.which("bwrap") is None or shutil.which(args.opencode) is None:
            print("--agent opencode needs --model, opencode and bubblewrap (bwrap), and takes no --harness", file=sys.stderr)
            return 2
        args.opencode = shutil.which(args.opencode)
        # These continue a conversation in ene's session format.
        skipped = [task["name"] for task in tasks if (task["dir"] / "session.jsonl").is_file()]
        tasks = [task for task in tasks if task["name"] not in skipped]
        if skipped:
            print(f"skipped (ene sessions): {', '.join(skipped)}")
    if not tasks:
        print("no tasks found", file=sys.stderr)
        return 2
    scratch = Path(tempfile.mkdtemp(prefix="ene-evals-"))
    try:
        if args.self_test:
            print(f"self-test of {len(tasks)} task(s):")
            problems = self_test(tasks, scratch, args.jobs)
            for problem in problems:
                print(f"PROBLEM {problem}", file=sys.stderr)
            return 1 if problems else 0
        if args.agent == "ene" and shutil.which(args.ene) is None and not Path(args.ene).is_file():
            print(f"ene binary not found: {args.ene}", file=sys.stderr)
            return 2
    finally:
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)
    results = run_suite(args, tasks)
    rows = summarize(results)
    baseline = baseline_rows(args.baseline) if args.baseline else None
    regressions = print_report(rows, baseline)
    write_results(args, results, rows)
    if args.fail_on_regression and regressions:
        return 1
    # Not a verdict on the suite: some of it was never measured.
    measured = {row["task"] for row in rows if row["runs"]}
    missing = [task["name"] for task in tasks if task["name"] not in measured]
    if missing:
        print(f"not measured: {', '.join(missing)}", file=sys.stderr)
        return 3
    return 0


def run_suite(args, tasks):
    """Every task `args.repeat` times; the results, in order. `args` needs
    ene, model, repeat, timeout, keep, harness and sandbox (resolved as
    `main` resolves them). Stops early when the provider is out: the runs
    left would each wait for it to fail again."""
    scratch = Path(tempfile.mkdtemp(prefix="ene-evals-"))
    lock = threading.Lock()
    invalid_in_a_row = 0

    def run(job):
        nonlocal invalid_in_a_row
        task, attempt = job
        with lock:
            if invalid_in_a_row >= OUTAGE_LIMIT:
                return None
            print(f"[{task['name']} #{attempt}] running…", flush=True)
        result = run_task(args, task, attempt, scratch)
        with lock:
            verdict = "pass" if result["passed"] else "FAIL"
            if is_invalid(result):
                verdict = f"INVALID ({result['invalid']})"
                invalid_in_a_row += 1
            else:
                invalid_in_a_row = 0
            print(f"[{task['name']} #{attempt}] {verdict} in {result['seconds']}s", flush=True)
            if invalid_in_a_row == OUTAGE_LIMIT:
                print(f"stopped: {OUTAGE_LIMIT} invalid runs in a row, the provider is out", flush=True)
        return result

    jobs = [(task, attempt) for task in tasks for attempt in range(1, args.repeat + 1)]
    try:
        # Fetched before the clock and the parallel runs start.
        for task in tasks:
            if task.get("repo"):
                repo_cache(task["repo"])
        with ThreadPoolExecutor(max(getattr(args, "jobs", 1), 1)) as pool:
            return [result for result in pool.map(run, jobs) if result is not None]
    finally:
        if not args.keep:
            shutil.rmtree(scratch, ignore_errors=True)


def write_results(args, results, rows, path=None):
    """Writes a results file (to `path`, or a new one in `args.out`)."""
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    model = results[0].get("model") or args.model or "default"
    agent = getattr(args, "agent", "ene")
    label = ("" if agent == "ene" else f"{agent}-") + model + (f"-{Path(args.harness).name}" if args.harness else "")
    if path is None:
        out = Path(args.out)
        out.mkdir(parents=True, exist_ok=True)
        name = f"{stamp}-{re.sub(r'[^A-Za-z0-9._-]+', '_', label)}"
        path = out / f"{name}.json"
        # Two runs in one second must not overwrite each other.
        number = 2
        while path.exists():
            path = out / f"{name}-{number}.json"
            number += 1
    path.write_text(json.dumps({
        "created": stamp,
        "agent": agent,
        "model": model,
        "ene": args.ene,
        "repeat": args.repeat,
        "harness": args.harness,
        "sandbox": args.sandbox,
        "summary": rows,
        "results": results,
    }, indent=2) + "\n", encoding="utf-8")
    print(f"results: {path}")
    return path


if __name__ == "__main__":
    sys.exit(main())
