#!/usr/bin/env python3
"""Runs the ene binary against scripted model replies: no network, no cost.

Where run-evals.py measures a real model, this checks the harness: the replies
are fixed, so a failure is ene's. Each evals/fixtures/<name>.json is

  prompt      what ene is asked (or "prompts": several runs, continuing the
              same session; each may be {"prompt", "args", "write": {...}})
  model       <provider>/<model>; every provider named in "replies" exists,
              as does "down", which nothing listens on. local/ goes to the
              provider "local"
  files       the project, by path
  settings    ene's settings.json (customProviders is added)
  env, args   added to ene's
  permission_mode  default workspace-write
  replies     {provider: [reply, ...]}, one for each request:
                {"text": ...} {"thinking": ...} {"calls": [{"name", "input"}]}
                (any of them together; "prompt_tokens" sets the usage),
                {"status": 429, "error": "..."}, {"cut": true} (the connection
                ends in the middle), {"garbage": true} (not SSE), "wait": secs
              {"repeat": n, ...} gives a reply n times. Requests without
              "stream" get a summary, unless "side" has replies.
  expect      exit       ene's exit code (default 0; a list for several runs)
              requests   {provider: count}; others must get none
              files      {path: content, or null for absent}
              message    texts the last answer or error contains
              report     {key: value} of the last JSON report
              has, lacks {provider: {request index: [texts]}} in the request
              calls      tool names run, in order
              errors     how many of them failed
              compactions  at least this many
              events     {kind: count} in the session's event log
              never_logged  texts that are nowhere in it

Every request is counted, so an unexpected one fails the fixture. Each fixture
runs twice, and both must come out the same. Exit code 1: something failed.
"""

import argparse
import collections
import concurrent.futures
import http.server
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FIXTURES = ROOT / "evals" / "fixtures"
SUMMARY = "## Objective\nGo on with the task.\n\n## Work state\nSee the messages."


class Providers:
    """The scripted providers of one run, each under /<provider>/v1."""

    def __init__(self, replies):
        self.replies = {name: expand(script) for name, script in replies.items()}
        self.requests = {name: [] for name in self.replies}
        self.side = []
        self.problems = []
        self.first_action = None
        self.started = time.monotonic()
        self.lock = threading.Lock()
        outer = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_):
                pass

            def do_GET(self):
                self.reply_json(200, {"data": [{"id": "m", "object": "model"}]})

            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
                outer.answer(self, self.path.split("/")[1], body)

            def reply_json(self, status, value):
                data = json.dumps(value).encode()
                self.send_response(status)
                self.send_header("content-type", "application/json")
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.port = self.server.server_address[1]
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

    def answer(self, http_request, provider, body):
        with self.lock:
            if not body.get("stream"):
                self.side.append({"provider": provider, "body": body})
                script = self.replies.get("side")
                reply = script.pop(0) if script else {"text": SUMMARY}
                index = len(self.side)
            elif provider not in self.requests:
                self.problems.append(f"a request to {provider}, which has no replies")
                reply, index = {"status": 400, "error": "unexpected"}, 0
            else:
                index = len(self.requests[provider])
                self.requests[provider].append(body)
                script = self.replies[provider]
                if index >= len(script):
                    self.problems.append(f"request {index} to {provider} has no scripted reply")
                    reply = {"status": 400, "error": "no scripted reply"}
                else:
                    reply = script[index]
            if reply.get("calls") and self.first_action is None:
                self.first_action = time.monotonic() - self.started
        time.sleep(reply.get("wait", 0))
        try:
            if "status" in reply:
                error = {"message": reply.get("error", "scripted error"), "type": "scripted"}
                http_request.reply_json(reply["status"], {"error": error})
            elif body.get("stream"):
                self.stream(http_request, provider, index, reply)
            else:
                http_request.reply_json(200, {
                    "id": "side", "model": body.get("model"),
                    "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": reply["text"]}}],
                    "usage": {"prompt_tokens": 100, "completion_tokens": 20},
                })
        except (BrokenPipeError, ConnectionResetError):
            pass

    def stream(self, http_request, provider, index, reply):
        http_request.send_response(200)
        http_request.send_header("content-type", "text/event-stream")
        http_request.send_header("connection", "close")
        http_request.end_headers()
        http_request.close_connection = True

        def send(delta, finish=None, **more):
            chunk = {"id": f"{provider}-{index}", "model": "m", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}], **more}
            http_request.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
            http_request.wfile.flush()

        if reply.get("garbage"):
            http_request.wfile.write(b"data: {\"choices\": [{\"delta\": oops\n\n")
            return
        if "thinking" in reply:
            send({"reasoning_content": reply["thinking"]})
        if "text" in reply:
            send({"content": reply["text"]})
        for at, call in enumerate(reply.get("calls", [])):
            arguments = call.get("raw") or json.dumps(call.get("input", {}))
            if reply.get("cut"):
                arguments = arguments[: len(arguments) // 2]
            function = {"name": call["name"], "arguments": arguments}
            send({"tool_calls": [{"index": at, "id": f"call_{provider}_{index}_{at}", "type": "function", "function": function}]})
        if reply.get("cut"):
            return
        usage = {"prompt_tokens": reply.get("prompt_tokens", 1000), "completion_tokens": reply.get("completion_tokens", 20)}
        if "cached_tokens" in reply:
            usage["prompt_tokens_details"] = {"cached_tokens": reply["cached_tokens"]}
        send({}, reply.get("finish") or ("tool_calls" if reply.get("calls") else "stop"), usage=usage)
        http_request.wfile.write(b"data: [DONE]\n\n")


def expand(script):
    replies = []
    for reply in script:
        reply = dict(reply)
        replies += [reply] * reply.pop("repeat", 1)
    return replies


def environment(fixture, home, port):
    keep = ("PATH", "LANG", "LC_ALL", "TERM", "USER", "TMPDIR")
    env = {name: os.environ[name] for name in keep if name in os.environ}
    env.update({
        "HOME": str(home), "ENE_CONFIG_HOME": str(home / ".ene"),
        "ENE_MODELS_CATALOG": "0", "ENE_LEARNING": "0", "ENE_AUTO_MEMORY": "0",
        "GIT_CONFIG_GLOBAL": "/dev/null", "NO_COLOR": "1",
    })
    if "local" in fixture["replies"]:
        env["ENE_LOCAL_BASE_URL"] = f"http://127.0.0.1:{port}/local/v1"
    env.update(fixture.get("env", {}))
    return env


def custom_providers(fixture, port):
    providers = {
        name: {"baseUrl": f"http://127.0.0.1:{port}/{name}/v1", "apiKey": f"synthetic-{name}"}
        for name in fixture["replies"] if name not in ("local", "side")
    }
    # Port 9 (discard) has no listener.
    providers["down"] = {"baseUrl": "http://127.0.0.1:9/v1", "apiKey": "synthetic-down"}
    return providers


def write_files(work, files):
    for name, content in files.items():
        path = work / name
        if content is None:
            path.unlink(missing_ok=True)
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")


def events_of(stdout):
    for line in stdout.splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            continue
        if isinstance(event, dict):
            yield event


def sent_results(requests):
    """Every tool result ene sent back, once: [(call id, name, input, output)]."""
    calls, results = {}, {}
    for request in requests:
        for message in request.get("messages", []):
            for call in message.get("tool_calls") or []:
                calls[call["id"]] = (call["function"]["name"], call["function"]["arguments"])
            if message.get("role") == "tool":
                results.setdefault(message["tool_call_id"], str(message.get("content")))
    return [(call, *calls.get(call, ("?", "")), output) for call, output in results.items()]


def run_once(args, fixture):
    root = Path(tempfile.mkdtemp(prefix="ene-fixture-"))
    work, home = root / "work", root / "home"
    (home / ".ene").mkdir(parents=True)
    work.mkdir()
    write_files(work, fixture.get("files", {}))
    providers = Providers(fixture["replies"])
    settings = dict(fixture.get("settings", {}))
    settings["customProviders"] = custom_providers(fixture, providers.port)
    (home / ".ene" / "settings.json").write_text(json.dumps(settings), encoding="utf-8")
    env = environment(fixture, home, providers.port)
    for command in (["init", "-q"], ["add", "-A"], ["-c", "user.name=e", "-c", "user.email=e@e", "commit", "-qm", "start", "--allow-empty"]):
        subprocess.run(["git", *command], cwd=work, env=env, check=True)
    if "prompts" in fixture:
        # Runs of one session, as a restart continues it.
        session = work / ".ene" / "fixture-session.jsonl"
        write_files(work, {".ene/fixture-session.jsonl": json.dumps({
            "type": "session_meta", "version": 1, "session_id": "session-fixture", "model": fixture["model"],
            "workspace_root": str(work), "created_at_ms": 1767225600000, "updated_at_ms": 1767225600000}) + "\n"})
        env["ENE_BACKGROUND_SESSION"] = str(session)
    exits, answers, usage, stderr, report = [], [], {}, "", {}
    try:
        for run in fixture.get("prompts") or [fixture["prompt"]]:
            run = {"prompt": run} if isinstance(run, str) else run
            write_files(work, run.get("write", {}))
            command = [args.ene, "--model", fixture["model"], "--permission-mode", fixture.get("permission_mode", "workspace-write"),
                       "--output-format", "stream-json", *fixture.get("args", []), *run.get("args", []), "prompt", run["prompt"]]
            process = subprocess.Popen(command, cwd=work, env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            try:
                stdout, said = process.communicate(timeout=run.get("kill_after", args.timeout))
                exits.append(process.returncode)
            except subprocess.TimeoutExpired:
                process.kill()
                stdout, said = process.communicate()
                exits.append("killed" if "kill_after" in run else "timeout")
            stderr += said
            answer = ""
            for event in events_of(stdout):
                if event.get("type") == "result":
                    report = event
                for key in ("message", "result", "error"):
                    if isinstance(event.get(key), str):
                        answer = event[key]
                for name, count in (event.get("usage") or {}).items():
                    if isinstance(count, int) and event.get("type") == "result":
                        usage[name] = usage.get(name, 0) + count
            answers.append(answer or said)
        # None when nobody asked for one, not 0.
        seconds = time.monotonic() - providers.started
        logs = "".join(path.read_text(encoding="utf-8") for path in sorted((home / ".ene" / "events").glob("*.jsonl")))
        files = {name: (work / name).read_text(encoding="utf-8") if (work / name).is_file() else None
                 for name in fixture["expect"].get("files", {})}
    finally:
        providers.close()
        if args.keep:
            (root / "requests.json").write_text(json.dumps(providers.requests, indent=1))
            (root / "stderr.txt").write_text(stderr)
            print(f"  kept {root}")
        else:
            shutil.rmtree(root, ignore_errors=True)
    everything = [request for requests in providers.requests.values() for request in requests]
    results = sent_results(everything)
    seen, repeated = set(), 0
    for _, name, arguments, _ in results:
        repeated += (name, arguments) in seen
        seen.add((name, arguments))
    return {
        "exit": exits,
        "requests": {name: len(requests) for name, requests in providers.requests.items() if name != "side"},
        "side_requests": len(providers.side),
        # The same order each time, or the prompt cache is lost.
        "tools": [[tool["function"]["name"] for tool in request.get("tools") or []] for request in everything],
        "calls": [name for _, name, _, _ in results],
        "failed_calls": sum(is_error(output) for *_, output in results),
        "repeated_calls": repeated,
        "compactions": max((compactions(request) for request in everything), default=0),
        "usage": usage or None,
        "files": files,
        "problems": providers.problems,
        "verification": report.get("verification"),
        "events": dict(collections.Counter(json.loads(line)["kind"] for line in logs.splitlines())),
        "_logs": logs,
        "_report": report,
        "_answers": answers,
        "_bodies": providers.requests,
        "_side": providers.side,
        "_stderr": stderr,
        "_seconds": round(seconds, 2),
        "_first_action": providers.first_action and round(providers.first_action, 2),
    }


def is_error(output):
    return bool(re.match(r"(Error|error|Not run|Permission|tool .* denied)", output)) or "needs approval" in output


def compactions(request):
    text = json.dumps(request.get("messages", []))
    return text.count("This session is being continued from a previous conversation")


def check(fixture, run):
    """What of `expect` did not happen."""
    expect, wrong = fixture["expect"], list(run["problems"])

    def differs(what, got, wanted):
        if got != wanted:
            wrong.append(f"{what}: {got!r}, expected {wanted!r}")

    exits = expect.get("exit", 0)
    differs("exit", run["exit"], exits if isinstance(exits, list) else [exits] * len(run["exit"]))
    wanted = {name: 0 for name in run["requests"]}
    wanted.update(expect.get("requests", {}))
    if "requests" in expect:
        differs("requests", run["requests"], wanted)
    for name, content in expect.get("files", {}).items():
        differs(name, run["files"][name], content)
    if "calls" in expect:
        differs("calls", run["calls"], expect["calls"])
    if "errors" in expect:
        differs("failed calls", run["failed_calls"], expect["errors"])
    for key, value in expect.get("report", {}).items():
        differs(f"report {key}", run["_report"].get(key), value)
    for kind, count in expect.get("events", {}).items():
        differs(f"{kind} events", run["events"].get(kind, 0), count)
    for text in expect.get("never_logged", []):
        if text in run["_logs"]:
            wrong.append(f"the event log has {text!r}")
    if run["compactions"] < expect.get("compactions", 0):
        wrong.append(f"compacted {run['compactions']} times, expected {expect['compactions']}")
    for text in expect.get("message", []):
        if text not in run["_answers"][-1]:
            wrong.append(f"the answer lacks {text!r}: {run['_answers'][-1][:300]!r}")
    for key, present in (("has", True), ("lacks", False)):
        for provider, requests in expect.get(key, {}).items():
            bodies = [side["body"] for side in run["_side"]] if provider == "side" else run["_bodies"].get(provider, [])
            for index, texts in requests.items():
                if int(index) >= len(bodies) or -int(index) > len(bodies):
                    wrong.append(f"{provider} got no request {index}")
                    continue
                # Text as the model reads it, and the tools' definitions as sent.
                body = json.dumps(bodies[int(index)], ensure_ascii=False)
                for text in texts:
                    if (json.dumps(text, ensure_ascii=False)[1:-1] in body or text in json.dumps(bodies[int(index)].get("tools"))) != present:
                        wrong.append(f"request {index} to {provider} {'lacks' if present else 'has'} {text!r}")
    return wrong


def normalized(run):
    return {key: value for key, value in run.items() if not key.startswith("_")}


def run_fixture(args, path):
    fixture = json.loads(path.read_text(encoding="utf-8"))
    runs = [run_once(args, fixture) for _ in range(args.repeat)]
    wrong = check(fixture, runs[0])
    for later in runs[1:]:
        for key, value in normalized(runs[0]).items():
            if normalized(later)[key] != value:
                wrong.append(f"not the same twice: {key} {value!r}, then {normalized(later)[key]!r}")
    row = {"fixture": path.stem, "passed": not wrong, "wrong": wrong, **normalized(runs[0]),
           "seconds": [run["_seconds"] for run in runs], "first_action_seconds": [run["_first_action"] for run in runs]}
    row.pop("files")
    row.pop("tools")
    row["tool_definition_chars"] = [len(json.dumps(request.get("tools"))) for requests in runs[0]["_bodies"].values() for request in requests][:1]
    return row, runs[0]["_stderr"]


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--ene", default=str(ROOT / "rust" / "target" / "debug" / "ene"))
    parser.add_argument("--fixtures", type=Path, default=FIXTURES)
    parser.add_argument("--only", action="append", help="fixtures whose name contains this (repeatable)")
    parser.add_argument("--repeat", type=int, default=2)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--timeout", type=int, default=90)
    parser.add_argument("--keep", action="store_true", help="keep the scratch directories, with requests.json")
    parser.add_argument("--out", type=Path, help="write the results here")
    parser.add_argument("--baseline", type=Path, help="earlier results to compare with")
    args = parser.parse_args(argv)
    args.ene = shutil.which(args.ene) or args.ene
    if not Path(args.ene).is_file():
        parser.error(f"no ene at {args.ene}; build it with cargo build -p rusty-claude-cli")
    paths = [path for path in sorted(args.fixtures.glob("*.json")) if not args.only or any(part in path.stem for part in args.only)]
    if not paths:
        parser.error("no such fixture")
    before = {}
    if args.baseline:
        before = {row["fixture"]: row for row in json.loads(args.baseline.read_text(encoding="utf-8"))["fixtures"]}
    rows = []
    with concurrent.futures.ThreadPoolExecutor(args.jobs) as pool:
        for row, stderr in pool.map(lambda path: run_fixture(args, path), paths):
            rows.append(row)
            print(f"{'pass' if row['passed'] else 'FAIL'}  {row['fixture']:32} {row['seconds'][0]:6.1f}s  requests {sum(row['requests'].values())}")
            for line in row["wrong"]:
                print(f"      {line}")
            if row["wrong"] and stderr.strip():
                print("      stderr: " + "\n              ".join(stderr.strip().splitlines()[-8:]))
            old = before.get(row["fixture"])
            if old:
                changes = [f"{key} {old[key]} -> {row[key]}" for key in ("passed", "requests", "calls", "failed_calls", "repeated_calls", "compactions", "usage")
                           if old.get(key) != row[key]]
                if changes:
                    print("      since the baseline: " + "; ".join(changes))
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps({"fixtures": rows}, indent=1) + "\n", encoding="utf-8")
    failed = sum(not row["passed"] for row in rows)
    print(f"{len(rows) - failed} of {len(rows)} fixtures passed")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
