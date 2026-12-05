"""The Run button scenario: run commands from a reply and send their results back.

Drives the app's own Run, Stop and Send to chat handlers through the benchmark protocol on
a seeded reply. Each command runs in a real login shell on a real pseudo-terminal, and each
result is queued to the Codex protocol playback. Checks follow
docs/plans/run-code-blocks.md, "Tests".
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import time
import uuid
from contextlib import closing
from pathlib import Path

from .core import Capture, file_sha256, write_json
from .launcher import configure_database
from .macos import FootprintReader
from .report import save_report

CHAT_ID = str(uuid.uuid5(uuid.NAMESPACE_URL, "smaller-talk/benchmark/commands-v1"))
HEADING = "# Command result:"
REPLY = "Recorded reply to the command result."
PID_FILE = "command-pids"
LARGE_LINES = 100_000
SHORT = "echo benchmark-short"
LARGE = f"seq -f 'benchmark line %.0f' 1 {LARGE_LINES}"
# The shell and a background child that ignores Ctrl+C, so Stop has a whole group to end.
STOPPED = f'sleep 600 & echo "$$ $!" > {PID_FILE}; echo ready; sleep 600'
COMMANDS = (SHORT, LARGE, STOPPED)
# A result message holds at most 32 KiB of output, plus the command and a short frame.
MESSAGE_LIMIT = 40 * 1024


def seed_reply(database: Path) -> None:
    """A chat whose one reply offers the scenario's commands, with the setting on."""
    reply = "\n\n".join(f"Step {n}:\n\n```bash\n{command}\n```" for n, command in enumerate(COMMANDS, 1))
    with closing(sqlite3.connect(database)) as connection, connection:
        connection.execute("PRAGMA foreign_keys=ON")
        connection.execute("INSERT INTO chats(id,title,created_at) VALUES(?,?,?)",
                           (CHAT_ID, "Command benchmark", 1_700_000_000_000))
        for index, (role, body) in enumerate((("user", "How do I run these?"), ("assistant", reply + "\n\nDone."))):
            connection.execute("INSERT INTO messages(id,chat_id,role,body,created_at) VALUES(?,?,?,?,?)",
                               (str(uuid.uuid5(uuid.NAMESPACE_URL, f"commands-v1/{index}")), CHAT_ID, role, body,
                                1_700_000_000_000 + index))
        payload = json.loads(connection.execute("SELECT payload FROM global_settings WHERE id=1").fetchone()[0])
        payload["run_commands_enabled"] = True
        connection.execute("UPDATE global_settings SET payload=? WHERE id=1", (json.dumps(payload),))


def alive(pid: int) -> bool:
    """Whether the process still runs. A zombie waiting to be reaped has exited."""
    state = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return bool(state) and not state.startswith("Z")


def read_pids(path: Path) -> list[int]:
    try:
        words = path.read_text().split()
    except FileNotFoundError:
        return []
    return [int(word) for word in words] if len(words) == 2 else []


def await_gone(pids: list[int], events, limit: float = 5) -> list[int]:
    """The processes still running after `limit` seconds."""
    deadline = time.monotonic() + limit
    while True:
        remaining = [pid for pid in pids if alive(pid)]
        if not remaining or time.monotonic() >= deadline:
            return remaining
        events.settle(0.1)


def verify_results(database: Path, cycles: int) -> dict:
    with closing(sqlite3.connect(f"file:{database}?mode=ro", uri=True)) as connection:
        bodies = [row[0] for row in connection.execute(
            "SELECT body FROM messages WHERE chat_id=? AND role='user' ORDER BY created_at,rowid", (CHAT_ID,))]
        turns = [row[0] for row in connection.execute("SELECT status FROM turns WHERE chat_id=?", (CHAT_ID,))]
        pending = connection.execute("SELECT count(*) FROM message_queue WHERE chat_id=?", (CHAT_ID,)).fetchone()[0]
    results = [body for body in bodies if body.startswith(HEADING)]
    expected = [(SHORT, "Exit: 0", "benchmark-short"), (LARGE, "Exit: 0", f"benchmark line {LARGE_LINES}"),
                (STOPPED, "Exit: stopped by the user", "ready")]
    expected += [expected[1]] * (cycles - 1)
    if len(results) != len(expected):
        raise ValueError(f"Expected {len(expected)} stored result messages, found {len(results)}")
    for body, (command, status, output) in zip(results, expected):
        if f"```bash\n{command}\n```" not in body or f"\n{status}\n" not in body or f"\n{output}\n" not in body:
            raise ValueError(f"The stored result of {command!r} lacks its command, '{status}' or expected output")
        if len(body.encode()) > MESSAGE_LIMIT:
            raise ValueError(f"The stored result of {command!r} exceeds the size limit: {len(body.encode())} bytes")
    if "omitted]" not in results[1]:
        raise ValueError("The large result does not say that output was omitted")
    if pending or turns != ["completed"] * len(expected):
        raise ValueError(f"Unexpected persisted execution state: turns={turns}, queue={pending}")
    return {"results": len(results), "result_bytes": [len(body.encode()) for body in results],
            "completed_turns": len(turns)}


def trial(base: Path, binary: Path, args, build: str) -> dict:
    from .browser import wait_count
    from .scenarios import (AppEvents, HarnessFailure, ScenarioFailure, await_backend_exit, bundle,
                            cleanup, seed_workspace)
    base.mkdir(mode=0o700)
    data, workspace = base / "data", base / "workspace"
    data.mkdir()
    workspace.mkdir()
    workspace_revision = seed_workspace(workspace, base)
    environment = {**os.environ, "SMALLER_TALK_DATA_DIR": str(data)}
    fixture = base / "codex-playback"
    shutil.copyfile(Path(__file__).with_name("playback.py"), fixture)
    fixture.chmod(0o700)
    environment["SMALLER_TALK_CODEX_BIN"] = str(fixture)
    fixture_config = base / "playback.json"
    # Every turn's input is a result message, which the playback checks for.
    write_json(fixture_config, {"prompt": HEADING, "response": REPLY, "chunk_chars": 80,
                                "chunk_interval_s": 0.08, "evidence_directory": str(base)})
    environment["SMALLER_TALK_BENCH_FIXTURE"] = str(fixture_config)
    with (base / "setup.log").open("w") as log:
        for command in ("db-create", "db-migrate"):
            subprocess.run([str(binary), command], env=environment, cwd=workspace,
                           stdout=log, stderr=subprocess.STDOUT, check=True, timeout=60)
    database = data / "chats.sqlite3"
    configure_database(database, "Unsent", "benchmark-playback", "low")
    seed_reply(database)
    cycles = args.command_cycles
    workload = {"protocol": 1, "scenario": "commands", "build": build, "large_command_runs": cycles,
                "commands_sha256": hashlib.sha256("\n".join(COMMANDS).encode()).hexdigest(),
                "large_output_lines": LARGE_LINES, "shell": os.environ.get("SHELL"),
                "workspace_revision": workspace_revision, "settle_s": args.settle_seconds,
                "viewport": "1120x780 logical window content; display scale inherited",
                "window": "kept above other apps' windows so that it goes on drawing",
                "launch_definition": "fresh process and database; Run button setting on; OS caches not flushed"}
    write_json(base / "workload.json", workload)
    # The scenario waits for drawn frames, and macOS draws none for a covered window.
    write_json(base / "benchmark.json", {"protocol": 1, "keep_window_visible": True})
    result = {"kind": "commands", "build": build, "pair": 0, "directory": str(base),
              "outcome": "incomplete", "binary_sha256": file_sha256(binary)}
    capture = events = app = None
    started_pids: list[int] = []
    reason = "Scenario did not finish"
    print(f"  {base.name}: commands / {build}", flush=True)
    try:
        with (base / "app.log").open("w") as log:
            app = subprocess.Popen([str(bundle(binary, base)), "benchmark", str(base)], env=environment,
                                   cwd=workspace, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT,
                                   text=True, start_new_session=True)
        result["app_pid"] = app.pid
        events = AppEvents(base / "app-events.jsonl", app)
        events.wait("boot_waiting", args.timeout)
        capture = Capture(base / "capture", app.pid, [], "smaller-talk", f"{args.label}: commands/{build}",
                          args.context, args.interval, base / "workload.json", footprint_reader=FootprintReader())
        events.capture = capture
        capture.mark("launch")
        capture.start()
        events.send("start")
        events.wait("ui_ready", args.timeout)
        if not events.wait("window_kept_visible", args.timeout)["data"]["ok"]:
            raise HarnessFailure("The benchmark window could not be kept above other windows")
        capture.mark("settle", "Wait for provider discovery and shell environment capture to exit, then warm up")
        await_backend_exit(capture, events)
        events.settle(args.settle_seconds)
        capture.mark("before-open", "Unsent chat shown; the reply with commands not yet opened")
        events.settle(args.settle_seconds)

        def open_reply():
            opened = events.action("open", args.timeout, chat_id=CHAT_ID)
            if opened["data"].get("message_count") != 2:
                raise HarnessFailure("The seeded command reply did not load")
            events.settle(args.settle_seconds)

        open_reply()
        capture.mark("idle", "Reply with three command blocks open; nothing run yet")
        events.settle(args.settle_seconds)
        # Opening a first reply warms caches that stay, so the close check compares with this.
        events.action("close", args.timeout)
        capture.mark("closed-unrun", "The reply's tab opened and closed with nothing run")
        events.settle(args.settle_seconds)
        open_reply()
        capture.mark("reopened", "Reply open again before the first run")
        finished, queued, completed = 0, 0, 0
        runs = []

        def count(name):
            return len([e for e in events.events if e["event"] == name])

        def run(index: int) -> dict:
            nonlocal finished
            # The block stays on screen, so its output panel is drawn while it runs.
            events.action("scroll", args.timeout, end=False)
            before = count("command_started")
            events.send("run_command", index=index)
            wait_count(events, "command_started", before + 1, args.timeout)
            if index == 2:
                stop(index)
            finished += 1
            done = wait_count(events, "command_finished", finished, args.timeout)
            started = [e for e in events.events if e["event"] == "command_started"][-1]
            runs.append({"index": index, "seconds": done["elapsed_s"] - started["elapsed_s"],
                         **done["data"]["detail"]})
            return done["data"]["detail"]

        def stop(index: int):
            deadline = time.monotonic() + args.timeout
            while not (pids := read_pids(workspace / PID_FILE)):
                if time.monotonic() >= deadline:
                    raise ScenarioFailure("The command to be stopped did not report its processes")
                events.settle(0.1)
            started_pids.extend(pids)
            capture.mark("running-with-child", "A command and its background child are running")
            events.settle(args.settle_seconds)
            if not all(alive(pid) for pid in pids):
                raise HarnessFailure("The command's processes ended before Stop")
            events.send("stop_command", index=index)

        def delivered():
            nonlocal queued, completed
            queued += 1
            sent = wait_count(events, "command_result_queued", queued, args.timeout)["data"]["detail"]
            if not sent["ok"]:
                raise ScenarioFailure(f"The result was not queued: {sent['error']}")
            completed += 1
            wait_count(events, "rendered_complete", completed, args.timeout)
            await_backend_exit(capture, events)

        capture.mark("short", "Run a short command; its result is sent and answered")
        if run(0)["status"] != "0":
            raise ScenarioFailure(f"The short command failed: {runs[-1]}")
        delivered()
        events.settle(args.settle_seconds)
        for cycle in range(1, cycles + 1):
            capture.mark(f"large-{cycle}", f"Run a {LARGE_LINES}-line command; its result is sent and answered")
            if run(1)["status"] != "0":
                raise ScenarioFailure(f"The large command failed: {runs[-1]}")
            delivered()
            events.action("scroll", args.timeout, end=False)
            capture.mark(f"large-settled-{cycle}", "Large run finished, delivered and on screen")
            events.settle(args.settle_seconds)
            if cycle == 1:
                capture.mark("stop", "Run a command with a background child, then stop it")
                if run(2)["status"] != "stopped by the user":
                    raise ScenarioFailure(f"The stopped command reported something else: {runs[-1]}")
                remaining = await_gone(started_pids, events)
                if remaining:
                    raise ScenarioFailure(f"Processes survived Stop: {remaining}")
                result["stopped_processes_gone"] = len(started_pids)
                if count("command_result_queued") != queued:
                    raise ScenarioFailure("A stopped command's result was sent without being asked for")
                events.send("send_result", index=2)
                delivered()
        result["runs"] = runs
        capture.mark("post", "Every command finished and its result answered")
        await_backend_exit(capture, events)
        events.settle(args.settle_seconds)
        events.action("close", args.timeout)
        capture.mark("closed", "Chat tab closed")
        events.settle(args.settle_seconds)
        result["sent"] = verify_results(database, cycles)
        result["outcome"], reason = "completed", "Runs, Stop, stored results and process exit verified"
    except KeyboardInterrupt:
        reason = "Interrupted by operator"
        raise
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        reason = f"{type(error).__name__}: {error}"
        if "_rendered" in str(error):
            reason += " (keep the benchmark window on screen: macOS stops drawing a hidden window)"
        result["outcome"] = "product_failure" if isinstance(error, (ScenarioFailure, ValueError)) else "harness_invalid"
        print(f"    {reason}", flush=True)
    finally:
        try:
            if capture:
                capture.finish(result["outcome"], reason)
                report = save_report(capture.output)
                result["outcome"] = report["outcome"] if report["outcome"] != "completed" else result["outcome"]
                result["metrics"] = phase_metrics(report)
                result["checks"] = checks(result["metrics"], cycles)
        except (OSError, ValueError, RuntimeError) as error:
            result["outcome"], reason = "harness_invalid", f"Report/collector failure: {error}"
        finally:
            if app:
                result["cleanup"] = cleanup(app, events, capture)
                if (result["cleanup"]["forced_app_shutdown"] or result["cleanup"]["terminated_residual_children"]
                        or result["cleanup"]["app_exit_code"] != 0) and result["outcome"] == "completed":
                    result["outcome"], reason = "product_failure", "App did not shut down cleanly"
            # Never leave the scenario's own sleepers behind, whatever failed.
            for pid in started_pids:
                if alive(pid):
                    os.kill(pid, 9)
        result["reason"] = reason
        write_json(base / "trial.json", result)
    return result


def phase_metrics(report: dict) -> dict:
    from .browser import phase_metrics as footprint
    return footprint(report)


def checks(metrics: dict, cycles: int) -> dict:
    """Whether memory settles. Descriptive: a busy host can move any of these."""
    def median(name):
        return metrics.get(name, {}).get("app_footprint_median_mib")
    out = {}
    unrun, first, last = median("closed-unrun"), median("large-settled-1"), median(f"large-settled-{cycles}")
    closed = median("closed")
    if cycles > 1 and first is not None and last is not None:
        out["repeated_large_runs_add_little"] = {"delta_mib": last - first, "pass": last - first <= 8}
    if unrun is not None and closed is not None:
        out["close_within_12_mib_of_closed_unrun"] = {"delta_mib": closed - unrun, "pass": closed - unrun <= 12}
    return out


def report_lines(trials: list[dict]) -> list[str]:
    lines = ["", "## Commands run from replies", "",
             "App-only footprint medians (MiB). Checks are descriptive on a busy host. The app's idle footprint "
             "is bimodal, about 55 MiB apart. The benchmark window must stay on the current space.", "",
             "| Build | Before open | Idle, nothing run | Closed, nothing run | After first large run | While running with a child | After last large run | All finished | Tab closed |",
             "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"]
    for t in trials:
        if t.get("kind") != "commands":
            continue
        m = t.get("metrics", {})
        cycles = max([int(k.rsplit("-", 1)[1]) for k in m if k.startswith("large-settled-")] or [1])
        names = ("before-open", "idle", "closed-unrun", "large-settled-1", "running-with-child", f"large-settled-{cycles}", "post", "closed")
        values = [m.get(name, {}).get("app_footprint_median_mib") for name in names]
        lines.append(f"| {t['build']} | " + " | ".join(f"{v:.2f}" if v is not None else "unavailable" for v in values) + " |")
        for name, check in t.get("checks", {}).items():
            lines.append(f"- {t['build']}: {name}: {check['delta_mib']:+.2f} MiB ({'pass' if check['pass'] else 'over'})")
    return lines
