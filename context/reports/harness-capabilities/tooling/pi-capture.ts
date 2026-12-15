// Observe-only Pi capture extension for harness capability experiments.
// Load with: pi -e <this file>. Appends one JSON line per delivered event to
// $PI_CAP_LOG as {seq, recv_ts, source, event, payload, ctx}.
// High-volume events (message_update, provider_stream_event, context*) are
// reduced to their type/size so logs stay small.
// Optional fault injection: PI_CAP_FAULT=block|throw applies to tool_call for
// the tool named by PI_CAP_FAULT_TOOL (default bash).
// Optional continuation: PI_CAP_CONTINUE_ONCE=<text> makes the first agent_before_settle
// append a hidden custom_message with that text and request one continuation.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { appendFileSync } from "node:fs";

const LOG = process.env.PI_CAP_LOG;
let seq = 0;
let continued = false;

const EVENTS = [
	"project_trust", "resources_discover", "session_start", "session_info_changed",
	"session_before_switch", "session_before_fork", "session_before_compact",
	"session_compact", "session_compact_failed", "session_shutdown", "mcp_servers_change",
	"session_before_tree", "session_tree", "context", "context_with_system",
	"cache_warming_decision", "before_provider_request", "before_provider_headers",
	"after_provider_response", "provider_stream_event", "before_agent_start", "agent_start",
	"agent_end", "agent_before_settle", "agent_settled", "ui_prompt_start", "ui_prompt_end",
	"turn_start", "turn_end", "message_start", "message_update", "message_end",
	"tool_execution_start", "tool_execution_update", "tool_execution_end", "model_select",
	"thinking_level_select", "tool_call", "tool_result", "user_bash", "input",
] as const;

function safe(value: unknown): unknown {
	const seen = new WeakSet<object>();
	return JSON.parse(
		JSON.stringify(value, (key, v) => {
			if (key === "signal" || key === "headers") return v === undefined ? v : "<omitted>";
			if (typeof v === "string" && v.length > 1500) return `${v.slice(0, 1500)}<...cut ${v.length} chars>`;
			if (typeof v === "bigint") return v.toString();
			if (typeof v === "function") return "<fn>";
			if (v && typeof v === "object") {
				if (seen.has(v)) return "<circular>";
				seen.add(v);
			}
			return v;
		}) ?? "null",
	);
}

function reduce(name: string, event: any): unknown {
	switch (name) {
		case "message_update":
			return { type: event.type, role: event.message?.role, streamType: event.assistantMessageEvent?.type };
		case "provider_stream_event":
			return { type: event.type, provider: event.provider, api: event.api, model: event.model, dataType: event.data?.type };
		case "context":
		case "context_with_system":
			return { type: event.type, messageCount: event.messages?.length, roles: event.messages?.map((m: any) => m.role) };
		case "before_provider_request":
			return { type: event.type, payloadKeys: event.payload ? Object.keys(event.payload) : null };
		case "before_agent_start":
			return { type: event.type, messageType: event.messageType, prompt: event.prompt, systemPromptChars: event.systemPrompt?.length, skills: event.systemPromptOptions?.skills?.map((s: any) => s.name), contextFiles: event.systemPromptOptions?.contextFiles?.map((f: any) => f.path), selectedTools: event.systemPromptOptions?.selectedTools };
		case "session_before_compact":
			return { type: event.type, reason: event.reason, willRetry: event.willRetry, customInstructions: event.customInstructions, tokensBefore: event.preparation?.tokensBefore, firstKeptEntryId: event.preparation?.firstKeptEntryId, branchEntryCount: event.branchEntries?.length };
		case "agent_end":
		case "agent_before_settle":
			return { ...event, messages: event.messages?.map((m: any) => ({ role: m.role, responseId: m.responseId, stopReason: m.stopReason })), context: undefined };
		case "turn_end":
			return { ...event, context: event.context ? "<omitted>" : undefined };
		default:
			return event;
	}
}

function ctxInfo(ctx: any): unknown {
	try {
		return {
			sessionId: ctx?.sessionManager?.getSessionId?.(),
			sessionFile: ctx?.sessionManager?.getSessionFile?.(),
			leafId: ctx?.sessionManager?.getLeafId?.(),
			model: ctx?.model ? `${ctx.model.provider}/${ctx.model.id}` : undefined,
			thinking: ctx?.thinkingLevel,
			mode: ctx?.mode,
			hasUI: ctx?.hasUI,
			cwd: ctx?.cwd,
		};
	} catch (error) {
		return { ctxError: String(error) };
	}
}

function write(name: string, event: unknown, ctx: unknown) {
	if (!LOG) return;
	seq += 1;
	const line = {
		seq,
		recv_ts: new Date().toISOString(),
		mono_us: Number(process.hrtime.bigint() / 1000n),
		pid: process.pid,
		source: "pi-capture-extension",
		event: name,
		payload: safe(reduce(name, event)),
		ctx: safe(ctxInfo(ctx)),
	};
	appendFileSync(LOG, `${JSON.stringify(line)}\n`);
}

export default function capture(pi: ExtensionAPI) {
	for (const name of EVENTS) {
		pi.on(name as any, (event: any, ctx: any) => {
			write(name, event, ctx);
			if (name === "project_trust") return { trusted: "undecided" };
			if (name === "agent_before_settle" && process.env.PI_CAP_CONTINUE_ONCE && !continued) {
				continued = true;
				return {
					entries: [...(event.entries ?? []), {
						type: "custom_message",
						customType: "lab-continue",
						content: process.env.PI_CAP_CONTINUE_ONCE,
						display: false,
					}],
					continue: true,
				};
			}
			if (name === "tool_call") {
				const fault = process.env.PI_CAP_FAULT;
				const target = process.env.PI_CAP_FAULT_TOOL || "bash";
				if (fault && event.toolName === target) {
					if (fault === "throw") throw new Error("PI_CAP_FAULT throw");
					if (fault === "block") return { block: true, reason: "PI_CAP_FAULT block" };
				}
			}
			return undefined;
		});
	}
}
