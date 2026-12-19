import { beforeEach, describe, expect, mock, spyOn, test } from "bun:test";

type SpawnCall = {
	command: string;
	args: string[];
	cwd?: string;
	input?: string;
};

let spawnCalls: SpawnCall[] = [];
let mockSpawnSyncResult: {
	status: number;
	stdout: string;
	error?: Error;
} | null = null;

mock.module("node:child_process", () => ({
	spawn: () => {
		throw new Error("unexpected asynchronous spawn");
	},
	spawnSync: (
		command: string,
		args: string[],
		options: { cwd?: string; input?: string },
	) => {
		spawnCalls.push({ command, args, cwd: options.cwd, input: options.input });

		if (mockSpawnSyncResult === null) {
			return {
				status: 1,
				stdout: "",
				stderr: "no mock result set",
				error: new Error("No mock result"),
			};
		}

		if (mockSpawnSyncResult.error) {
			return {
				status: null,
				stdout: "",
				stderr: "",
				error: Object.assign(mockSpawnSyncResult.error, { code: "ENOENT" }),
			};
		}

		return {
			status: mockSpawnSyncResult.status,
			stdout: mockSpawnSyncResult.stdout,
			stderr: "",
			error: undefined,
		};
	},
}));

const { default: plugin } = await import("./opencode-bash-policy-plugin.ts");

type Handler = (event: unknown) => unknown;

async function setupPlugin(directory = "/repo") {
	const hooks = new Map<string, Handler>();
	await plugin.setup({
		location: { directory },
		tool: {
			hook: (name: string, handler: Handler) => {
				hooks.set(name, handler);
			},
		},
	} as never);
	const before = hooks.get("execute.before");
	if (before === undefined) {
		throw new Error("execute.before was not registered");
	}
	return before;
}

function shellEvent(input: unknown) {
	return { tool: "shell", sessionID: "ses_1", id: "call_1", input };
}

function policyResult(decision: string, reason: string | null = null) {
	return JSON.stringify({
		status: "ok",
		decision,
		command: "git push --force",
		normalized_argv: ["git", "push", "--force"],
		reason,
		policy_id: reason === null ? null : "lab-policy",
	});
}

beforeEach(() => {
	spawnCalls = [];
	mockSpawnSyncResult = null;
});

describe("SCE OpenCode bash-policy plugin", () => {
	test("exports an OpenCode 2.x plugin definition", () => {
		expect(plugin.id).toBe("sce.bash-policy");
		expect(typeof plugin.setup).toBe("function");
	});

	test("ignores non-shell tools", async () => {
		const before = await setupPlugin();
		await before({ tool: "bash", input: { command: "rm -rf /" } });
		await before({ tool: "read", input: { path: "a.txt" } });
		expect(spawnCalls).toHaveLength(0);
	});

	test("ignores shell events without a usable command", async () => {
		const before = await setupPlugin();
		for (const input of [
			undefined,
			null,
			{},
			{ command: 42 },
			{ command: "" },
		]) {
			await before(shellEvent(input));
		}
		expect(spawnCalls).toHaveLength(0);
	});

	test("allows the command when the policy decision is allow", async () => {
		mockSpawnSyncResult = { status: 0, stdout: policyResult("allow") };
		const before = await setupPlugin();
		await expect(
			Promise.resolve(before(shellEvent({ command: "git status" }))),
		).resolves.toBeUndefined();
		expect(spawnCalls).toHaveLength(1);
	});

	test("warns once on incomplete analysis and preserves the decision", async () => {
		const warn = spyOn(console, "warn").mockImplementation(() => {});
		try {
			const before = await setupPlugin();
			for (const decision of ["allow", "deny"]) {
				mockSpawnSyncResult = {
					status: 0,
					stdout: JSON.stringify({
						decision,
						reason: "policy denial",
						unresolved: ["script cycle", "command limit"],
					}),
				};
				const invoke = () => before(shellEvent({ command: "bash run.sh" }));
				if (decision === "deny") {
					expect(invoke).toThrow("policy denial");
				} else {
					expect(invoke()).toBeUndefined();
				}
			}
			mockSpawnSyncResult = { status: 0, stdout: policyResult("allow") };
			before(shellEvent({ command: "echo ok" }));
			expect(warn).toHaveBeenCalledTimes(2);
			expect(warn).toHaveBeenCalledWith(
				"SCE Bash policy analysis incomplete (script cycle, command limit)",
			);
		} finally {
			warn.mockRestore();
		}
	});

	test("throws the policy reason when the decision is deny", async () => {
		mockSpawnSyncResult = {
			status: 0,
			stdout: policyResult("deny", "Blocked by SCE bash-tool policy"),
		};
		const before = await setupPlugin();
		expect(() => before(shellEvent({ command: "git push --force" }))).toThrow(
			"Blocked by SCE bash-tool policy",
		);
	});

	test("evaluates the policy in the OpenCode location directory", async () => {
		mockSpawnSyncResult = { status: 0, stdout: policyResult("allow") };
		const before = await setupPlugin("/work/repo");
		await before(shellEvent({ command: "git status" }));
		expect(spawnCalls[0]).toEqual({
			command: "sce",
			args: ["policy", "bash", "--input", "normalized", "--output", "json"],
			cwd: "/work/repo",
			input: JSON.stringify({ command: "git status" }),
		});
	});

	test("fails open when the sce CLI is missing", async () => {
		mockSpawnSyncResult = { status: 1, stdout: "", error: new Error("ENOENT") };
		const before = await setupPlugin();
		expect(() => before(shellEvent({ command: "git status" }))).not.toThrow();
	});

	test("fails open on a non-zero exit, empty stdout, or invalid JSON", async () => {
		const before = await setupPlugin();
		for (const result of [
			{ status: 2, stdout: policyResult("deny", "nope") },
			{ status: 0, stdout: "" },
			{ status: 0, stdout: "not json" },
		]) {
			mockSpawnSyncResult = result;
			expect(() => before(shellEvent({ command: "git status" }))).not.toThrow();
		}
	});
});
