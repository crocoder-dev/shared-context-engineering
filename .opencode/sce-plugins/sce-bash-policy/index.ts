import { spawnSync } from "node:child_process";

interface JsonPolicyResult {
	status: string;
	decision: string;
	command: string;
	normalized_argv?: string[];
	reason?: string;
	policy_id?: string;
	unresolved?: string[];
}

type ToolExecuteBeforeEvent = {
	tool: string;
	input?: unknown;
};

type PluginContext = {
	location?: { directory?: string };
	tool: {
		hook(
			name: "execute.before",
			handler: (event: ToolExecuteBeforeEvent) => void | Promise<void>,
		): unknown;
	};
};

const SCE_INSTALL_URL =
	"https://sce.crocoder.dev/docs/getting-started#install-cli";

const SHELL_TOOL = "shell";

function evaluateBashCommandPolicy(
	command: string,
	cwd: string,
): JsonPolicyResult | null {
	try {
		const result = spawnSync(
			"sce",
			["policy", "bash", "--input", "normalized", "--output", "json"],
			{
				cwd,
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

function shellCommand(event: ToolExecuteBeforeEvent): string | undefined {
	if (event.tool !== SHELL_TOOL) {
		return undefined;
	}
	const input = event.input;
	if (input === null || typeof input !== "object") {
		return undefined;
	}
	const command = (input as { command?: unknown }).command;
	return typeof command === "string" && command.length > 0
		? command
		: undefined;
}

export default {
	id: "sce.bash-policy",
	setup: async (ctx: PluginContext) => {
		// The OpenCode service hosts many locations, so its process cwd is not
		// the repository whose `.sce/config.json` policies apply.
		const cwd = ctx.location?.directory ?? process.cwd();

		await ctx.tool.hook("execute.before", (event) => {
			const command = shellCommand(event);
			if (command === undefined) {
				return;
			}

			const policyResult = evaluateBashCommandPolicy(command, cwd);
			if (!policyResult) {
				return;
			}

			const { unresolved } = policyResult;
			if (Array.isArray(unresolved) && unresolved.length > 0) {
				console.warn(
					`SCE Bash policy analysis incomplete (${unresolved.join(", ")})`,
				);
			}

			if (policyResult.decision === "deny" && policyResult.reason) {
				throw new Error(policyResult.reason);
			}
		});
	},
};
