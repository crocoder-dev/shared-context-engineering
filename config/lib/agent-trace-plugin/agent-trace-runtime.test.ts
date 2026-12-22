import {
	afterEach,
	beforeEach,
	describe,
	expect,
	mock,
	spyOn,
	test,
} from "bun:test";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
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

async function setupPlugin(directory: string) {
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
		hook(name: string) {
			return name.startsWith("execute.")
				? required(toolHooks, name)
				: required(sessionHooks, name);
		},
		async emit(event: unknown) {
			events.push(event);
			await settle();
		},
	};
}

function items(call: HookCall) {
	return call.payload.payloads as Array<Record<string, unknown>>;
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
			[
				{ type: "message", message_id: "msg_a", role: "assistant" },
				{
					type: "execution",
					observation: "step_started",
					session_id: "ses_1",
					assistant_message_id: "msg_a",
				},
			],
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
			for (const item of items(call).filter(
				(entry) => entry.type !== "execution",
			)) {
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
		await emit({
			type: "session.step.ended",
			data: { sessionID: "ses_1", assistantMessageID: "msg_t", finish: "stop" },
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

describe("SCE OpenCode agent-trace plugin turn and step correlation", () => {
	type Plugin = Awaited<ReturnType<typeof setupPlugin>>;
	type FixtureRecord =
		| { hook: string; payload: unknown }
		| { event: Record<string, unknown> };
	type Item = Record<string, unknown>;

	const MODEL = { id: "deepseek-v4.1-flash-free", providerID: "opencode" };

	function fixture(name: string): FixtureRecord[] {
		return readFileSync(
			join(import.meta.dir, "fixtures", "opencode", `${name}.jsonl`),
			"utf8",
		)
			.trim()
			.split("\n")
			.map((line) => JSON.parse(line) as FixtureRecord);
	}

	async function replay(plugin: Plugin, records: FixtureRecord[]) {
		for (const record of records) {
			if ("hook" in record) {
				await plugin.hook(record.hook)(record.payload);
			} else {
				await plugin.emit(record.event);
			}
		}
	}

	function executionItems(): Item[] {
		return hookCalls.flatMap((call) =>
			items(call).filter((item) => item.type === "execution"),
		);
	}

	function describeItem(item: Item): string {
		const turn = item.turn as Item | undefined;
		switch (item.observation) {
			case "turn_started":
				return `turn_started ${item.session_id} ${item.first_user_message_id}`;
			case "turn_ended":
				return `turn_ended ${item.session_id} ${item.first_user_message_id} ${item.outcome}`;
			case "request_turn_linked":
				return `link ${item.session_id} ${item.assistant_message_id} -> ${turn?.session_id} ${turn?.first_user_message_id}`;
			case "compaction_request_turn_linked":
				return `link ${item.session_id} ${item.input_id} -> ${turn?.session_id} ${turn?.first_user_message_id}`;
			case "compaction_request_started":
			case "compaction_request_ended":
				return `${item.observation} ${item.session_id} ${item.input_id}`;
			default:
				return `${item.observation} ${item.session_id} ${item.assistant_message_id}`;
		}
	}

	function sequence(): string[] {
		return executionItems().map(describeItem);
	}

	function stepOf(session: string, step: string, turn?: [string, string]) {
		const link = turn
			? [`link ${session} ${step} -> ${turn[0]} ${turn[1]}`]
			: [];
		return {
			started: [`step_started ${session} ${step}`, ...link],
			ended: (observation = "step_ended") => [
				`${observation} ${session} ${step}`,
				...link,
			],
		};
	}

	const bus = (
		type: string,
		session: string,
		seq: number | undefined,
		data: Record<string, unknown> = {},
	) => ({
		id: `evt_${type}_${seq}`,
		type,
		...(seq === undefined ? {} : { durable: { aggregateID: session, seq } }),
		data: { sessionID: session, ...data },
	});

	const stepStarted = (session: string, seq: number, step: string) =>
		bus("session.step.started", session, seq, {
			assistantMessageID: step,
			agent: "build",
			model: MODEL,
			started: 1_000 + seq,
		});

	const stepEnded = (session: string, seq: number, step: string) =>
		bus("session.step.ended", session, seq, {
			assistantMessageID: step,
			finish: "stop",
			tokens: {
				input: 1,
				output: 2,
				reasoning: 0,
				cache: { read: 0, write: 0 },
			},
		});

	describe("OC-E29: one turn with two steps", () => {
		const S = "ses_d8ef9b136ffexn0UpcxzZ34hCl";
		const U = "msg_271064ed70017zMp5sQU2OPhAG";
		const A1 = "msg_27106502c001xTRZ4YbUJO3kbh";
		const A2 = "msg_271065987001P1OZjOfWJpFqLQ";

		test("yields one turn, one link per step, and matching request starts and ends", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E29"));

			const first = stepOf(S, A1, [S, U]);
			const second = stepOf(S, A2, [S, U]);
			expect(sequence()).toEqual([
				`turn_started ${S} ${U}`,
				...first.started,
				...first.ended(),
				...second.started,
				...second.ended(),
				`turn_ended ${S} ${U} completed`,
			]);
			const ended = executionItems().filter(
				(item) => item.observation === "step_ended",
			);
			expect(ended).toEqual([
				expect.objectContaining({
					assistant_message_id: A1,
					model: MODEL,
					started: 1797192568880,
					finish: "tool-calls",
					tokens: {
						input: 4273,
						output: 48,
						reasoning: 0,
						cache: { read: 768, write: 0 },
					},
				}),
				expect.objectContaining({
					assistant_message_id: A2,
					model: MODEL,
					started: 1797192571274,
					finish: "stop",
					tokens: {
						input: 112,
						output: 20,
						reasoning: 54,
						cache: { read: 4992, write: 0 },
					},
				}),
			]);
			const stepStartCalls = hookCalls.filter((call) =>
				items(call).some((item) => item.observation === "step_started"),
			);
			expect(stepStartCalls).toHaveLength(2);
		});

		test("a sequence cut before execution.succeeded stores no turn end", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E29").slice(0, -1));

			expect(sequence()).toContain(`turn_started ${S} ${U}`);
			expect(
				executionItems().filter((item) => item.observation === "turn_ended"),
			).toEqual([]);
		});
	});

	describe("OC-E18: background subagent", () => {
		const P = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
		const C = "ses_d8ef8002dffexERRuE2b6CdcDz";
		const U = "msg_27107f4360018AimcfpYM67krP";
		const parentSteps = [
			"msg_27107f587001tEg2OxfcyAwLa7",
			"msg_27107fff1001WgjEFPBFeZPOpz",
			"msg_271081c10001sSW3Nrl1DnuPLj",
		];
		const childSteps = [
			"msg_27107ffe20014F4rgviugREEfX",
			"msg_27108087a001XOU3kBkzW4WDoC",
			"msg_271081391001HO7JIIF3y8lBkb",
		];

		test("one root turn spans both parent executions, every parent and child step links to it, and child items carry the child agent id", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E18"));

			const all = executionItems();
			const turnFacts = all.filter((item) =>
				String(item.observation).startsWith("turn_"),
			);
			expect(turnFacts.map(describeItem)).toEqual([
				`turn_started ${P} ${U}`,
				`turn_ended ${P} ${U} completed`,
			]);
			const lastParentEnd = all.findIndex(
				(item) =>
					item.observation === "step_ended" &&
					item.assistant_message_id === parentSteps[2],
			);
			const turnEnd = all.findIndex(
				(item) => item.observation === "turn_ended",
			);
			expect(lastParentEnd).toBeGreaterThan(-1);
			expect(turnEnd).toBeGreaterThan(lastParentEnd);

			const linkedSteps = new Set(
				all
					.filter((item) => item.observation === "request_turn_linked")
					.map((item) => {
						expect(item.turn).toEqual({
							session_id: P,
							first_user_message_id: U,
						});
						return `${item.session_id} ${item.assistant_message_id}`;
					}),
			);
			expect([...linkedSteps].sort()).toEqual(
				[
					...parentSteps.map((step) => `${P} ${step}`),
					...childSteps.map((step) => `${C} ${step}`),
				].sort(),
			);
			for (const observation of ["step_started", "step_ended"]) {
				expect(
					all
						.filter((item) => item.observation === observation)
						.map((item) => item.assistant_message_id)
						.sort(),
				).toEqual([...parentSteps, ...childSteps].sort());
			}

			for (const item of all) {
				if (item.session_id === C) {
					expect(item.agent_id).toBe(C);
				} else {
					expect(item.session_id).toBe(P);
					expect(item).not.toHaveProperty("agent_id");
				}
			}
		});

		test("without the idle background report the turn ends at the first parent execution end", async () => {
			const plugin = await setupPlugin(repo);
			await replay(
				plugin,
				fixture("OC-E18").filter(
					(record) =>
						!("hook" in record && record.hook === "experimental.idle"),
				),
			);

			const turnEnds = executionItems().filter(
				(item) => item.observation === "turn_ended",
			);
			expect(turnEnds).toHaveLength(1);
			const continuationStep = executionItems().find(
				(item) =>
					item.observation === "step_started" &&
					item.assistant_message_id === parentSteps[2],
			);
			expect(executionItems().indexOf(turnEnds[0])).toBeLessThan(
				executionItems().indexOf(continuationStep as Item),
			);
		});
	});

	describe("OC-E21: interrupted steps", () => {
		const runs: Array<[string, string, string]> = [
			[
				"ses_d8ef43764ffeBY3L3e702TSQND",
				"msg_2710bc8b4001RNKlhr7Hp1Vr3j",
				"msg_2710bca0d0010ojsZgZQ7OUUD5",
			],
			[
				"ses_d8ef3fdc5ffeCxKzSZZE2JbIlS",
				"msg_2710c02550016Sye5MX5qQHlel",
				"msg_2710c03a6001q9sjYTGXZwkXxy",
			],
		];

		test("an aborted step and an interrupted execution end the request and the turn", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E21"));

			expect(sequence()).toEqual(
				runs.flatMap(([session, prompt, step]) => {
					const request = stepOf(session, step, [session, prompt]);
					return [
						`turn_started ${session} ${prompt}`,
						...request.started,
						...request.ended("step_failed"),
						`turn_ended ${session} ${prompt} interrupted`,
					];
				}),
			);
			for (const item of executionItems().filter(
				(entry) => entry.observation === "step_failed",
			)) {
				expect(item.error).toEqual({
					type: "aborted",
					message: "Step interrupted",
				});
				expect(item.model).toEqual(MODEL);
			}
		});
	});

	describe("manual compaction", () => {
		const compactionItems = () =>
			executionItems()
				.filter((item) =>
					String(item.observation).startsWith("compaction_request"),
				)
				.map(({ generated_at_unix_ms: _, ...rest }) => rest);

		function expectCompactionEnvelopes(
			session: string,
			input: string,
			model: Item,
			tokens: Item,
		) {
			expect(compactionItems()).toEqual([
				{
					type: "execution",
					session_id: session,
					observation: "compaction_request_started",
					input_id: input,
				},
				{
					type: "execution",
					session_id: session,
					observation: "compaction_request_ended",
					input_id: input,
					model,
					tokens,
				},
			]);
			expect(
				hookCalls
					.map((call) => items(call).map((item) => item.observation))
					.filter((observations) =>
						observations.some((observation) =>
							String(observation).startsWith("compaction"),
						),
					),
			).toEqual([
				["compaction_started", "compaction_request_started"],
				["compaction_ended", "compaction_request_ended"],
			]);
		}

		test("OC-E20: replay yields the two prompted turns and one unlinked compaction request between them", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E20"));

			const S = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
			const U1 = "msg_2711062a90017jMsSclVXsZdzK";
			const U2 = "msg_27110946a001gTACtQhNCKJoP1";
			const INPUT = "msg_2711085cb0010274HZULdS6Cfp";
			const first = stepOf(S, "msg_27110642c001WqhyxCTLanns8s", [S, U1]);
			const second = stepOf(S, "msg_271106c6c0012sE7TKm8KiAVs8", [S, U1]);
			const third = stepOf(S, "msg_271109487001dDAuw4xpp2kz7b", [S, U2]);
			expect(sequence()).toEqual([
				`turn_started ${S} ${U1}`,
				...first.started,
				...first.ended(),
				...second.started,
				...second.ended(),
				`turn_ended ${S} ${U1} completed`,
				`compaction_request_started ${S} ${INPUT}`,
				`compaction_request_ended ${S} ${INPUT}`,
				`turn_started ${S} ${U2}`,
				...third.started,
				...third.ended(),
				`turn_ended ${S} ${U2} completed`,
			]);
			expectCompactionEnvelopes(
				S,
				INPUT,
				{ id: "big-pickle", providerID: "opencode" },
				{
					input: 5017,
					output: 200,
					reasoning: 0,
					cache: { read: 768, write: 0 },
				},
			);
		});

		test("OC-E27: replay yields the two prompted turns and one unlinked compaction request between them", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E27"));

			const S = "ses_d8eee791affeII3PGCAwHU2SMu";
			const U1 = "msg_2711186e8001h6R91W7d5WMy0y";
			const U2 = "msg_2711237f0001iWZLEktOqHebZ4";
			const INPUT = "msg_27111e7c5001iP94CS81INYj29";
			const first = stepOf(S, "msg_27111872a001JYDKFiSTn94Dnr", [S, U1]);
			const second = stepOf(S, "msg_2711192f2001eVvP5mJAyUxHWU", [S, U1]);
			const third = stepOf(S, "msg_271123800001S71CwP5meflGXg", [S, U2]);
			expect(sequence()).toEqual([
				`turn_started ${S} ${U1}`,
				...first.started,
				...first.ended(),
				...second.started,
				...second.ended(),
				`turn_ended ${S} ${U1} completed`,
				`compaction_request_started ${S} ${INPUT}`,
				`compaction_request_ended ${S} ${INPUT}`,
				`turn_started ${S} ${U2}`,
				...third.started,
				...third.ended("step_failed"),
				`turn_ended ${S} ${U2} interrupted`,
			]);
			expectCompactionEnvelopes(
				S,
				INPUT,
				{ id: "deepseek-v4.1-flash-free", providerID: "opencode" },
				{
					input: 672,
					output: 118,
					reasoning: 0,
					cache: { read: 5120, write: 0 },
				},
			);
		});

		test("a compaction execution starts no turn and leaves a pending prompt for the next execution", async () => {
			const plugin = await setupPlugin(repo);
			const S = "ses_c";
			await plugin.prompt({ sessionID: S, messageID: "msg_u" });
			await plugin.hook("compaction")({ sessionID: S });
			await plugin.emit(bus("session.execution.started", S, 2));
			expect(sequence()).toEqual([]);
			await plugin.emit(bus("session.execution.succeeded", S, 3));
			await plugin.emit(bus("session.execution.started", S, 4));

			expect(sequence()).toEqual([`turn_started ${S} msg_u`]);
		});

		const S = "ses_cq";
		const started = (seq: number, data: Record<string, unknown> = {}) =>
			bus("session.compaction.started", S, seq, {
				reason: "manual",
				inputID: "msg_in",
				...data,
			});
		const ended = (seq: number, data: Record<string, unknown> = {}) =>
			bus("session.compaction.ended", S, seq, {
				reason: "manual",
				model: { id: "m", providerID: "p" },
				tokens: { input: 7, output: 3 },
				...data,
			});

		test("a compaction.ended without a seen compaction.started sends no request item", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(ended(1));
			await plugin.emit(started(2, { inputID: undefined }));
			await plugin.emit(ended(3));

			expect(compactionItems()).toEqual([]);
		});

		test("an interrupted compaction sends no request end, and a later end stays unpaired", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.hook("compaction")({ sessionID: S });
			await plugin.emit(bus("session.execution.started", S, 1));
			await plugin.emit(started(2));
			await plugin.emit(
				bus("session.execution.interrupted", S, 3, { reason: "user" }),
			);
			await plugin.emit(ended(4));

			expect(sequence()).toEqual([`compaction_request_started ${S} msg_in`]);
		});

		test("a compaction during an active turn links its start and end to the active turn", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u" });
			await plugin.emit(bus("session.execution.started", S, 1));
			await plugin.emit(started(2));
			await plugin.emit(ended(3));
			await plugin.emit(bus("session.execution.succeeded", S, 4));

			expect(sequence()).toEqual([
				`turn_started ${S} msg_u`,
				`compaction_request_started ${S} msg_in`,
				`link ${S} msg_in -> ${S} msg_u`,
				`compaction_request_ended ${S} msg_in`,
				`link ${S} msg_in -> ${S} msg_u`,
				`turn_ended ${S} msg_u completed`,
			]);
		});
	});

	describe("steering, replay, and missing terminal events", () => {
		const S = "ses_s";

		test("a prompt delivered during a running execution starts no turn", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u1" });
			await plugin.emit(bus("session.execution.started", S, 2));
			await plugin.prompt({ sessionID: S, messageID: "msg_u2" });
			await plugin.emit(stepStarted(S, 3, "msg_a"));
			await plugin.emit(stepEnded(S, 4, "msg_a"));
			await plugin.emit(bus("session.execution.succeeded", S, 5));
			await plugin.emit(bus("session.execution.started", S, 6));
			await plugin.emit(stepStarted(S, 7, "msg_b"));

			const request = stepOf(S, "msg_a", [S, "msg_u1"]);
			expect(sequence()).toEqual([
				`turn_started ${S} msg_u1`,
				...request.started,
				...request.ended(),
				`turn_ended ${S} msg_u1 completed`,
				`step_started ${S} msg_b`,
			]);
		});

		test("a second prompt before the execution starts keeps the first prompt as the turn anchor", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u1" });
			await plugin.prompt({ sessionID: S, messageID: "msg_u2" });
			await plugin.emit(bus("session.execution.started", S, 2));

			expect(sequence()).toEqual([`turn_started ${S} msg_u1`]);
		});

		test("a new prompt replaces an open turn without a synthetic end", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u1" });
			await plugin.emit(bus("session.execution.started", S, 2));
			await plugin.hook("experimental.idle")({
				sessionID: S,
				background: [{ kind: "subagent", childSessionID: "ses_child" }],
			});
			await plugin.emit(bus("session.execution.succeeded", S, 3));
			await plugin.prompt({ sessionID: S, messageID: "msg_u2" });
			await plugin.emit(bus("session.execution.started", S, 4));
			await plugin.emit(bus("session.execution.succeeded", S, 5));

			expect(sequence()).toEqual([
				`turn_started ${S} msg_u1`,
				`turn_started ${S} msg_u2`,
				`turn_ended ${S} msg_u2 completed`,
			]);
		});

		test("a redelivered or lower-seq execution or step event changes no state and emits nothing", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u1" });
			await plugin.emit(bus("session.execution.started", S, 10));
			await plugin.emit(stepStarted(S, 11, "msg_a"));
			await plugin.emit(stepEnded(S, 12, "msg_a"));
			const before = sequence();

			await plugin.emit(bus("session.execution.started", S, 10));
			await plugin.emit(stepStarted(S, 11, "msg_a"));
			await plugin.emit(stepEnded(S, 12, "msg_a"));
			await plugin.emit(bus("session.execution.succeeded", S, 12));
			await plugin.emit(
				bus("session.execution.interrupted", S, 9, { reason: "user" }),
			);

			expect(sequence()).toEqual(before);

			await plugin.emit(stepStarted(S, 13, "msg_b"));
			await plugin.emit(bus("session.execution.succeeded", S, 14));
			expect(sequence().slice(before.length)).toEqual([
				...stepOf(S, "msg_b", [S, "msg_u1"]).started,
				`turn_ended ${S} msg_u1 completed`,
			]);
		});

		test("durable seq high-water marks are tracked per session", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: "ses_1", messageID: "msg_u1" });
			await plugin.prompt({ sessionID: "ses_2", messageID: "msg_u2" });
			await plugin.emit(bus("session.execution.started", "ses_1", 50));
			await plugin.emit(bus("session.execution.started", "ses_2", 2));

			expect(sequence()).toEqual([
				"turn_started ses_1 msg_u1",
				"turn_started ses_2 msg_u2",
			]);
		});

		test("a step without a terminal event stores no request end", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u1" });
			await plugin.emit(bus("session.execution.started", S, 2));
			await plugin.emit(stepStarted(S, 3, "msg_a"));
			await plugin.emit(bus("session.execution.interrupted", S, 4));

			expect(sequence()).toEqual([
				`turn_started ${S} msg_u1`,
				...stepOf(S, "msg_a", [S, "msg_u1"]).started,
				`turn_ended ${S} msg_u1 interrupted`,
			]);
		});

		test("an interrupt ends the turn even while background work is pending", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.prompt({ sessionID: S, messageID: "msg_u1" });
			await plugin.emit(bus("session.execution.started", S, 2));
			await plugin.hook("experimental.idle")({
				sessionID: S,
				background: [{ kind: "subagent", childSessionID: "ses_child" }],
			});
			await plugin.emit(bus("session.execution.succeeded", S, 3));
			expect(sequence()).toEqual([`turn_started ${S} msg_u1`]);

			await plugin.emit(bus("session.execution.started", S, 4));
			await plugin.emit(bus("session.execution.interrupted", S, 5));

			expect(sequence()).toEqual([
				`turn_started ${S} msg_u1`,
				`turn_ended ${S} msg_u1 interrupted`,
			]);
		});

		test("a step outside any turn is stored without a link", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(bus("session.execution.started", S, 2));
			await plugin.emit(stepStarted(S, 3, "msg_a"));
			await plugin.emit(stepEnded(S, 4, "msg_a"));
			await plugin.emit(bus("session.execution.succeeded", S, 5));

			expect(sequence()).toEqual([
				`step_started ${S} msg_a`,
				`step_ended ${S} msg_a`,
			]);
		});

		test("a step end keeps native null tokens and a non-aborted failure", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(stepStarted(S, 2, "msg_a"));
			await plugin.emit(
				bus("session.step.failed", S, 3, {
					assistantMessageID: "msg_a",
					tokens: null,
					error: { type: "api", message: "429" },
				}),
			);

			const failed = executionItems().find(
				(item) => item.observation === "step_failed",
			);
			expect(failed).toMatchObject({
				assistant_message_id: "msg_a",
				model: MODEL,
				started: 1_002,
				tokens: null,
				error: { type: "api", message: "429" },
			});
			expect(failed).not.toHaveProperty("finish");
		});

		test("a child known only from session.created writes unlinked requests with its agent id", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(
				bus("session.created", "ses_child", 0, {
					parentID: "ses_parent",
					agent: "general",
				}),
			);
			await plugin.prompt({ sessionID: "ses_child", messageID: "msg_cp" });
			await plugin.emit(bus("session.execution.started", "ses_child", 2));
			await plugin.emit(stepStarted("ses_child", 3, "msg_c"));
			await plugin.emit(bus("session.execution.succeeded", "ses_child", 4));

			expect(executionItems()).toEqual([
				expect.objectContaining({
					observation: "step_started",
					session_id: "ses_child",
					agent_id: "ses_child",
				}),
			]);
		});
	});

	describe("part metadata", () => {
		const P = "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ";
		const C = "ses_d8ef8002dffexERRuE2b6CdcDz";
		const CHILD_PROMPT = "msg_27107ffd5002tTQz30FqQBnErG";
		const PARENT_STEP = "msg_271081c10001sSW3Nrl1DnuPLj";
		const CHILD_STEP = "msg_271081391001HO7JIIF3y8lBkb";
		const PATCH =
			"Index: a.txt\n===================================================================\n--- a.txt\n+++ a.txt\n@@ -1,1 +1,1 @@\n-hello\n+bye\n";

		function partItems(): Item[] {
			return hookCalls
				.filter((call) => call.subcommand === "conversation-trace")
				.flatMap((call) =>
					items(call).filter((item) => item.type === "message.part"),
				);
		}

		function metadataOf(item: Item) {
			return {
				tool_call_id: item.tool_call_id,
				agent_id: item.agent_id,
				agent_type: item.agent_type,
			};
		}

		const NO_METADATA = {
			tool_call_id: undefined,
			agent_id: undefined,
			agent_type: undefined,
		};

		const content = (
			type: "session.text.ended" | "session.reasoning.ended",
			session: string,
			step: string,
			text: string,
		) =>
			bus(type, session, undefined, {
				assistantMessageID: step,
				text,
				ordinal: 0,
			});

		const editAfter = (session: string, step: string, callId: string) => ({
			tool: "edit",
			sessionID: session,
			messageID: step,
			id: callId,
			status: "completed",
			result: { metadata: { files: [{ file: "a.txt", patch: PATCH }] } },
		});

		const questionAfter = (session: string, step: string, callId: string) => ({
			tool: "question",
			sessionID: session,
			messageID: step,
			id: callId,
			status: "completed",
			input: { questions: [{ question: "Pick?" }] },
			result: { metadata: { answers: [["a"]] } },
		});

		test("OC-E18: child text and reasoning parts carry the child id and agent type; root parts and the early child prompt part carry none", async () => {
			const plugin = await setupPlugin(repo);
			const withPromptText = fixture("OC-E18").map((record) =>
				"hook" in record && record.hook === "prompt"
					? {
							...record,
							payload: {
								...(record.payload as Item),
								prompt: { text: "prompt text" },
							},
						}
					: record,
			);
			await replay(plugin, withPromptText);
			await plugin.emit(
				content("session.text.ended", C, CHILD_STEP, "child text"),
			);
			await plugin.emit(
				content("session.reasoning.ended", C, CHILD_STEP, "child thought"),
			);
			await plugin.emit(
				content("session.text.ended", P, PARENT_STEP, "root text"),
			);

			const parts = partItems();
			expect(
				parts.map((item) => [item.session_id, item.text, metadataOf(item)]),
			).toEqual([
				[P, "prompt text", NO_METADATA],
				[C, "prompt text", NO_METADATA],
				[
					C,
					"child text",
					{ tool_call_id: undefined, agent_id: C, agent_type: "general" },
				],
				[
					C,
					"child thought",
					{ tool_call_id: undefined, agent_id: C, agent_type: "general" },
				],
				[P, "root text", NO_METADATA],
			]);
			expect(parts[1].message_id).toBe(CHILD_PROMPT);
		});

		test("question and patch parts carry the native tool call id, and only a child session adds its agent", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(
				bus("session.created", "ses_child", 0, {
					parentID: "ses_parent",
					agent: "explore",
				}),
			);
			hookCalls = [];

			await plugin.after(editAfter("ses_parent", "msg_p", "call_patch_p"));
			await plugin.after(questionAfter("ses_parent", "msg_p", "call_q_p"));
			await plugin.after(editAfter("ses_child", "msg_c", "call_patch_c"));
			await plugin.after(questionAfter("ses_child", "msg_c", "call_q_c"));

			expect(
				partItems().map((item) => [item.part_type, metadataOf(item)]),
			).toEqual([
				["patch", { ...NO_METADATA, tool_call_id: "call_patch_p" }],
				["question", { ...NO_METADATA, tool_call_id: "call_q_p" }],
				[
					"patch",
					{
						tool_call_id: "call_patch_c",
						agent_id: "ses_child",
						agent_type: "explore",
					},
				],
				[
					"question",
					{
						tool_call_id: "call_q_c",
						agent_id: "ses_child",
						agent_type: "explore",
					},
				],
			]);
		});

		test("the subagent tool agent is kept when session.created later names another agent", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.after({
				tool: "subagent",
				sessionID: "ses_parent",
				messageID: "msg_p",
				id: "call_sub",
				input: { agent: "general" },
				status: "completed",
				result: { output: { sessionID: "ses_child" } },
			});
			await plugin.emit(
				bus("session.created", "ses_child", 0, {
					parentID: "ses_parent",
					agent: "explore",
				}),
			);
			hookCalls = [];

			await plugin.emit(
				content("session.text.ended", "ses_child", "msg_c", "child text"),
			);

			expect(partItems().map(metadataOf)).toEqual([
				{
					tool_call_id: undefined,
					agent_id: "ses_child",
					agent_type: "general",
				},
			]);
		});

		test("a child known without any agent name carries its id and no agent type", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.after({
				tool: "subagent",
				sessionID: "ses_parent",
				messageID: "msg_p",
				id: "call_sub",
				status: "completed",
				result: { output: { sessionID: "ses_child" } },
			});
			hookCalls = [];

			await plugin.emit(
				content("session.text.ended", "ses_child", "msg_c", "child text"),
			);

			const [part] = partItems();
			expect(metadataOf(part)).toEqual({
				tool_call_id: undefined,
				agent_id: "ses_child",
				agent_type: undefined,
			});
			expect(part).not.toHaveProperty("agent_type");
		});
	});

	describe("bounded correlation state", () => {
		const OVERFLOW = 4_097;

		test("the in-flight step map evicts its oldest entry first", async () => {
			const plugin = await setupPlugin(repo);
			const S = "ses_b";
			await plugin.prompt({ sessionID: S, messageID: "msg_u" });
			await plugin.emit(bus("session.execution.started", S, 1));
			await Promise.all(
				Array.from({ length: OVERFLOW }, (_, index) =>
					plugin.emit(stepStarted(S, 2 + index, `msg_${index}`)),
				),
			);
			hookCalls = [];

			await plugin.emit(stepEnded(S, 10_000, "msg_0"));
			await plugin.emit(stepEnded(S, 10_001, "msg_1"));

			const [evicted, kept] = executionItems().filter(
				(item) => item.observation === "step_ended",
			);
			expect(evicted).not.toHaveProperty("model");
			expect(evicted).not.toHaveProperty("started");
			expect(kept).toMatchObject({ model: MODEL, started: 1_003 });
			expect(sequence()).toEqual([
				`step_ended ${S} msg_0`,
				`step_ended ${S} msg_1`,
				`link ${S} msg_1 -> ${S} msg_u`,
			]);
		});

		test("the session state map evicts its oldest session first", async () => {
			const plugin = await setupPlugin(repo);
			for (let index = 0; index < OVERFLOW; index++) {
				await plugin.prompt({
					sessionID: `ses_${index}`,
					messageID: `msg_${index}`,
				});
			}

			await plugin.emit(bus("session.execution.started", "ses_1", 2));
			await plugin.emit(bus("session.execution.started", "ses_0", 2));

			expect(sequence()).toEqual(["turn_started ses_1 msg_1"]);
		});

		test("the child session map evicts its oldest child first", async () => {
			const plugin = await setupPlugin(repo);
			const P = "ses_p";
			await plugin.prompt({ sessionID: P, messageID: "msg_u" });
			await plugin.emit(bus("session.execution.started", P, 2));
			for (let index = 0; index < OVERFLOW; index++) {
				await plugin.after({
					tool: "subagent",
					sessionID: P,
					messageID: "msg_parent",
					id: `call_${index}`,
					status: "completed",
					result: { output: { sessionID: `ses_child_${index}` } },
				});
			}
			hookCalls = [];

			await plugin.emit(stepStarted("ses_child_0", 2, "msg_c0"));
			await plugin.emit(stepStarted("ses_child_1", 2, "msg_c1"));

			expect(sequence()).toEqual([
				"step_started ses_child_0 msg_c0",
				"step_started ses_child_1 msg_c1",
				`link ses_child_1 msg_c1 -> ${P} msg_u`,
			]);
			expect(executionItems()[0]).not.toHaveProperty("agent_id");
			expect(executionItems()[1]).toMatchObject({ agent_id: "ses_child_1" });
		});

		test("the ignored title step map evicts its oldest step first", async () => {
			const plugin = await setupPlugin(repo);
			const S = "ses_t";
			await Promise.all(
				Array.from({ length: OVERFLOW }, (_, index) =>
					plugin.emit(
						bus("session.step.started", S, 1 + index, {
							assistantMessageID: `msg_${index}`,
							agent: "title",
						}),
					),
				),
			);

			await plugin.emit(stepEnded(S, 10_000, "msg_0"));
			await plugin.emit(stepEnded(S, 10_001, "msg_1"));

			expect(sequence()).toEqual([`step_ended ${S} msg_0`]);
		});
	});

	describe("lifecycle observations", () => {
		function lifecycleCalls(): HookCall[] {
			return hookCalls.filter((call) =>
				items(call).some((item) => item.type === "lifecycle"),
			);
		}

		function lifecycleItems(): Item[] {
			return lifecycleCalls()
				.flatMap(items)
				.filter((item) => item.type === "lifecycle");
		}

		function eventLifecycleItems(): Item[] {
			return lifecycleItems().filter(
				(item) => item.observation !== "session_usage_reported",
			);
		}

		function withoutTime(item: Item): Item {
			const { generated_at_unix_ms: _, ...rest } = item;
			return rest;
		}

		test("OC-E20: the model switch and the manual compaction each send one lifecycle item, without compaction text, model, or tokens", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E20"));

			const S = "ses_d8eef9d63ffeDHpBrz3NL7olXe";
			for (const call of lifecycleCalls()) {
				expect(call.mode).toBe("sync");
				expect(call.payload.tool_name).toBe("opencode");
				expect(
					items(call).filter((item) => item.type === "lifecycle"),
				).toHaveLength(1);
			}
			expect(eventLifecycleItems().map(withoutTime)).toEqual([
				{
					type: "lifecycle",
					session_id: S,
					observation: "model_changed",
					model: { id: "big-pickle", providerID: "opencode" },
					previous: { id: "deepseek-v4.1-flash-free", providerID: "opencode" },
				},
				{
					type: "lifecycle",
					session_id: S,
					observation: "compaction_started",
					reason: "manual",
				},
				{
					type: "lifecycle",
					session_id: S,
					observation: "compaction_ended",
					reason: "manual",
				},
			]);
			const sent = JSON.stringify(eventLifecycleItems());
			expect(sent).not.toContain("KIWI");
			expect(sent).not.toContain("5017");
			expect(sent).not.toContain("msg_2711085cb0010274HZULdS6Cfp");
		});

		test("OC-E27: a root session.created sends nothing; the compaction sends a start and an end", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E27"));

			expect(
				eventLifecycleItems().map((item) => [item.observation, item.reason]),
			).toEqual([
				["compaction_started", "manual"],
				["compaction_ended", "manual"],
			]);
		});

		test("OC-E18: a child session.created sends one subagent_started on the parent session with the child id and agent", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E18"));

			expect(lifecycleItems().map(withoutTime)).toEqual([
				{
					type: "lifecycle",
					session_id: "ses_d8ef80bd6ffeQM1E4MBv7Fe7bZ",
					agent_id: "ses_d8ef8002dffexERRuE2b6CdcDz",
					observation: "subagent_started",
					agent_type: "general",
				},
			]);
		});

		test("OC-E23: a model selection sends the selected and previous models", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E23"));

			expect(lifecycleItems().map(withoutTime)).toEqual([
				{
					type: "lifecycle",
					session_id: "ses_d8ef7520bffeyhLb13uSYQEA5H",
					observation: "model_changed",
					model: { id: "deepseek-v4.1-flash-free", providerID: "opencode" },
					previous: { id: "big-pickle", providerID: "opencode" },
				},
			]);
		});

		test("OC-E28: every permission request is sent, and only the rejected one is denied", async () => {
			const plugin = await setupPlugin(repo);
			await replay(plugin, fixture("OC-E28"));

			const rejected = {
				type: "lifecycle",
				session_id: "ses_d8ef6c6c7ffeh0eq9cheC4ti0i",
				action: "edit",
				tool_call_id: "call_adb94838dffe4f3590f3a47f",
			};
			const allowed = {
				type: "lifecycle",
				session_id: "ses_d8ef6b15bffeReq8VRH6RUwljX",
				action: "edit",
				tool_call_id: "call_fdd51f584883494da2509735",
			};
			expect(lifecycleItems().map(withoutTime)).toEqual([
				{ ...rejected, observation: "permission_requested" },
				{ ...rejected, observation: "permission_denied" },
				{ ...allowed, observation: "permission_requested" },
			]);
		});

		test("an unmatched or repeated reject reply sends nothing", async () => {
			const plugin = await setupPlugin(repo);
			const S = "ses_perm";
			await plugin.emit({
				type: "permission.replied",
				data: { sessionID: S, requestID: "per_unknown", reply: "reject" },
			});
			await plugin.emit({
				type: "permission.asked",
				data: { id: "per_1", sessionID: S, action: "bash" },
			});
			for (let index = 0; index < 2; index++) {
				await plugin.emit({
					type: "permission.replied",
					data: { sessionID: S, requestID: "per_1", reply: "reject" },
				});
			}

			expect(lifecycleItems().map(withoutTime)).toEqual([
				{
					type: "lifecycle",
					session_id: S,
					observation: "permission_requested",
					action: "bash",
				},
				{
					type: "lifecycle",
					session_id: S,
					observation: "permission_denied",
					action: "bash",
				},
			]);
		});

		test("a redelivered or lower-seq lifecycle event sends nothing", async () => {
			const plugin = await setupPlugin(repo);
			const S = "ses_l";
			const created = bus("session.created", "ses_lc", 0, {
				parentID: S,
				agent: "general",
			});
			await plugin.emit(created);
			await plugin.emit(bus("session.execution.started", "ses_lc", 1));
			await plugin.emit(created);
			const compaction = bus("session.compaction.started", S, 5, {
				reason: "manual",
				inputID: "msg_in",
			});
			await plugin.emit(compaction);
			await plugin.emit(compaction);
			await plugin.emit(
				bus("session.compaction.started", S, 4, {
					reason: "manual",
					inputID: "msg_other",
				}),
			);
			await plugin.emit(
				bus("session.model.selected", S, 4, {
					model: MODEL,
					previous: MODEL,
				}),
			);
			await plugin.emit(
				bus("session.compaction.ended", S, 3, { reason: "manual" }),
			);

			expect(lifecycleItems().map((item) => item.observation)).toEqual([
				"subagent_started",
				"compaction_started",
			]);
			expect(
				executionItems().map((item) => [item.observation, item.input_id]),
			).toEqual([["compaction_request_started", "msg_in"]]);
		});

		test("lifecycle items of a known child session carry the child agent id", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(
				bus("session.created", "ses_kid", 0, {
					parentID: "ses_dad",
					agent: "explore",
				}),
			);
			await plugin.emit(
				bus("session.compaction.started", "ses_kid", 1, { reason: "auto" }),
			);
			await plugin.emit({
				type: "permission.asked",
				data: {
					id: "per_kid",
					sessionID: "ses_kid",
					action: "edit",
					source: { messageID: "msg_k", id: "call_k" },
				},
			});

			expect(
				lifecycleItems().map((item) => [
					item.observation,
					item.session_id,
					item.agent_id,
				]),
			).toEqual([
				["subagent_started", "ses_dad", "ses_kid"],
				["compaction_started", "ses_kid", "ses_kid"],
				["permission_requested", "ses_kid", "ses_kid"],
			]);
		});

		test("lifecycle events add no execution item", async () => {
			const plugin = await setupPlugin(repo);
			for (const name of ["OC-E23", "OC-E28"]) {
				await replay(plugin, fixture(name));
			}

			expect(executionItems()).toEqual([]);
		});

		function usageItems(): Item[] {
			return lifecycleItems().filter(
				(item) => item.observation === "session_usage_reported",
			);
		}

		function nativeTokens(counters: [number, number, number, number, number]) {
			const [input, output, reasoning, read, write] = counters;
			return { input, output, reasoning, cache: { read, write } };
		}

		function withoutUsage(records: FixtureRecord[]): FixtureRecord[] {
			return records.filter(
				(record) =>
					!("event" in record) || record.event.type !== "session.usage.updated",
			);
		}

		const usageFixtures: Array<
			[string, string, Array<[number, number, number, number, number]>]
		> = [
			[
				"OC-E20",
				"ses_d8eef9d63ffeDHpBrz3NL7olXe",
				[
					[4283, 65, 25, 768, 0],
					[4384, 74, 209, 1152, 0],
					[4588, 107, 209, 6144, 0],
					[9605, 307, 209, 6912, 0],
					[9887, 311, 209, 11904, 0],
				],
			],
			[
				"OC-E27",
				"ses_d8eee791affeII3PGCAwHU2SMu",
				[
					[92, 7, 0, 384, 0],
					[4365, 49, 114, 1152, 0],
					[4585, 61, 114, 6144, 0],
					[5257, 179, 114, 11264, 0],
					[5474, 227, 226, 16256, 0],
				],
			],
		];

		for (const [name, session, snapshots] of usageFixtures) {
			test(`${name}: every session.usage.updated sends one usage item alone, with the native cumulative tokens and no cost`, async () => {
				const plugin = await setupPlugin(repo);
				await replay(plugin, fixture(name));

				const usageCalls = hookCalls.filter((call) =>
					items(call).some(
						(item) => item.observation === "session_usage_reported",
					),
				);
				for (const call of usageCalls) {
					expect(call.mode).toBe("sync");
					expect(call.payload.tool_name).toBe("opencode");
					expect(items(call)).toHaveLength(1);
				}
				expect(usageItems().map(withoutTime)).toEqual(
					snapshots.map((counters) => ({
						type: "lifecycle",
						session_id: session,
						observation: "session_usage_reported",
						tokens: nativeTokens(counters),
					})),
				);
			});

			test(`${name}: usage snapshots add no execution item and change no other item`, async () => {
				const strip = (item: Item) => withoutTime(item);
				const withUsage = await setupPlugin(repo);
				await replay(withUsage, fixture(name));
				const full = hookCalls
					.flatMap(items)
					.filter((item) => item.observation !== "session_usage_reported")
					.map(strip);

				hookCalls = [];
				const without = await setupPlugin(repo);
				await replay(without, withoutUsage(fixture(name)));

				expect(full).toEqual(hookCalls.flatMap(items).map(strip));
			});
		}

		test("a usage snapshot of a known child session carries the child agent id, and absent counters stay absent", async () => {
			const plugin = await setupPlugin(repo);
			await plugin.emit(
				bus("session.created", "ses_kid", 0, {
					parentID: "ses_dad",
					agent: "explore",
				}),
			);
			hookCalls = [];
			await plugin.emit({
				type: "session.usage.updated",
				data: { sessionID: "ses_kid", cost: 0, tokens: { input: 0 } },
			});

			expect(usageItems().map(withoutTime)).toEqual([
				{
					type: "lifecycle",
					session_id: "ses_kid",
					agent_id: "ses_kid",
					observation: "session_usage_reported",
					tokens: { input: 0 },
				},
			]);
		});

		test("a usage event without a session or a tokens object sends nothing", async () => {
			const plugin = await setupPlugin(repo);
			for (const data of [
				{ sessionID: "ses_u", cost: 0 },
				{ sessionID: "ses_u", tokens: null },
				{ sessionID: "", tokens: { input: 1 } },
				{ tokens: { input: 1 } },
			]) {
				await plugin.emit({ type: "session.usage.updated", data });
			}

			expect(hookCalls).toEqual([]);
		});

		test("a redelivered usage event, which has no durable seq, is sent again", async () => {
			const plugin = await setupPlugin(repo);
			const usage = {
				id: "evt_usage",
				type: "session.usage.updated",
				data: { sessionID: "ses_u", tokens: { input: 92, output: 7 } },
			};
			await plugin.emit(usage);
			await plugin.emit(usage);

			expect(usageItems().map((item) => item.tokens)).toEqual([
				{ input: 92, output: 7 },
				{ input: 92, output: 7 },
			]);
		});
		test("the permission request map evicts its oldest request first", async () => {
			const plugin = await setupPlugin(repo);
			const S = "ses_pb";
			await Promise.all(
				Array.from({ length: 4_097 }, (_, index) =>
					plugin.emit({
						type: "permission.asked",
						data: { id: `per_${index}`, sessionID: S, action: "edit" },
					}),
				),
			);
			hookCalls = [];

			for (const requestID of ["per_0", "per_1"]) {
				await plugin.emit({
					type: "permission.replied",
					data: { sessionID: S, requestID, reply: "reject" },
				});
			}

			expect(lifecycleItems().map((item) => item.observation)).toEqual([
				"permission_denied",
			]);
		});
	});
});
