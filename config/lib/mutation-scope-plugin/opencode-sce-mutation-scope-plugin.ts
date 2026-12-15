import { spawnSync } from "node:child_process";

const SCE_INSTALL_URL =
	"https://sce.crocoder.dev/docs/getting-started#install-cli";

const FAIL_CLOSED_MESSAGE =
	"SCE could not establish OpenCode mutation attribution for this tool execution.";

const ADAPTER_TIMEOUT_MS = 20_000;

const SHELL_TOOL = "shell";
const ADAPTER_BASH_TOOL = "bash";
const WRITE_AHEAD_START_TOOLS = new Set(["write", "edit", "apply_patch"]);
const TITLE_AGENT = "title";

type ToolHookEvent = {
	tool: string;
	sessionID?: string;
	id?: string;
};

type ToolExecuteAfterEvent = ToolHookEvent & {
	status?: string;
};

type StepStartedEvent = {
	type: "session.step.started";
	data?: {
		sessionID?: string;
		agent?: string;
		model?: { id?: string; providerID?: string };
	};
};

type BusEvent = StepStartedEvent | { type: string };

type PluginContext = {
	location?: { directory?: string };
	event: { subscribe(): AsyncIterable<BusEvent> };
	tool: {
		hook(
			name: "execute.before",
			handler: (event: ToolHookEvent) => void | Promise<void>,
		): unknown;
		hook(
			name: "execute.after",
			handler: (event: ToolExecuteAfterEvent) => void | Promise<void>,
		): unknown;
	};
};

type AdapterPayload = {
	hook_event_name:
		| "ToolExecuteBefore"
		| "ShellEnv"
		| "ToolExecuteAfter"
		| "ToolError";
	session_id?: string;
	call_id?: string;
	cwd: string;
	tool_name?: string;
	model?: string | null;
};

type AdapterOutcome = "ok" | "failed" | "cli-missing";

function forwardToAdapter(payload: AdapterPayload): AdapterOutcome {
	let result: ReturnType<typeof spawnSync>;
	try {
		result = spawnSync("sce", ["hooks", "opencode-mutation-scope"], {
			cwd: payload.cwd,
			input: JSON.stringify(payload),
			encoding: "utf8",
			timeout: ADAPTER_TIMEOUT_MS,
		});
	} catch {
		return "failed";
	}

	if (result.error) {
		if ((result.error as NodeJS.ErrnoException).code === "ENOENT") {
			console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			return "cli-missing";
		}
		return "failed";
	}

	return result.status === 0 ? "ok" : "failed";
}

function forwardFailClosed(payload: AdapterPayload): void {
	if (forwardToAdapter(payload) !== "ok") {
		throw new Error(FAIL_CLOSED_MESSAGE);
	}
}

function forwardBestEffort(payload: AdapterPayload): void {
	forwardToAdapter(payload);
}

function nonEmpty(value: unknown): value is string {
	return typeof value === "string" && value.length > 0;
}

// The adapter's tracked-tool vocabulary predates OpenCode 2.x, which renamed
// the `bash` tool to `shell`.
function adapterToolName(tool: string): string | undefined {
	if (tool === SHELL_TOOL) {
		return ADAPTER_BASH_TOOL;
	}
	return WRITE_AHEAD_START_TOOLS.has(tool) ? tool : undefined;
}

function observedStepModel(
	event: StepStartedEvent,
): { sessionID: string; model: string | undefined } | undefined {
	const data = event.data;
	if (!data || !nonEmpty(data.sessionID) || data.agent === TITLE_AGENT) {
		return undefined;
	}
	const providerId = data.model?.providerID;
	const modelId = data.model?.id;
	return {
		sessionID: data.sessionID,
		model:
			nonEmpty(providerId) && nonEmpty(modelId)
				? `${providerId}/${modelId}`
				: undefined,
	};
}

export default {
	id: "sce.mutation-scope",
	setup: async (ctx: PluginContext) => {
		const repoRoot = ctx.location?.directory ?? process.cwd();
		const observedModelBySessionId: Map<string, string> = new Map();

		// Every step replaces the session's observation, so a model switch or a
		// step without model evidence never leaves a stale model in place.
		const observeEvents = async () => {
			try {
				for await (const event of ctx.event.subscribe()) {
					if (event.type !== "session.step.started") {
						continue;
					}
					const observation = observedStepModel(event as StepStartedEvent);
					if (observation === undefined) {
						continue;
					}
					if (observation.model === undefined) {
						observedModelBySessionId.delete(observation.sessionID);
					} else {
						observedModelBySessionId.set(
							observation.sessionID,
							observation.model,
						);
					}
				}
			} catch {}
		};
		void observeEvents();

		await ctx.tool.hook("execute.before", (event) => {
			const toolName = adapterToolName(event.tool);
			if (toolName === undefined) {
				return;
			}
			if (!nonEmpty(event.sessionID) || !nonEmpty(event.id)) {
				throw new Error(FAIL_CLOSED_MESSAGE);
			}
			const model = observedModelBySessionId.get(event.sessionID) ?? null;

			if (toolName === ADAPTER_BASH_TOOL) {
				forwardFailClosed({
					hook_event_name: "ShellEnv",
					session_id: event.sessionID,
					call_id: event.id,
					cwd: repoRoot,
					model,
				});
				return;
			}

			forwardFailClosed({
				hook_event_name: "ToolExecuteBefore",
				session_id: event.sessionID,
				call_id: event.id,
				cwd: repoRoot,
				tool_name: toolName,
				model,
			});
		});

		await ctx.tool.hook("execute.after", (event) => {
			const toolName = adapterToolName(event.tool);
			if (
				toolName === undefined ||
				!nonEmpty(event.sessionID) ||
				!nonEmpty(event.id)
			) {
				return;
			}

			forwardBestEffort({
				hook_event_name:
					event.status === "completed" ? "ToolExecuteAfter" : "ToolError",
				session_id: event.sessionID,
				call_id: event.id,
				cwd: repoRoot,
				tool_name: toolName,
			});
		});
	},
};
