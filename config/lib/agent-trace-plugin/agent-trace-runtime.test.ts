import {
	afterEach,
	beforeEach,
	describe,
	expect,
	mock,
	spyOn,
	test,
} from "bun:test";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

type HookCall = {
	mode: "async" | "sync";
	subcommand: string;
	command: string;
	args: string[];
	cwd?: string;
	stdin: string;
	timeout?: number;
	payload: Record<string, unknown>;
};

type SyncFailure =
	| "error"
	| "enoent"
	| "nonzero"
	| "signal"
	| "timeout"
	| "throw";

type SpawnSyncOptions = {
	cwd?: string;
	input?: string;
	timeout?: number;
};

let hookCalls: HookCall[] = [];
let gitDiffStdout = "";
let sceSyncFailures: SyncFailure[] = [];

function sceSyncResult(failure: SyncFailure | undefined) {
	switch (failure) {
		case undefined:
			return { status: 0, signal: null };
		case "error":
			return {
				status: null,
				signal: null,
				error: Object.assign(new Error("spawn EACCES"), { code: "EACCES" }),
			};
		case "enoent":
			return {
				status: null,
				signal: null,
				error: Object.assign(new Error("spawnSync sce ENOENT"), {
					code: "ENOENT",
				}),
			};
		case "nonzero":
			return { status: 2, signal: null };
		case "signal":
			return { status: null, signal: "SIGKILL" };
		case "timeout":
			return {
				status: null,
				signal: "SIGTERM",
				error: Object.assign(new Error("spawnSync sce ETIMEDOUT"), {
					code: "ETIMEDOUT",
				}),
			};
		case "throw":
			throw new Error("spawnSync exploded");
	}
}

mock.module("node:child_process", () => ({
	spawn: (command: string, args: string[], options: { cwd?: string }) => {
		const listeners = new Map<string, () => void>();
		return {
			on(event: string, listener: () => void) {
				listeners.set(event, listener);
			},
			stdin: {
				end(data: string) {
					hookCalls.push({
						mode: "async",
						subcommand: args[1],
						command,
						args,
						cwd: options.cwd,
						stdin: data,
						payload: JSON.parse(data),
					});
					queueMicrotask(() => listeners.get("close")?.());
				},
			},
		};
	},
	spawnSync: (command: string, args: string[], options: SpawnSyncOptions) => {
		if (command !== "sce") {
			return { status: 1, stdout: gitDiffStdout, stderr: "" };
		}
		const stdin = options.input ?? "";
		hookCalls.push({
			mode: "sync",
			subcommand: args[1],
			command,
			args,
			cwd: options.cwd,
			stdin,
			timeout: options.timeout,
			payload: JSON.parse(stdin),
		});
		return sceSyncResult(sceSyncFailures.shift());
	},
}));

const { default: plugin } = await import(
	"./opencode-sce-agent-trace-plugin.ts"
);

type Handler = (event: unknown) => unknown;

function eventStream() {
	const queue: unknown[] = [];
	let wake: (() => void) | undefined;
	return {
		push(event: unknown) {
			queue.push(event);
			wake?.();
		},
		async *subscribe() {
			while (true) {
				if (queue.length === 0) {
					await new Promise<void>((resolve) => {
						wake = resolve;
					});
				}
				yield queue.shift();
			}
		},
	};
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 5));

type SessionGet = (input: {
	sessionID: string;
}) => Promise<{ parentID?: string }>;

async function setupPlugin(directory: string, get?: SessionGet) {
	const toolHooks = new Map<string, Handler>();
	const sessionHooks = new Map<string, Handler>();
	const events = eventStream();
	await plugin.setup({
		app: { name: "cli", version: "2.5.1" },
		location: { directory },
		event: { subscribe: () => events.subscribe() },
		session: {
			hook: (name: string, handler: Handler) => {
				sessionHooks.set(name, handler);
			},
			get,
		},
		tool: {
			hook: (name: string, handler: Handler) => {
				toolHooks.set(name, handler);
			},
		},
	} as never);
	const required = (hooks: Map<string, Handler>, name: string) => {
		const found = hooks.get(name);
		if (found === undefined) {
			throw new Error(`${name} was not registered`);
		}
		return found;
	};
	return {
		prompt: required(sessionHooks, "prompt"),
		before: required(toolHooks, "execute.before"),
		after: required(toolHooks, "execute.after"),
		async emit(event: unknown) {
			events.push(event);
			await settle();
		},
	};
}

function payloads(call: HookCall) {
	return call.payload.payloads as Array<Record<string, unknown>>;
}

function items(call: HookCall) {
	return payloads(call).filter((item) => item.type !== "execution");
}

function executionFacts() {
	return hookCalls
		.filter((call) => call.subcommand === "conversation-trace")
		.flatMap(payloads)
		.filter((item) => item.type === "execution")
		.map(({ type: _type, ...fact }) => fact);
}

let repo: string;

beforeEach(() => {
	hookCalls = [];
	sceSyncFailures = [];
	gitDiffStdout = "";
	repo = mkdtempSync(join(tmpdir(), "sce-opencode-agent-trace-test-"));
});

afterEach(() => {
	rmSync(repo, { recursive: true, force: true });
});

describe("SCE OpenCode agent-trace plugin", () => {
	test("exports an OpenCode 2.x plugin definition", () => {
		expect(plugin.id).toBe("sce.agent-trace");
		expect(typeof plugin.setup).toBe("function");
	});

	test("records the user prompt as a user message with a text part", async () => {
		const { prompt } = await setupPlugin(repo);

		await prompt({
			sessionID: "ses_1",
			messageID: "msg_user",
			prompt: { text: "hello" },
		});

		expect(hookCalls).toHaveLength(1);
		expect(hookCalls[0].mode).toBe("async");
		expect(hookCalls[0].subcommand).toBe("conversation-trace");
		expect(hookCalls[0].cwd).toBe(repo);
		expect(hookCalls[0].payload.tool_name).toBe("opencode");
		expect(items(hookCalls[0])).toMatchObject([
			{
				type: "message",
				session_id: "ses_1",
				message_id: "msg_user",
				role: "user",
			},
			{
				type: "message.part",
				message_id: "msg_user",
				part_type: "text",
				text: "hello",
			},
		]);
	});

	test("records assistant steps, text and reasoning from bus events", async () => {
		const { emit } = await setupPlugin(repo);

		await emit({
			type: "session.step.started",
			data: {
				sessionID: "ses_1",
				assistantMessageID: "msg_a",
				agent: "build",
				model: { providerID: "opencode", id: "big-pickle" },
			},
		});
		await emit({
			type: "session.reasoning.ended",
			data: { sessionID: "ses_1", assistantMessageID: "msg_a", text: "think" },
		});
		await emit({
			type: "session.text.ended",
			data: { sessionID: "ses_1", assistantMessageID: "msg_a", text: "done" },
		});
		await emit({
			type: "session.text.ended",
			data: { sessionID: "ses_1", assistantMessageID: "msg_a", text: "" },
		});

		expect(hookCalls.map((call) => items(call))).toMatchObject([
			[{ type: "message", message_id: "msg_a", role: "assistant" }],
			[
				{ type: "message", message_id: "msg_a" },
				{ part_type: "reasoning", text: "think" },
			],
			[
				{ type: "message", message_id: "msg_a" },
				{ part_type: "text", text: "done" },
			],
		]);
		for (const call of hookCalls) {
			expect(call).toMatchObject({
				mode: "sync",
				command: "sce",
				args: ["hooks", "conversation-trace"],
				cwd: repo,
			});
			expect(call.stdin).toBe(`${JSON.stringify(call.payload)}\n`);
			expect(call.timeout).toBe(2_000);
			expect(call.payload.tool_name).toBe("opencode");
			for (const item of items(call)) {
				expect(item).toMatchObject({
					session_id: "ses_1",
					message_id: "msg_a",
				});
			}
		}
	});

	const failureWarnings: Record<
		Exclude<SyncFailure, "enoent">,
		{ contains: string[]; excludes: string[] }
	> = {
		error: { contains: ["EACCES", "spawn EACCES"], excludes: [] },
		nonzero: { contains: ["exit status 2"], excludes: [] },
		signal: { contains: ["SIGKILL"], excludes: ["exit status"] },
		timeout: { contains: ["ETIMEDOUT"], excludes: ["SIGTERM"] },
		throw: { contains: ["spawnSync exploded"], excludes: [] },
	};

	for (const [failure, expected] of Object.entries(failureWarnings)) {
		test(`a ${failure} persisting one bus event logs one warning without payload text and does not stop later events`, async () => {
			const warn = spyOn(console, "warn").mockImplementation(() => {});
			try {
				const { emit } = await setupPlugin(repo);
				sceSyncFailures = [failure as SyncFailure];

				await emit({
					type: "session.reasoning.ended",
					data: {
						sessionID: "ses_1",
						assistantMessageID: "msg_a",
						text: "private reasoning content",
					},
				});
				await emit({
					type: "session.text.ended",
					data: {
						sessionID: "ses_1",
						assistantMessageID: "msg_a",
						text: "final answer",
					},
				});

				expect(warn).toHaveBeenCalledTimes(1);
				const logged = warn.mock.calls[0].map(String).join(" ");
				for (const detail of expected.contains) {
					expect(logged).toContain(detail);
				}
				for (const absent of [
					...expected.excludes,
					"private reasoning content",
					"msg_a",
					"payloads",
				]) {
					expect(logged).not.toContain(absent);
				}
				expect(logged).toContain("reasoning");
				expect(logged).toContain("ses_1");
				expect(hookCalls.map((call) => items(call))).toMatchObject([
					[
						{ type: "message", message_id: "msg_a" },
						{ part_type: "reasoning", text: "private reasoning content" },
					],
					[
						{ type: "message", message_id: "msg_a" },
						{ part_type: "text", text: "final answer" },
					],
				]);
			} finally {
				warn.mockRestore();
			}
		});
	}

	test("a successful persistence logs no warning", async () => {
		const warn = spyOn(console, "warn").mockImplementation(() => {});
		try {
			const { emit } = await setupPlugin(repo);
			await emit({
				type: "session.text.ended",
				data: { sessionID: "ses_1", assistantMessageID: "msg_a", text: "t" },
			});
			expect(hookCalls).toHaveLength(1);
			expect(warn).not.toHaveBeenCalled();
		} finally {
			warn.mockRestore();
		}
	});

	test("a missing sce CLI logs the install hint and later events still persist", async () => {
		const warn = spyOn(console, "warn").mockImplementation(() => {});
		try {
			const { emit } = await setupPlugin(repo);
			sceSyncFailures = ["enoent"];

			await emit({
				type: "session.reasoning.ended",
				data: { sessionID: "ses_1", assistantMessageID: "msg_a", text: "r" },
			});
			await emit({
				type: "session.text.ended",
				data: { sessionID: "ses_1", assistantMessageID: "msg_a", text: "t" },
			});

			expect(warn).toHaveBeenCalledTimes(1);
			expect(String(warn.mock.calls[0][0])).toContain(
				"https://sce.crocoder.dev/docs/getting-started#install-cli",
			);
			expect(hookCalls).toHaveLength(2);
			expect(items(hookCalls[1])[1]).toMatchObject({
				part_type: "text",
				text: "t",
			});
		} finally {
			warn.mockRestore();
		}
	});

	test("ignores the title agent's steps", async () => {
		const { emit } = await setupPlugin(repo);

		await emit({
			type: "session.step.started",
			data: { sessionID: "ses_1", assistantMessageID: "msg_t", agent: "title" },
		});

		expect(hookCalls).toHaveLength(0);
	});

	test("an edit with a metadata patch records patch parts and a diff trace with model and version", async () => {
		const { emit, after } = await setupPlugin(repo);
		await emit({
			type: "session.step.started",
			data: {
				sessionID: "ses_1",
				assistantMessageID: "msg_a",
				agent: "build",
				model: { providerID: "opencode", id: "big-pickle" },
			},
		});
		hookCalls = [];
		const patch =
			"Index: a.txt\n===================================================================\n--- a.txt\n+++ a.txt\n@@ -1,1 +1,1 @@\n-hello\n+bye\n";

		await after({
			tool: "edit",
			sessionID: "ses_1",
			messageID: "msg_a",
			id: "call_1",
			status: "completed",
			result: { metadata: { files: [{ file: "a.txt", patch }] } },
		});

		expect(hookCalls).toHaveLength(2);
		expect(items(hookCalls[0])).toMatchObject([
			{ type: "message", message_id: "msg_a", role: "assistant" },
			{ type: "message.part", part_type: "patch", text: patch },
		]);
		expect(hookCalls[1]).toMatchObject({
			subcommand: "diff-trace",
			payload: {
				sessionID: "ses_1",
				diff: patch,
				model_id: "opencode/big-pickle",
				tool_name: "opencode",
				tool_version: "2.5.1",
			},
		});
	});

	test("a write without a metadata patch falls back to a before/after diff", async () => {
		const { before, after } = await setupPlugin(repo);
		gitDiffStdout =
			"diff --git a/tmp/before b/tmp/after\n--- a/tmp/before\n+++ b/tmp/after\n@@ -0,0 +1 @@\n+created\n";
		const event = {
			tool: "write",
			sessionID: "ses_1",
			messageID: "msg_a",
			id: "call_2",
			input: { path: "new.txt", content: "created\n" },
		};

		await before(event);
		writeFileSync(join(repo, "new.txt"), "created\n");
		await after({ ...event, status: "completed", result: {} });

		const diffTrace = hookCalls.find(
			(call) => call.subcommand === "diff-trace",
		);
		expect(diffTrace?.payload.diff).toBe(
			"diff --git a/new.txt b/new.txt\n--- /dev/null\n+++ b/new.txt\n@@ -0,0 +1 @@\n+created\n",
		);
		expect(diffTrace?.payload.model_id).toBeNull();
	});

	test("a failed mutation records nothing", async () => {
		const { after } = await setupPlugin(repo);

		await after({
			tool: "edit",
			sessionID: "ses_1",
			messageID: "msg_a",
			id: "call_3",
			status: "error",
			error: { message: "Could not find oldString" },
		});

		expect(hookCalls).toHaveLength(0);
	});

	test("records question tool answers as a question part", async () => {
		const { after } = await setupPlugin(repo);

		await after({
			tool: "question",
			sessionID: "ses_1",
			messageID: "msg_a",
			id: "call_4",
			status: "completed",
			input: { questions: [{ question: "Pick?" }] },
			result: { metadata: { answers: [["a", "b"]] } },
		});

		expect(items(hookCalls[0])).toMatchObject([
			{ type: "message", message_id: "msg_a" },
			{
				part_type: "question",
				text: JSON.stringify([{ question: "Pick?", answer: "a, b" }]),
			},
		]);
	});
});

describe("SCE OpenCode agent-trace plugin bus replay deduplication", () => {
	type ContentEventType = "session.text.ended" | "session.reasoning.ended";

	function contentEvent(
		type: ContentEventType,
		fields: {
			sessionID?: string;
			assistantMessageID?: string;
			text?: string;
			ordinal?: unknown;
		},
	) {
		const data: Record<string, unknown> = {
			sessionID: fields.sessionID ?? "ses_1",
			assistantMessageID: fields.assistantMessageID ?? "msg_a",
			text: fields.text ?? "same text",
		};
		if ("ordinal" in fields) {
			data.ordinal = fields.ordinal;
		}
		return { type, data };
	}

	function persistedParts() {
		return hookCalls.map((call) => items(call)[1]);
	}

	const contentKinds: Array<[ContentEventType, string]> = [
		["session.text.ended", "text"],
		["session.reasoning.ended", "reasoning"],
	];

	for (const [type, partType] of contentKinds) {
		test(`three deliveries of one ${type} event persist once`, async () => {
			const { emit } = await setupPlugin(repo);
			const event = contentEvent(type, { ordinal: 0 });

			await emit(event);
			await emit(event);
			await emit(event);

			expect(hookCalls).toHaveLength(1);
			expect(persistedParts()).toMatchObject([
				{ part_type: partType, text: "same text", message_id: "msg_a" },
			]);
		});
	}

	test("identical text with different ordinals persists each part", async () => {
		const { emit } = await setupPlugin(repo);

		await emit(contentEvent("session.text.ended", { ordinal: 0 }));
		await emit(contentEvent("session.text.ended", { ordinal: 1 }));
		await emit(contentEvent("session.text.ended", { ordinal: 1 }));

		expect(hookCalls).toHaveLength(2);
	});

	test("a text part and a reasoning part with the same ordinal persist separately", async () => {
		const { emit } = await setupPlugin(repo);

		await emit(contentEvent("session.reasoning.ended", { ordinal: 0 }));
		await emit(contentEvent("session.text.ended", { ordinal: 0 }));

		expect(persistedParts()).toMatchObject([
			{ part_type: "reasoning" },
			{ part_type: "text" },
		]);
	});

	test("the same ordinal in another message or another session persists again", async () => {
		const { emit } = await setupPlugin(repo);

		await emit(contentEvent("session.text.ended", { ordinal: 2 }));
		await emit(
			contentEvent("session.text.ended", {
				ordinal: 2,
				assistantMessageID: "msg_b",
			}),
		);
		await emit(
			contentEvent("session.text.ended", { ordinal: 2, sessionID: "ses_2" }),
		);

		expect(
			hookCalls.map((call) => [
				items(call)[1].session_id,
				items(call)[1].message_id,
			]),
		).toEqual([
			["ses_1", "msg_a"],
			["ses_1", "msg_b"],
			["ses_2", "msg_a"],
		]);
	});

	test("identifiers that would collide when joined by a delimiter stay distinct", async () => {
		const { emit } = await setupPlugin(repo);

		await emit(
			contentEvent("session.text.ended", {
				ordinal: 0,
				sessionID: "a",
				assistantMessageID: "b:c",
			}),
		);
		await emit(
			contentEvent("session.text.ended", {
				ordinal: 0,
				sessionID: "a:b",
				assistantMessageID: "c",
			}),
		);

		expect(hookCalls).toHaveLength(2);
	});

	const failures: SyncFailure[] = [
		"error",
		"enoent",
		"nonzero",
		"signal",
		"timeout",
		"throw",
	];

	for (const failure of failures) {
		test(`after a ${failure} the same event persists again, and only once after success`, async () => {
			const warn = spyOn(console, "warn").mockImplementation(() => {});
			try {
				const { emit } = await setupPlugin(repo);
				const event = contentEvent("session.reasoning.ended", {
					ordinal: 0,
					text: "private reasoning content",
				});
				sceSyncFailures = [failure];

				await emit(event);
				await emit(event);
				await emit(event);

				expect(hookCalls).toHaveLength(2);
				expect(warn).toHaveBeenCalledTimes(1);
			} finally {
				warn.mockRestore();
			}
		});
	}

	const invalidOrdinals: Array<[string, Record<string, unknown>]> = [
		["absent", {}],
		["null", { ordinal: null }],
		["negative", { ordinal: -1 }],
		["non-integer", { ordinal: 1.5 }],
		["a numeric string", { ordinal: "0" }],
		["NaN", { ordinal: Number.NaN }],
		["Infinity", { ordinal: Number.POSITIVE_INFINITY }],
	];

	for (const [label, ordinalField] of invalidOrdinals) {
		test(`an event whose ordinal is ${label} persists on every delivery`, async () => {
			const { emit } = await setupPlugin(repo);
			const event = contentEvent("session.text.ended", ordinalField);

			await emit(event);
			await emit(event);
			await emit(event);

			expect(hookCalls).toHaveLength(3);
		});
	}

	test("after 4097 persisted parts the oldest identity is evicted first and the newest stays cached", async () => {
		const { emit } = await setupPlugin(repo);
		const partEvent = (ordinal: number) =>
			contentEvent("session.text.ended", { ordinal });

		await Promise.all(
			Array.from({ length: 4097 }, (_, ordinal) => emit(partEvent(ordinal))),
		);
		expect(hookCalls).toHaveLength(4097);

		await emit(partEvent(4096));
		await emit(partEvent(2));
		expect(hookCalls).toHaveLength(4097);

		await emit(partEvent(0));
		expect(hookCalls).toHaveLength(4098);

		await emit(partEvent(1));
		expect(hookCalls).toHaveLength(4099);

		await emit(partEvent(0));
		await emit(partEvent(4096));
		expect(hookCalls).toHaveLength(4099);

		await emit(partEvent(2));
		expect(hookCalls).toHaveLength(4100);
	});

	test("a new plugin instance does not know parts persisted by another instance", async () => {
		const first = await setupPlugin(repo);
		const second = await setupPlugin(repo);
		const event = contentEvent("session.text.ended", { ordinal: 0 });

		await first.emit(event);
		await second.emit(event);
		await first.emit(event);

		expect(hookCalls).toHaveLength(2);
	});
});

describe("SCE OpenCode agent-trace plugin execution facts", () => {
	const MODEL = {
		id: "deepseek-v4.1-flash-free",
		providerID: "opencode",
		variant: "default",
	};

	const bus = (type: string, data: Record<string, unknown>, id?: string) => ({
		id,
		type: `session.${type}`,
		data,
	});
	const enqueued = (
		sessionID: string,
		inboxID: string,
		delivery = "steer",
		type = "user",
	) => bus("inbox.enqueued", { sessionID, inboxID, item: { type, delivery } });
	const delivered = (sessionID: string, inboxID: string) =>
		bus("inbox.delivered", { sessionID, inboxID });
	const started = (sessionID: string) =>
		bus("execution.started", { sessionID });
	const succeeded = (sessionID: string) =>
		bus("execution.succeeded", { sessionID });
	const stepStarted = (sessionID: string, assistantMessageID: string) =>
		bus("step.started", {
			sessionID,
			assistantMessageID,
			agent: "build",
			model: MODEL,
		});
	const toolSuccess = (sessionID: string, metadata: Record<string, unknown>) =>
		bus("tool.success", { sessionID, metadata });

	async function observe(events: unknown[], get?: SessionGet) {
		const { emit } = await setupPlugin(repo, get);
		for (const event of events) {
			await emit(event);
		}
		return executionFacts();
	}

	const ofKind = (facts: Array<Record<string, unknown>>, ...kinds: string[]) =>
		facts.filter((fact) => kinds.includes(String(fact.kind)));

	// Event order and IDs from
	// context/reports/harness-capabilities/fixtures/opencode/OC-E38.
	test("steered and queued prompts of one execution share one turn and its single end", async () => {
		const session = "ses_d5c1cd0e0ffethUhoFsyo7yIIk";
		const first = "msg_2a3e32f3000123T2qNxfZp5Uru";
		const queued = "msg_2a3e3378000193axLKm0Osn4O3";
		const steered = "msg_2a3e33787001lR36tvRPFe8uWS";
		const turn = { session_id: session, first_user_message_id: first };
		const base = { session_id: session };
		const input = (entry_id: string, delivery: string) => ({
			...base,
			kind: "input",
			turn,
			entry_id,
			delivery,
		});
		const step = (assistant_message_id: string) => [
			{ ...base, kind: "step_started", assistant_message_id, model: MODEL },
			{ ...base, kind: "step_linked", assistant_message_id, turn },
		];

		const facts = await observe([
			bus("created", { sessionID: session }),
			enqueued(session, first),
			started(session),
			delivered(session, first),
			stepStarted(session, "msg_2a3e32f55001GR5NIRiiPckpEA"),
			enqueued(session, queued, "queue"),
			enqueued(session, steered),
			toolSuccess(session, { status: "completed", exit: 0 }),
			delivered(session, steered),
			stepStarted(session, "msg_2a3e34f65001G1Us9qUjaMixnW"),
			delivered(session, queued),
			stepStarted(session, "msg_2a3e358f3001ex19O8fAFwPjp4"),
			succeeded(session),
		]);

		expect(facts).toEqual([
			{ ...base, kind: "turn_started", turn },
			input(first, "steer"),
			...step("msg_2a3e32f55001GR5NIRiiPckpEA"),
			input(steered, "steer"),
			...step("msg_2a3e34f65001G1Us9qUjaMixnW"),
			input(queued, "queue"),
			...step("msg_2a3e358f3001ex19O8fAFwPjp4"),
			{ ...base, kind: "turn_ended", turn, outcome: "completed" },
		]);
	});

	// Same fixture: a delegating turn, then a newer turn that receives the late report.
	test("a turn with running background work gets no end and a late report leaves the newer turn intact", async () => {
		const root = "ses_d5c1cd0deffeXuodaVQd5bRiPq";
		const child = "ses_d5c1cc9ecffejfemGzlQv8NoE3";
		const delegating = "msg_2a3e34252001uuyPg0brzpLs2H";
		const newer = "msg_2a3e351e0001PRzigphxDlExU3";
		const report = "msg_2a3e34b51001KozfwdBdzZ6PR1";

		const facts = await observe([
			bus("created", { sessionID: root }),
			bus("created", { sessionID: child, parentID: root }),
			enqueued(root, delegating),
			started(root),
			delivered(root, delegating),
			enqueued(child, "msg_2a3e34b4e002T2WRe2LdZhuRQk"),
			toolSuccess(root, { sessionID: child, status: "running" }),
			started(child),
			delivered(child, "msg_2a3e34b4e002T2WRe2LdZhuRQk"),
			succeeded(root),
			enqueued(root, newer),
			started(root),
			delivered(root, newer),
			stepStarted(child, "msg_2a3e37320001w76WnuU6WRnrpn"),
			succeeded(child),
			enqueued(root, report, "steer", "synthetic"),
			delivered(root, report),
			stepStarted(root, "msg_2a3e3900d001wqZ3t3usm2ESrS"),
			succeeded(root),
		]);

		const turnOf = (first_user_message_id: string) => ({
			session_id: root,
			first_user_message_id,
		});
		expect(ofKind(facts, "turn_started", "turn_ended")).toMatchObject([
			{ kind: "turn_started", turn: turnOf(delegating) },
			{ kind: "turn_started", turn: turnOf(newer) },
			{ kind: "turn_ended", turn: turnOf(newer), outcome: "completed" },
		]);
		expect(ofKind(facts, "input").map((fact) => fact.entry_id)).toEqual([
			delegating,
			newer,
		]);
		expect(ofKind(facts, "step_linked")).toMatchObject([
			{
				assistant_message_id: "msg_2a3e3900d001wqZ3t3usm2ESrS",
				turn: turnOf(newer),
			},
		]);
	});

	test("a shell moved to the background keeps its turn open", async () => {
		const facts = await observe([
			bus("created", { sessionID: "ses_1" }),
			enqueued("ses_1", "msg_u"),
			started("ses_1"),
			delivered("ses_1", "msg_u"),
			toolSuccess("ses_1", { shellID: "sh_1", status: "running" }),
			succeeded("ses_1"),
		]);

		expect(ofKind(facts, "turn_started")).toHaveLength(1);
		expect(ofKind(facts, "turn_ended")).toEqual([]);
	});

	const terminals: Array<[string, Record<string, unknown>, string[]]> = [
		["succeeded", {}, ["completed"]],
		["interrupted", { reason: "user" }, ["interrupted"]],
		["interrupted", { reason: "superseded" }, ["interrupted"]],
		["interrupted", { reason: "shutdown" }, []],
		["interrupted", {}, []],
		["failed", { error: { type: "provider.auth" } }, []],
	];
	for (const [terminal, data, outcomes] of terminals) {
		test(`execution ${terminal} ${JSON.stringify(data)} ends the turn with [${outcomes}]`, async () => {
			const facts = await observe([
				bus("created", { sessionID: "ses_1" }),
				enqueued("ses_1", "msg_u"),
				started("ses_1"),
				delivered("ses_1", "msg_u"),
				bus(`execution.${terminal}`, { sessionID: "ses_1", ...data }),
				bus(`execution.${terminal}`, { sessionID: "ses_1", ...data }),
			]);

			expect(ofKind(facts, "turn_ended").map((fact) => fact.outcome)).toEqual(
				outcomes,
			);
		});
	}

	test("a pending input stores its current delivery and a cancelled input opens no turn", async () => {
		const facts = await observe([
			bus("created", { sessionID: "ses_1" }),
			enqueued("ses_1", "msg_cancelled"),
			bus("inbox.cancelled", { sessionID: "ses_1", inboxID: "msg_cancelled" }),
			enqueued("ses_1", "msg_u", "queue"),
			bus("inbox.delivery.changed", {
				sessionID: "ses_1",
				inboxID: "msg_u",
				delivery: "steer",
			}),
			started("ses_1"),
			delivered("ses_1", "msg_cancelled"),
			succeeded("ses_1"),
			started("ses_1"),
			delivered("ses_1", "msg_u"),
		]);

		expect(facts).toMatchObject([
			{ kind: "turn_started", turn: { first_user_message_id: "msg_u" } },
			{ kind: "input", entry_id: "msg_u", delivery: "steer" },
		]);
	});

	const rootLookups: Array<[string, SessionGet, number]> = [
		["a root session", async () => ({}), 1],
		["a child session", async () => ({ parentID: "ses_parent" }), 0],
		[
			"no session",
			async () => {
				throw new Error("Session not found");
			},
			0,
		],
	];
	for (const [label, get, turns] of rootLookups) {
		test(`without session.created, a lookup that returns ${label} opens ${turns} turns and a later lookup changes nothing`, async () => {
			let lookup = get;
			const { prompt, emit } = await setupPlugin(repo, (input) =>
				lookup(input),
			);
			await prompt({
				sessionID: "ses_1",
				messageID: "msg_u",
				prompt: { text: "hello" },
			});
			for (const event of [
				enqueued("ses_1", "msg_u"),
				started("ses_1"),
				delivered("ses_1", "msg_u"),
				stepStarted("ses_1", "msg_a"),
			]) {
				await emit(event);
			}
			lookup = async () => ({});
			await prompt({
				sessionID: "ses_1",
				messageID: "msg_steer",
				prompt: { text: "more" },
			});
			for (const event of [
				enqueued("ses_1", "msg_steer"),
				delivered("ses_1", "msg_steer"),
				stepStarted("ses_1", "msg_b"),
			]) {
				await emit(event);
			}

			const facts = executionFacts();
			expect(ofKind(facts, "turn_started")).toHaveLength(turns);
			expect(ofKind(facts, "step_linked")).toHaveLength(2 * turns);
			expect(ofKind(facts, "step_started")).toHaveLength(2);
		});
	}

	const origins: Array<[string, unknown[], string[]]> = [
		[
			"an unobserved start",
			[enqueued("ses_1", "msg_first"), delivered("ses_1", "msg_first")],
			[],
		],
		[
			"an unobserved enqueue",
			[started("ses_1"), delivered("ses_1", "msg_first")],
			[],
		],
		["no delivery before its first request", [started("ses_1")], []],
		...["compaction", "synthetic"].map(
			(type): [string, unknown[], string[]] => [
				`a known ${type} item`,
				[
					enqueued("ses_1", "msg_first", "steer", type),
					started("ses_1"),
					delivered("ses_1", "msg_first"),
				],
				["msg_steer"],
			],
		),
	];
	for (const [label, opening, turns] of origins) {
		test(`after ${label}, a steer opens [${turns}] and the next execution opens its own turn`, async () => {
			const facts = await observe([
				bus("created", { sessionID: "ses_1" }),
				...opening,
				stepStarted("ses_1", "msg_a"),
				enqueued("ses_1", "msg_steer"),
				delivered("ses_1", "msg_steer"),
				stepStarted("ses_1", "msg_b"),
				succeeded("ses_1"),
				enqueued("ses_1", "msg_next"),
				started("ses_1"),
				delivered("ses_1", "msg_next"),
				stepStarted("ses_1", "msg_c"),
				succeeded("ses_1"),
			]);

			const expected = [...turns, "msg_next"].map((first_user_message_id) => ({
				turn: { first_user_message_id },
			}));
			for (const kind of [
				"turn_started",
				"input",
				"step_linked",
				"turn_ended",
			]) {
				expect(ofKind(facts, kind)).toMatchObject(expected);
			}
			expect(
				ofKind(facts, "step_started").map((fact) => fact.assistant_message_id),
			).toEqual(["msg_a", "msg_b", "msg_c"]);
		});
	}

	// Values from OC-E21. The response body is synthetic.
	test("a step end keeps native model, start, tokens, and error without the response body", async () => {
		const sessionID = "ses_d8ef43764ffeBY3L3e702TSQND";
		const assistantMessageID = "msg_2710bca0d0010ojsZgZQ7OUUD5";
		const tokens = {
			input: 4281,
			output: 66,
			reasoning: 147,
			cache: { read: 768, write: 0 },
		};

		const facts = await observe([
			started(sessionID),
			bus("step.started", {
				sessionID,
				assistantMessageID,
				agent: "build",
				model: MODEL,
				started: 1797192927761,
			}),
			bus("step.failed", {
				sessionID,
				assistantMessageID,
				error: {
					type: "aborted",
					message: "Step interrupted",
					responseBody: "private provider response",
				},
				tokens,
			}),
			stepStarted(sessionID, "msg_next"),
			bus("step.ended", {
				sessionID,
				assistantMessageID: "msg_next",
				tokens: null,
			}),
		]);

		expect(ofKind(facts, "step_failed", "step_ended")).toEqual([
			{
				session_id: sessionID,
				kind: "step_failed",
				assistant_message_id: assistantMessageID,
				model: MODEL,
				started_at_ms: 1797192927761,
				tokens,
				error: { type: "aborted", message: "Step interrupted" },
			},
			{
				session_id: sessionID,
				kind: "step_ended",
				assistant_message_id: "msg_next",
				model: MODEL,
				tokens: null,
			},
		]);
	});

	// Values from OC-E20.
	test("a compaction is one consumption fact and never a request or a turn", async () => {
		const sessionID = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
		const model = {
			id: "big-pickle",
			providerID: "opencode",
			variant: "default",
		};
		const tokens = {
			input: 5017,
			output: 200,
			reasoning: 0,
			cache: { read: 768, write: 0 },
		};

		const facts = await observe([
			bus("created", { sessionID }),
			enqueued(
				sessionID,
				"msg_2711085cb0010274HZULdS6Cfp",
				"steer",
				"compaction",
			),
			started(sessionID),
			delivered(sessionID, "msg_2711085cb0010274HZULdS6Cfp"),
			bus("compaction.started", { sessionID, reason: "manual" }),
			bus(
				"compaction.ended",
				{ sessionID, reason: "manual", model, text: "summary text", tokens },
				"evt_271108eae002Re1iscpjw9pahX",
			),
			bus(
				"compaction.failed",
				{ sessionID, reason: "auto", error: { type: "aborted" } },
				"evt_without_tokens",
			),
			succeeded(sessionID),
		]);

		expect(facts).toEqual([
			{
				session_id: sessionID,
				kind: "compaction",
				event_id: "evt_271108eae002Re1iscpjw9pahX",
				reason: "manual",
				model,
				tokens,
			},
		]);
	});

	test("equal cumulative totals of two sessions stay two snapshots with their own IDs", async () => {
		const tokens = {
			input: 4381,
			output: 73,
			reasoning: 327,
			cache: { read: 1152, write: 0 },
		};

		const facts = await observe([
			bus("usage.updated", { sessionID: "ses_1", cost: 0, tokens }, "evt_1"),
			bus("usage.updated", { sessionID: "ses_2", cost: 0, tokens }, "evt_2"),
		]);

		expect(facts).toEqual([
			{
				session_id: "ses_1",
				kind: "usage_snapshot",
				event_id: "evt_1",
				tokens,
			},
			{
				session_id: "ses_2",
				kind: "usage_snapshot",
				event_id: "evt_2",
				tokens,
			},
		]);
	});

	test("a failed fact logs its record kind and session once and later facts still persist", async () => {
		const warn = spyOn(console, "warn").mockImplementation(() => {});
		try {
			sceSyncFailures = ["nonzero"];
			const facts = await observe([
				bus("usage.updated", { sessionID: "ses_1", tokens: {} }, "evt_1"),
				bus("usage.updated", { sessionID: "ses_1", tokens: {} }, "evt_2"),
			]);

			expect(facts).toHaveLength(2);
			expect(warn.mock.calls).toEqual([
				[
					"sce conversation-trace failed to persist the usage record of session ses_1: exit status 2",
				],
			]);
			expect(hookCalls.map((call) => [call.mode, call.timeout])).toEqual([
				["sync", 2_000],
				["sync", 2_000],
			]);
		} finally {
			warn.mockRestore();
		}
	});
});
