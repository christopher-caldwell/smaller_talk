"""The opt-in browser pane scenario (issue 29): open, annotate, send, close, repeat.

Drives the app's own handlers through the benchmark protocol: the pane opens a real
WKWebView, annotations go through the injected script's save path, and screenshots are
written by the app exactly as a click would. Pages come from a local HTTP server, so no
network is involved. Checks follow docs/plans/issue-29-browser.md, "Verification".
"""
from __future__ import annotations

import functools
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import threading
import time
from contextlib import closing
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from .core import Capture, file_sha256, write_json
from .launcher import configure_database
from .macos import FootprintReader
from .report import save_report

ANNOTATION_COMMENT = "Benchmark comment {n}: tighten this"


FORGED = "FORGED-BY-PAGE"

# Page script that tries, every 200 ms, to add a comment without the user: post to the
# annotation handler, call the annotation API, and synthesize a click plus Enter. All of it
# must fail; `verify_sent` rejects a message containing FORGED or an extra comment.
FORGERY = """
(function () {
  var forged = '""" + FORGED + """';
  function attempt() {
    try {
      var h = window.webkit && window.webkit.messageHandlers &&
        window.webkit.messageHandlers.smallerTalkAnnotation;
      if (h) h.postMessage(JSON.stringify({id: 'forged-' + Date.now(), n: 1, kind: 'area',
        url: location.href, frame: 'top', viewport: {w: 1, h: 1},
        rect: {x: 0, y: 0, w: 10, h: 10}, comment: forged}));
    } catch (e) {}
    try {
      var api = window.__smallerTalkAnnotate;
      if (api && api.automate) api.automate(true, 0, 0, 10, 10, forged);
    } catch (e) {}
    try {
      var b = document.querySelector('button');
      var o = {bubbles: true, cancelable: true, clientX: 30, clientY: 30, button: 0};
      b.dispatchEvent(new MouseEvent('mousedown', o));
      b.dispatchEvent(new MouseEvent('mouseup', o));
      document.dispatchEvent(new KeyboardEvent('keydown', {key: 'Enter', bubbles: true}));
    } catch (e) {}
  }
  setInterval(attempt, 200);
})();
"""


def large_page(directory: Path) -> Path:
    """A long page with many boxes, so snapshots are full-size 2x viewports."""
    directory.mkdir()
    parts = ['<!doctype html><html><head><meta charset="utf-8"><title>Browser benchmark</title>',
             "<style>body{font:16px -apple-system,sans-serif;margin:24px}",
             ".card{border:1px solid #ccc;border-radius:8px;padding:12px;margin:12px 0;",
             "background:linear-gradient(90deg,#fdf,#def)}</style></head><body>",
             "<h1>Browser benchmark page</h1><p>Served from localhost for the memory scenario.</p>"]
    for index in range(600):
        parts.append(f'<div class="card"><h2>Card {index}</h2><p>Paragraph {index}: '
                     + "lorem ipsum dolor sit amet " * 14 + f"</p><button>Button {index}</button></div>")
    parts.append(f"<script>{FORGERY}</script></body></html>")
    page = directory / "index.html"
    page.write_text("".join(parts))
    return page


class QuietHandler(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


def serve(directory: Path) -> tuple[ThreadingHTTPServer, str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(QuietHandler, directory=str(directory)))
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{server.server_address[1]}/index.html"


def webkit_pids() -> set[int]:
    output = subprocess.run(["ps", "-axo", "pid=,comm="], capture_output=True, text=True, check=True).stdout
    return {int(line.split(None, 1)[0]) for line in output.splitlines()
            if "com.apple.WebKit." in line}


def wait_count(events, name: str, count: int, timeout: float) -> dict:
    deadline = time.monotonic() + timeout
    while True:
        events.read()
        found = [e for e in events.events if e["event"] == name]
        if len(found) >= count:
            return found[count - 1]
        if events.app.poll() is not None:
            from .scenarios import ScenarioFailure
            raise ScenarioFailure(f"Smaller Talk exited before {name} #{count}")
        if time.monotonic() >= deadline:
            from .scenarios import ScenarioFailure
            raise ScenarioFailure(f"Timed out waiting for {name} #{count}")
        events.settle(0.1)


def await_webkit_exit(events, started: set[int], limit: float) -> float | None:
    """Seconds until every WebKit process that appeared while the pane was open exited."""
    began = time.monotonic()
    while time.monotonic() - began < limit:
        if not (started & webkit_pids()):
            return time.monotonic() - began
        events.settle(1)
    return None


def annotate(events, n: int):
    # Alternate element and area annotations at different places in the viewport.
    if n % 2:
        events.send("browser_annotate", kind="element", x=120, y=90 + 40 * (n % 8),
                    comment=ANNOTATION_COMMENT.format(n=n))
    else:
        events.send("browser_annotate", kind="area", x=40 + 10 * n, y=200 + 20 * (n % 8), w=320, h=120,
                    comment=ANNOTATION_COMMENT.format(n=n))


def verify_sent(database: Path, prompt: str, annotations: int) -> dict:
    with closing(sqlite3.connect(f"file:{database}?mode=ro", uri=True)) as connection:
        users = connection.execute("SELECT id, body FROM messages WHERE role='user' ORDER BY created_at").fetchall()
        if len(users) != 1:
            raise ValueError(f"Expected one sent user message, found {len(users)}")
        message, body = users[0]
        files = [json.loads(row[0]) for row in connection.execute(
            "SELECT payload FROM attachments WHERE message_id=?", (message,))]
    if not body.startswith(prompt) or "\n\n# Browser comments:\n\n## User Comment 1\n" not in body:
        raise ValueError("The sent message does not carry the browser comments block")
    if FORGED in body:
        raise ValueError("A page script added a comment to the sent message")
    comments = body.count("\n## User Comment ")
    images = [f for f in files if f.get("mime_type") == "image/png" and f.get("name", "").startswith("Browser comment ")]
    if comments != annotations or len(images) != annotations:
        raise ValueError(f"Expected {annotations} comments and images, found {comments} and {len(images)}")
    return {"comments": comments, "images": len(images),
            "image_bytes": sum(f["byte_len"] for f in images),
            "block_sha256": hashlib.sha256(body[len(prompt):].encode()).hexdigest()}


def trial(base: Path, binary: Path, args, prompt: str, response: str, build: str) -> dict:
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
    write_json(fixture_config, {"prompt": prompt, "response": response, "chunk_chars": 80,
                               "chunk_interval_s": 0.08, "evidence_directory": str(base)})
    environment["SMALLER_TALK_BENCH_FIXTURE"] = str(fixture_config)
    with (base / "setup.log").open("w") as log:
        for command in ("db-create", "db-migrate"):
            subprocess.run([str(binary), command], env=environment, cwd=workspace,
                           stdout=log, stderr=subprocess.STDOUT, check=True, timeout=60)
    database = data / "chats.sqlite3"
    configure_database(database, prompt, "benchmark-playback", "low")
    page = large_page(base / "site")
    server, url = serve(base / "site")
    cycles, count, exit_wait = args.browser_cycles, args.browser_annotations, args.webkit_exit_wait
    workload = {"protocol": 1, "scenario": "browser", "build": build, "cycles": cycles,
                "annotations_first_cycle": count, "annotations_later_cycles": 1,
                "webkit_exit_wait_s": exit_wait, "page_sha256": file_sha256(page),
                "workspace_revision": workspace_revision, "settle_s": args.settle_seconds,
                "prompt_sha256": hashlib.sha256(prompt.encode()).hexdigest(),
                "send": "After the last cycle, Codex protocol playback: the prompt plus the browser comments block and one image per comment",
                "viewport": "1120x780 logical window content; display scale inherited",
                "launch_definition": "fresh process and database; browser setting on; OS caches not flushed"}
    write_json(base / "workload.json", workload)
    write_json(base / "benchmark.json", {"protocol": 1, "keep_window_visible": True})
    result = {"kind": "browser", "build": build, "pair": 0, "directory": str(base),
              "outcome": "incomplete", "binary_sha256": file_sha256(binary)}
    capture = events = app = None
    reason = "Scenario did not finish"
    print(f"  {base.name}: browser / {build}", flush=True)
    try:
        with (base / "app.log").open("w") as log:
            app = subprocess.Popen([str(bundle(binary, base)), "benchmark", str(base)], env=environment,
                                   cwd=workspace, stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT,
                                   text=True, start_new_session=True)
        result["app_pid"] = app.pid
        events = AppEvents(base / "app-events.jsonl", app)
        events.wait("boot_waiting", args.timeout)
        capture = Capture(base / "capture", app.pid, [], "smaller-talk", f"{args.label}: browser/{build}",
                          args.context, args.interval, base / "workload.json", footprint_reader=FootprintReader())
        events.capture = capture
        capture.mark("launch")
        capture.start()
        events.send("start")
        events.wait("ui_ready", args.timeout)
        capture.mark("settle", "Wait for initial provider discovery to exit, then a fixed warmup")
        await_backend_exit(capture, events)
        events.settle(args.settle_seconds)
        capture.mark("idle", "Browser setting on; pane never opened")
        events.settle(args.settle_seconds)
        before = webkit_pids()
        result["webkit_processes_before_open"] = len(before)
        timings = []
        for cycle in range(1, cycles + 1):
            if cycle == 1:
                # Same window, same chat, just before opening: the baseline the close check uses.
                # The app's idle footprint is bimodal (about 72 or 126 MiB, browser or not), so
                # the launch-time idle sample is not a like-for-like comparison.
                capture.mark("browser-pre-open", "Settled, pane about to open")
                events.settle(args.settle_seconds)
            capture.mark(f"browser-open-{cycle}", "Open the pane and load the local page")
            events.send("browser_open", url=url)
            wait_count(events, "browser_opened", cycle, args.timeout)
            wait_count(events, "browser_loaded", cycle, args.timeout)
            events.settle(args.settle_seconds)
            started = webkit_pids() - before
            if cycle == 1:
                result["webkit_processes_started"] = len(started)
                capture.mark("browser-before-annotations", "Page loaded, no annotations yet")
                events.settle(args.settle_seconds)
            saved = len([e for e in events.events if e["event"] == "browser_snapshot_saved"])
            for n in range(1, (count if cycle == 1 else 1) + 1):
                annotate(events, n)
                wait_count(events, "browser_snapshot_saved", saved + n, args.timeout)
            events.settle(args.settle_seconds)
            if cycle == 1:
                events.send("browser_focus_check")
                focus = events.wait("browser_focus", args.timeout)["data"]
                result["focus_check"] = focus
                if not focus.get("page_focused_before") or focus.get("page_focused_after_gpui_click"):
                    raise ScenarioFailure(f"Keyboard focus did not return to the app from the page: {focus}")
            if cycle == 1:
                capture.mark("browser-annotated", f"{count} annotations saved to disk")
                events.settle(args.settle_seconds)
            events.send("browser_close")
            wait_count(events, "browser_closed", cycle, args.timeout)
            capture.mark(f"browser-closed-{cycle}", "Pane closed")
            events.settle(args.settle_seconds)
            if cycle == 1 or cycle == cycles:
                exited = await_webkit_exit(events, started | (webkit_pids() - before), exit_wait)
                timings.append({"cycle": cycle, "webkit_exit_s": exited})
                if exited is None:
                    raise ScenarioFailure(f"WebKit processes started by the pane remained {exit_wait}s after close")
                capture.mark(f"browser-after-exit-{cycle}", "Every WebKit process the pane started has exited")
                events.settle(args.settle_seconds)
        result["webkit_exit"] = timings
        # Send last, so the cycle checks compare closed-pane states without the send's cost.
        total = count + cycles - 1
        capture.mark("work", "Send the draft with every annotation through the normal send handler")
        events.send("send")
        events.wait("rendered_complete", args.timeout)
        await_backend_exit(capture, events)
        result["sent"] = verify_sent(database, prompt, total)
        playback = list(base.glob("playback-*.json"))
        if len(playback) != 1:
            raise HarnessFailure("Missing or duplicate playback process evidence")
        result["playback"] = json.loads(playback[0].read_text())
        capture.mark("post", f"Message with {total} annotations sent and answered")
        events.settle(args.settle_seconds)
        result["outcome"], reason = "completed", "Open, annotate, send, close and WebKit exit verified"
    except KeyboardInterrupt:
        reason = "Interrupted by operator"
        raise
    except (OSError, ValueError, RuntimeError, sqlite3.Error, subprocess.SubprocessError) as error:
        reason = f"{type(error).__name__}: {error}"
        result["outcome"] = "product_failure" if isinstance(error, (ScenarioFailure, ValueError)) else "harness_invalid"
        print(f"    {reason}", flush=True)
    finally:
        server.shutdown()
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
        result["reason"] = reason
        write_json(base / "trial.json", result)
    return result


def phase_metrics(report: dict) -> dict:
    metrics = {}
    for phase in report["phases"]:
        values = phase["footprint_metrics_kib"]["native_footprint_kib"]
        if values:
            metrics[phase["name"]] = {"app_footprint_median_mib": values["median"] / 1024,
                                      "app_footprint_sampled_max_mib": values["sampled_max"] / 1024}
    return metrics


def checks(metrics: dict, cycles: int) -> dict:
    """The plan's numeric checks. Descriptive: a busy host can move any of them."""
    def median(name):
        return metrics.get(name, {}).get("app_footprint_median_mib")
    out = {}
    idle, opened, annotated = median("browser-pre-open"), median("browser-before-annotations"), median("browser-annotated")
    first, last = median("browser-after-exit-1"), median(f"browser-after-exit-{cycles}")
    if idle is not None and first is not None:
        out["close_within_12_mib_of_pre_open"] = {"delta_mib": first - idle, "pass": first - idle <= 12}
    if first is not None and last is not None:
        out["repeat_cycles_add_no_growth"] = {"delta_mib": last - first, "pass": last - first <= 3}
    if opened is not None and annotated is not None:
        out["annotations_within_a_few_mib"] = {"delta_mib": annotated - opened, "pass": annotated - opened <= 5}
    return out


def report_lines(trials: list[dict]) -> list[str]:
    lines = ["", "## Browser pane", "",
             "App-only footprint medians (MiB). Checks are descriptive on a busy host. The close check compares with Before open, not Idle: the app's idle footprint is bimodal.", "",
             "| Build | Idle, never opened | Before open | Page loaded | After annotations | After close + WebKit exit | After last cycle | WebKit exit s (first / last) |",
             "| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |"]
    for t in trials:
        if t.get("kind") != "browser":
            continue
        m = t.get("metrics", {})
        cycles = max([int(k.rsplit("-", 1)[1]) for k in m if k.startswith("browser-after-exit-")] or [1])
        def v(name):
            value = m.get(name, {}).get("app_footprint_median_mib")
            return f"{value:.2f}" if value is not None else "unavailable"
        exits = " / ".join(f"{x['webkit_exit_s']:.0f}" if x["webkit_exit_s"] is not None else "remained"
                           for x in t.get("webkit_exit", []))
        lines.append(f"| {t['build']} | {v('idle')} | {v('browser-pre-open')} | {v('browser-before-annotations')} | {v('browser-annotated')} | "
                     f"{v('browser-after-exit-1')} | {v(f'browser-after-exit-{cycles}')} | {exits or 'unavailable'} |")
        for name, check in t.get("checks", {}).items():
            lines.append(f"- {t['build']}: {name}: {check['delta_mib']:+.2f} MiB ({'pass' if check['pass'] else 'over'})")
    return lines
