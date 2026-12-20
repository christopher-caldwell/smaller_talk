#!/usr/bin/env python3
"""A standalone test program for Smaller Talk's local panel path. It knows nothing else.

usage: local_panel.py STATE_DIR

It records its environment, working folder and arguments in STATE_DIR/env.json, its process id in
STATE_DIR/pid, and every line the host sends in STATE_DIR/received.jsonl. It serves a page on a
free 127.0.0.1 port and reports it. Lines appended to STATE_DIR/inject.jsonl are forwarded to
the host verbatim once it is ready, so a test can send drafts, junk or errors. It exits when
stdin closes (and then creates STATE_DIR/closed) unless the mode says otherwise.

STATE_DIR/mode picks one behavior (default "normal"):
  normal       report ready and serve until stdin closes
  no_ready     say nothing and wait
  bad_url      report a ready address that is not allowed
  exit_ready   report ready, then exit by itself
  exit_early   exit before reporting ready
  ignore_close report ready and keep running after stdin closes
  junk         send invalid lines until the host gives up
  big          send one line over 64 KiB, then report ready
"""
import http.server
import json
import os
import sys
import threading
import time

state = sys.argv[1]
path = lambda name: os.path.join(state, name)


def send(line):
    sys.stdout.write(line.rstrip("\n") + "\n")
    sys.stdout.flush()


mode = "normal"
if os.path.exists(path("mode")):
    mode = open(path("mode")).read().strip()

with open(path("env.json"), "w") as f:
    json.dump({"env": dict(os.environ), "cwd": os.getcwd(), "argv": sys.argv}, f)
with open(path("pid"), "w") as f:
    f.write(str(os.getpid()))
sys.stderr.write("diagnostic noise on stderr\n")
sys.stderr.flush()


class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"<!doctype html><title>Fixture</title><p>Fixture panel</p>"
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Page)
threading.Thread(target=server.serve_forever, daemon=True).start()
url = "http://127.0.0.1:%d/" % server.server_address[1]


def watch_stdin():
    for line in sys.stdin:
        with open(path("received.jsonl"), "a") as f:
            f.write(line)
    open(path("closed"), "w").close()
    if mode != "ignore_close":
        os._exit(0)


threading.Thread(target=watch_stdin, daemon=True).start()

if mode == "exit_early":
    sys.exit(3)
elif mode == "no_ready":
    time.sleep(600)
elif mode == "bad_url":
    send(json.dumps({"type": "ready", "url": "http://localhost:1/"}))
elif mode == "junk":
    for _ in range(30):
        send("this is not json")
        time.sleep(0.01)
    time.sleep(600)
elif mode == "big":
    send(json.dumps({"type": "error", "text": "x" * (70 * 1024)}))
    send(json.dumps({"type": "ready", "url": url}))
else:
    send(json.dumps({"type": "ready", "url": url}))

if mode == "exit_ready":
    time.sleep(0.2)
    sys.exit(0)

seen = 0
while True:
    try:
        lines = [l.rstrip("\n") for l in open(path("inject.jsonl")) if l.strip()]
    except FileNotFoundError:
        lines = []
    for line in lines[seen:]:
        send(line)
    seen = len(lines)
    time.sleep(0.02)
