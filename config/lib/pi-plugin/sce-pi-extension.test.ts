import {
	afterAll,
	afterEach,
	beforeEach,
	describe,
	expect,
	mock,
	test,
} from "bun:test";
import { EventEmitter } from "node:events";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import type {
	AttemptKey,
	PiMutationScopePayload,
	RetryScheduleFn,
} from "./sce-pi-extension.ts";

type SpawnSyncCall = {
	command: string;
	args: string[];
	payload: Record<string, unknown> | undefined;
};

type SpawnCall = {
	command: string;
	args: string[];
	child: FakeChild;
};

class FakeChild extends EventEmitter {
	stdin = {
		writes: [] as string[],
		write: (data: string) => {
			this.stdin.writes.push(data);
			return true;
		},
		end: (data?: string) => {
			if (data) {
				this.stdin.writes.push(data);
				divertToolPartBatch(this, data);
			}
		},
	};
	stdout = new EventEmitter();

	emitLine(payload: Record<string, unknown>): void {
		this.stdout.emit("data", Buffer.from(`${JSON.stringify(payload)}\n`));
	}

	killed = false;
	kill(): void {
		this.killed = true;
	}
}

let spawnSyncCalls: SpawnSyncCall[] = [];
let spawnSyncResult: {
	status: number | null;
	error?: NodeJS.ErrnoException;
} = { status: 0 };

let spawnCalls: SpawnCall[] = [];

type ToolPartBatch = {
	tool_name: string;
	payloads: Array<Record<string, unknown>>;
};

let toolPartBatches: ToolPartBatch[] = [];

function divertToolPartBatch(child: FakeChild, data: string): void {
	const batch = JSON.parse(data) as Partial<ToolPartBatch>;
	const isToolPart = batch.payloads?.some((item) =>
		["tool_call", "tool_result", "tool_failure"].includes(
			String(item.part_type),
		),
	);
	if (isToolPart) {
		toolPartBatches.push(batch as ToolPartBatch);
		spawnCalls = spawnCalls.filter((call) => call.child !== child);
	}
}

const realChildProcessModule = createRequire(import.meta.url)(
	"node:child_process",
);
const realSpawnSync: typeof import("node:child_process").spawnSync =
	realChildProcessModule.spawnSync;

mock.module("node:child_process", () => ({
	...realChildProcessModule,
	spawnSync: (
		command: string,
		args: string[],
		options: { input?: string; cwd?: string },
	) => {
		if (command !== "sce") {
			return realSpawnSync(command, args, options as never);
		}
		spawnSyncCalls.push({
			command,
			args,
			payload: options.input ? JSON.parse(options.input) : undefined,
		});
		if (spawnSyncResult.error) {
			return {
				status: null,
				stdout: "",
				stderr: "",
				error: spawnSyncResult.error,
			};
		}
		return {
			status: spawnSyncResult.status,
			stdout: "",
			stderr: "",
			error: undefined,
		};
	},
}));

const realChildProcess = createRequire(import.meta.url)("node:child_process");
const originalSpawn = realChildProcess.spawn;
realChildProcess.spawn = (command: string, args: string[]) => {
	const child = new FakeChild();
	spawnCalls.push({ command, args, child });
	return child;
};
afterAll(() => {
	realChildProcess.spawn = originalSpawn;
});

const realFsPromisesModule = createRequire(import.meta.url)("node:fs/promises");

mock.module("node:fs/promises", () => ({
	...realFsPromisesModule,
	readdir: async (dir: string) => {
		if (dir.endsWith("/.pi/extensions")) {
			return ["sce"];
		}
		return [];
	},
}));

mock.module("@earendil-works/pi-coding-agent", () => ({
	isToolCallEventType: (toolName: string, event: { toolName: string }) =>
		event.toolName === toolName,
}));

const { default: sceExtension, createTerminalDeliveryTracker } = await import(
	"./sce-pi-extension.ts"
);

type Handler = (event: unknown, ctx?: unknown) => unknown;

function makeApi() {
	const handlers = new Map<string, Handler[]>();
	const api = {
		on: (event: string, handler: Handler) => {
			const list = handlers.get(event) ?? [];
			list.push(handler);
			handlers.set(event, list);
		},
	};
	return { api, handlers };
}

function flush(): Promise<void> {
	return new Promise((resolve) => setImmediate(resolve));
}

function ctxFor(cwd: string, sessionId = "ses_1") {
	return {
		cwd,
		sessionManager: { getSessionId: () => sessionId },
		model: undefined,
	};
}

let smokeTempDirs: string[] = [];

beforeEach(() => {
	spawnSyncCalls = [];
	spawnSyncResult = { status: 0 };
	spawnCalls = [];
	toolPartBatches = [];
	smokeTempDirs = [];
});

afterEach(() => {
	for (const dir of smokeTempDirs) {
		rmSync(dir, { recursive: true, force: true });
	}
});

describe("mutation-scope tool_call Start", () => {
	test("does not call the adapter for a read-only tool", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [, startHandler] = handlers.get("tool_call") ?? [];
		await startHandler?.(
			{ toolName: "read", toolCallId: "c1" },
			ctxFor("/repo"),
		);
		expect(spawnSyncCalls).toHaveLength(0);
	});

	test("forwards a tracked bash tool_call as ToolCall and allows on success", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [, startHandler] = handlers.get("tool_call") ?? [];
		const result = await startHandler?.(
			{ toolName: "bash", toolCallId: "c1" },
			ctxFor("/repo", "ses_a"),
		);
		expect(result).toBeUndefined();
		expect(spawnSyncCalls).toHaveLength(1);
		expect(spawnSyncCalls[0].args).toEqual(["hooks", "pi-mutation-scope"]);
		expect(spawnSyncCalls[0].payload).toEqual({
			hook_event_name: "ToolCall",
			session_id: "ses_a",
			tool_call_id: "c1",
			cwd: "/repo",
			tool_name: "bash",
			model: undefined,
		});
	});

	test("blocks the tool call when the adapter denies Start", async () => {
		spawnSyncResult = { status: 1 };
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [, startHandler] = handlers.get("tool_call") ?? [];
		const result = await startHandler?.(
			{ toolName: "edit", toolCallId: "c2" },
			ctxFor("/repo"),
		);
		expect(result).toEqual({
			block: true,
			reason:
				"SCE could not establish Pi mutation attribution for this tool execution.",
		});
	});

	test("blocks the tool call when the sce CLI is missing", async () => {
		spawnSyncResult = {
			status: null,
			error: Object.assign(new Error("not found"), { code: "ENOENT" }),
		};
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [, startHandler] = handlers.get("tool_call") ?? [];
		const result = await startHandler?.(
			{ toolName: "write", toolCallId: "c3" },
			ctxFor("/repo"),
		);
		expect(result).toEqual({
			block: true,
			reason:
				"SCE could not establish Pi mutation attribution for this tool execution.",
		});
	});
});

describe("mutation-scope execution-evidence and Close forwarding", () => {
	test("forwards tool_execution_start for a tracked tool as telemetry", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("tool_execution_start") ?? [];
		handler?.({ toolName: "bash", toolCallId: "c1" }, ctxFor("/repo", "ses_x"));
		expect(spawnCalls).toHaveLength(1);
		expect(spawnCalls[0].args).toEqual(["hooks", "pi-mutation-scope"]);
		expect(spawnCalls[0].child.stdin.writes[0]).toContain(
			'"hook_event_name":"ToolExecutionStart"',
		);
	});

	test("does not forward tool_execution_start for an untracked tool", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("tool_execution_start") ?? [];
		handler?.({ toolName: "grep", toolCallId: "c1" }, ctxFor("/repo"));
		expect(spawnCalls).toHaveLength(0);
	});

	test("forwards a tracked tool_result as ToolResult", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const mutationScopeHandler = (handlers.get("tool_result") ?? [])[0];
		mutationScopeHandler?.(
			{ toolName: "write", toolCallId: "c5", isError: false },
			ctxFor("/repo", "ses_y"),
		);
		expect(spawnCalls).toHaveLength(1);
		const payload = JSON.parse(spawnCalls[0].child.stdin.writes[0]);
		expect(payload).toEqual({
			hook_event_name: "ToolResult",
			session_id: "ses_y",
			tool_call_id: "c5",
			cwd: "/repo",
			tool_name: "write",
		});
	});

	test("forwards a tracked tool_execution_end as ToolExecutionEnd", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("tool_execution_end") ?? [];
		handler?.(
			{ toolName: "edit", toolCallId: "c6", isError: false },
			ctxFor("/repo", "ses_z"),
		);
		expect(spawnCalls).toHaveLength(1);
		const payload = JSON.parse(spawnCalls[0].child.stdin.writes[0]);
		expect(payload).toEqual({
			hook_event_name: "ToolExecutionEnd",
			session_id: "ses_z",
			tool_call_id: "c6",
			cwd: "/repo",
			tool_name: "edit",
		});
	});

	test("does not forward tool_execution_end for an untracked tool", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("tool_execution_end") ?? [];
		handler?.({ toolName: "ls", toolCallId: "c7" }, ctxFor("/repo"));
		expect(spawnCalls).toHaveLength(0);
	});
});

const FAIL_CLOSED_REASON =
	"SCE could not establish Pi mutation attribution for this tool execution.";

describe("terminal transport ordering (Problem 1)", () => {
	test("ToolExecutionEnd is withheld until its own ToolResult delivery settles, then sent in order", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [resultHandler] = handlers.get("tool_result") ?? [];
		const [endHandler] = handlers.get("tool_execution_end") ?? [];

		resultHandler?.(
			{ toolName: "bash", toolCallId: "c1", isError: false },
			ctxFor("/repo", "ses_order"),
		);
		expect(spawnCalls).toHaveLength(1);

		endHandler?.(
			{ toolName: "bash", toolCallId: "c1", isError: false },
			ctxFor("/repo", "ses_order"),
		);
		await flush();
		expect(spawnCalls).toHaveLength(1);

		spawnCalls[0].child.emit("close", 0);
		await flush();
		await flush();

		expect(spawnCalls).toHaveLength(2);
		expect(
			JSON.parse(spawnCalls[0].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolResult");
		expect(
			JSON.parse(spawnCalls[1].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionEnd");
	});
});

describe("D9 terminal transport failure", () => {
	test("a failed ToolResult delivery denies Starts immediately and converts a later ToolExecutionEnd into ToolExecutionAbandon", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [resultHandler] = handlers.get("tool_result") ?? [];
		const [endHandler] = handlers.get("tool_execution_end") ?? [];
		const [, startHandler] = handlers.get("tool_call") ?? [];

		resultHandler?.(
			{ toolName: "bash", toolCallId: "c2", isError: false },
			ctxFor("/repo", "ses_fail"),
		);
		expect(spawnCalls).toHaveLength(1);
		spawnCalls[0].child.emit("close", 1);
		await flush();

		const denied = await startHandler?.(
			{ toolName: "bash", toolCallId: "c2-sibling" },
			ctxFor("/repo"),
		);
		expect(denied).toEqual({ block: true, reason: FAIL_CLOSED_REASON });

		endHandler?.(
			{ toolName: "bash", toolCallId: "c2", isError: false },
			ctxFor("/repo", "ses_fail"),
		);
		await flush();

		expect(spawnCalls).toHaveLength(2);
		expect(
			JSON.parse(spawnCalls[1].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionAbandon");

		spawnCalls[1].child.emit("close", 0);
		await flush();

		const allowed = await startHandler?.(
			{ toolName: "bash", toolCallId: "c2-again" },
			ctxFor("/repo"),
		);
		expect(allowed).toBeUndefined();
	});

	test("denies a tracked Start while a tool_execution_end delivery is unresolved", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [endHandler] = handlers.get("tool_execution_end") ?? [];
		endHandler?.(
			{ toolName: "write", toolCallId: "c8", isError: false },
			ctxFor("/repo"),
		);
		const [, startHandler] = handlers.get("tool_call") ?? [];
		const result = await startHandler?.(
			{ toolName: "bash", toolCallId: "c8b" },
			ctxFor("/repo"),
		);
		expect(result).toEqual({ block: true, reason: FAIL_CLOSED_REASON });
		expect(spawnSyncCalls).toHaveLength(0);
	});

	test("clears the unresolved marker once tool_execution_end delivery succeeds", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [endHandler] = handlers.get("tool_execution_end") ?? [];
		endHandler?.(
			{ toolName: "write", toolCallId: "c9", isError: false },
			ctxFor("/repo"),
		);
		expect(spawnCalls).toHaveLength(1);
		spawnCalls[0].child.emit("close", 0);
		await flush();

		const [, startHandler] = handlers.get("tool_call") ?? [];
		const result = await startHandler?.(
			{ toolName: "bash", toolCallId: "c9b" },
			ctxFor("/repo"),
		);
		expect(result).toBeUndefined();
	});

	test("retries a failed tool_execution_end delivery as ToolExecutionAbandon using a synchronous retry seam", async () => {
		spawnCalls = [];
		const scheduled: Array<() => void> = [];
		const syncSchedule: RetryScheduleFn = (run) => {
			scheduled.push(run);
		};
		const tracker = createTerminalDeliveryTracker(syncSchedule);
		const key = { sessionId: "ses_d10", toolCallId: "c10" };
		const endPayload: PiMutationScopePayload = {
			hook_event_name: "ToolExecutionEnd",
			session_id: "ses_d10",
			tool_call_id: "c10",
			cwd: "/repo",
			tool_name: "bash",
		};

		const endPromise = tracker.forwardEnd("/repo", endPayload, key);
		await flush();
		expect(spawnCalls).toHaveLength(1);
		expect(
			JSON.parse(spawnCalls[0].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionEnd");

		spawnCalls[0].child.emit("close", 1);
		await endPromise;
		expect(tracker.hasUnresolved()).toBe(true);
		expect(scheduled).toHaveLength(1);

		const retry = scheduled.shift();
		retry?.();
		expect(spawnCalls).toHaveLength(2);
		expect(
			JSON.parse(spawnCalls[1].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionAbandon");

		spawnCalls[1].child.emit("close", 0);
		await flush();
		expect(tracker.hasUnresolved()).toBe(false);
	});

	test("a ToolExecutionEnd transport failure after a successful ToolResult retries as ToolExecutionAbandon, never a delayed End", async () => {
		spawnCalls = [];
		const scheduled: Array<() => void> = [];
		const syncSchedule: RetryScheduleFn = (run) => {
			scheduled.push(run);
		};
		const tracker = createTerminalDeliveryTracker(syncSchedule);
		const key = { sessionId: "ses_d3", toolCallId: "c3" };
		const resultPayload: PiMutationScopePayload = {
			hook_event_name: "ToolResult",
			session_id: "ses_d3",
			tool_call_id: "c3",
			cwd: "/repo",
			tool_name: "bash",
		};
		const endPayload: PiMutationScopePayload = {
			...resultPayload,
			hook_event_name: "ToolExecutionEnd",
		};

		tracker.forwardResult("/repo", resultPayload, key);
		spawnCalls[0].child.emit("close", 0);
		await flush();

		const endPromise = tracker.forwardEnd("/repo", endPayload, key);
		await flush();
		expect(spawnCalls).toHaveLength(2);
		expect(
			JSON.parse(spawnCalls[1].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionEnd");

		spawnCalls[1].child.emit("close", 1);
		await endPromise;
		expect(tracker.hasUnresolved()).toBe(true);

		const retry = scheduled.shift();
		retry?.();
		expect(spawnCalls).toHaveLength(3);
		expect(
			JSON.parse(spawnCalls[2].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionAbandon");
		expect(tracker.hasUnresolved()).toBe(true);

		spawnCalls[2].child.emit("close", 0);
		await flush();
		expect(tracker.hasUnresolved()).toBe(false);
	});

	test("same toolCallId in two different sessions maintain independent unresolved state", async () => {
		spawnCalls = [];
		const tracker = createTerminalDeliveryTracker();
		const keyA: AttemptKey = { sessionId: "ses_A", toolCallId: "c1" };
		const keyB: AttemptKey = { sessionId: "ses_B", toolCallId: "c1" };
		const resultPayloadA: PiMutationScopePayload = {
			hook_event_name: "ToolResult",
			session_id: "ses_A",
			tool_call_id: "c1",
			cwd: "/repo",
			tool_name: "bash",
		};
		const resultPayloadB: PiMutationScopePayload = {
			...resultPayloadA,
			session_id: "ses_B",
		};

		tracker.forwardResult("/repo", resultPayloadA, keyA);
		tracker.forwardResult("/repo", resultPayloadB, keyB);
		expect(spawnCalls).toHaveLength(2);

		spawnCalls[0].child.emit("close", 1);
		await flush();
		expect(tracker.hasUnresolved()).toBe(true);

		spawnCalls[1].child.emit("close", 1);
		await flush();
		expect(tracker.hasUnresolved()).toBe(true);

		const endA = tracker.forwardEnd(
			"/repo",
			{ ...resultPayloadA, hook_event_name: "ToolExecutionEnd" },
			keyA,
		);
		await flush();
		expect(spawnCalls).toHaveLength(3);
		expect(
			JSON.parse(spawnCalls[2].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionAbandon");
		spawnCalls[2].child.emit("close", 0);
		await endA;

		expect(tracker.hasUnresolved()).toBe(true);

		const endB = tracker.forwardEnd(
			"/repo",
			{ ...resultPayloadB, hook_event_name: "ToolExecutionEnd" },
			keyB,
		);
		await flush();
		expect(spawnCalls).toHaveLength(4);
		expect(
			JSON.parse(spawnCalls[3].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionAbandon");
		spawnCalls[3].child.emit("close", 0);
		await endB;

		expect(tracker.hasUnresolved()).toBe(false);
	});
});

describe("user_bash guard", () => {
	const originalPlatform = process.platform;

	afterEach(() => {
		Object.defineProperty(process, "platform", {
			value: originalPlatform,
		});
	});

	test("refuses unconditionally on win32", async () => {
		Object.defineProperty(process, "platform", { value: "win32" });
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const result = await handler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd: "/repo",
		});
		expect(result).toEqual({
			result: {
				output:
					"SCE does not support guarded user_bash execution on Windows in this release; run this command outside Pi.",
				exitCode: 1,
				cancelled: false,
				truncated: false,
			},
		});
		expect(spawnCalls).toHaveLength(0);
	});

	test("returns wrapped operations once the supervisor acknowledges armed", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const pending = handler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd: "/repo",
		}) as Promise<{ operations?: { exec: unknown } }>;
		await flush();

		expect(spawnCalls).toHaveLength(1);
		expect(spawnCalls[0].args).toEqual(["hooks", "external-mutation-guard"]);
		expect(spawnCalls[0].child.stdin.writes[0]).toBe(
			`${JSON.stringify({ operation: "arm" })}\n`,
		);
		spawnCalls[0].child.emitLine({ status: "armed" });

		const result = await pending;
		expect(result.operations).toBeDefined();
		expect(typeof result.operations?.exec).toBe("function");
	});

	test("refuses and terminates the supervisor when it closes before armed", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const pending = handler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd: "/repo",
		}) as Promise<{ result?: { output: string } }>;
		await flush();

		spawnCalls[0].child.emit("close");

		const result = await pending;
		expect(result.result?.output).toBe(
			"SCE could not establish the worktree external-mutation guard for this command.",
		);
		expect(spawnCalls[0].child.killed).toBe(true);
	});

	test("wrapped exec relays stdout/stderr to onData and resolves on the result line", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const pending = handler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd: "/repo",
		}) as Promise<{
			operations: {
				exec: (
					command: string,
					cwd: string,
					options: { onData: (data: Buffer) => void },
				) => Promise<{ exitCode: number | null }>;
			};
		}>;
		await flush();
		spawnCalls[0].child.emitLine({ status: "armed" });
		const { operations } = await pending;

		const chunks: string[] = [];
		const execPromise = operations.exec("echo hi", "/repo", {
			onData: (data) => chunks.push(data.toString()),
		});

		expect(spawnCalls[0].child.stdin.writes.at(-1)).toBe(
			`${JSON.stringify({ operation: "exec", command: "echo hi", cwd: "/repo", env: {} })}\n`,
		);
		spawnCalls[0].child.emitLine({ stream: "stdout", data: "hi\n" });
		spawnCalls[0].child.emitLine({ status: "result", exit_code: 0 });

		const execResult = await execPromise;
		expect(execResult).toEqual({ exitCode: 0 });
		expect(chunks).toEqual(["hi\n"]);
	});

	test("wrapped exec sends a cancel operation on abort", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const pending = handler?.({
			type: "user_bash",
			command: "sleep 10",
			excludeFromContext: false,
			cwd: "/repo",
		}) as Promise<{
			operations: {
				exec: (
					command: string,
					cwd: string,
					options: { onData: (data: Buffer) => void; signal?: AbortSignal },
				) => Promise<{ exitCode: number | null }>;
			};
		}>;
		await flush();
		spawnCalls[0].child.emitLine({ status: "armed" });
		const { operations } = await pending;

		const controller = new AbortController();
		const execPromise = operations.exec("sleep 10", "/repo", {
			onData: () => {},
			signal: controller.signal,
		});
		controller.abort();
		expect(spawnCalls[0].child.stdin.writes.at(-1)).toBe(
			`${JSON.stringify({ operation: "cancel" })}\n`,
		);

		spawnCalls[0].child.emitLine({ status: "result", exit_code: null });
		await execPromise;
	});

	test("wrapped exec rejects when the control channel closes before any result frame, never resolving exitCode: null", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const pending = handler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd: "/repo",
		}) as Promise<{
			operations: {
				exec: (
					command: string,
					cwd: string,
					options: { onData: (data: Buffer) => void },
				) => Promise<{ exitCode: number | null }>;
			};
		}>;
		await flush();
		spawnCalls[0].child.emitLine({ status: "armed" });
		const { operations } = await pending;

		const execPromise = operations.exec("echo hi", "/repo", {
			onData: () => {},
		});
		spawnCalls[0].child.emit("close");

		await expect(execPromise).rejects.toThrow(
			"SCE lost contact with the external-mutation-guard supervisor before it reported a command result.",
		);
		expect(spawnCalls).toHaveLength(1);
	});

	test("an explicit supervisor result with exit_code null is a valid authoritative completion, not a channel-loss fabrication", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [handler] = handlers.get("user_bash") ?? [];
		const pending = handler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd: "/repo",
		}) as Promise<{
			operations: {
				exec: (
					command: string,
					cwd: string,
					options: { onData: (data: Buffer) => void },
				) => Promise<{ exitCode: number | null }>;
			};
		}>;
		await flush();
		spawnCalls[0].child.emitLine({ status: "armed" });
		const { operations } = await pending;

		const execPromise = operations.exec("echo hi", "/repo", {
			onData: () => {},
		});
		spawnCalls[0].child.emitLine({ status: "result", exit_code: null });

		await expect(execPromise).resolves.toEqual({ exitCode: null });
	});

	test("a competing extension consuming user_bash ahead of SCE prevents SCE's handler from ever running, while tracked-tool attribution in the same session is unaffected", async () => {
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const [sceHandler] = handlers.get("user_bash") ?? [];
		expect(sceHandler).toBeDefined();

		let sceHandlerInvoked = false;
		const spiedSceHandler: Handler = (event, ctx) => {
			sceHandlerInvoked = true;
			return sceHandler?.(event, ctx);
		};

		const competingHandler: Handler = () => ({
			result: {
				output: "handled by another extension",
				exitCode: 0,
				cancelled: false,
				truncated: false,
			},
		});
		const orderedHandlers: Handler[] = [competingHandler, spiedSceHandler];

		let dispatched: unknown;
		for (const handler of orderedHandlers) {
			const result = await handler(
				{
					type: "user_bash",
					command: "echo hi",
					excludeFromContext: false,
					cwd: "/repo",
				},
				undefined,
			);
			if (result) {
				dispatched = result;
				break;
			}
		}

		expect(dispatched).toEqual({
			result: {
				output: "handled by another extension",
				exitCode: 0,
				cancelled: false,
				truncated: false,
			},
		});
		expect(sceHandlerInvoked).toBe(false);
		expect(spawnCalls).toHaveLength(0);

		const [, startHandler] = handlers.get("tool_call") ?? [];
		const callResult = await startHandler?.(
			{ toolName: "bash", toolCallId: "c_after_competing_user_bash" },
			ctxFor("/repo", "ses_after_competing_user_bash"),
		);
		expect(callResult).toBeUndefined();
		expect(spawnSyncCalls).toHaveLength(1);
	});
});

type CaptureLine = {
	tag: string;
	hook: string;
	payload: {
		event?: Record<string, unknown>;
		model?: { provider: string; id: string };
	};
};

const FIXTURES_DIR = join(
	import.meta.dir,
	"..",
	"..",
	"..",
	"cli/src/services/hooks/pi_mutation_scope/fixtures/captures",
);

function loadCaptureLines(fixtureFile: string): CaptureLine[] {
	const raw = readFileSync(join(FIXTURES_DIR, fixtureFile), "utf8");
	return raw
		.trim()
		.split("\n")
		.map((line) => JSON.parse(line) as CaptureLine)
		.filter(
			(line) => line.tag === "capture" && line.payload.event !== undefined,
		);
}

function findEvent(
	lines: CaptureLine[],
	hook: string,
	occurrence = 0,
): Record<string, unknown> {
	const matches = lines.filter((line) => line.hook === hook);
	const match = matches[occurrence];
	if (!match?.payload.event) {
		throw new Error(`fixture missing hook "${hook}" occurrence ${occurrence}`);
	}
	return match.payload.event;
}

function findRawPayload(
	lines: CaptureLine[],
	hook: string,
	occurrence = 0,
): Record<string, unknown> {
	const matches = lines.filter((line) => line.hook === hook);
	const match = matches[occurrence];
	if (!match) {
		throw new Error(`fixture missing hook "${hook}" occurrence ${occurrence}`);
	}
	return match.payload as unknown as Record<string, unknown>;
}

async function emitToolCall(
	handlers: Handler[],
	event: unknown,
	ctx: unknown,
): Promise<{ block?: boolean; reason?: string } | undefined> {
	let result: { block?: boolean; reason?: string } | undefined;
	for (const handler of handlers) {
		const handlerResult = (await handler(event, ctx)) as
			| { block?: boolean; reason?: string }
			| undefined;
		if (handlerResult) {
			result = handlerResult;
			if (result.block) {
				return result;
			}
		}
	}
	return result;
}

async function emitAll(
	handlers: Handler[],
	event: unknown,
	ctx: unknown,
): Promise<void> {
	for (const handler of handlers) {
		await handler(event, ctx);
	}
}

function ctxFromCapture(
	cwd: string,
	sessionId: string,
	model: { provider: string; id: string } | undefined,
) {
	return {
		cwd,
		sessionManager: { getSessionId: () => sessionId },
		model,
	};
}

function makeTempGitRepo(): string {
	const dir = mkdtempSync(join(tmpdir(), "sce-pi-smoke-"));
	const init = realSpawnSync("git", ["init", "--quiet"], { cwd: dir } as never);
	if (init.status !== 0) {
		throw new Error(`git init failed: ${init.stderr?.toString() ?? ""}`);
	}
	realSpawnSync("git", ["config", "user.email", "smoke@example.com"], {
		cwd: dir,
	} as never);
	realSpawnSync("git", ["config", "user.name", "Smoke Test"], {
		cwd: dir,
	} as never);
	return dir;
}

async function settleAllSpawns(rounds = 5): Promise<void> {
	for (let i = 0; i < rounds; i++) {
		for (const call of spawnCalls) {
			if (!call.child.killed) {
				call.child.emit("close", 0);
			}
		}
		await flush();
	}
}

describe("pinned Pi capture-replay smoke (T01 lifecycle fixtures, Linux)", () => {
	test("bash: tool_execution_start -> tool_call -> tool_result -> tool_execution_end reaches confirmed Close wiring, with model provenance", async () => {
		const lines = loadCaptureLines("bash-success.jsonl");
		const startEvent = findEvent(lines, "tool_execution_start");
		const callEvent = findEvent(lines, "tool_call");
		const resultEvent = findEvent(lines, "tool_result");
		const endEvent = findEvent(lines, "tool_execution_end");
		const model = findRawPayload(lines, "tool_call").model as {
			provider: string;
			id: string;
		};

		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_bash_smoke", model);

		await emitAll(handlers.get("tool_execution_start") ?? [], startEvent, ctx);
		expect(spawnCalls).toHaveLength(1);
		expect(
			JSON.parse(spawnCalls[0].child.stdin.writes[0]).hook_event_name,
		).toBe("ToolExecutionStart");

		const callResult = await emitToolCall(
			handlers.get("tool_call") ?? [],
			callEvent,
			ctx,
		);
		expect(callResult).toBeUndefined();
		expect(spawnSyncCalls.at(-1)?.payload).toEqual({
			hook_event_name: "ToolCall",
			session_id: "ses_bash_smoke",
			tool_call_id: (callEvent as { toolCallId: string }).toolCallId,
			cwd,
			tool_name: "bash",
			model: `${model.provider}/${model.id}`,
		});

		await emitAll(handlers.get("tool_result") ?? [], resultEvent, ctx);
		await emitAll(handlers.get("tool_execution_end") ?? [], endEvent, ctx);
		await settleAllSpawns();

		const forwarded = spawnCalls.map(
			(call) => JSON.parse(call.child.stdin.writes[0]).hook_event_name,
		);
		expect(forwarded).toEqual([
			"ToolExecutionStart",
			"ToolResult",
			"ToolExecutionEnd",
		]);
	});

	test("write: missing model yields NULL provenance (ctx.model absent for this attempt)", async () => {
		const lines = loadCaptureLines("write-success.jsonl");
		const callEvent = findEvent(lines, "tool_call");

		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_write_nomodel", undefined);

		await emitToolCall(handlers.get("tool_call") ?? [], callEvent, ctx);
		expect(spawnSyncCalls.at(-1)?.payload).toEqual({
			hook_event_name: "ToolCall",
			session_id: "ses_write_nomodel",
			tool_call_id: (callEvent as { toolCallId: string }).toolCallId,
			cwd,
			tool_name: "write",
			model: undefined,
		});
	});

	test("read-only and custom/unknown tools create zero mutation-scope footprint", async () => {
		const readonlyLines = loadCaptureLines("readonly-footprint.jsonl");
		const customLines = loadCaptureLines("customtool.jsonl");
		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_readonly", undefined);

		for (const hook of [
			"tool_execution_start",
			"tool_call",
			"tool_result",
			"tool_execution_end",
		]) {
			for (const lines of [readonlyLines, customLines]) {
				const matches = lines.filter((line) => line.hook === hook);
				for (const match of matches) {
					if (hook === "tool_call") {
						await emitToolCall(
							handlers.get("tool_call") ?? [],
							match.payload.event,
							ctx,
						);
					} else {
						await emitAll(handlers.get(hook) ?? [], match.payload.event, ctx);
					}
				}
			}
		}

		expect(spawnSyncCalls).toHaveLength(0);
		expect(spawnCalls).toHaveLength(0);
	});

	test("edit: real before/after file mutation in a real Git repo drives Start/Close and the diff-trace pipeline", async () => {
		const lines = loadCaptureLines("edit-success.jsonl");
		const startEvent = findEvent(lines, "tool_execution_start", 1);
		const callEvent = findEvent(lines, "tool_call", 1) as {
			toolCallId: string;
			toolName: string;
			input: { path: string };
		};
		const resultEvent = findEvent(lines, "tool_result", 1);
		const endEvent = findEvent(lines, "tool_execution_end", 1);
		const model = findRawPayload(lines, "tool_call", 1).model as {
			provider: string;
			id: string;
		};

		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const filePath = join(cwd, callEvent.input.path);
		writeFileSync(filePath, "line1");

		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_edit_smoke", model);

		await emitAll(handlers.get("tool_execution_start") ?? [], startEvent, ctx);
		const callResult = await emitToolCall(
			handlers.get("tool_call") ?? [],
			callEvent,
			ctx,
		);
		expect(callResult).toBeUndefined();

		writeFileSync(filePath, "line2");

		await emitAll(handlers.get("tool_result") ?? [], resultEvent, ctx);
		await emitAll(handlers.get("tool_execution_end") ?? [], endEvent, ctx);
		await settleAllSpawns();

		const mutationScopeCalls = spawnSyncCalls.filter(
			(call) => call.args[1] === "pi-mutation-scope",
		);
		expect(mutationScopeCalls).toHaveLength(1);
		expect(mutationScopeCalls[0].payload).toEqual({
			hook_event_name: "ToolCall",
			session_id: "ses_edit_smoke",
			tool_call_id: callEvent.toolCallId,
			cwd,
			tool_name: "edit",
			model: `${model.provider}/${model.id}`,
		});

		const mutationScopeSpawns = spawnCalls.filter(
			(call) => call.args[1] === "pi-mutation-scope",
		);
		const forwarded = mutationScopeSpawns.map(
			(call) => JSON.parse(call.child.stdin.writes[0]).hook_event_name,
		);
		expect(forwarded).toEqual([
			"ToolExecutionStart",
			"ToolResult",
			"ToolExecutionEnd",
		]);

		const traceSpawns = spawnCalls.filter(
			(call) =>
				call.args[1] === "diff-trace" || call.args[1] === "conversation-trace",
		);
		expect(traceSpawns.length).toBeGreaterThan(0);
		const diffTraceSpawn = spawnCalls.find(
			(call) => call.args[1] === "diff-trace",
		);
		const diffPayload = diffTraceSpawn
			? JSON.parse(diffTraceSpawn.child.stdin.writes[0])
			: undefined;
		expect(diffPayload?.diff).toContain("-line1");
		expect(diffPayload?.diff).toContain("+line2");
	});

	test("SCE Start failure blocks a real tool_call event before execution", async () => {
		spawnSyncResult = { status: 1 };
		const lines = loadCaptureLines("bash-success.jsonl");
		const callEvent = findEvent(lines, "tool_call");
		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_denied", undefined);

		const result = await emitToolCall(
			handlers.get("tool_call") ?? [],
			callEvent,
			ctx,
		);
		expect(result).toEqual({
			block: true,
			reason:
				"SCE could not establish Pi mutation attribution for this tool execution.",
		});
	});

	test("later-extension rejection after a successful SCE Start produces tool_execution_end with no preceding tool_result (D7 abandon shape)", async () => {
		const lines = loadCaptureLines("probeB-later-block.jsonl");
		const startEvent = findEvent(lines, "tool_execution_start");
		const callEvent = findEvent(lines, "tool_call");
		const endEvent = findEvent(lines, "tool_execution_end");
		expect(lines.filter((line) => line.hook === "tool_result")).toHaveLength(0);

		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_later_block", undefined);

		await emitAll(handlers.get("tool_execution_start") ?? [], startEvent, ctx);

		const combinedHandlers: Handler[] = [
			...(handlers.get("tool_call") ?? []),
			() => ({ block: true, reason: "competing extension blocked" }),
		];
		const overall = await emitToolCall(combinedHandlers, callEvent, ctx);
		expect(overall).toEqual({
			block: true,
			reason: "competing extension blocked",
		});
		expect(spawnSyncCalls.at(-1)?.payload).toMatchObject({
			hook_event_name: "ToolCall",
		});

		await emitAll(handlers.get("tool_execution_end") ?? [], endEvent, ctx);
		await flush();

		const forwarded = spawnCalls.map(
			(call) => JSON.parse(call.child.stdin.writes[0]).hook_event_name,
		);
		expect(forwarded).toEqual(["ToolExecutionStart", "ToolExecutionEnd"]);
	});

	test("mutate-then-error (isError: true) still forwards ToolResult/ToolExecutionEnd", async () => {
		const lines = loadCaptureLines("bash-nonzero.jsonl");
		const startEvent = findEvent(lines, "tool_execution_start");
		const callEvent = findEvent(lines, "tool_call");
		const resultEvent = findEvent(lines, "tool_result") as { isError: boolean };
		const endEvent = findEvent(lines, "tool_execution_end");
		expect(resultEvent.isError).toBe(true);

		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFromCapture(cwd, "ses_error", undefined);

		await emitAll(handlers.get("tool_execution_start") ?? [], startEvent, ctx);
		await emitToolCall(handlers.get("tool_call") ?? [], callEvent, ctx);
		await emitAll(handlers.get("tool_result") ?? [], resultEvent, ctx);
		await emitAll(handlers.get("tool_execution_end") ?? [], endEvent, ctx);
		await settleAllSpawns();

		const forwarded = spawnCalls.map(
			(call) => JSON.parse(call.child.stdin.writes[0]).hook_event_name,
		);
		expect(forwarded).toEqual([
			"ToolExecutionStart",
			"ToolResult",
			"ToolExecutionEnd",
		]);
	});
});

test("message_end sends the exact conversation batch without usage", async () => {
	const { api, handlers } = makeApi();
	sceExtension(api as never);
	await emitAll(
		handlers.get("message_end") ?? [],
		{
			type: "message_end",
			message: {
				role: "assistant",
				responseId: "resp_1",
				content: [
					{ type: "thinking", thinking: "plan" },
					{ type: "text", text: "done" },
				],
				usage: { input: 28, output: 26, totalTokens: 54, cost: { total: 1 } },
			},
		},
		ctxFor("/repo"),
	);

	expect(spawnCalls.map((call) => call.args)).toEqual([
		["hooks", "conversation-trace"],
	]);
	const batch = spawnCalls[0].child.stdin.writes.join("");
	const shared = {
		session_id: "ses_1",
		message_id: "resp_1",
		generated_at_unix_ms: expect.any(Number),
	};
	expect(JSON.parse(batch)).toEqual({
		tool_name: "pi",
		payloads: [
			{ ...shared, type: "message", role: "assistant" },
			{
				...shared,
				type: "message.part",
				part_type: "reasoning",
				text: "plan",
			},
			{ ...shared, type: "message.part", part_type: "text", text: "done" },
		],
	});
	expect(batch).not.toContain("usage");
});

describe("Pi tool-call parts", () => {
	async function replayParts(fixtureFile: string, sessionId: string) {
		const lines = loadCaptureLines(fixtureFile);
		const callEvent = findEvent(lines, "tool_call");
		const resultEvent = findEvent(lines, "tool_result");
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const ctx = ctxFor("/repo", sessionId);
		await emitToolCall(handlers.get("tool_call") ?? [], callEvent, ctx);
		await emitAll(handlers.get("tool_result") ?? [], resultEvent, ctx);
		return callEvent.toolCallId as string;
	}

	function expectedPart(fields: Record<string, unknown>) {
		return {
			tool_name: "pi",
			payloads: [
				{
					type: "message.part",
					generated_at_unix_ms: expect.any(Number),
					...fields,
				},
			],
		};
	}

	test("a successful custom tool sends its requested and result parts with the native call ID", async () => {
		const callId = await replayParts("customtool.jsonl", "ses_custom");
		const shared = {
			session_id: "ses_custom",
			tool_use_id: callId,
			tool_name: "probe_mutate",
			tool_input: {},
		};
		expect(toolPartBatches).toEqual([
			expectedPart({ ...shared, part_type: "tool_call" }),
			expectedPart({
				...shared,
				part_type: "tool_result",
				tool_response: [{ type: "text", text: "wrote ct.txt" }],
			}),
		]);
	});

	test("isError sends a tool_failure part with the native error text", async () => {
		const callId = await replayParts("bash-nonzero.jsonl", "ses_nonzero");
		const shared = {
			session_id: "ses_nonzero",
			tool_use_id: callId,
			tool_name: "bash",
			tool_input: { command: 'sh -c "printf partial > nz.txt; exit 7"' },
		};
		expect(toolPartBatches).toEqual([
			expectedPart({ ...shared, part_type: "tool_call" }),
			expectedPart({
				...shared,
				part_type: "tool_failure",
				error: "(no output)\n\nCommand exited with code 7",
			}),
		]);
	});

	test("a call that SCE blocks still sends its requested part", async () => {
		spawnSyncResult = { status: 1 };
		const { api, handlers } = makeApi();
		sceExtension(api as never);
		const result = await emitToolCall(
			handlers.get("tool_call") ?? [],
			{ toolName: "bash", toolCallId: "c1", input: { command: "ls" } },
			ctxFor("/repo"),
		);
		expect(result?.block).toBe(true);
		expect(toolPartBatches.map((batch) => batch.payloads[0].part_type)).toEqual(
			["tool_call"],
		);
	});
});

describe("Windows-specific pinned Pi capture-replay smoke (D13 disposition)", () => {
	const originalPlatform = process.platform;

	afterEach(() => {
		Object.defineProperty(process, "platform", { value: originalPlatform });
	});

	test("user_bash is unconditionally refused, and a tracked bash tool_call in the same session still reaches confirmed Close wiring", async () => {
		Object.defineProperty(process, "platform", { value: "win32" });

		const cwd = makeTempGitRepo();
		smokeTempDirs.push(cwd);
		const { api, handlers } = makeApi();
		sceExtension(api as never);

		const [userBashHandler] = handlers.get("user_bash") ?? [];
		const refusal = await userBashHandler?.({
			type: "user_bash",
			command: "echo hi",
			excludeFromContext: false,
			cwd,
		});
		expect(refusal).toEqual({
			result: {
				output:
					"SCE does not support guarded user_bash execution on Windows in this release; run this command outside Pi.",
				exitCode: 1,
				cancelled: false,
				truncated: false,
			},
		});
		expect(spawnCalls).toHaveLength(0);

		const lines = loadCaptureLines("bash-success.jsonl");
		const startEvent = findEvent(lines, "tool_execution_start");
		const callEvent = findEvent(lines, "tool_call");
		const resultEvent = findEvent(lines, "tool_result");
		const endEvent = findEvent(lines, "tool_execution_end");
		const model = findRawPayload(lines, "tool_call").model as {
			provider: string;
			id: string;
		};
		const ctx = ctxFromCapture(cwd, "ses_win32_bash", model);

		await emitAll(handlers.get("tool_execution_start") ?? [], startEvent, ctx);
		const callResult = await emitToolCall(
			handlers.get("tool_call") ?? [],
			callEvent,
			ctx,
		);
		expect(callResult).toBeUndefined();
		await emitAll(handlers.get("tool_result") ?? [], resultEvent, ctx);
		await emitAll(handlers.get("tool_execution_end") ?? [], endEvent, ctx);
		await settleAllSpawns();

		const forwarded = spawnCalls.map(
			(call) => JSON.parse(call.child.stdin.writes[0]).hook_event_name,
		);
		expect(forwarded).toEqual([
			"ToolExecutionStart",
			"ToolResult",
			"ToolExecutionEnd",
		]);
	});
});

// Session-file entry chains and native ids from PI-E32
// (context/reports/harness-capabilities/fixtures/pi/PI-E32/session-files.jsonl).
type FixtureEntry = {
	id: string;
	parentId: string | null;
	kind: "user" | "assistant" | "toolResult" | "system" | "custom_message";
	text?: string;
};

type FixtureLink = [string, FixtureEntry["kind"], string?];

function chain(...entries: FixtureLink[]) {
	return entries;
}

function buildEntries(
	root: string | null,
	entries: FixtureLink[],
): FixtureEntry[] {
	const built: FixtureEntry[] = [];
	let parentId = root;
	for (const [id, kind, text] of entries) {
		built.push({ id, parentId, kind, text });
		parentId = id;
	}
	return built;
}

const P1_SLOW_PROMPT =
	"Run this bash command and wait for it: bash tests/slow.sh";
const P1_STEER = "When you reply after the command, include the word STEERED.";
const P1_FOLLOW_UP = "Reply with exactly: followup";

const P1_ENTRIES = buildEntries(
	"e8dd7b15",
	chain(
		["f003c62a", "system"],
		["98f3e2b4", "user"],
		["7d23435b", "assistant"],
		["cdfa09cc", "user"],
		["7b1feb4a", "assistant"],
		["4972eb0f", "toolResult"],
		["66f6c6e5", "assistant"],
		["593d3dde", "toolResult"],
		["3a918e49", "assistant"],
		["4037fde8", "user"],
		["f970b145", "assistant"],
		["e222544b", "user", P1_SLOW_PROMPT],
		["d8cb7761", "assistant"],
		["3f4f3d7f", "toolResult"],
		["8424db2b", "user", P1_STEER],
		["18993daa", "assistant"],
		["d2e3d931", "user", "Run this bash command: sleep 4; echo a"],
		["cd6b0708", "assistant"],
		["77ca7654", "toolResult"],
		["babdcb1b", "assistant"],
		["fc39b3bd", "user", P1_FOLLOW_UP],
		["810bf57e", "assistant"],
		["4da380c2", "user"],
		["23426073", "assistant"],
		["c1248248", "toolResult"],
		["63634d6e", "assistant"],
		["a5288b40", "user"],
		["71d37d2d", "assistant"],
		["cd97b7a8", "user"],
		["a065ff1f", "assistant"],
	),
);

const P1_SESSION = "01a27a07-a668-74c2-8b1c-75757ab62ccd";

function executionHarness(entries: FixtureEntry[]) {
	const byId = new Map(entries.map((entry) => [entry.id, entry]));
	const lookups: string[] = [];
	const hidden = new Set<string>();
	let sessionId = P1_SESSION;
	const { api, handlers } = makeApi();
	sceExtension(api as never);

	const ctx = () => ({
		cwd: "/repo",
		model: undefined,
		sessionManager: {
			getSessionId: () => sessionId,
			getEntry: (id: string) => {
				lookups.push(id);
				const entry = byId.get(id);
				if (!entry || hidden.has(id)) {
					return undefined;
				}
				return entry.kind === "custom_message"
					? {
							type: "custom_message",
							id,
							parentId: entry.parentId,
							content: entry.text,
						}
					: {
							type: "message",
							id,
							parentId: entry.parentId,
							message: { role: entry.kind, content: entry.text },
						};
			},
		},
	});

	const emit = (event: string, payload: Record<string, unknown> = {}) => {
		for (const handler of handlers.get(event) ?? []) {
			handler({ type: event, ...payload }, ctx());
		}
	};

	return {
		lookups,
		hidden,
		switchSession(next: string) {
			sessionId = next;
		},
		input(text = "prompt", streamingBehavior?: "steer" | "followUp") {
			emit("input", {
				text,
				source: "rpc",
				...(streamingBehavior ? { streamingBehavior } : {}),
			});
		},
		agentStart() {
			emit("agent_start");
		},
		turnEnd(messageEntryId: string, message: Record<string, unknown> = {}) {
			emit("turn_end", {
				turnIndex: 0,
				messageEntryId,
				message: { role: "assistant", stopReason: "stop", ...message },
				toolResults: [],
			});
		},
		beforeSettle(outcome: "completed" | "aborted" | "error" = "completed") {
			emit("agent_before_settle", { outcome, continue: false, entries: [] });
		},
		settled(aborted: unknown = false) {
			emit("agent_settled", { aborted });
		},
		emit,
	};
}

function observationBatches(): Array<{
	sessionId: string;
	facts: Array<Record<string, unknown>>;
}> {
	return spawnCalls
		.filter((call) => call.args[1] === "pi-observation")
		.map((call) => {
			expect(call.command).toBe("sce");
			expect(call.args).toEqual(["hooks", "pi-observation"]);
			return JSON.parse(call.child.stdin.writes.join(""));
		});
}

const SESSION_FACT_KINDS = new Set<unknown>([
	"session_start",
	"session_shutdown",
	"model_select",
	"session_compact",
]);

function executionBatches() {
	return observationBatches().filter(
		(batch) => !batch.facts.every((fact) => SESSION_FACT_KINDS.has(fact.kind)),
	);
}

function factsSummary() {
	return executionBatches().map((batch) =>
		batch.facts.map((fact) => {
			switch (fact.kind) {
				case "execution_started":
					return `start ${fact.turnEntryId}`;
				case "input":
					return `input ${fact.turnEntryId}/${fact.entryId}${
						fact.streamingBehavior ? ` ${fact.streamingBehavior}` : ""
					}`;
				case "turn_end":
					return `request ${fact.turnEntryId ?? "?"}/${fact.messageEntryId}`;
				case "agent_settled":
					return `settled ${fact.turnEntryId} aborted=${fact.aborted}`;
				default:
					return `unexpected ${String(fact.kind)}`;
			}
		}),
	);
}

describe("Pi execution observations (PI-E32 sequences)", () => {
	test("a multi-request prompt is one turn; each later walk reads only new entries", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input();
		pi.agentStart();
		pi.turnEnd("7b1feb4a", {
			provider: null,
			model: "gpt-5.6-luna",
			responseId: "resp_057cc735f7939493016b2149a6432087d28747af0fc5c2b203",
			stopReason: "toolUse",
			timestamp: 1797343653644,
			usage: {
				input: 47,
				output: 40,
				cacheRead: 1238,
				cacheWrite: 0,
				reasoning: 10,
				totalTokens: 1325,
				cost: { total: 0.00008216, totalFromProvider: false },
			},
			content: [{ type: "text", text: "secret" }],
		});
		const firstWalk = pi.lookups.splice(0);
		pi.turnEnd("66f6c6e5", { stopReason: "toolUse" });
		const secondWalk = pi.lookups.splice(0);
		pi.turnEnd("3a918e49");
		pi.beforeSettle();
		pi.settled(false);

		expect(firstWalk).toEqual(["7b1feb4a", "cdfa09cc"]);
		expect(secondWalk).toEqual(["66f6c6e5", "4972eb0f"]);
		expect(factsSummary()).toEqual([
			[
				"start cdfa09cc",
				"input cdfa09cc/cdfa09cc",
				"request cdfa09cc/7b1feb4a",
			],
			["request cdfa09cc/66f6c6e5"],
			["request cdfa09cc/3a918e49"],
			["settled cdfa09cc aborted=false"],
		]);

		const [first] = observationBatches();
		expect(first.sessionId).toBe(P1_SESSION);
		expect(first.facts[2]).toEqual({
			kind: "turn_end",
			turnEntryId: "cdfa09cc",
			messageEntryId: "7b1feb4a",
			message: {
				model: "gpt-5.6-luna",
				responseId: "resp_057cc735f7939493016b2149a6432087d28747af0fc5c2b203",
				stopReason: "toolUse",
				timestamp: 1797343653644,
				usage: {
					input: 47,
					output: 40,
					cacheRead: 1238,
					cacheWrite: 0,
					reasoning: 10,
					totalTokens: 1325,
				},
			},
		});
	});

	test("a steer joins the running turn and is paired with its steer input", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input(P1_SLOW_PROMPT);
		pi.agentStart();
		pi.input(P1_STEER, "steer");
		pi.turnEnd("d8cb7761", { stopReason: "toolUse" });
		pi.turnEnd("18993daa");
		pi.beforeSettle();
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start e222544b",
				"input e222544b/e222544b",
				"request e222544b/d8cb7761",
			],
			["input e222544b/8424db2b steer", "request e222544b/18993daa"],
			["settled e222544b aborted=false"],
		]);
	});

	test("a follow-up stays in the same turn and gets the follow-up input", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input("Run this bash command: sleep 4; echo a");
		pi.agentStart();
		pi.input(P1_FOLLOW_UP, "followUp");
		pi.turnEnd("cd6b0708", { stopReason: "toolUse" });
		pi.turnEnd("babdcb1b");
		pi.turnEnd("810bf57e");
		pi.beforeSettle();
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start d2e3d931",
				"input d2e3d931/d2e3d931",
				"request d2e3d931/cd6b0708",
			],
			["request d2e3d931/babdcb1b"],
			["input d2e3d931/fc39b3bd followUp", "request d2e3d931/810bf57e"],
			["settled d2e3d931 aborted=false"],
		]);
	});

	test("a continuation agent_start stays in the turn; its custom_message has no delivery", () => {
		const pi = executionHarness(
			buildEntries(
				"c83d24e8",
				chain(
					["011ebc1e", "system"],
					["12f14e96", "user"],
					["1800b42e", "assistant"],
					["42238c9d", "custom_message"],
					["82c225d7", "assistant"],
				),
			),
		);
		pi.input();
		pi.agentStart();
		pi.turnEnd("1800b42e");
		pi.emit("agent_end");
		pi.beforeSettle();
		pi.agentStart();
		pi.turnEnd("82c225d7");
		pi.emit("agent_end");
		pi.beforeSettle();
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start 12f14e96",
				"input 12f14e96/12f14e96",
				"request 12f14e96/1800b42e",
			],
			["input 12f14e96/42238c9d", "request 12f14e96/82c225d7"],
			["settled 12f14e96 aborted=false"],
		]);
	});

	test("an abort settles as aborted and forwards the zero usage untouched", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input();
		pi.agentStart();
		pi.turnEnd("23426073", { stopReason: "toolUse" });
		pi.turnEnd("63634d6e", {
			responseId: null,
			stopReason: "aborted",
			timestamp: 1797343708590,
			usage: {
				input: 0,
				output: 0,
				cacheRead: 0,
				cacheWrite: 0,
				totalTokens: 0,
			},
		});
		pi.emit("agent_end");
		pi.settled(true);

		expect(factsSummary()).toEqual([
			[
				"start 4da380c2",
				"input 4da380c2/4da380c2",
				"request 4da380c2/23426073",
			],
			["request 4da380c2/63634d6e"],
			["settled 4da380c2 aborted=true"],
		]);
		expect(observationBatches()[1].facts[0].message).toEqual({
			responseId: null,
			stopReason: "aborted",
			timestamp: 1797343708590,
			usage: {
				input: 0,
				output: 0,
				cacheRead: 0,
				cacheWrite: 0,
				totalTokens: 0,
			},
		});
	});

	test("a last agent_before_settle outcome of error sends no terminal fact", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input();
		pi.agentStart();
		pi.turnEnd("7d23435b", { stopReason: "error" });
		pi.beforeSettle("error");
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start 98f3e2b4",
				"input 98f3e2b4/98f3e2b4",
				"request 98f3e2b4/7d23435b",
			],
		]);
	});

	test("SIGINT before the first turn_end sends nothing; resume anchors on the new entry", () => {
		const p3 = buildEntries(
			"8dc06bad",
			chain(
				["41974234", "system"],
				["3d242933", "user"],
				["8a62c1e3", "assistant"],
			),
		);
		const interrupted = executionHarness(p3);
		interrupted.switchSession("01a27a09-4554-75f0-aff3-d2f89cbb16a2");
		interrupted.input();
		interrupted.agentStart();
		expect(observationBatches()).toEqual([]);

		const resumed = executionHarness([
			...p3,
			...buildEntries(
				"8a62c1e3",
				chain(["6fbbca69", "user"], ["404e83c1", "assistant"]),
			),
		]);
		resumed.switchSession("01a27a09-4554-75f0-aff3-d2f89cbb16a2");
		resumed.input();
		resumed.agentStart();
		resumed.turnEnd("404e83c1");
		resumed.beforeSettle();
		resumed.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start 6fbbca69",
				"input 6fbbca69/6fbbca69",
				"request 6fbbca69/404e83c1",
			],
			["settled 6fbbca69 aborted=false"],
		]);
	});

	test.each([
		"session_before_switch",
		"session_shutdown",
		"session_start",
	])("%s discards the active execution and its unpaired inputs, even for the same session", (resetEvent) => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input();
		pi.agentStart();
		pi.turnEnd("71d37d2d");
		pi.input("queued", "followUp");
		pi.emit(resetEvent, { reason: "resume" });
		pi.settled(false);
		pi.input();
		pi.agentStart();
		pi.turnEnd("a065ff1f");
		pi.beforeSettle();
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start a5288b40",
				"input a5288b40/a5288b40",
				"request a5288b40/71d37d2d",
			],
			[
				"start cd97b7a8",
				"input cd97b7a8/cd97b7a8",
				"request cd97b7a8/a065ff1f",
			],
			["settled cd97b7a8 aborted=false"],
		]);
	});

	test("a different session id on a later event discards the previous session's execution", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.switchSession("01a27a09-9735-75d5-b724-8a5e0f262a6a");
		pi.input();
		pi.agentStart();
		pi.input("queued", "followUp");
		pi.switchSession(P1_SESSION);
		pi.input();
		pi.agentStart();
		pi.turnEnd("a065ff1f");
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start cd97b7a8",
				"input cd97b7a8/cd97b7a8",
				"request cd97b7a8/a065ff1f",
			],
			["settled cd97b7a8 aborted=false"],
		]);
		expect(observationBatches()[0].sessionId).toBe(P1_SESSION);
	});

	test("a CLI fork forwards only its new request and never walks copied history", () => {
		const pi = executionHarness([
			...P1_ENTRIES,
			...buildEntries(
				"a065ff1f",
				chain(["8a84ce8e", "user"], ["e52c3262", "assistant"]),
			),
		]);
		pi.switchSession("01a27a09-a604-73d1-9788-8a18501a5ef7");
		pi.emit("session_start", { reason: "startup" });
		pi.input();
		pi.agentStart();
		pi.turnEnd("e52c3262");
		pi.beforeSettle();
		pi.settled(false);

		expect(pi.lookups).toEqual(["e52c3262", "8a84ce8e"]);
		expect(factsSummary()).toEqual([
			[
				"start 8a84ce8e",
				"input 8a84ce8e/8a84ce8e",
				"request 8a84ce8e/e52c3262",
			],
			["settled 8a84ce8e aborted=false"],
		]);
	});

	test("an RPC fork resets on session_start and forwards only its new request", () => {
		const pi = executionHarness([
			...P1_ENTRIES.slice(0, 9),
			...buildEntries(
				"3a918e49",
				chain(["878437e1", "user"], ["efd87bf8", "assistant"]),
			),
		]);
		pi.emit("session_before_fork", { entryId: "4037fde8", position: "before" });
		pi.emit("session_shutdown", { reason: "fork" });
		pi.switchSession("01a27a0a-0d4f-72cb-8b82-74f249bfe9dc");
		pi.emit("session_start", { reason: "fork" });
		pi.input();
		pi.agentStart();
		pi.turnEnd("efd87bf8");
		pi.beforeSettle();
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start 878437e1",
				"input 878437e1/878437e1",
				"request 878437e1/efd87bf8",
			],
			["settled 878437e1 aborted=false"],
		]);
		expect(executionBatches()[0].sessionId).toBe(
			"01a27a0a-0d4f-72cb-8b82-74f249bfe9dc",
		);
	});
});

describe("Pi execution observation corrections", () => {
	test("a turn_end without an active execution still sends its request", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.turnEnd("7d23435b");
		pi.settled(false);

		expect(factsSummary()).toEqual([["request ?/7d23435b"]]);
	});

	test("an input without a persisted entry does not shift a later delivery", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input("Run this bash command: sleep 4; echo a");
		pi.agentStart();
		pi.input("/handled-by-another-extension", "steer");
		pi.input(P1_FOLLOW_UP, "followUp");
		pi.turnEnd("cd6b0708", { stopReason: "toolUse" });
		pi.turnEnd("babdcb1b");
		pi.turnEnd("810bf57e");

		expect(factsSummary()[2]).toEqual([
			"input d2e3d931/fc39b3bd followUp",
			"request d2e3d931/810bf57e",
		]);
	});

	test("an entry whose text matches more than one pending input has no delivery", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input(P1_SLOW_PROMPT);
		pi.agentStart();
		pi.input(P1_STEER, "steer");
		pi.input(P1_STEER, "followUp");
		pi.turnEnd("d8cb7761", { stopReason: "toolUse" });
		pi.turnEnd("18993daa");

		expect(factsSummary()[1]).toEqual([
			"input e222544b/8424db2b",
			"request e222544b/18993daa",
		]);
	});

	test("after a failed walk, the next walk reaches back to the last resolved request", () => {
		const pi = executionHarness(
			buildEntries(
				null,
				chain(
					["u0", "user", "prompt"],
					["m0", "assistant"],
					["u1", "user", P1_STEER],
					["t1", "toolResult"],
					["m1", "assistant"],
					["m2", "assistant"],
				),
			),
		);
		pi.input();
		pi.agentStart();
		pi.input(P1_STEER, "steer");
		pi.turnEnd("m0");
		pi.hidden.add("t1");
		pi.turnEnd("m1");
		pi.hidden.delete("t1");
		pi.turnEnd("m2");

		expect(factsSummary()).toEqual([
			["start u0", "input u0/u0", "request u0/m0"],
			["request u0/m1"],
			["input u0/u1 steer", "request u0/m2"],
		]);
	});

	test.each([
		undefined,
		"true",
		1,
	])("agent_settled with aborted %p sends no terminal fact", (aborted) => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input();
		pi.agentStart();
		pi.turnEnd("7d23435b");
		pi.beforeSettle();
		pi.emit("agent_settled", aborted === undefined ? {} : { aborted });

		expect(factsSummary()).toEqual([
			[
				"start 98f3e2b4",
				"input 98f3e2b4/98f3e2b4",
				"request 98f3e2b4/7d23435b",
			],
		]);
	});
});

describe("Pi execution observation bounds", () => {
	test("only the first 16 pending inputs are kept for matching", () => {
		const queued = Array.from(
			{ length: 17 },
			(_, i): FixtureLink => [`u${i + 1}`, "user", `queued ${i + 1}`],
		);
		const pi = executionHarness(
			buildEntries(
				null,
				chain(["u0", "user", "prompt"], ["m0", "assistant"], ...queued, [
					"m1",
					"assistant",
				]),
			),
		);
		pi.input();
		pi.agentStart();
		for (let i = 1; i <= 17; i++) {
			pi.input(`queued ${i}`, "followUp");
		}
		pi.turnEnd("m0");
		pi.turnEnd("m1");

		const second = observationBatches()[1].facts;
		const inputs = second.filter((fact) => fact.kind === "input");
		expect(inputs.map((fact) => fact.entryId)).toEqual(
			queued.map(([id]) => id),
		);
		expect(inputs.map((fact) => fact.streamingBehavior ?? null)).toEqual([
			...Array.from({ length: 15 }, () => "followUp"),
			null,
			null,
		]);
	});

	test("a later walk past the step bound keeps the request but resolves no input", () => {
		const filler = Array.from({ length: 70 }, (_, i) => [
			`t${i}`,
			"toolResult",
		]) as Array<[string, FixtureEntry["kind"]]>;
		const pi = executionHarness(
			buildEntries(
				null,
				chain(["u0", "user"], ["m0", "assistant"], ["u1", "user"], ...filler, [
					"m1",
					"assistant",
				]),
			),
		);
		pi.input();
		pi.agentStart();
		pi.input("queued", "steer");
		pi.turnEnd("m0");
		pi.turnEnd("m1");
		pi.settled(false);

		expect(factsSummary()).toEqual([
			["start u0", "input u0/u0", "request u0/m0"],
			["request u0/m1"],
			["settled u0 aborted=false"],
		]);
		expect(pi.lookups.length).toBeLessThanOrEqual(2 + 64);
	});

	test("a first walk past the step bound still sends every request, without a turn", () => {
		const filler = Array.from({ length: 70 }, (_, i) => [
			`t${i}`,
			"toolResult",
		]) as Array<[string, FixtureEntry["kind"]]>;
		const pi = executionHarness(
			buildEntries(
				null,
				chain(
					["u0", "user"],
					...filler,
					["m0", "assistant"],
					["m1", "assistant"],
				),
			),
		);
		pi.input();
		pi.agentStart();
		pi.turnEnd("m0");
		pi.turnEnd("m1");
		pi.settled(false);

		expect(factsSummary()).toEqual([["request ?/m0"], ["request ?/m1"]]);
		expect(observationBatches()[0].facts[0]).not.toHaveProperty("turnEntryId");
	});
});

// Event payloads from PI-E20
// (context/reports/harness-capabilities/fixtures/pi/PI-E20).
describe("Pi lifecycle and compaction facts", () => {
	test("session_start and session_shutdown send their reason on their own session", () => {
		const pi = executionHarness([]);
		pi.emit("session_start", { reason: "startup" });
		pi.emit("session_shutdown", {
			reason: "fork",
			targetSessionFile: "/home/user/target.jsonl",
		});
		pi.switchSession("01a27a0a-0d4f-72cb-8b82-74f249bfe9dc");
		pi.emit("session_start", {
			reason: "fork",
			previousSessionFile: "/home/user/previous.jsonl",
		});

		expect(observationBatches()).toEqual([
			{
				sessionId: P1_SESSION,
				facts: [{ kind: "session_start", reason: "startup" }],
			},
			{
				sessionId: P1_SESSION,
				facts: [{ kind: "session_shutdown", reason: "fork" }],
			},
			{
				sessionId: "01a27a0a-0d4f-72cb-8b82-74f249bfe9dc",
				facts: [{ kind: "session_start", reason: "fork" }],
			},
		]);
	});

	test("model_select sends only the provider and id of each model", () => {
		const pi = executionHarness([]);
		const terra = {
			id: "gpt-5.6-terra",
			provider: "openai-codex",
			baseUrl: "https://chatgpt.com/backend-api",
			contextWindow: 272000,
		};
		const luna = { ...terra, id: "gpt-5.6-luna" };
		pi.emit("model_select", {
			model: terra,
			previousModel: luna,
			source: "set",
		});
		pi.emit("model_select", {
			model: luna,
			previousModel: undefined,
			source: "restore",
		});

		expect(observationBatches().map((batch) => batch.facts)).toEqual([
			[
				{
					kind: "model_select",
					model: { provider: "openai-codex", id: "gpt-5.6-terra" },
					previousModel: { provider: "openai-codex", id: "gpt-5.6-luna" },
					source: "set",
				},
			],
			[
				{
					kind: "model_select",
					model: { provider: "openai-codex", id: "gpt-5.6-luna" },
					source: "restore",
				},
			],
		]);
	});

	test("session_compact sends the entry id and raw counters, without summary or cost", () => {
		const pi = executionHarness([]);
		pi.emit("session_compact", {
			compactionEntry: {
				type: "compaction",
				id: "ec9240af",
				parentId: "103cdbe7",
				summary: "secret",
				tokensBefore: 1524,
				usage: {
					input: 245,
					output: 87,
					cacheRead: 0,
					cacheWrite: 0,
					reasoning: 33,
					totalTokens: 332,
					cost: { total: 0.0001534 },
				},
			},
			fromExtension: false,
			reason: "manual",
			willRetry: false,
		});
		pi.emit("session_compact", {
			compactionEntry: { type: "compaction", id: "9d28c9ee" },
			reason: "threshold",
		});

		expect(observationBatches().map((batch) => batch.facts)).toEqual([
			[
				{
					kind: "session_compact",
					reason: "manual",
					compactionEntry: {
						id: "ec9240af",
						usage: {
							input: 245,
							output: 87,
							cacheRead: 0,
							cacheWrite: 0,
							reasoning: 33,
							totalTokens: 332,
						},
					},
				},
			],
			[
				{
					kind: "session_compact",
					reason: "threshold",
					compactionEntry: { id: "9d28c9ee" },
				},
			],
		]);
	});

	test("a compaction or model change during an execution keeps its turn", () => {
		const pi = executionHarness(P1_ENTRIES);
		pi.input();
		pi.agentStart();
		pi.turnEnd("7b1feb4a");
		pi.emit("session_compact", {
			compactionEntry: { id: "9d28c9ee" },
			reason: "threshold",
		});
		pi.emit("model_select", {
			model: { provider: "openai-codex", id: "gpt-5.6-terra" },
			source: "cycle",
		});
		pi.turnEnd("66f6c6e5");
		pi.settled(false);

		expect(factsSummary()).toEqual([
			[
				"start cdfa09cc",
				"input cdfa09cc/cdfa09cc",
				"request cdfa09cc/7b1feb4a",
			],
			["request cdfa09cc/66f6c6e5"],
			["settled cdfa09cc aborted=false"],
		]);
	});

	test.each([
		"session_before_compact",
		"session_compact_failed",
		"session_before_switch",
		"session_before_fork",
		"thinking_level_select",
	])("%s sends no fact", (event) => {
		const pi = executionHarness([]);
		pi.emit(event, { reason: "manual" });

		expect(observationBatches()).toEqual([]);
	});
});
