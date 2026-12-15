"""Correlates Claude Code API messages with the prompt (turn) that caused them,
using only structural transcript evidence: parentUuid chains, user-record
promptId, assistant requestRef -> api-request id, subagent agentId and
requestSessionId (fork copies). No timestamp matching is used for attribution.

Usage: python3 claude-request-attribution.py <session.jsonl> [--prefix-check] [--json]
Reads <session>/subagents/*.jsonl and subagents/model-calls/*.record when present.
"""
import json
import sys
from pathlib import Path


def records(path):
    out = []
    for n, line in enumerate(Path(path).read_text().splitlines(), 1):
        try:
            out.append((n, json.loads(line)))
        except json.JSONDecodeError:
            out.append((n, {"type": "<unparsed>"}))
    return out


def sce_snapshot_key(rec):
    """Mirror of the fields SCE hashes into a claude_model_usage observation."""
    msg = rec.get("message") or {}
    usage = msg.get("usage") or {}
    cc = usage.get("cache_creation") or {}
    counters = lambda u: (
        u.get("input_tokens"), u.get("output_tokens"), u.get("cache_read_input_tokens"),
        u.get("cache_creation_input_tokens"),
        (u.get("cache_creation") or {}).get("ephemeral_5m_input_tokens"),
        (u.get("cache_creation") or {}).get("ephemeral_1h_input_tokens"),
    )
    its = usage.get("iterations")
    return json.dumps([
        msg.get("id"), rec.get("requestId"), msg.get("model"), msg.get("stop_reason"),
        counters(usage), [counters(i) for i in its] if isinstance(its, list) else None,
    ])


def analyze(main_path, upto_line=None):
    main_path = Path(main_path)
    files = [("main", main_path)]
    sub_dir = main_path.with_suffix("") / "subagents"
    if sub_dir.is_dir():
        files += [("subagent", p) for p in sorted(sub_dir.glob("*.jsonl"))]
    by_uuid, prompts, api_requests, messages, aux = {}, {}, {}, {}, []
    for kind, path in files:
        for n, rec in records(path):
            if kind == "main" and upto_line is not None and n > upto_line:
                break
            if rec.get("uuid"):
                by_uuid[rec["uuid"]] = rec
            if rec.get("type") == "api-request":
                api_requests[rec["id"]] = rec
            if rec.get("type") == "user" and rec.get("turnPromptId"):
                prompts.setdefault(rec["turnPromptId"], {
                    "line": n, "turnOrigin": rec.get("turnOrigin"), "promptSource": rec.get("promptSource"),
                    "turnPosition": rec.get("turnPosition"), "sessionId": rec.get("sessionId"),
                    "requestSessionId": rec.get("requestSessionId"),
                    "text": str((rec.get("message") or {}).get("content"))[:60],
                })
            if rec.get("type") != "assistant":
                continue
            mid = (rec.get("message") or {}).get("id")
            if not mid:
                continue
            m = messages.setdefault(mid, {
                "message_id": mid, "requestId": rec.get("requestId"), "requestRefs": set(), "records": 0,
                "snapshots": set(), "promptIds": set(), "agentIds": set(), "files": set(), "first_line": n,
                "sessionIds": set(), "requestSessionIds": set(), "model": (rec.get("message") or {}).get("model"),
                "stop_reasons": set(),
            })
            m["records"] += 1
            m["files"].add(kind)
            m["snapshots"].add(sce_snapshot_key(rec))
            m["stop_reasons"].add((rec.get("message") or {}).get("stop_reason"))
            if rec.get("requestRef"):
                m["requestRefs"].add(rec["requestRef"])
            if rec.get("agentId"):
                m["agentIds"].add(rec["agentId"])
            m["sessionIds"].add(rec.get("sessionId"))
            if rec.get("requestSessionId"):
                m["requestSessionIds"].add(rec["requestSessionId"])
            m["_parents"] = m.get("_parents", []) + [rec.get("parentUuid")]
    # Model-call records (compaction and other internal calls) are attachments, not assistant messages.
    for path in sorted(sub_dir.glob("*/*.record")) if sub_dir.is_dir() else []:
        for n, rec in records(path):
            att = rec.get("attachment") or {}
            if att.get("type") == "model_call" and "came" in att:
                aux.append({"file": str(path.relative_to(main_path.parent)), "source": att.get("source"),
                            "requestId": att["came"].get("requestId"), "usage": att["came"].get("usage"),
                            "stop_reason": att["came"].get("stop_reason"), "isAborted": att["came"].get("isAborted")})
    for m in messages.values():
        for parent in m.pop("_parents"):
            # Rule T: nearest ancestor prompt record (turnPromptId). Rule P: nearest ancestor promptId.
            seen, cur, nearest_pid, root = set(), parent, None, None
            while cur and cur not in seen:
                seen.add(cur)
                rec = by_uuid.get(cur)
                if rec is None:
                    m["promptIds"].add("<missing-parent>")
                    break
                if nearest_pid is None and rec.get("promptId"):
                    nearest_pid = rec["promptId"]
                if rec.get("turnPromptId"):
                    m["promptIds"].add(rec["turnPromptId"])
                    m.setdefault("mechanism", set()).add("parentUuid->prompt record turnPromptId")
                    break
                root = rec
                cur = rec.get("parentUuid")
            else:
                if root is not None and root.get("isSidechain") and root.get("promptId"):
                    m["promptIds"].add(root["promptId"])
                    m.setdefault("mechanism", set()).add("subagent root user record promptId")
                else:
                    m["promptIds"].add("<chain-root>")
            if nearest_pid is not None:
                m.setdefault("nearest_promptId", set()).add(nearest_pid)
        real = {p for p in m["promptIds"] if not p.startswith("<")}
        m["attribution"] = ("attributed" if len(real) == 1 and len(m["promptIds"]) == 1
                            else "ambiguous" if len(real) > 1 else "unattributed")
        m["prompt"] = next(iter(real)) if len(real) == 1 else None
        m["nearest_promptId_disagrees"] = sorted(m.get("nearest_promptId", set()) - real) or None
        m["api_request_ts"] = [api_requests[r]["timestamp"] for r in m["requestRefs"] if r in api_requests]
        m["copied_from_session"] = sorted(s for s in m["requestSessionIds"] if s not in m["sessionIds"])
    return prompts, messages, aux


def main():
    args = sys.argv[1:]
    path = args[0]
    prompts, messages, aux = analyze(path)
    rows = []
    for m in sorted(messages.values(), key=lambda m: (m["files"] != {"main"}, m["first_line"])):
        p = prompts.get(m["prompt"] or "", {})
        rows.append({
            "message_id": m["message_id"], "requestId": m["requestId"], "requestRef": sorted(m["requestRefs"]),
            "api_request_ts": m["api_request_ts"], "agentId": sorted(m["agentIds"]) or None,
            "records": m["records"], "distinct_sce_snapshots": len(m["snapshots"]),
            "stop_reasons": sorted(str(s) for s in m["stop_reasons"]),
            "promptId": m["prompt"], "attribution": m["attribution"], "chain_results": sorted(m["promptIds"]),
            "prompt_origin": p.get("turnOrigin"), "prompt_text": p.get("text"),
            "copied_from_session": m["copied_from_session"] or None,
            "mechanism": sorted(m.get("mechanism", [])),
            "nearest_promptId_disagrees": m["nearest_promptId_disagrees"],
        })
    result = {"prompts": prompts, "messages": rows, "aux_model_calls": aux}
    if "--prefix-check" in args:
        full = {r["message_id"]: r["promptId"] for r in rows}
        mismatches = []
        for pid, p in sorted(prompts.items(), key=lambda kv: kv[1]["line"]):
            _, part, _ = analyze(path, upto_line=p["line"])
            for mid, m in part.items():
                if full.get(mid) != m["prompt"]:
                    mismatches.append({"cut_at_prompt": pid, "message_id": mid, "prefix": m["prompt"], "full": full.get(mid)})
        result["prefix_check"] = {"cuts": len(prompts), "mismatches": mismatches}
    print(json.dumps(result, indent=1, default=sorted))


if __name__ == "__main__":
    main()
