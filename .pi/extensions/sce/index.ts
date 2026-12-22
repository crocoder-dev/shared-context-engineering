import type { ChildProcess, ChildProcessByStdio } from "node:child_process";
import { spawnSync } from "node:child_process";
import { randomUUID } from "node:crypto";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import {
	dirname,
	isAbsolute,
	join,
	relative,
	resolve as resolvePath,
} from "node:path";
import type { Readable, Writable } from "node:stream";
import { fileURLToPath } from "node:url";
import {
	type ExtensionAPI,
	isToolCallEventType,
} from "@earendil-works/pi-coding-agent";

interface JsonPolicyResult {
	status: string;
	decision: string;
	command: string;
	normalized_argv?: string[];
	reason?: string;
	policy_id?: string;
}

const SCE_INSTALL_URL =
	"https://sce.crocoder.dev/docs/getting-started#install-cli";
const TOOL_NAME = "pi" as const;

type SpawnFn = typeof import("node:child_process").spawn;

function nodeSpawn(
	command: string,
	args: readonly string[],
	options: { cwd: string; stdio: readonly ["pipe", "ignore", "ignore"] },
): ChildProcessByStdio<Writable, null, null>;
function nodeSpawn(
	command: string,
	args: readonly string[],
	options: { cwd: string; stdio: readonly ["pipe", "pipe", "ignore"] },
): ChildProcessByStdio<Writable, Readable, null>;
function nodeSpawn(
	command: string,
	args: readonly string[],
	options: Record<string, unknown>,
): ChildProcess {
	const spawnImpl = createRequire(import.meta.url)("node:child_process")
		.spawn as SpawnFn;
	return spawnImpl(command, args as string[], options as never);
}

type ConversationTraceMessageItem = {
	type: "message";
	session_id: string;
	message_id: string;
	role: "user" | "assistant";
	generated_at_unix_ms: number;
};

type ConversationTraceMessagePartItem = {
	type: "message.part";
	session_id: string;
	message_id: string;
	part_type: "text" | "reasoning" | "patch";
	text: string;
	generated_at_unix_ms: number;
};

type ConversationTraceToolPartItem = {
	type: "message.part";
	session_id: string;
	tool_use_id: string;
	tool_name: string;
	tool_input: unknown;
	generated_at_unix_ms: number;
} & (
	| { part_type: "tool_call" }
	| { part_type: "tool_result"; tool_response: unknown }
	| { part_type: "tool_failure"; error: string }
);

type ConversationTraceItem =
	| ConversationTraceMessageItem
	| ConversationTraceMessagePartItem
	| ConversationTraceToolPartItem;

type ConversationTracePayload = {
	tool_name: typeof TOOL_NAME;
	payloads: ConversationTraceItem[];
};

type DiffTracePayload = {
	sessionID: string;
	diff: string;
	time: number;
	model_id: string | null;
	tool_name: typeof TOOL_NAME;
	tool_version: string | null;
};

type PendingFileMutation = {
	absolutePath: string;
	diffLabel: string;
	before: string | undefined;
};

function evaluateBashCommandPolicy(command: string): JsonPolicyResult | null {
	try {
		const result = spawnSync(
			"sce",
			["policy", "bash", "--input", "normalized", "--output", "json"],
			{
				input: JSON.stringify({ command }),
				encoding: "utf8",
				timeout: 10_000,
			},
		);

		if (result.error) {
			if ((result.error as NodeJS.ErrnoException).code === "ENOENT") {
				console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			}
			return null;
		}

		if (result.status !== 0) {
			return null;
		}

		const stdout = result.stdout?.trim();
		if (!stdout) {
			return null;
		}

		const parsed: JsonPolicyResult = JSON.parse(stdout);
		return parsed;
	} catch {
		return null;
	}
}

type SceHookPayloads = {
	"conversation-trace": ConversationTracePayload;
	"diff-trace": DiffTracePayload;
	"pi-observation": PiObservationBatch;
};

function runSceHook<Hook extends keyof SceHookPayloads>(
	cwd: string,
	hook: Hook,
	payload: SceHookPayloads[Hook],
): Promise<void> {
	return new Promise<void>((resolve) => {
		const child = nodeSpawn("sce", ["hooks", hook], {
			cwd,
			stdio: ["pipe", "ignore", "ignore"],
		});

		child.on("error", (err: NodeJS.ErrnoException) => {
			if (err.code === "ENOENT") {
				console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			}
			resolve();
		});
		child.on("close", () => resolve());

		child.stdin.end(`${JSON.stringify(payload)}\n`);
	});
}

type MessageContentBlock = {
	type: string;
	text?: unknown;
	thinking?: unknown;
};

function extractMessageParts(
	content: string | readonly MessageContentBlock[],
): Array<{ part_type: "text" | "reasoning"; text: string }> {
	if (typeof content === "string") {
		return content.length > 0 ? [{ part_type: "text", text: content }] : [];
	}

	const parts: Array<{ part_type: "text" | "reasoning"; text: string }> = [];
	for (const block of content) {
		if (block.type === "text" && typeof block.text === "string" && block.text) {
			parts.push({ part_type: "text", text: block.text });
		} else if (
			block.type === "thinking" &&
			typeof block.thinking === "string" &&
			block.thinking
		) {
			parts.push({ part_type: "reasoning", text: block.thinking });
		}
	}
	return parts;
}

function buildMessageEndConversationTracePayload(
	sessionId: string,
	message: {
		role: string;
		content: string | readonly MessageContentBlock[];
		responseId?: string;
	},
): ConversationTracePayload | undefined {
	if (message.role !== "user" && message.role !== "assistant") {
		return undefined;
	}

	const messageId = message.responseId ?? randomUUID();
	const generatedAtUnixMs = Date.now();

	const payloads: ConversationTraceItem[] = [
		{
			type: "message",
			session_id: sessionId,
			message_id: messageId,
			role: message.role,
			generated_at_unix_ms: generatedAtUnixMs,
		},
	];

	for (const part of extractMessageParts(message.content)) {
		payloads.push({
			type: "message.part",
			session_id: sessionId,
			message_id: messageId,
			part_type: part.part_type,
			text: part.text,
			generated_at_unix_ms: generatedAtUnixMs,
		});
	}

	return { tool_name: TOOL_NAME, payloads };
}

type PiToolEvent = { toolCallId: string; toolName: string; input: unknown };

function toolPartBase(sessionId: string, event: PiToolEvent) {
	return {
		type: "message.part" as const,
		session_id: sessionId,
		tool_use_id: event.toolCallId,
		tool_name: event.toolName,
		tool_input: event.input,
		generated_at_unix_ms: Date.now(),
	};
}

function toolCallPart(
	sessionId: string,
	event: PiToolEvent,
): ConversationTraceToolPartItem {
	return { ...toolPartBase(sessionId, event), part_type: "tool_call" };
}

function toolResultPart(
	sessionId: string,
	event: PiToolEvent & {
		content: readonly MessageContentBlock[];
		isError: boolean;
	},
): ConversationTraceToolPartItem {
	const base = toolPartBase(sessionId, event);
	if (!event.isError) {
		return {
			...base,
			part_type: "tool_result",
			tool_response: event.content,
		};
	}
	return {
		...base,
		part_type: "tool_failure",
		error: contentText(event.content) ?? "",
	};
}

async function resolvePiToolVersion(): Promise<string | null> {
	try {
		const entryPath = fileURLToPath(
			import.meta.resolve("@earendil-works/pi-coding-agent"),
		);
		const packageJsonPath = join(dirname(entryPath), "..", "package.json");
		const parsed: { version?: unknown } = JSON.parse(
			await readFile(packageJsonPath, "utf8"),
		);
		return typeof parsed.version === "string" && parsed.version.length > 0
			? parsed.version
			: null;
	} catch {
		return null;
	}
}

async function readFileOrUndefined(path: string): Promise<string | undefined> {
	try {
		return await readFile(path, "utf8");
	} catch {
		return undefined;
	}
}

function diffLabelFor(cwd: string, absolutePath: string): string {
	const relPath = relative(cwd, absolutePath);
	return relPath.length > 0 && !relPath.startsWith("..") && !isAbsolute(relPath)
		? relPath
		: absolutePath;
}

function rewriteDiffLabels(
	diff: string,
	label: string,
	isCreate: boolean,
): string {
	const lines = diff.split("\n");
	for (let i = 0; i < lines.length; i++) {
		const line = lines[i];
		if (line.startsWith("@@")) {
			break;
		}
		if (line.startsWith("diff --git ")) {
			lines[i] = `diff --git a/${label} b/${label}`;
		} else if (line.startsWith("--- ")) {
			lines[i] = isCreate ? "--- /dev/null" : `--- a/${label}`;
		} else if (line.startsWith("+++ ")) {
			lines[i] = `+++ b/${label}`;
		}
	}
	return lines.join("\n");
}

async function buildUnifiedDiff(
	label: string,
	before: string | undefined,
	after: string,
): Promise<string | undefined> {
	const tempDir = await mkdtemp(join(tmpdir(), "sce-pi-diff-"));
	try {
		const beforePath = join(tempDir, "before");
		const afterPath = join(tempDir, "after");
		await writeFile(beforePath, before ?? "", "utf8");
		await writeFile(afterPath, after, "utf8");

		const result = spawnSync(
			"git",
			["diff", "--no-index", "--no-ext-diff", "--", beforePath, afterPath],
			{ encoding: "utf8", timeout: 10_000 },
		);

		if (result.error || result.status !== 1) {
			return undefined;
		}
		const stdout = result.stdout;
		if (!stdout) {
			return undefined;
		}
		return rewriteDiffLabels(stdout, label, before === undefined);
	} catch {
		return undefined;
	} finally {
		await rm(tempDir, { recursive: true, force: true }).catch(() => {});
	}
}

export type PiMutationHookEventName =
	| "ToolExecutionStart"
	| "ToolCall"
	| "ToolResult"
	| "ToolExecutionEnd"
	| "ToolExecutionAbandon";

export type PiMutationScopePayload = {
	hook_event_name: PiMutationHookEventName;
	session_id: string;
	tool_call_id: string;
	cwd: string;
	tool_name: string;
	model?: string;
};

const MUTATION_SCOPE_FAIL_CLOSED_MESSAGE =
	"SCE could not establish Pi mutation attribution for this tool execution.";
const MUTATION_SCOPE_TIMEOUT_MS = 20_000;

const TRACKED_MUTATION_TOOL_NAMES = new Set(["bash", "edit", "write"]);

type MutationScopeStartOutcome = "ok" | "denied" | "cli-missing";

function forwardMutationScopeStart(
	payload: PiMutationScopePayload,
): MutationScopeStartOutcome {
	let result: ReturnType<typeof spawnSync>;
	try {
		result = spawnSync("sce", ["hooks", "pi-mutation-scope"], {
			input: JSON.stringify(payload),
			encoding: "utf8",
			timeout: MUTATION_SCOPE_TIMEOUT_MS,
		});
	} catch {
		return "denied";
	}

	if (result.error) {
		if ((result.error as NodeJS.ErrnoException).code === "ENOENT") {
			console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			return "cli-missing";
		}
		return "denied";
	}

	return result.status === 0 ? "ok" : "denied";
}

function forwardMutationScopeBestEffort(
	cwd: string,
	payload: PiMutationScopePayload,
): Promise<void> {
	return new Promise<void>((resolve) => {
		const child = nodeSpawn("sce", ["hooks", "pi-mutation-scope"], {
			cwd,
			stdio: ["pipe", "ignore", "ignore"],
		});

		child.on("error", (err: NodeJS.ErrnoException) => {
			if (err.code === "ENOENT") {
				console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			}
			resolve();
		});
		child.on("close", () => resolve());

		child.stdin.end(`${JSON.stringify(payload)}\n`);
	});
}

function attemptMutationScopeDelivery(
	cwd: string,
	payload: PiMutationScopePayload,
): Promise<boolean> {
	return new Promise<boolean>((resolve) => {
		const child = nodeSpawn("sce", ["hooks", "pi-mutation-scope"], {
			cwd,
			stdio: ["pipe", "ignore", "ignore"],
		});

		let settled = false;
		const finish = (delivered: boolean) => {
			if (settled) {
				return;
			}
			settled = true;
			resolve(delivered);
		};

		child.on("error", (err: NodeJS.ErrnoException) => {
			if (err.code === "ENOENT") {
				console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			}
			finish(false);
		});
		child.on("close", (code) => finish(code === 0));

		child.stdin.end(`${JSON.stringify(payload)}\n`);
	});
}

const TERMINAL_RETRY_INITIAL_MS = 500;
const TERMINAL_RETRY_MAX_MS = 10_000;

export type AttemptKey = { sessionId: string; toolCallId: string };

function attemptMapKey(key: AttemptKey): string {
	return `s=${key.sessionId.length}:${key.sessionId}|c=${key.toolCallId.length}:${key.toolCallId}`;
}

type ResultDeliveryOutcome = "delivered" | "failed";

export type RetryScheduleFn = (run: () => void, delayMs: number) => void;

const defaultRetrySchedule: RetryScheduleFn = (run, delayMs) => {
	const timer = setTimeout(run, delayMs);
	timer.unref?.();
};

export function createTerminalDeliveryTracker(
	schedule: RetryScheduleFn = defaultRetrySchedule,
) {
	const attempts = new Map<
		string,
		{ resultDelivery: Promise<ResultDeliveryOutcome> }
	>();
	const unresolved = new Set<string>();

	function scheduleAbandonRetry(
		cwd: string,
		endPayload: PiMutationScopePayload,
		mapKey: string,
		delayMs: number,
	): void {
		const abandonPayload: PiMutationScopePayload = {
			...endPayload,
			hook_event_name: "ToolExecutionAbandon",
		};
		schedule(() => {
			void attemptMutationScopeDelivery(cwd, abandonPayload).then(
				(delivered) => {
					if (delivered) {
						unresolved.delete(mapKey);
						return;
					}
					scheduleAbandonRetry(
						cwd,
						endPayload,
						mapKey,
						Math.min(delayMs * 2, TERMINAL_RETRY_MAX_MS),
					);
				},
			);
		}, delayMs);
	}

	async function deliverEndThenFallbackToAbandon(
		cwd: string,
		endPayload: PiMutationScopePayload,
		mapKey: string,
	): Promise<void> {
		unresolved.add(mapKey);
		const delivered = await attemptMutationScopeDelivery(cwd, endPayload);
		if (delivered) {
			unresolved.delete(mapKey);
			return;
		}
		scheduleAbandonRetry(cwd, endPayload, mapKey, TERMINAL_RETRY_INITIAL_MS);
	}

	async function deliverAbandonImmediately(
		cwd: string,
		endPayload: PiMutationScopePayload,
		mapKey: string,
	): Promise<void> {
		unresolved.add(mapKey);
		const abandonPayload: PiMutationScopePayload = {
			...endPayload,
			hook_event_name: "ToolExecutionAbandon",
		};
		const delivered = await attemptMutationScopeDelivery(cwd, abandonPayload);
		if (delivered) {
			unresolved.delete(mapKey);
			return;
		}
		scheduleAbandonRetry(cwd, endPayload, mapKey, TERMINAL_RETRY_INITIAL_MS);
	}

	return {
		hasUnresolved(): boolean {
			return unresolved.size > 0;
		},

		forwardResult(
			cwd: string,
			payload: PiMutationScopePayload,
			key: AttemptKey,
		): void {
			const mapKey = attemptMapKey(key);
			const resultDelivery = attemptMutationScopeDelivery(cwd, payload).then(
				(delivered): ResultDeliveryOutcome => {
					if (delivered) {
						return "delivered";
					}
					unresolved.add(mapKey);
					return "failed";
				},
			);
			attempts.set(mapKey, { resultDelivery });
		},

		async forwardEnd(
			cwd: string,
			payload: PiMutationScopePayload,
			key: AttemptKey,
		): Promise<void> {
			const mapKey = attemptMapKey(key);
			const entry = attempts.get(mapKey);
			attempts.delete(mapKey);

			if (!entry) {
				await deliverEndThenFallbackToAbandon(cwd, payload, mapKey);
				return;
			}

			const outcome = await entry.resultDelivery;
			if (outcome === "failed") {
				await deliverAbandonImmediately(cwd, payload, mapKey);
				return;
			}

			await deliverEndThenFallbackToAbandon(cwd, payload, mapKey);
		},
	};
}

const GUARD_ESTABLISH_TIMEOUT_MS = 10_000;

const GUARD_UNAVAILABLE_MESSAGE =
	"SCE could not establish the worktree external-mutation guard for this command.";
const WINDOWS_UNSUPPORTED_MESSAGE =
	"SCE does not support guarded user_bash execution on Windows in this release; run this command outside Pi.";

function guardRefusal(output: string) {
	return {
		result: { output, exitCode: 1, cancelled: false, truncated: false },
	};
}

type GuardLine =
	| { status: "armed" }
	| { stream: "stdout" | "stderr"; data: string }
	| { status: "result"; exit_code: number | null };

class LineReader {
	private buffer = "";
	private readonly onLine: (line: string) => void;

	constructor(onLine: (line: string) => void) {
		this.onLine = onLine;
	}

	push(chunk: Buffer | string): void {
		this.buffer += chunk.toString();
		let index = this.buffer.indexOf("\n");
		while (index !== -1) {
			const line = this.buffer.slice(0, index);
			this.buffer = this.buffer.slice(index + 1);
			if (line.length > 0) {
				this.onLine(line);
			}
			index = this.buffer.indexOf("\n");
		}
	}
}

class ExternalMutationGuardSession {
	private readonly child: ReturnType<typeof nodeSpawn>;
	private readonly pendingLines: GuardLine[] = [];
	private readonly waiters: Array<(line: GuardLine | undefined) => void> = [];
	private closed = false;

	constructor(cwd: string) {
		this.child = nodeSpawn("sce", ["hooks", "external-mutation-guard"], {
			cwd,
			stdio: ["pipe", "pipe", "ignore"],
		});
		const reader = new LineReader((line) => {
			try {
				this.deliver(JSON.parse(line) as GuardLine);
			} catch {}
		});
		this.child.stdout?.on("data", (chunk: Buffer) => reader.push(chunk));
		this.child.on("close", () => {
			this.closed = true;
			this.deliver(undefined);
		});
		this.child.on("error", () => {
			this.closed = true;
			this.deliver(undefined);
		});
	}

	private deliver(line: GuardLine | undefined): void {
		const waiter = this.waiters.shift();
		if (waiter) {
			waiter(line);
		} else if (line !== undefined) {
			this.pendingLines.push(line);
		}
	}

	private nextLine(): Promise<GuardLine | undefined> {
		const queued = this.pendingLines.shift();
		if (queued) {
			return Promise.resolve(queued);
		}
		if (this.closed) {
			return Promise.resolve(undefined);
		}
		return new Promise((resolve) => this.waiters.push(resolve));
	}

	private send(payload: Record<string, unknown>): void {
		this.child.stdin?.write(`${JSON.stringify(payload)}\n`);
	}

	async waitForArmed(timeoutMs: number): Promise<boolean> {
		this.send({ operation: "arm" });
		const timedOut = Symbol("timeout");
		const timeout = new Promise<typeof timedOut>((resolve) => {
			setTimeout(() => resolve(timedOut), timeoutMs);
		});
		const outcome = await Promise.race([this.nextLine(), timeout]);
		return (
			outcome !== undefined &&
			outcome !== timedOut &&
			"status" in outcome &&
			outcome.status === "armed"
		);
	}

	exec(
		command: string,
		cwd: string,
		options: {
			onData: (data: Buffer) => void;
			signal?: AbortSignal;
			timeout?: number;
			env?: NodeJS.ProcessEnv;
		},
	): Promise<{ exitCode: number | null }> {
		const env: Record<string, string> = {};
		if (options.env) {
			for (const [key, value] of Object.entries(options.env)) {
				if (typeof value === "string") {
					env[key] = value;
				}
			}
		}
		this.send({ operation: "exec", command, cwd, env });

		const onAbort = () => this.send({ operation: "cancel" });
		options.signal?.addEventListener("abort", onAbort);
		const timeoutHandle = options.timeout
			? setTimeout(onAbort, options.timeout)
			: undefined;

		return (async () => {
			try {
				for (;;) {
					const line = await this.nextLine();
					if (line === undefined) {
						throw new Error(
							"SCE lost contact with the external-mutation-guard supervisor before it reported a command result.",
						);
					}
					if ("stream" in line) {
						options.onData(Buffer.from(line.data));
						continue;
					}
					if (line.status === "result") {
						return { exitCode: line.exit_code };
					}
				}
			} finally {
				options.signal?.removeEventListener("abort", onAbort);
				if (timeoutHandle) {
					clearTimeout(timeoutHandle);
				}
			}
		})();
	}

	terminate(): void {
		this.child.kill();
	}
}

type PiObservedUsage = {
	input?: number;
	output?: number;
	cacheRead?: number;
	cacheWrite?: number;
	reasoning?: number;
	totalTokens?: number;
};

type PiObservedMessage = {
	provider?: string;
	model?: string;
	responseId?: string | null;
	stopReason?: string;
	timestamp?: number;
	usage?: PiObservedUsage;
};

type PiObservedModel = { provider?: string; id?: string };

export type PiObservationFact =
	| { kind: "execution_started"; turnEntryId: string }
	| {
			kind: "input";
			turnEntryId: string;
			entryId: string;
			streamingBehavior?: string;
	  }
	| {
			kind: "turn_end";
			turnEntryId?: string;
			messageEntryId: string;
			message: PiObservedMessage;
	  }
	| { kind: "agent_settled"; turnEntryId: string; aborted: boolean }
	| {
			kind: "session_compact";
			reason?: string;
			compactionEntry: { id: string; usage?: PiObservedUsage };
	  }
	| { kind: "session_start"; reason?: string }
	| { kind: "session_shutdown"; reason?: string }
	| {
			kind: "model_select";
			model: PiObservedModel;
			previousModel?: PiObservedModel;
			source?: string;
	  };

export type PiObservationBatch = {
	sessionId: string;
	facts: PiObservationFact[];
};

type PiEntryView = {
	type: string;
	parentId: string | null;
	message?: { role?: unknown; content?: unknown };
	content?: unknown;
};

type PiEntryLookup = (id: string) => PiEntryView | undefined;

export type PiExecutionContext = {
	sessionId: string;
	cwd: string;
	getEntry: PiEntryLookup;
};

export type PiObservationSendFn = (
	cwd: string,
	batch: PiObservationBatch,
) => void;

const MAX_ENTRY_WALK_STEPS = 64;
const MAX_PENDING_INPUTS = 16;

const USAGE_COUNTER_KEYS = [
	"input",
	"output",
	"cacheRead",
	"cacheWrite",
	"reasoning",
	"totalTokens",
] as const;

type PendingInput = { text: string; streamingBehavior: string | undefined };

type ActiveExecution = {
	sessionId: string;
	pendingInputs: PendingInput[];
	boundaryEntryId: string | undefined;
	turnEntryId: string | undefined;
	turnEndSeen: boolean;
	lastSettleOutcome: string | undefined;
};

type InputEntry = { id: string; text: string | undefined };

function isInputEntry(entry: PiEntryView): boolean {
	return (
		entry.type === "custom_message" ||
		(entry.type === "message" && entry.message?.role === "user")
	);
}

function entryText(entry: PiEntryView): string | undefined {
	return contentText(
		entry.type === "custom_message" ? entry.content : entry.message?.content,
	);
}

function contentText(content: unknown): string | undefined {
	if (typeof content === "string") {
		return content;
	}
	if (!Array.isArray(content)) {
		return undefined;
	}
	const texts = content
		.filter((block) => block?.type === "text" && typeof block.text === "string")
		.map((block) => block.text as string);
	return texts.length > 0 ? texts.join("\n") : undefined;
}

/**
 * Returns the `streamingBehavior` of the one pending input whose text equals
 * the entry text, and removes that input. No match, or more than one, leaves
 * the delivery unknown.
 */
function takeMatchingDelivery(
	execution: ActiveExecution,
	text: string | undefined,
): string | undefined {
	if (text === undefined) {
		return undefined;
	}
	const matches = execution.pendingInputs.filter(
		(input) => input.text === text,
	);
	if (matches.length !== 1) {
		return undefined;
	}
	execution.pendingInputs.splice(
		execution.pendingInputs.indexOf(matches[0]),
		1,
	);
	return matches[0].streamingBehavior;
}

function optionalString(value: unknown): string | undefined {
	return typeof value === "string" ? value : undefined;
}

function observedUsage(usage: unknown): PiObservedUsage | undefined {
	if (!usage || typeof usage !== "object") {
		return undefined;
	}
	const native = usage as Record<string, unknown>;
	const observed: PiObservedUsage = {};
	for (const key of USAGE_COUNTER_KEYS) {
		const counter = native[key];
		if (typeof counter === "number") {
			observed[key] = counter;
		}
	}
	return observed;
}

function observedModel(model: {
	provider: unknown;
	id: unknown;
}): PiObservedModel {
	return {
		provider: optionalString(model.provider),
		id: optionalString(model.id),
	};
}

function observedMessage(message: unknown): PiObservedMessage {
	const native = (message ?? {}) as Record<string, unknown>;
	return {
		provider: optionalString(native.provider),
		model: optionalString(native.model),
		responseId:
			native.responseId === null ? null : optionalString(native.responseId),
		stopReason: optionalString(native.stopReason),
		timestamp:
			typeof native.timestamp === "number" ? native.timestamp : undefined,
		usage: observedUsage(native.usage),
	};
}

/**
 * Walks `parentId` from `messageEntryId` back to the entries that this request
 * newly consumed. Without a boundary, the walk stops at the first input entry;
 * with one, it stops at the boundary. Returns the entries oldest first, or
 * `undefined` when the walk cannot be resolved within the step bound.
 */
function resolveNewInputEntries(
	boundaryEntryId: string | undefined,
	messageEntryId: string,
	getEntry: PiEntryLookup,
): InputEntry[] | undefined {
	const found: InputEntry[] = [];
	let cursor: string | null = messageEntryId;
	for (let step = 0; step < MAX_ENTRY_WALK_STEPS; step++) {
		if (cursor === null) {
			return undefined;
		}
		if (cursor === boundaryEntryId) {
			return found.reverse();
		}
		const entry = getEntry(cursor);
		if (!entry) {
			return undefined;
		}
		if (cursor !== messageEntryId && isInputEntry(entry)) {
			found.push({ id: cursor, text: entryText(entry) });
			if (boundaryEntryId === undefined) {
				return found;
			}
		}
		cursor = entry.parentId;
	}
	return undefined;
}

/**
 * Groups native Pi events into executions: one active execution per session,
 * from the first `input` (or `agent_start` without one) to `agent_settled`.
 * Every request is sent. Turn, input, and terminal facts are sent only once
 * the first `turn_end` anchors the turn to a persisted entry.
 */
export function createPiExecutionTracker(send: PiObservationSendFn) {
	let active: ActiveExecution | undefined;

	function executionFor(
		sessionId: string,
		create: boolean,
	): ActiveExecution | undefined {
		if (active && active.sessionId !== sessionId) {
			active = undefined;
		}
		if (!active && create) {
			active = {
				sessionId,
				pendingInputs: [],
				boundaryEntryId: undefined,
				turnEntryId: undefined,
				turnEndSeen: false,
				lastSettleOutcome: undefined,
			};
		}
		return active;
	}

	return {
		input(
			context: PiExecutionContext,
			text: unknown,
			streamingBehavior: unknown,
		): void {
			const execution = executionFor(context.sessionId, true);
			if (
				!execution ||
				typeof text !== "string" ||
				execution.pendingInputs.length >= MAX_PENDING_INPUTS
			) {
				return;
			}
			execution.pendingInputs.push({
				text,
				streamingBehavior: optionalString(streamingBehavior),
			});
		},

		agentStart(context: PiExecutionContext): void {
			executionFor(context.sessionId, true);
		},

		turnEnd(
			context: PiExecutionContext,
			messageEntryId: unknown,
			message: unknown,
		): void {
			if (typeof messageEntryId !== "string" || messageEntryId.length === 0) {
				return;
			}
			const execution = executionFor(context.sessionId, false);
			const isFirstRequest = execution !== undefined && !execution.turnEndSeen;
			const newEntries =
				execution && (isFirstRequest || execution.turnEntryId)
					? resolveNewInputEntries(
							execution.boundaryEntryId,
							messageEntryId,
							context.getEntry,
						)
					: undefined;
			if (execution) {
				execution.turnEndSeen = true;
				if (newEntries) {
					execution.boundaryEntryId = messageEntryId;
					execution.turnEntryId ??= newEntries[0]?.id;
				}
			}
			const turnEntryId = execution?.turnEntryId;

			const facts: PiObservationFact[] = [];
			if (execution && turnEntryId) {
				if (isFirstRequest) {
					facts.push({ kind: "execution_started", turnEntryId });
				}
				for (const entry of newEntries ?? []) {
					const streamingBehavior = takeMatchingDelivery(execution, entry.text);
					facts.push({
						kind: "input",
						turnEntryId,
						entryId: entry.id,
						...(streamingBehavior ? { streamingBehavior } : {}),
					});
				}
			}
			facts.push({
				kind: "turn_end",
				...(turnEntryId ? { turnEntryId } : {}),
				messageEntryId,
				message: observedMessage(message),
			});
			send(context.cwd, { sessionId: context.sessionId, facts });
		},

		beforeSettle(context: PiExecutionContext, outcome: unknown): void {
			const execution = executionFor(context.sessionId, false);
			if (execution) {
				execution.lastSettleOutcome = optionalString(outcome);
			}
		},

		settled(context: PiExecutionContext, aborted: unknown): void {
			const execution = executionFor(context.sessionId, false);
			active = undefined;
			if (
				!execution?.turnEntryId ||
				typeof aborted !== "boolean" ||
				execution.lastSettleOutcome === "error"
			) {
				return;
			}
			send(context.cwd, {
				sessionId: context.sessionId,
				facts: [
					{
						kind: "agent_settled",
						turnEntryId: execution.turnEntryId,
						aborted,
					},
				],
			});
		},

		reset(): void {
			active = undefined;
		},
	};
}

type PiExecutionHandlerContext = {
	cwd: string;
	sessionManager: {
		getSessionId(): string;
		getEntry(id: string): PiEntryView | undefined;
	};
};

function executionContextFor(
	ctx: PiExecutionHandlerContext,
): PiExecutionContext {
	return {
		sessionId: ctx.sessionManager.getSessionId(),
		cwd: ctx.cwd,
		getEntry: (id) => ctx.sessionManager.getEntry(id),
	};
}

/**
 * Pi 1.10.0 events and fields that the pinned 0.80.6 extension types do not
 * declare: `agent_before_settle` with its `outcome`, `turn_end.messageEntryId`,
 * `agent_settled.aborted`, and `session_compact.compactionEntry.usage`.
 */
type PiSettleEventRegistrar = {
	on(
		event: "agent_before_settle",
		handler: (
			event: { outcome?: unknown },
			ctx: PiExecutionHandlerContext,
		) => void,
	): void;
};

type PiTurnEndEntryFields = { messageEntryId?: unknown };

type PiSettledFields = { aborted?: unknown };

type PiCompactionUsageFields = { usage?: unknown };

export default function sceExtension(pi: ExtensionAPI): void {
	const pendingFileMutations = new Map<string, PendingFileMutation>();
	const piToolVersionPromise = resolvePiToolVersion();
	const terminalDelivery = createTerminalDeliveryTracker();
	const sendObservations: PiObservationSendFn = (cwd, batch) => {
		void runSceHook(cwd, "pi-observation", batch);
	};
	const executions = createPiExecutionTracker(sendObservations);

	function sendSessionFact(
		ctx: PiExecutionHandlerContext,
		fact: PiObservationFact,
	): void {
		sendObservations(ctx.cwd, {
			sessionId: ctx.sessionManager.getSessionId(),
			facts: [fact],
		});
	}

	function sendToolPart(cwd: string, part: ConversationTraceToolPartItem) {
		void runSceHook(cwd, "conversation-trace", {
			tool_name: TOOL_NAME,
			payloads: [part],
		});
	}

	pi.on("input", (event, ctx) => {
		executions.input(
			executionContextFor(ctx),
			event.text,
			event.streamingBehavior,
		);
		return undefined;
	});

	pi.on("agent_start", (_event, ctx) => {
		executions.agentStart(executionContextFor(ctx));
	});

	pi.on("turn_end", (event, ctx) => {
		executions.turnEnd(
			executionContextFor(ctx),
			(event as PiTurnEndEntryFields).messageEntryId,
			event.message,
		);
	});

	(pi as unknown as PiSettleEventRegistrar).on(
		"agent_before_settle",
		(event, ctx) => {
			executions.beforeSettle(executionContextFor(ctx), event.outcome);
		},
	);

	pi.on("agent_settled", (event, ctx) => {
		executions.settled(
			executionContextFor(ctx),
			(event as PiSettledFields).aborted,
		);
	});

	pi.on("session_before_switch", () => {
		executions.reset();
		return undefined;
	});

	pi.on("session_shutdown", (event, ctx) => {
		executions.reset();
		sendSessionFact(ctx, {
			kind: "session_shutdown",
			reason: optionalString(event.reason),
		});
	});

	pi.on("session_start", (event, ctx) => {
		executions.reset();
		sendSessionFact(ctx, {
			kind: "session_start",
			reason: optionalString(event.reason),
		});
	});

	pi.on("model_select", (event, ctx) => {
		sendSessionFact(ctx, {
			kind: "model_select",
			model: observedModel(event.model),
			previousModel: event.previousModel && observedModel(event.previousModel),
			source: optionalString(event.source),
		});
	});

	pi.on("session_compact", (event, ctx) => {
		const entry = event.compactionEntry;
		sendSessionFact(ctx, {
			kind: "session_compact",
			reason: optionalString(event.reason),
			compactionEntry: {
				id: entry.id,
				usage: observedUsage((entry as PiCompactionUsageFields).usage),
			},
		});
	});

	pi.on("tool_call", (event, ctx) => {
		sendToolPart(
			ctx.cwd,
			toolCallPart(ctx.sessionManager.getSessionId(), event),
		);

		if (!isToolCallEventType("bash", event)) {
			return undefined;
		}

		const command = event.input.command;
		if (typeof command !== "string" || command.length === 0) {
			return undefined;
		}

		const policyResult = evaluateBashCommandPolicy(command);
		if (!policyResult) {
			return undefined;
		}

		if (policyResult.decision === "deny" && policyResult.reason) {
			return { block: true, reason: policyResult.reason };
		}

		return undefined;
	});

	pi.on("tool_call", async (event, ctx) => {
		if (!TRACKED_MUTATION_TOOL_NAMES.has(event.toolName)) {
			return undefined;
		}

		if (terminalDelivery.hasUnresolved()) {
			return { block: true, reason: MUTATION_SCOPE_FAIL_CLOSED_MESSAGE };
		}

		const outcome = forwardMutationScopeStart({
			hook_event_name: "ToolCall",
			session_id: ctx.sessionManager.getSessionId(),
			tool_call_id: event.toolCallId,
			cwd: ctx.cwd,
			tool_name: event.toolName,
			model: ctx.model ? `${ctx.model.provider}/${ctx.model.id}` : undefined,
		});

		if (outcome === "ok") {
			return undefined;
		}
		return { block: true, reason: MUTATION_SCOPE_FAIL_CLOSED_MESSAGE };
	});

	pi.on("tool_execution_start", (event, ctx) => {
		if (!TRACKED_MUTATION_TOOL_NAMES.has(event.toolName)) {
			return;
		}
		void forwardMutationScopeBestEffort(ctx.cwd, {
			hook_event_name: "ToolExecutionStart",
			session_id: ctx.sessionManager.getSessionId(),
			tool_call_id: event.toolCallId,
			cwd: ctx.cwd,
			tool_name: event.toolName,
		});
	});

	pi.on("tool_result", (event, ctx) => {
		const sessionId = ctx.sessionManager.getSessionId();
		sendToolPart(ctx.cwd, toolResultPart(sessionId, event));

		if (!TRACKED_MUTATION_TOOL_NAMES.has(event.toolName)) {
			return;
		}
		terminalDelivery.forwardResult(
			ctx.cwd,
			{
				hook_event_name: "ToolResult",
				session_id: sessionId,
				tool_call_id: event.toolCallId,
				cwd: ctx.cwd,
				tool_name: event.toolName,
			},
			{ sessionId, toolCallId: event.toolCallId },
		);
	});

	pi.on("tool_execution_end", (event, ctx) => {
		if (!TRACKED_MUTATION_TOOL_NAMES.has(event.toolName)) {
			return;
		}
		const sessionId = ctx.sessionManager.getSessionId();
		void terminalDelivery.forwardEnd(
			ctx.cwd,
			{
				hook_event_name: "ToolExecutionEnd",
				session_id: sessionId,
				tool_call_id: event.toolCallId,
				cwd: ctx.cwd,
				tool_name: event.toolName,
			},
			{ sessionId, toolCallId: event.toolCallId },
		);
	});

	pi.on("user_bash", async (event) => {
		if (process.platform === "win32") {
			return guardRefusal(WINDOWS_UNSUPPORTED_MESSAGE);
		}

		const guard = new ExternalMutationGuardSession(event.cwd);
		const armed = await guard.waitForArmed(GUARD_ESTABLISH_TIMEOUT_MS);
		if (!armed) {
			guard.terminate();
			return guardRefusal(GUARD_UNAVAILABLE_MESSAGE);
		}

		return {
			operations: {
				exec: (
					command: string,
					cwd: string,
					options: {
						onData: (data: Buffer) => void;
						signal?: AbortSignal;
						timeout?: number;
						env?: NodeJS.ProcessEnv;
					},
				) => guard.exec(command, cwd, options),
			},
		};
	});

	pi.on("tool_call", async (event, ctx) => {
		if (
			!isToolCallEventType("edit", event) &&
			!isToolCallEventType("write", event)
		) {
			return undefined;
		}

		const targetPath = event.input.path;
		if (typeof targetPath !== "string" || targetPath.length === 0) {
			return undefined;
		}

		const absolutePath = resolvePath(ctx.cwd, targetPath);
		pendingFileMutations.set(event.toolCallId, {
			absolutePath,
			diffLabel: diffLabelFor(ctx.cwd, absolutePath),
			before: await readFileOrUndefined(absolutePath),
		});
		return undefined;
	});

	pi.on("tool_result", async (event, ctx) => {
		const pending = pendingFileMutations.get(event.toolCallId);
		if (!pending) {
			return;
		}
		pendingFileMutations.delete(event.toolCallId);

		if (event.isError) {
			return;
		}

		const after = await readFileOrUndefined(pending.absolutePath);
		if (after === undefined || after === pending.before) {
			return;
		}

		const diff = await buildUnifiedDiff(
			pending.diffLabel,
			pending.before,
			after,
		);
		if (!diff) {
			return;
		}

		const sessionId = ctx.sessionManager.getSessionId();
		const generatedAtUnixMs = Date.now();
		const patchMessageId = `${event.toolCallId}-patch`;

		void runSceHook(ctx.cwd, "conversation-trace", {
			tool_name: TOOL_NAME,
			payloads: [
				{
					type: "message",
					session_id: sessionId,
					message_id: patchMessageId,
					role: "assistant",
					generated_at_unix_ms: generatedAtUnixMs,
				},
				{
					type: "message.part",
					session_id: sessionId,
					message_id: patchMessageId,
					part_type: "patch",
					text: diff,
					generated_at_unix_ms: generatedAtUnixMs,
				},
			],
		});

		void runSceHook(ctx.cwd, "diff-trace", {
			sessionID: sessionId,
			diff,
			time: generatedAtUnixMs,
			model_id: ctx.model ? `${ctx.model.provider}/${ctx.model.id}` : null,
			tool_name: TOOL_NAME,
			tool_version: await piToolVersionPromise,
		});
	});

	pi.on("message_end", (event, ctx) => {
		const message = event.message;
		if (message.role !== "user" && message.role !== "assistant") {
			return;
		}

		const payload = buildMessageEndConversationTracePayload(
			ctx.sessionManager.getSessionId(),
			message,
		);
		if (payload) {
			void runSceHook(ctx.cwd, "conversation-trace", payload);
		}
	});
}
