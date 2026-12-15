"""E33: compares, per OpenCode run, the bus events delivered to the durability probe,
the records the probe managed to persist, the facts recoverable from the native
opencode.db, and (optionally) what SCE persisted in the Agent Trace DB.

Usage: python3 opencode-durability-compare.py <opencode.db> [--sce <agent-trace.db>] <run-dir>...
A run dir holds delivered.jsonl / persisted.jsonl from opencode-durability-probe.ts.
"""
import json
import sqlite3
import sys
from pathlib import Path


def jsonl(path):
    p = Path(path)
    return [json.loads(l) for l in p.read_text().splitlines() if l.strip()] if p.exists() else []


def main():
    args = sys.argv[1:]
    native = sqlite3.connect(f"file:{args.pop(0)}?mode=ro", uri=True)
    sce = None
    if args and args[0] == "--sce":
        args.pop(0)
        sce = sqlite3.connect(f"file:{args.pop(0)}?mode=ro", uri=True)
    for run in args:
        delivered = jsonl(Path(run) / "delivered.jsonl")
        persisted = jsonl(Path(run) / "persisted.jsonl")
        sessions = {d["sessionID"] for d in delivered if d.get("sessionID")}
        row = {"run": Path(run).name, "rc": (Path(run) / "rc").read_text().strip() if (Path(run) / "rc").exists() else None}
        count = lambda items, t: sum(1 for i in items if i.get("type") == t)
        row["delivered"] = {t: count(delivered, t) for t in ("session.step.ended", "session.text.ended", "session.execution.succeeded", "location.shutdown")}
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
        print(json.dumps(row))


if __name__ == "__main__":
    main()
