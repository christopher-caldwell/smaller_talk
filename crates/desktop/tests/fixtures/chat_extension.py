#!/usr/bin/env python3
"""A standalone test extension for Smaller Talk's local extension path. It knows nothing else.

usage: chat_extension.py STATE_DIR

On every start it records its environment and sends each line of STATE_DIR/script.jsonl whose
request id it has not seen acknowledged (an extension that keeps its own unresolved questions).
It appends every line the host sends to STATE_DIR/received.jsonl and acknowledges each answer,
unless STATE_DIR/hold_ack exists. Lines appended to STATE_DIR/inject.jsonl are forwarded to the
host verbatim while it runs, so a test can send duplicates or junk. It exits when stdin closes,
or, once, when STATE_DIR/exit_now appears.
"""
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


def read_lines(name):
    try:
        with open(path(name)) as f:
            return [l.rstrip("\n") for l in f if l.strip()]
    except FileNotFoundError:
        return []


with open(path("env.json"), "w") as f:
    json.dump({"env": dict(os.environ), "cwd": os.getcwd(), "argv": sys.argv}, f)
with open(path("starts"), "a") as f:
    f.write("start\n")

acked = {json.loads(l)["id"] for l in read_lines("acked.jsonl")}
for line in read_lines("script.jsonl"):
    if json.loads(line).get("id") not in acked:
        send(line)


def inject():
    seen = 0
    while True:
        if os.path.exists(path("exit_now")):
            os.remove(path("exit_now"))
            os._exit(0)
        lines = read_lines("inject.jsonl")
        for line in lines[seen:]:
            send(line)
        seen = len(lines)
        time.sleep(0.02)


threading.Thread(target=inject, daemon=True).start()

for raw in sys.stdin:
    with open(path("received.jsonl"), "a") as f:
        f.write(raw)
    message = json.loads(raw)
    if message.get("type") == "answer" and not os.path.exists(path("hold_ack")):
        with open(path("acked.jsonl"), "a") as f:
            f.write(json.dumps({"id": message["id"]}) + "\n")
        send(json.dumps({"type": "ack", "id": message["id"]}))
