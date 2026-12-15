import { beforeEach, describe, expect, mock, test } from "bun:test";

type SpawnCall = {
	command: string;
	args: string[];
	payload: Record<string, unknown>;
};

let spawnCalls: SpawnCall[] = [];
let mockResult: { status: number | null; error?: Error } = { status: 0 };

mock.module("node:child_process", () => ({
	spawn: () => {
		throw new Error("unexpected asynchronous spawn");
	},
	spawnSync: (command: string, args: string[], options: { input?: string }) => {
		spawnCalls.push({
			command,
			args,
			payload: options.input ? JSON.parse(options.input) : {},
		});
		if (mockResult.error) {
			return { status: null, stdout: "", stderr: "", error: mockResult.error };
		}
		return {
			status: mockResult.status,
			stdout: "",
			stderr: "",
			error: undefined,
		};
	},
}));

const { default: plugin } = await import(
	"./opencode-sce-mutation-scope-plugin.ts"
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

async function setupPlugin() {
	const hooks = new Map<string, Handler>();
	const events = eventStream();
	await plugin.setup({
		location: { directory: "/repo" },
		event: { subscribe: () => events.subscribe() },
		tool: {
			hook: (name: string, handler: Handler) => {
				hooks.set(name, handler);
			},
		},
	} as never);
	const handler = (name: string) => {
		const found = hooks.get(name);
		if (found === undefined) {
			throw new Error(`${name} was not registered`);
		}
		return found;
	};
	return {
		before: handler("execute.before"),
		after: handler("execute.after"),
		async emit(event: unknown) {
			events.push(event);
			await new Promise((resolve) => setTimeout(resolve, 0));
		},
	};
}

function stepStarted(
	sessionID: string,
	model?: { providerID?: string; id?: string },
	agent = "build",
) {
	return {
		type: "session.step.started",
		data: { sessionID, assistantMessageID: "msg_1", agent, model },
	};
}

beforeEach(() => {
	spawnCalls = [];
	mockResult = { status: 0 };
});

describe("SCE OpenCode mutation-scope plugin", () => {
	test("exports an OpenCode 2.x plugin definition", () => {
		expect(plugin.id).toBe("sce.mutation-scope");
		expect(typeof plugin.setup).toBe("function");
	});

	test("forwards a write execute.before as a fail-closed ToolExecuteBefore with the step model", async () => {
		const { before, emit } = await setupPlugin();
		await emit(
			stepStarted("ses_1", { providerID: "opencode", id: "big-pickle" }),
		);

		await before({ tool: "write", sessionID: "ses_1", id: "call_1" });

		expect(spawnCalls).toHaveLength(1);
		expect(spawnCalls[0].args).toEqual(["hooks", "opencode-mutation-scope"]);
		expect(spawnCalls[0].payload).toEqual({
			hook_event_name: "ToolExecuteBefore",
			session_id: "ses_1",
			call_id: "call_1",
			cwd: "/repo",
			tool_name: "write",
			model: "opencode/big-pickle",
		});
	});

	test("anchors the shell tool Start as a fail-closed ShellEnv", async () => {
		const { before } = await setupPlugin();

		await before({
			tool: "shell",
			sessionID: "ses_1",
			id: "call_2",
			input: { command: "touch a" },
		});

		expect(spawnCalls[0].payload).toEqual({
			hook_event_name: "ShellEnv",
			session_id: "ses_1",
			call_id: "call_2",
			cwd: "/repo",
			model: null,
		});
	});

	test("throws when the adapter exits non-zero on a Start", async () => {
		mockResult = { status: 1 };
		const { before } = await setupPlugin();

		expect(() =>
			before({ tool: "edit", sessionID: "ses_1", id: "call_1" }),
		).toThrow("SCE could not establish OpenCode mutation attribution");
	});

	test("fails closed when the sce CLI is missing", async () => {
		mockResult = {
			status: null,
			error: Object.assign(new Error("spawn sce ENOENT"), { code: "ENOENT" }),
		};
		const { before } = await setupPlugin();

		expect(() =>
			before({ tool: "shell", sessionID: "ses_1", id: "call_1" }),
		).toThrow("SCE could not establish OpenCode mutation attribution");
	});

	test("fails closed without invoking the adapter when the session or call id is missing", async () => {
		const { before } = await setupPlugin();

		for (const event of [
			{ tool: "shell", id: "call_1" },
			{ tool: "shell", sessionID: "", id: "call_1" },
			{ tool: "write", sessionID: "ses_1" },
			{ tool: "write", sessionID: "ses_1", id: "" },
		]) {
			expect(() => before(event)).toThrow(
				"SCE could not establish OpenCode mutation attribution",
			);
		}
		expect(spawnCalls).toHaveLength(0);
	});

	test("ignores untracked tools", async () => {
		const { before, after } = await setupPlugin();

		for (const tool of ["read", "bash", "subagent", "skill"]) {
			await before({ tool, sessionID: "ses_1", id: "call_1" });
			await after({
				tool,
				sessionID: "ses_1",
				id: "call_1",
				status: "completed",
			});
		}
		expect(spawnCalls).toHaveLength(0);
	});

	test("a completed execute.after forwards a best-effort Close with the adapter tool name", async () => {
		mockResult = { status: 1 };
		const { after } = await setupPlugin();

		expect(() =>
			after({
				tool: "shell",
				sessionID: "ses_1",
				id: "call_1",
				status: "completed",
			}),
		).not.toThrow();

		expect(spawnCalls[0].payload).toEqual({
			hook_event_name: "ToolExecuteAfter",
			session_id: "ses_1",
			call_id: "call_1",
			cwd: "/repo",
			tool_name: "bash",
		});
	});

	test("an errored execute.after forwards a best-effort ToolError", async () => {
		const { after } = await setupPlugin();

		await after({
			tool: "edit",
			sessionID: "ses_1",
			id: "call_3",
			status: "error",
		});

		expect(spawnCalls[0].payload).toEqual({
			hook_event_name: "ToolError",
			session_id: "ses_1",
			call_id: "call_3",
			cwd: "/repo",
			tool_name: "edit",
		});
	});

	test("a later step without a valid model clears the cached session model", async () => {
		const { before, emit } = await setupPlugin();
		await emit(
			stepStarted("ses_1", { providerID: "opencode", id: "big-pickle" }),
		);
		await emit(stepStarted("ses_1", { providerID: "opencode" }));

		await before({ tool: "write", sessionID: "ses_1", id: "call_1" });

		expect(spawnCalls[0].payload.model).toBeNull();
	});

	test("the title agent's step model is not observed", async () => {
		const { before, emit } = await setupPlugin();
		await emit(
			stepStarted("ses_1", { providerID: "opencode", id: "small" }, "title"),
		);

		await before({ tool: "write", sessionID: "ses_1", id: "call_1" });

		expect(spawnCalls[0].payload.model).toBeNull();
	});
});
