"""E33: compares, per OpenCode run, the bus events delivered to the durability probe,
the records the probe managed to persist, the facts recoverable from the native
opencode.db, and (optionally) what SCE persisted in the Agent Trace DB.

Usage: python3 opencode-durability-compare.py <opencode.db> [--sce <agent-trace.db>] [--server <probe-dir>] <run-dir>...
A run dir holds delivered.jsonl / persisted.jsonl from opencode-durability-probe.ts, or, with
--server, only the client's out.jsonl: the probe records of the shared long-lived server are
then filtered by the client's session id. signal.json (from run-sig.sh) is reported when present.
With --sce, every delivered assistant step, text and reasoning record of a non-title agent is
matched against the Agent Trace DB by message id, part type and exact text (needs delivered
records with messageID/agent/text, as the probe writes them since OC-E37).
"""
import json
import sqlite3
import sys
from pathlib import Path


def jsonl(path):
    p = Path(path)
    return [json.loads(l) for l in p.read_text().splitlines() if l.strip()] if p.exists() else []


ASSISTANT_RECORDS = ("session.step.started", "session.text.ended", "session.reasoning.ended")


def sce_record_check(sce, delivered):
    title_messages = {d.get("messageID") for d in delivered if d.get("type") == "session.step.started" and d.get("agent") == "title"}
    checked, missing = 0, []
    for d in delivered:
        if d.get("type") not in ASSISTANT_RECORDS or not d.get("messageID") or d.get("messageID") in title_messages:
            continue
        sid_sce = f"oc_{d['sessionID']}"
        if d["type"] == "session.step.started":
            found = sce.execute("select 1 from messages where session_id=? and message_id=? and role='assistant'", (sid_sce, d["messageID"])).fetchone()
        elif not d.get("text"):
            continue
        else:
            part_type = "text" if d["type"] == "session.text.ended" else "reasoning"
            found = sce.execute("select 1 from parts where session_id=? and message_id=? and type=? and text=?", (sid_sce, d["messageID"], part_type, d["text"])).fetchone()
        checked += 1
        if not found:
            missing.append({"id": d.get("id"), "type": d["type"], "messageID": d["messageID"]})
    return {"checked": checked, "missing": len(missing), "missing_records": missing}


def main():
    args = sys.argv[1:]
    native = sqlite3.connect(f"file:{args.pop(0)}?mode=ro", uri=True)
    sce = None
    if args and args[0] == "--sce":
        args.pop(0)
        sce = sqlite3.connect(f"file:{args.pop(0)}?mode=ro", uri=True)
    server = None
    if args and args[0] == "--server":
        args.pop(0)
        server = Path(args.pop(0))
    for run in args:
        if server is None:
            delivered = jsonl(Path(run) / "delivered.jsonl")
            persisted = jsonl(Path(run) / "persisted.jsonl")
            lifecycle = jsonl(Path(run) / "lifecycle.jsonl")
        else:
            own = {o.get("sessionID") for o in jsonl(Path(run) / "out.jsonl") if o.get("sessionID")}
            delivered = [d for d in jsonl(server / "delivered.jsonl") if d.get("sessionID") in own]
            persisted = [d for d in jsonl(server / "persisted.jsonl") if d.get("sessionID") in own]
            lifecycle = []
        sessions = {d["sessionID"] for d in delivered if d.get("sessionID")}
        row = {"run": Path(run).name, "rc": (Path(run) / "rc").read_text().strip() if (Path(run) / "rc").exists() else None}
        if (Path(run) / "signal.json").exists():
            row["signal"] = jsonl(Path(run) / "signal.json")
        if server is None:
            row["exit_listener_ran"] = any(l.get("what") == "process.exit" for l in lifecycle)
        count = lambda items, t: sum(1 for i in items if i.get("type") == t)
        row["delivered"] = {t: count(delivered, t) for t in ("session.step.started", "session.step.ended", "session.reasoning.ended", "session.text.ended", "session.execution.succeeded", "session.execution.interrupted", "location.shutdown")}
        row["delivered_total"] = len(delivered)
        row["persisted_ids_missing"] = len({d["id"] for d in delivered} - {p.get("id") for p in persisted}) if persisted or delivered else None
        for sid in sessions:
            msgs = native.execute("select type, data from session_message where session_id=?", (sid,)).fetchall()
            steps = [json.loads(d) for t, d in msgs if t == "assistant"]
            idle = [json.loads(d).get("outcome") for t, d in msgs if t == "idle"]
            texts = native.execute("select count(*) from session_part where session_id=? and type='text'", (sid,)).fetchone()[0]
            row["native"] = {
                "assistant_steps": len(steps),
                "steps_with_tokens": sum(1 for s in steps if s.get("tokens")),
                "steps_completed": sum(1 for s in steps if (s.get("time") or {}).get("completed")),
                "text_parts": texts, "idle_outcomes": idle,
            }
            if sce is not None:
                sid_sce = f"oc_{sid}"
                row["sce"] = {
                    "assistant_messages": sce.execute("select count(*) from messages where session_id=? and role='assistant'", (sid_sce,)).fetchone()[0],
                    "text_parts": sce.execute("select count(*) from parts where session_id=? and type='text'", (sid_sce,)).fetchone()[0],
                    "reasoning_parts": sce.execute("select count(*) from parts where session_id=? and type='reasoning'", (sid_sce,)).fetchone()[0],
                }
        if sce is not None:
            row["sce_records"] = sce_record_check(sce, delivered)
        print(json.dumps(row))


if __name__ == "__main__":
    main()
