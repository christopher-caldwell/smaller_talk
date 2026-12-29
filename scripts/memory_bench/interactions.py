"""Verified UI exercises in fresh offline profiles. Each action waits for a rendered frame."""
import json
import sqlite3
import uuid
from contextlib import closing

from .browser import large_page, serve, wait_count

INTERACTIONS = ("scroll", "navigation", "resize")
OFFLINE_SUITE = ("playback", *INTERACTIONS, "browser", "commands")


def seed_navigation(database, history_id):
    """Two projects and three chats. Reuse normal preference serialization."""
    ids = [history_id, *(str(uuid.uuid5(uuid.NAMESPACE_URL, f"benchmark/navigation/{i}")) for i in (1, 2))]
    with closing(sqlite3.connect(database)) as db, db:
        settings = json.loads(db.execute("SELECT payload FROM app_state WHERE id=1").fetchone()[0])
        prefs = settings["new_chat"]["preferences"]
        projects = [str(uuid.uuid5(uuid.NAMESPACE_URL, f"benchmark/project/{i}")) for i in (0, 1)]
        for i, project in enumerate(projects):
            db.execute("INSERT INTO projects(id,name) VALUES(?,?)", (project, f"Project {i}"))
        routes = []
        for i, chat in enumerate(ids):
            project = projects[i % 2]
            if i:
                db.execute("INSERT INTO chats(id,title,created_at) VALUES(?,?,?)",
                           (chat, f"Navigation {i}", 1700000000000 + i))
                for n in range(i * 10):
                    db.execute("INSERT INTO messages(id,chat_id,role,body,created_at) VALUES(?,?,?,?,?)",
                               (str(uuid.uuid5(uuid.UUID(chat), str(n))), chat, "user" if n % 2 == 0 else "assistant",
                                f"Project switch example {n}", 1700000000000 + n))
            db.execute("INSERT INTO chat_settings(chat_id,project_id,payload) VALUES(?,?,?)",
                       (chat, project, json.dumps(dict(prefs, project_id=project))))
            routes.append((chat, project, i * 10 if i else 200))
    return routes


def check(condition, message):
    if not condition:
        from .scenarios import ScenarioFailure
        raise ScenarioFailure(message)


def scroll(action):
    action("scroll", end=False)
    counts = []
    for back in (False, True, False, True):
        positions = []
        for _ in range(40):
            frame = action("scroll_step", back=back)
            positions.append((frame["scroll_item"], frame["offset_px"]))
        counts.append(len(set(positions)))
        check(counts[-1] >= 20 and (positions[-1] < positions[0] if back else positions[-1] > positions[0]),
              f"Scroll did not advance across frames (back={back}, distinct={counts[-1]})")
    return {"frames": 160, "distinct_positions_per_pass": counts}


def navigate(action, routes, settle):
    for chat, project, count in routes * 8:
        frame = action("open", chat_id=chat)
        check((frame.get("active_chat_id"), frame.get("project_id"), frame.get("message_count")) ==
              (chat, project, count), "Navigation displayed the wrong chat, project or transcript")
        settle(0.12)
    for _ in routes:
        frame = action("close")
    check(frame["project_id"] is None and frame["message_count"] == 0, "Tabs did not return to the draft")
    return {"visits": len(routes) * 8, "projects": len({r[1] for r in routes})}


def drag(action):
    def move(phase, delta=0):
        frame = action("divider", phase=phase, delta=delta)
        check(frame.get("dragging") == (phase in ("down", "drag")), f"Divider failed during {phase}")
        return frame["divider"]

    position = move("down")
    extremes = []
    for sign in (1, -1, 1, -1, 1, -1):
        previous = position
        steps = [move("drag", sign * 40) for _ in range(10)]
        position = steps[-1]
        check((position - previous) * sign > 0 and len(set(steps)) >= 3
              and all((b - a) * sign >= 0 for a, b in zip(steps, steps[1:])),
              "Divider failed to move continuously or reverse direction")
        extremes.append(position)
    released = move("up")
    check(abs(move("hover", -48) - released) < 0.001, "Divider moved after release")
    return extremes


def exercise(kind, base, events, args, history, routes):
    def action(command, **kwargs):
        data = events.action(command, args.timeout, **kwargs)["data"]
        check("panes" in data, "This binary lacks interaction controls. Compare older builds with --only playback.")
        return data

    if kind == "navigation":
        return navigate(action, routes, events.settle)
    opened = action("open", chat_id=history["chat_id"])
    check(opened["message_count"] == history["messages"], "History did not load")
    if kind == "scroll":
        evidence = scroll(action)
    else:
        evidence = {}
        for axis in ("row", "column"):
            check(action("split", axis=axis)["panes"] == 2, "Split did not open")
            evidence[axis] = drag(action)
            check(action("unsplit")["panes"] == 1, "Split did not close")
        large_page(base / "site")
        server, url = serve(base / "site")
        try:
            events.send("browser_open", url=url)
            wait_count(events, "browser_loaded", 1, args.timeout)
            events.settle(args.settle_seconds)
            evidence["browser"] = drag(action)
            events.send("browser_close")
            wait_count(events, "browser_closed", 1, args.timeout)
        finally:
            server.shutdown()
            server.server_close()
    check(action("close")["message_count"] == 0, "History tab did not close")
    return evidence
