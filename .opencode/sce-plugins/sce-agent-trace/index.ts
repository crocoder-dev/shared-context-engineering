import { spawn, spawnSync } from "node:child_process";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { isAbsolute, join, relative, resolve } from "node:path";

const SCE_INSTALL_URL =
	"https://sce.crocoder.dev/docs/getting-started#install-cli";
const TOOL_NAME = "opencode" as const;
const TITLE_AGENT = "title";
const QUESTION_TOOL = "question";
const SUBAGENT_TOOL = "subagent";
const FILE_MUTATION_TOOLS = new Set(["write", "edit", "apply_patch"]);
const QUESTION_TOOL_ANSWER_SEPARATOR = ", ";
const SCE_SYNC_HOOK_TIMEOUT_MS = 2_000;
const MAX_PERSISTED_BUS_PART_IDENTITIES = 4_096;
const MAX_CORRELATION_ENTRIES = 4_096;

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
} & PartMetadata;

type PartMetadata = {
	tool_call_id?: string;
	agent_id?: string;
	agent_type?: string;
};

type TurnRef = {
	session_id: string;
	first_user_message_id: string;
};

type NativeModel = { id: string; providerID: string };

type NativeStepError = { type?: string; message?: string };

type ExecutionObservation =
	| { observation: "turn_started"; first_user_message_id: string }
	| {
			observation: "turn_ended";
			first_user_message_id: string;
			outcome: "completed" | "interrupted";
	  }
	| {
			observation: "step_started";
			assistant_message_id: string;
			model?: NativeModel;
	  }
	| {
			observation: "step_ended";
			assistant_message_id: string;
			model?: NativeModel;
			started?: number;
			finish?: string;
			tokens?: unknown;
	  }
	| {
			observation: "step_failed";
			assistant_message_id: string;
			model?: NativeModel;
			started?: number;
			error?: NativeStepError;
			tokens?: unknown;
	  }
	| {
			observation: "request_turn_linked";
			assistant_message_id: string;
			turn: TurnRef;
	  }
	| { observation: "compaction_request_started"; input_id: string }
	| {
			observation: "compaction_request_ended";
			input_id: string;
			model?: NativeModel;
			tokens?: unknown;
	  }
	| {
			observation: "compaction_request_turn_linked";
			input_id: string;
			turn: TurnRef;
	  };

type ConversationTraceExecutionItem = {
	type: "execution";
	session_id: string;
	generated_at_unix_ms: number;
	agent_id?: string;
} & ExecutionObservation;

type LifecycleObservation =
	| { observation: "subagent_started"; agent_type?: string }
	| { observation: "compaction_started"; reason?: string }
	| { observation: "compaction_ended"; reason?: string }
	| {
			observation: "model_changed";
			model?: NativeModel;
			previous?: NativeModel;
	  }
	| {
			observation: "permission_requested" | "permission_denied";
			action: string;
			tool_call_id?: string;
	  }
	| { observation: "session_usage_reported"; tokens: Record<string, unknown> };

type ConversationTraceLifecycleItem = {
	type: "lifecycle";
	session_id: string;
	generated_at_unix_ms: number;
	agent_id?: string;
} & LifecycleObservation;

type ConversationTraceItem =
	| ConversationTraceMessageItem
	| ConversationTracePartItem
	| ConversationTraceExecutionItem
	| ConversationTraceLifecycleItem;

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
	result?: { metadata?: unknown; output?: unknown };
};

type SessionPromptEvent = {
	sessionID?: string;
	messageID?: string;
	prompt?: { text?: unknown };
};

type SessionHookEvent = {
	sessionID?: string;
};

type SessionIdleEvent = SessionHookEvent & {
	background?: unknown;
};

type StepStartedData = {
	sessionID?: string;
	assistantMessageID?: string;
	agent?: string;
	model?: { id?: string; providerID?: string };
	started?: unknown;
};

type StepEndedData = {
	sessionID?: string;
	assistantMessageID?: string;
	finish?: unknown;
	error?: unknown;
	tokens?: unknown;
};

type ContentEndedData = {
	sessionID?: string;
	assistantMessageID?: string;
	text?: unknown;
	ordinal?: unknown;
};

type BusEvent = { type: string; durable?: unknown; data?: unknown };

type SessionCorrelation = {
	highWaterSeq?: number;
	pendingPromptMessageId?: string;
	activeTurn?: TurnRef;
	executionRunning: boolean;
	nextExecutionIsCompaction: boolean;
	backgroundPending: boolean;
	inFlightCompaction?: InFlightCompaction;
};

type InFlightCompaction = { inputId: string; turn?: TurnRef };

type ChildSession = { parentTurn?: TurnRef; agentType?: string };

type PermissionRequest = {
	sessionId: string;
	action: string;
	toolCallId?: string;
};

type InFlightStep = {
	turn?: TurnRef;
	model?: NativeModel;
	started?: number;
};

type PluginContext = {
	app?: { version?: string };
	location?: { directory?: string };
	event: { subscribe(): AsyncIterable<BusEvent> };
	session: {
		hook(
			name: "prompt",
			handler: (event: SessionPromptEvent) => void | Promise<void>,
		): unknown;
		hook(
			name: "compaction",
			handler: (event: SessionHookEvent) => void | Promise<void>,
		): unknown;
		hook(
			name: "experimental.idle",
			handler: (event: SessionIdleEvent) => void | Promise<void>,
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
	recordKind: "step" | "text" | "reasoning" | "execution" | "lifecycle",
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

function rememberBounded<K, V>(map: Map<K, V>, key: K, value: V) {
	map.set(key, value);
	if (map.size > MAX_CORRELATION_ENTRIES) {
		const oldest = map.keys().next();
		if (!oldest.done) {
			map.delete(oldest.value);
		}
	}
}

function stepIdentity(sessionId: string, assistantMessageId: string): string {
	return JSON.stringify([sessionId, assistantMessageId]);
}

function nativeModel(value: unknown): NativeModel | undefined {
	const model = asRecord(value);
	return model && nonEmpty(model.id) && nonEmpty(model.providerID)
		? { id: model.id, providerID: model.providerID }
		: undefined;
}

function nativeStepError(value: unknown): NativeStepError | undefined {
	const error = asRecord(value);
	if (!error) {
		return undefined;
	}
	return {
		type: typeof error.type === "string" ? error.type : undefined,
		message: typeof error.message === "string" ? error.message : undefined,
	};
}

function executionItem(
	sessionId: string,
	agentId: string | undefined,
	observation: ExecutionObservation,
): ConversationTraceExecutionItem {
	return {
		type: "execution",
		session_id: sessionId,
		generated_at_unix_ms: Date.now(),
		agent_id: agentId,
		...observation,
	};
}

function lifecycleItem(
	sessionId: string,
	agentId: string | undefined,
	observation: LifecycleObservation,
): ConversationTraceLifecycleItem {
	return {
		type: "lifecycle",
		session_id: sessionId,
		generated_at_unix_ms: Date.now(),
		agent_id: agentId,
		...observation,
	};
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
	metadata: PartMetadata = {},
): ConversationTracePartItem {
	return {
		type: "message.part",
		session_id: sessionId,
		message_id: messageId,
		part_type: partType,
		text,
		generated_at_unix_ms: Date.now(),
		...metadata,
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
		const sessionCorrelations: Map<string, SessionCorrelation> = new Map();
		const childSessions: Map<string, ChildSession> = new Map();
		const inFlightSteps: Map<string, InFlightStep> = new Map();
		const ignoredTitleSteps: Map<string, true> = new Map();
		const permissionRequests: Map<string, PermissionRequest> = new Map();

		const sessionCorrelation = (sessionId: string): SessionCorrelation => {
			const existing = sessionCorrelations.get(sessionId);
			if (existing !== undefined) {
				return existing;
			}
			const created: SessionCorrelation = {
				executionRunning: false,
				nextExecutionIsCompaction: false,
				backgroundPending: false,
			};
			rememberBounded(sessionCorrelations, sessionId, created);
			return created;
		};

		// Redelivered and stale events must not move correlation state, so only
		// an event whose durable seq exceeds its session's high-water mark counts.
		const isFreshDurableEvent = (event: BusEvent): boolean => {
			const durable = asRecord(event.durable);
			const aggregateId = durable?.aggregateID;
			const seq = durable?.seq;
			if (!nonEmpty(aggregateId) || !Number.isInteger(seq)) {
				return true;
			}
			const correlation = sessionCorrelation(aggregateId);
			if (
				correlation.highWaterSeq !== undefined &&
				(seq as number) <= correlation.highWaterSeq
			) {
				return false;
			}
			correlation.highWaterSeq = seq as number;
			return true;
		};

		const childAgentId = (sessionId: string): string | undefined =>
			childSessions.has(sessionId) ? sessionId : undefined;

		const childPartMetadata = (sessionId: string): PartMetadata => {
			const child = childSessions.get(sessionId);
			return child === undefined
				? {}
				: { agent_id: sessionId, agent_type: child.agentType };
		};

		const persistExecutionItems = (
			sessionId: string,
			payloads: ConversationTraceExecutionItem[],
		) => {
			runSceConversationTraceSync(repoRoot, "execution", sessionId, {
				tool_name: TOOL_NAME,
				payloads,
			});
		};

		const turnItem = (
			turn: TurnRef,
			outcome?: "completed" | "interrupted",
		): ConversationTraceExecutionItem =>
			executionItem(
				turn.session_id,
				undefined,
				outcome === undefined
					? {
							observation: "turn_started",
							first_user_message_id: turn.first_user_message_id,
						}
					: {
							observation: "turn_ended",
							first_user_message_id: turn.first_user_message_id,
							outcome,
						},
			);

		const turnLinkItem = (
			sessionId: string,
			assistantMessageId: string,
			turn: TurnRef,
		): ConversationTraceExecutionItem =>
			executionItem(sessionId, childAgentId(sessionId), {
				observation: "request_turn_linked",
				assistant_message_id: assistantMessageId,
				turn,
			});

		const recordPrompt = (sessionId: string, messageId: string) => {
			if (childSessions.has(sessionId)) {
				return;
			}
			const correlation = sessionCorrelation(sessionId);
			if (
				!correlation.executionRunning &&
				correlation.pendingPromptMessageId === undefined
			) {
				correlation.pendingPromptMessageId = messageId;
			}
		};

		const recordSubagentChild = (event: ToolExecuteAfterEvent) => {
			const childSessionId = asRecord(event.result?.output)?.sessionID;
			if (!nonEmpty(event.sessionID) || !nonEmpty(childSessionId)) {
				return;
			}
			const known = childSessions.get(childSessionId);
			const parentTurn =
				sessionCorrelations.get(event.sessionID)?.activeTurn ??
				known?.parentTurn;
			const agent = asRecord(event.input)?.agent;
			const agentType =
				known?.agentType ?? (nonEmpty(agent) ? agent : undefined);
			rememberBounded(childSessions, childSessionId, { parentTurn, agentType });
		};

		const persistLifecycleItem = (
			sessionId: string,
			item: ConversationTraceLifecycleItem,
		) => {
			runSceConversationTraceSync(repoRoot, "lifecycle", sessionId, {
				tool_name: TOOL_NAME,
				payloads: [item],
			});
		};

		const recordSessionCreated = (event: BusEvent) => {
			const created = asRecord(event.data);
			if (
				!created ||
				!nonEmpty(created.sessionID) ||
				!nonEmpty(created.parentID) ||
				!isFreshDurableEvent(event)
			) {
				return;
			}
			const childSessionId = created.sessionID;
			const agentType = nonEmpty(created.agent) ? created.agent : undefined;
			const known = childSessions.get(childSessionId);
			if (known === undefined) {
				rememberBounded(childSessions, childSessionId, { agentType });
			} else {
				known.agentType ??= agentType;
			}
			persistLifecycleItem(
				created.parentID,
				lifecycleItem(created.parentID, childSessionId, {
					observation: "subagent_started",
					agent_type: agentType,
				}),
			);
		};

		const recordCompactionEvent = (event: BusEvent) => {
			const data = asRecord(event.data);
			const sessionId = data?.sessionID;
			if (!nonEmpty(sessionId) || !isFreshDurableEvent(event)) {
				return;
			}
			const agentId = childAgentId(sessionId);
			const started = event.type === "session.compaction.started";
			const payloads: ConversationTraceItem[] = [
				lifecycleItem(sessionId, agentId, {
					observation: started ? "compaction_started" : "compaction_ended",
					reason: nonEmpty(data?.reason) ? data.reason : undefined,
				}),
			];
			const correlation = sessionCorrelation(sessionId);
			let compaction: InFlightCompaction | undefined;
			if (started) {
				if (nonEmpty(data?.inputID)) {
					compaction = {
						inputId: data.inputID,
						turn: correlation.activeTurn,
					};
					correlation.inFlightCompaction = compaction;
					payloads.push(
						executionItem(sessionId, agentId, {
							observation: "compaction_request_started",
							input_id: compaction.inputId,
						}),
					);
				}
			} else {
				compaction = correlation.inFlightCompaction;
				correlation.inFlightCompaction = undefined;
				if (compaction !== undefined) {
					payloads.push(
						executionItem(sessionId, agentId, {
							observation: "compaction_request_ended",
							input_id: compaction.inputId,
							model: nativeModel(data?.model),
							tokens: data?.tokens,
						}),
					);
				}
			}
			if (compaction?.turn !== undefined) {
				payloads.push(
					executionItem(sessionId, agentId, {
						observation: "compaction_request_turn_linked",
						input_id: compaction.inputId,
						turn: compaction.turn,
					}),
				);
			}
			runSceConversationTraceSync(repoRoot, "lifecycle", sessionId, {
				tool_name: TOOL_NAME,
				payloads,
			});
		};

		const recordModelSelected = (event: BusEvent) => {
			const data = asRecord(event.data);
			const sessionId = data?.sessionID;
			if (!nonEmpty(sessionId) || !isFreshDurableEvent(event)) {
				return;
			}
			persistLifecycleItem(
				sessionId,
				lifecycleItem(sessionId, childAgentId(sessionId), {
					observation: "model_changed",
					model: nativeModel(data?.model),
					previous: nativeModel(data?.previous),
				}),
			);
		};

		const recordSessionUsage = (data: unknown) => {
			const usage = asRecord(data);
			const tokens = asRecord(usage?.tokens);
			if (!usage || !nonEmpty(usage.sessionID) || !tokens) {
				return;
			}
			persistLifecycleItem(
				usage.sessionID,
				lifecycleItem(usage.sessionID, childAgentId(usage.sessionID), {
					observation: "session_usage_reported",
					tokens,
				}),
			);
		};

		const permissionItem = (
			observation: "permission_requested" | "permission_denied",
			request: PermissionRequest,
		): ConversationTraceLifecycleItem =>
			lifecycleItem(request.sessionId, childAgentId(request.sessionId), {
				observation,
				action: request.action,
				tool_call_id: request.toolCallId,
			});

		const recordPermissionAsked = (data: unknown) => {
			const asked = asRecord(data);
			if (!asked || !nonEmpty(asked.sessionID) || !nonEmpty(asked.action)) {
				return;
			}
			const toolCallId = asRecord(asked.source)?.id;
			const request = {
				sessionId: asked.sessionID,
				action: asked.action,
				toolCallId: nonEmpty(toolCallId) ? toolCallId : undefined,
			};
			if (nonEmpty(asked.id)) {
				rememberBounded(permissionRequests, asked.id, request);
			}
			persistLifecycleItem(
				request.sessionId,
				permissionItem("permission_requested", request),
			);
		};

		const recordPermissionReplied = (data: unknown) => {
			const replied = asRecord(data);
			if (!replied || !nonEmpty(replied.requestID)) {
				return;
			}
			const request = permissionRequests.get(replied.requestID);
			permissionRequests.delete(replied.requestID);
			if (request !== undefined && replied.reply === "reject") {
				persistLifecycleItem(
					request.sessionId,
					permissionItem("permission_denied", request),
				);
			}
		};

		const recordExecutionStarted = (sessionId: string) => {
			const correlation = sessionCorrelation(sessionId);
			correlation.executionRunning = true;
			correlation.backgroundPending = false;
			if (correlation.nextExecutionIsCompaction) {
				correlation.nextExecutionIsCompaction = false;
				return;
			}
			if (childSessions.has(sessionId)) {
				correlation.pendingPromptMessageId = undefined;
				return;
			}
			const firstUserMessageId = correlation.pendingPromptMessageId;
			if (firstUserMessageId === undefined) {
				return;
			}
			correlation.pendingPromptMessageId = undefined;
			const turn = {
				session_id: sessionId,
				first_user_message_id: firstUserMessageId,
			};
			correlation.activeTurn = turn;
			persistExecutionItems(sessionId, [turnItem(turn)]);
		};

		const recordExecutionEnded = (
			sessionId: string,
			outcome: "completed" | "interrupted",
		) => {
			const correlation = sessionCorrelation(sessionId);
			correlation.executionRunning = false;
			if (outcome === "interrupted") {
				correlation.backgroundPending = false;
				correlation.inFlightCompaction = undefined;
			}
			const turn = correlation.activeTurn;
			if (turn === undefined || correlation.backgroundPending) {
				return;
			}
			correlation.activeTurn = undefined;
			persistExecutionItems(sessionId, [turnItem(turn, outcome)]);
		};

		const recordExecutionEvent = (event: BusEvent) => {
			const sessionId = asRecord(event.data)?.sessionID;
			if (!nonEmpty(sessionId) || !isFreshDurableEvent(event)) {
				return;
			}
			if (event.type === "session.execution.started") {
				recordExecutionStarted(sessionId);
			} else if (event.type === "session.execution.succeeded") {
				recordExecutionEnded(sessionId, "completed");
			} else {
				recordExecutionEnded(sessionId, "interrupted");
			}
		};

		const stepStartedItems = (
			sessionId: string,
			assistantMessageId: string,
			data: StepStartedData,
		): ConversationTraceExecutionItem[] => {
			const turn = childSessions.has(sessionId)
				? childSessions.get(sessionId)?.parentTurn
				: sessionCorrelations.get(sessionId)?.activeTurn;
			const model = nativeModel(data.model);
			rememberBounded(
				inFlightSteps,
				stepIdentity(sessionId, assistantMessageId),
				{
					turn,
					model,
					started: Number.isInteger(data.started)
						? (data.started as number)
						: undefined,
				},
			);
			const items = [
				executionItem(sessionId, childAgentId(sessionId), {
					observation: "step_started",
					assistant_message_id: assistantMessageId,
					model,
				}),
			];
			if (turn !== undefined) {
				items.push(turnLinkItem(sessionId, assistantMessageId, turn));
			}
			return items;
		};

		const recordStepEnded = (event: BusEvent) => {
			const data = asRecord(event.data) as StepEndedData | undefined;
			if (
				!data ||
				!nonEmpty(data.sessionID) ||
				!nonEmpty(data.assistantMessageID) ||
				!isFreshDurableEvent(event)
			) {
				return;
			}
			const sessionId = data.sessionID;
			const assistantMessageId = data.assistantMessageID;
			const identity = stepIdentity(sessionId, assistantMessageId);
			if (ignoredTitleSteps.has(identity)) {
				return;
			}
			const step = inFlightSteps.get(identity);
			inFlightSteps.delete(identity);
			const common = {
				assistant_message_id: assistantMessageId,
				model: step?.model,
				started: step?.started,
				tokens: data.tokens,
			};
			const items = [
				executionItem(
					sessionId,
					childAgentId(sessionId),
					event.type === "session.step.ended"
						? {
								observation: "step_ended",
								...common,
								finish:
									typeof data.finish === "string" ? data.finish : undefined,
							}
						: {
								observation: "step_failed",
								...common,
								error: nativeStepError(data.error),
							},
				),
			];
			if (step?.turn !== undefined) {
				items.push(turnLinkItem(sessionId, assistantMessageId, step.turn));
			}
			persistExecutionItems(sessionId, items);
		};

		const recordAssistantStep = (event: BusEvent) => {
			const data = event.data as StepStartedData | undefined;
			if (
				!data ||
				!nonEmpty(data.sessionID) ||
				!nonEmpty(data.assistantMessageID)
			) {
				return;
			}
			if (data.agent === TITLE_AGENT) {
				rememberBounded(
					ignoredTitleSteps,
					stepIdentity(data.sessionID, data.assistantMessageID),
					true,
				);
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
			const executionItems = isFreshDurableEvent(event)
				? stepStartedItems(data.sessionID, data.assistantMessageID, data)
				: [];
			runSceConversationTraceSync(repoRoot, "step", data.sessionID, {
				tool_name: TOOL_NAME,
				payloads: [
					messageItem(data.sessionID, data.assistantMessageID, "assistant"),
					...executionItems,
				],
			});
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
						childPartMetadata(data.sessionID),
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
						recordAssistantStep(event);
					} else if (
						event.type === "session.step.ended" ||
						event.type === "session.step.failed"
					) {
						recordStepEnded(event);
					} else if (
						event.type === "session.execution.started" ||
						event.type === "session.execution.succeeded" ||
						event.type === "session.execution.interrupted"
					) {
						recordExecutionEvent(event);
					} else if (event.type === "session.created") {
						recordSessionCreated(event);
					} else if (
						event.type === "session.compaction.started" ||
						event.type === "session.compaction.ended"
					) {
						recordCompactionEvent(event);
					} else if (event.type === "session.model.selected") {
						recordModelSelected(event);
					} else if (event.type === "session.usage.updated") {
						recordSessionUsage(event.data);
					} else if (event.type === "permission.asked") {
						recordPermissionAsked(event.data);
					} else if (event.type === "permission.replied") {
						recordPermissionReplied(event.data);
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
			recordPrompt(event.sessionID, event.messageID);
			const text = event.prompt?.text;
			const parts = nonEmpty(text)
				? [
						partItem(
							event.sessionID,
							event.messageID,
							"text",
							text,
							childPartMetadata(event.sessionID),
						),
					]
				: [];
			await runSceHook(
				repoRoot,
				"conversation-trace",
				messageWithParts(event.sessionID, event.messageID, "user", parts),
			);
		});

		await ctx.session.hook("compaction", (event) => {
			if (nonEmpty(event.sessionID)) {
				sessionCorrelation(event.sessionID).nextExecutionIsCompaction = true;
			}
		});

		await ctx.session.hook("experimental.idle", (event) => {
			if (nonEmpty(event.sessionID)) {
				sessionCorrelation(event.sessionID).backgroundPending =
					Array.isArray(event.background) && event.background.length > 0;
			}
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
			if (event.tool === SUBAGENT_TOOL) {
				recordSubagentChild(event);
				return;
			}
			if (
				!nonEmpty(event.sessionID) ||
				!nonEmpty(event.messageID) ||
				!nonEmpty(event.id)
			) {
				return;
			}
			const { sessionID, messageID, id: callId } = event;
			const toolPartMetadata: PartMetadata = {
				tool_call_id: callId,
				...childPartMetadata(sessionID),
			};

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
								toolPartMetadata,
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
							partItem(sessionID, messageID, "patch", patch, toolPartMetadata),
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
