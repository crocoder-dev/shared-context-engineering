import { spawn, spawnSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { isAbsolute, join, relative, resolve } from "node:path";

const SCE_INSTALL_URL =
	"https://sce.crocoder.dev/docs/getting-started#install-cli";
const TOOL_NAME = "opencode" as const;
const TITLE_AGENT = "title";
const QUESTION_TOOL = "question";
const FILE_MUTATION_TOOLS = new Set(["write", "edit", "apply_patch"]);
const QUESTION_TOOL_ANSWER_SEPARATOR = ", ";
const SCE_SYNC_HOOK_TIMEOUT_MS = 2_000;
const MAX_PERSISTED_BUS_PART_IDENTITIES = 4_096;

type DiffTracePayload = {
	sessionID: string;
	diff: string;
	time: number;
	model_id: string | null;
	tool_name: typeof TOOL_NAME;
	tool_version: string | null;
};

type ConversationTraceMessageItem = {
	type: "message";
	session_id: string;
	message_id: string;
	role: "user" | "assistant";
	generated_at_unix_ms: number;
};

type ConversationTracePartItem = {
	type: "message.part";
	session_id: string;
	message_id: string;
	part_type: "text" | "reasoning" | "patch" | "question";
	text: string;
	generated_at_unix_ms: number;
};

type ConversationTraceItem =
	| ConversationTraceMessageItem
	| ConversationTracePartItem;

type ConversationTracePayload = {
	tool_name: typeof TOOL_NAME;
	payloads: ConversationTraceItem[];
};

type QuestionToolAnswer = {
	question: string;
	answer: string;
};

type ToolHookEvent = {
	tool: string;
	sessionID?: string;
	messageID?: string;
	id?: string;
	input?: unknown;
};

type ToolExecuteAfterEvent = ToolHookEvent & {
	status?: string;
	result?: { metadata?: unknown };
};

type SessionPromptEvent = {
	sessionID?: string;
	messageID?: string;
	prompt?: { text?: unknown };
};

type StepStartedData = {
	sessionID?: string;
	assistantMessageID?: string;
	agent?: string;
	model?: { id?: string; providerID?: string };
};

type ContentEndedData = {
	sessionID?: string;
	assistantMessageID?: string;
	text?: unknown;
	ordinal?: unknown;
};

type BusEvent =
	| { type: "session.step.started"; data?: StepStartedData }
	| { type: "session.text.ended"; data?: ContentEndedData }
	| { type: "session.reasoning.ended"; data?: ContentEndedData }
	| { type: string; data?: unknown };

type PluginContext = {
	app?: { version?: string };
	location?: { directory?: string };
	event: { subscribe(): AsyncIterable<BusEvent> };
	session: {
		hook(
			name: "prompt",
			handler: (event: SessionPromptEvent) => void | Promise<void>,
		): unknown;
	};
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

function nonEmpty(value: unknown): value is string {
	return typeof value === "string" && value.length > 0;
}

function asRecord(value: unknown): Record<string, unknown> | undefined {
	return value !== null && typeof value === "object"
		? (value as Record<string, unknown>)
		: undefined;
}

function runSceHook(
	repoRoot: string,
	subcommand: "conversation-trace" | "diff-trace",
	payload: ConversationTracePayload | DiffTracePayload,
): Promise<void> {
	return new Promise<void>((resolveRun) => {
		const child = spawn("sce", ["hooks", subcommand], {
			cwd: repoRoot,
			stdio: ["pipe", "ignore", "ignore"],
		});

		child.on("error", (err: NodeJS.ErrnoException) => {
			if (err.code === "ENOENT") {
				console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
			}
			resolveRun();
		});
		child.on("close", () => resolveRun());

		child.stdin.end(`${JSON.stringify(payload)}\n`);
	});
}

function errorMessage(error: unknown): string {
	return error instanceof Error ? error.message : String(error);
}

function runSceConversationTraceSync(
	repoRoot: string,
	recordKind: "step" | "text" | "reasoning",
	sessionId: string,
	payload: ConversationTracePayload,
): boolean {
	const warnFailure = (detail: string) => {
		console.warn(
			`sce conversation-trace failed to persist the ${recordKind} record of session ${sessionId}: ${detail}`,
		);
	};
	try {
		const result = spawnSync("sce", ["hooks", "conversation-trace"], {
			cwd: repoRoot,
			input: `${JSON.stringify(payload)}\n`,
			stdio: ["pipe", "ignore", "ignore"],
			timeout: SCE_SYNC_HOOK_TIMEOUT_MS,
		});
		const error = result.error as NodeJS.ErrnoException | undefined;
		if (error?.code === "ENOENT") {
			console.warn(`sce CLI not found. Install it from ${SCE_INSTALL_URL}`);
		} else if (error) {
			warnFailure(`spawn error ${error.code ?? "unknown"}: ${error.message}`);
		} else if (result.signal) {
			warnFailure(`terminated by signal ${result.signal}`);
		} else if (result.status !== 0) {
			warnFailure(`exit status ${result.status}`);
		} else {
			return true;
		}
	} catch (error) {
		warnFailure(`exception: ${errorMessage(error)}`);
	}
	return false;
}

function isValidOrdinal(value: unknown): value is number {
	return Number.isInteger(value) && (value as number) >= 0;
}

function busPartIdentity(
	sessionId: string,
	assistantMessageId: string,
	partType: "text" | "reasoning",
	ordinal: number,
): string {
	return JSON.stringify([sessionId, assistantMessageId, partType, ordinal]);
}

function messageItem(
	sessionId: string,
	messageId: string,
	role: "user" | "assistant",
): ConversationTraceMessageItem {
	return {
		type: "message",
		session_id: sessionId,
		message_id: messageId,
		role,
		generated_at_unix_ms: Date.now(),
	};
}

function partItem(
	sessionId: string,
	messageId: string,
	partType: ConversationTracePartItem["part_type"],
	text: string,
): ConversationTracePartItem {
	return {
		type: "message.part",
		session_id: sessionId,
		message_id: messageId,
		part_type: partType,
		text,
		generated_at_unix_ms: Date.now(),
	};
}

// Parts are always sent with their message row: message inserts are
// idempotent, and bus events and hooks are not ordered against each other.
function messageWithParts(
	sessionId: string,
	messageId: string,
	role: "user" | "assistant",
	parts: ConversationTracePartItem[],
): ConversationTracePayload {
	return {
		tool_name: TOOL_NAME,
		payloads: [messageItem(sessionId, messageId, role), ...parts],
	};
}

function extractQuestionToolAnswers(
	event: ToolExecuteAfterEvent,
): QuestionToolAnswer[] | undefined {
	const questions = asRecord(event.input)?.questions;
	const answers = asRecord(event.result?.metadata)?.answers;
	if (
		!Array.isArray(questions) ||
		!Array.isArray(answers) ||
		questions.length === 0 ||
		questions.length !== answers.length
	) {
		return undefined;
	}

	const result: QuestionToolAnswer[] = [];
	questions.forEach((entry, index) => {
		const question = asRecord(entry)?.question;
		if (!nonEmpty(question)) {
			return;
		}
		const answer = Array.isArray(answers[index])
			? (answers[index] as unknown[]).map(String)
			: [];
		result.push({
			question,
			answer: answer.join(QUESTION_TOOL_ANSWER_SEPARATOR),
		});
	});
	return result;
}

function metadataPatches(event: ToolExecuteAfterEvent): string[] {
	const files = asRecord(event.result?.metadata)?.files;
	if (!Array.isArray(files)) {
		return [];
	}
	const patches: string[] = [];
	for (const file of files) {
		const patch = asRecord(file)?.patch;
		if (nonEmpty(patch)) {
			patches.push(patch);
		}
	}
	return patches;
}

function toolInputPath(event: ToolHookEvent, repoRoot: string) {
	const path = asRecord(event.input)?.path;
	if (!nonEmpty(path)) {
		return undefined;
	}
	return isAbsolute(path) ? path : resolve(repoRoot, path);
}

async function readFileOrUndefined(path: string): Promise<string | undefined> {
	try {
		return await readFile(path, "utf8");
	} catch {
		return undefined;
	}
}

function diffLabelFor(repoRoot: string, absolutePath: string): string {
	const relPath = relative(repoRoot, absolutePath);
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
	const tempDir = await mkdtemp(join(tmpdir(), "sce-opencode-diff-"));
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

		if (result.error || result.status !== 1 || !result.stdout) {
			return undefined;
		}
		return rewriteDiffLabels(result.stdout, label, before === undefined);
	} catch {
		return undefined;
	} finally {
		await rm(tempDir, { recursive: true, force: true }).catch(() => {});
	}
}

export default {
	id: "sce.agent-trace",
	setup: async (ctx: PluginContext) => {
		const repoRoot = ctx.location?.directory ?? process.cwd();
		const toolVersion = nonEmpty(ctx.app?.version) ? ctx.app.version : null;
		const observedModelBySessionId: Map<string, string> = new Map();
		const contentBeforeByCallId: Map<string, string | undefined> = new Map();
		const persistedBusPartIdentities: Set<string> = new Set();

		const recordAssistantStep = (data: StepStartedData | undefined) => {
			if (
				!data ||
				!nonEmpty(data.sessionID) ||
				!nonEmpty(data.assistantMessageID) ||
				data.agent === TITLE_AGENT
			) {
				return;
			}
			const providerId = data.model?.providerID;
			const modelId = data.model?.id;
			if (nonEmpty(providerId) && nonEmpty(modelId)) {
				observedModelBySessionId.set(
					data.sessionID,
					`${providerId}/${modelId}`,
				);
			} else {
				observedModelBySessionId.delete(data.sessionID);
			}
			runSceConversationTraceSync(
				repoRoot,
				"step",
				data.sessionID,
				messageWithParts(
					data.sessionID,
					data.assistantMessageID,
					"assistant",
					[],
				),
			);
		};

		const recordAssistantContent = (
			data: ContentEndedData | undefined,
			partType: "text" | "reasoning",
		) => {
			if (
				!data ||
				!nonEmpty(data.sessionID) ||
				!nonEmpty(data.assistantMessageID) ||
				!nonEmpty(data.text)
			) {
				return;
			}
			const identity = isValidOrdinal(data.ordinal)
				? busPartIdentity(
						data.sessionID,
						data.assistantMessageID,
						partType,
						data.ordinal,
					)
				: undefined;
			if (identity !== undefined && persistedBusPartIdentities.has(identity)) {
				return;
			}
			const persisted = runSceConversationTraceSync(
				repoRoot,
				partType,
				data.sessionID,
				messageWithParts(data.sessionID, data.assistantMessageID, "assistant", [
					partItem(
						data.sessionID,
						data.assistantMessageID,
						partType,
						data.text,
					),
				]),
			);
			if (persisted && identity !== undefined) {
				persistedBusPartIdentities.add(identity);
				if (
					persistedBusPartIdentities.size > MAX_PERSISTED_BUS_PART_IDENTITIES
				) {
					const oldestIdentity = persistedBusPartIdentities.values().next();
					if (!oldestIdentity.done) {
						persistedBusPartIdentities.delete(oldestIdentity.value);
					}
				}
			}
		};

		const observeEvents = async () => {
			try {
				for await (const event of ctx.event.subscribe()) {
					if (event.type === "session.step.started") {
						recordAssistantStep(event.data as StepStartedData);
					} else if (event.type === "session.text.ended") {
						recordAssistantContent(event.data as ContentEndedData, "text");
					} else if (event.type === "session.reasoning.ended") {
						recordAssistantContent(event.data as ContentEndedData, "reasoning");
					}
				}
			} catch (error) {
				console.warn(
					`sce agent-trace stopped observing OpenCode events: ${errorMessage(error)}`,
				);
			}
		};
		void observeEvents();

		await ctx.session.hook("prompt", async (event) => {
			if (!nonEmpty(event.sessionID) || !nonEmpty(event.messageID)) {
				return;
			}
			const text = event.prompt?.text;
			const parts = nonEmpty(text)
				? [partItem(event.sessionID, event.messageID, "text", text)]
				: [];
			await runSceHook(
				repoRoot,
				"conversation-trace",
				messageWithParts(event.sessionID, event.messageID, "user", parts),
			);
		});

		await ctx.tool.hook("execute.before", async (event) => {
			if (!FILE_MUTATION_TOOLS.has(event.tool) || !nonEmpty(event.id)) {
				return;
			}
			const path = toolInputPath(event, repoRoot);
			if (path !== undefined) {
				contentBeforeByCallId.set(event.id, await readFileOrUndefined(path));
			}
		});

		const writeFallbackPatch = async (
			event: ToolExecuteAfterEvent,
			callId: string,
		): Promise<string | undefined> => {
			if (!contentBeforeByCallId.has(callId)) {
				return undefined;
			}
			const before = contentBeforeByCallId.get(callId);
			const path = toolInputPath(event, repoRoot);
			if (path === undefined) {
				return undefined;
			}
			const after = await readFileOrUndefined(path);
			if (after === undefined || after === before) {
				return undefined;
			}
			return buildUnifiedDiff(diffLabelFor(repoRoot, path), before, after);
		};

		await ctx.tool.hook("execute.after", async (event) => {
			if (
				!nonEmpty(event.sessionID) ||
				!nonEmpty(event.messageID) ||
				!nonEmpty(event.id)
			) {
				return;
			}
			const { sessionID, messageID, id: callId } = event;

			if (event.tool === QUESTION_TOOL && event.status === "completed") {
				const answers = extractQuestionToolAnswers(event);
				if (answers !== undefined) {
					await runSceHook(
						repoRoot,
						"conversation-trace",
						messageWithParts(sessionID, messageID, "assistant", [
							partItem(
								sessionID,
								messageID,
								"question",
								JSON.stringify(answers),
							),
						]),
					);
				}
				return;
			}

			if (!FILE_MUTATION_TOOLS.has(event.tool)) {
				return;
			}
			try {
				if (event.status !== "completed") {
					return;
				}
				let patches = metadataPatches(event);
				if (patches.length === 0) {
					const fallback = await writeFallbackPatch(event, callId);
					patches = fallback === undefined ? [] : [fallback];
				}
				if (patches.length === 0) {
					return;
				}

				await runSceHook(
					repoRoot,
					"conversation-trace",
					messageWithParts(
						sessionID,
						messageID,
						"assistant",
						patches.map((patch) =>
							partItem(sessionID, messageID, "patch", patch),
						),
					),
				);
				await runSceHook(repoRoot, "diff-trace", {
					sessionID,
					diff: patches.join("\n"),
					time: Date.now(),
					model_id: observedModelBySessionId.get(sessionID) ?? null,
					tool_name: TOOL_NAME,
					tool_version: toolVersion,
				});
			} finally {
				contentBeforeByCallId.delete(callId);
			}
		});
	},
};
