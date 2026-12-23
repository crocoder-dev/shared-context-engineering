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
const MAX_TRACKED_ENTRIES = 4_096;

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

type TurnKey = {
	session_id: string;
	first_user_message_id: string;
};

type NativeModel = { id?: string; providerID?: string };

type NativeError = { type?: string; message?: string };

type ExecutionFact =
	| { kind: "turn_started"; turn: TurnKey }
	| { kind: "input"; turn: TurnKey; entry_id: string; delivery?: string }
	| {
			kind: "turn_ended";
			turn: TurnKey;
			outcome: "completed" | "interrupted";
	  }
	| {
			kind: "step_started";
			assistant_message_id: string;
			model?: NativeModel;
	  }
	| { kind: "step_linked"; assistant_message_id: string; turn: TurnKey }
	| {
			kind: "step_ended" | "step_failed";
			assistant_message_id: string;
			model?: NativeModel;
			started_at_ms?: number;
			tokens?: unknown;
			error?: NativeError;
	  }
	| {
			kind: "compaction";
			event_id: string;
			reason?: string;
			model?: NativeModel;
			tokens: unknown;
	  }
	| { kind: "usage_snapshot"; event_id: string; tokens: unknown };

type ConversationTraceExecutionItem = {
	type: "execution";
	session_id: string;
} & ExecutionFact;

type ConversationTraceItem =
	| ConversationTraceMessageItem
	| ConversationTracePartItem
	| ConversationTraceExecutionItem;

type BusRecordKind =
	| "step"
	| "text"
	| "reasoning"
	| "turn"
	| "request"
	| "compaction"
	| "usage";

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
	model?: NativeModel;
	started?: unknown;
};

type StepEndedData = {
	assistantMessageID?: string;
	tokens?: unknown;
	error?: NativeError;
};

type InboxData = {
	inboxID?: string;
	delivery?: string;
	item?: { type?: string; delivery?: string };
};

type SessionUsageData = {
	reason?: string;
	model?: NativeModel;
	tokens?: unknown;
};

type ContentEndedData = {
	sessionID?: string;
	assistantMessageID?: string;
	text?: unknown;
	ordinal?: unknown;
};

type BusEvent = { id?: string; type: string; data?: unknown };

type PluginContext = {
	app?: { version?: string };
	location?: { directory?: string };
	event: { subscribe(): AsyncIterable<BusEvent> };
	session: {
		hook(
			name: "prompt",
			handler: (event: SessionPromptEvent) => void | Promise<void>,
		): unknown;
		get(input: { sessionID: string }): Promise<{ parentID?: string | null }>;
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
	recordKind: BusRecordKind,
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

type TrackedStep = {
	assistantMessageId: string;
	model?: NativeModel;
	startedAtMs?: number;
};

type TrackedTurn = { key: TurnKey; hasBackgroundWork: boolean };

type TrackedExecution = {
	origin?: "observed" | "unknown";
	turn?: TrackedTurn;
	openStep?: TrackedStep;
};

type TrackedSession = {
	isRoot?: boolean;
	pendingInbox: Map<string, { type?: string; delivery?: string }>;
	execution?: TrackedExecution;
};

function setBounded<Value>(
	map: Map<string, Value>,
	key: string,
	value: Value,
): void {
	map.set(key, value);
	if (map.size > MAX_TRACKED_ENTRIES) {
		const oldest = map.keys().next();
		if (!oldest.done) {
			map.delete(oldest.value);
		}
	}
}

function executionItem(
	sessionId: string,
	fact: ExecutionFact,
): ConversationTraceExecutionItem {
	return { type: "execution", session_id: sessionId, ...fact };
}

function startsBackgroundWork(metadata: unknown): boolean {
	const fields = asRecord(metadata);
	return (
		fields?.status === "running" &&
		(nonEmpty(fields.sessionID) || nonEmpty(fields.shellID))
	);
}

function turnOutcome(
	terminalType: string,
	reason: unknown,
): "completed" | "interrupted" | undefined {
	if (terminalType === "session.execution.succeeded") {
		return "completed";
	}
	// A shutdown keeps the native claim, so a restarted server resumes the work.
	return terminalType === "session.execution.interrupted" &&
		nonEmpty(reason) &&
		reason !== "shutdown"
		? "interrupted"
		: undefined;
}

function createExecutionTracker(
	persist: (
		recordKind: BusRecordKind,
		sessionId: string,
		facts: ExecutionFact[],
	) => void,
) {
	const sessions: Map<string, TrackedSession> = new Map();

	const trackSession = (sessionId: string): TrackedSession => {
		const known = sessions.get(sessionId);
		if (known !== undefined) {
			return known;
		}
		const session: TrackedSession = { pendingInbox: new Map() };
		setBounded(sessions, sessionId, session);
		return session;
	};

	const setParent = (sessionId: string, parentId: unknown) => {
		trackSession(sessionId).isRoot = !nonEmpty(parentId);
	};

	const deliverInput = (sessionId: string, inboxId: string) => {
		const session = sessions.get(sessionId);
		const item = session?.pendingInbox.get(inboxId);
		session?.pendingInbox.delete(inboxId);
		const execution = session?.execution;
		if (execution === undefined) {
			return;
		}
		if (
			item?.type === undefined ||
			(item.type === "user" && session?.isRoot === undefined)
		) {
			execution.origin = "unknown";
		} else {
			execution.origin ??= "observed";
		}
		if (item?.type !== "user") {
			return;
		}
		const facts: ExecutionFact[] = [];
		if (execution.turn === undefined) {
			if (session?.isRoot !== true || execution.origin === "unknown") {
				return;
			}
			const key = { session_id: sessionId, first_user_message_id: inboxId };
			execution.turn = { key, hasBackgroundWork: false };
			facts.push({ kind: "turn_started", turn: key });
		}
		facts.push({
			kind: "input",
			turn: execution.turn.key,
			entry_id: inboxId,
			delivery: item.delivery,
		});
		persist("turn", sessionId, facts);
	};

	const startStep = (
		sessionId: string,
		assistantMessageId: string,
		data: StepStartedData,
	): ExecutionFact[] => {
		const execution = sessions.get(sessionId)?.execution;
		if (execution !== undefined) {
			execution.origin ??= "unknown";
			execution.openStep = {
				assistantMessageId,
				model: data.model,
				startedAtMs: Number.isInteger(data.started)
					? (data.started as number)
					: undefined,
			};
		}
		const facts: ExecutionFact[] = [
			{
				kind: "step_started",
				assistant_message_id: assistantMessageId,
				model: data.model,
			},
		];
		if (execution?.turn !== undefined) {
			facts.push({
				kind: "step_linked",
				assistant_message_id: assistantMessageId,
				turn: execution.turn.key,
			});
		}
		return facts;
	};

	const endStep = (
		kind: "step_ended" | "step_failed",
		sessionId: string,
		data: StepEndedData,
	) => {
		const assistantMessageId = data.assistantMessageID;
		if (!nonEmpty(assistantMessageId)) {
			return;
		}
		const execution = sessions.get(sessionId)?.execution;
		let step: TrackedStep | undefined;
		if (execution?.openStep?.assistantMessageId === assistantMessageId) {
			step = execution.openStep;
			execution.openStep = undefined;
		}
		persist("request", sessionId, [
			{
				kind,
				assistant_message_id: assistantMessageId,
				model: step?.model,
				started_at_ms: step?.startedAtMs,
				tokens: data.tokens,
				// The native error can also hold the provider response body.
				error:
					kind === "step_failed"
						? { type: data.error?.type, message: data.error?.message }
						: undefined,
			},
		]);
	};

	const endExecution = (
		sessionId: string,
		terminalType: string,
		reason: unknown,
	) => {
		const session = sessions.get(sessionId);
		const turn = session?.execution?.turn;
		if (session !== undefined) {
			session.execution = undefined;
		}
		const outcome = turnOutcome(terminalType, reason);
		if (
			turn !== undefined &&
			!turn.hasBackgroundWork &&
			outcome !== undefined
		) {
			persist("turn", sessionId, [
				{ kind: "turn_ended", turn: turn.key, outcome },
			]);
		}
	};

	const observeInbox = (type: string, sessionId: string, data: InboxData) => {
		if (!nonEmpty(data.inboxID)) {
			return;
		}
		if (type === "session.inbox.enqueued") {
			setBounded(trackSession(sessionId).pendingInbox, data.inboxID, {
				type: data.item?.type,
				delivery: data.item?.delivery,
			});
		} else if (type === "session.inbox.delivered") {
			deliverInput(sessionId, data.inboxID);
		} else if (type === "session.inbox.cancelled") {
			sessions.get(sessionId)?.pendingInbox.delete(data.inboxID);
		} else if (type === "session.inbox.delivery.changed") {
			const item = sessions.get(sessionId)?.pendingInbox.get(data.inboxID);
			if (item !== undefined) {
				item.delivery = data.delivery;
			}
		}
	};

	const observeUsage = (
		kind: "compaction" | "usage",
		sessionId: string,
		eventId: unknown,
		{ reason, model, tokens }: SessionUsageData,
	) => {
		if (!nonEmpty(eventId) || asRecord(tokens) === undefined) {
			return;
		}
		persist(kind, sessionId, [
			kind === "compaction"
				? { kind, event_id: eventId, reason, model, tokens }
				: { kind: "usage_snapshot", event_id: eventId, tokens },
		]);
	};

	const observe = (event: BusEvent) => {
		const data = asRecord(event.data);
		const sessionId = data?.sessionID;
		if (data === undefined || !nonEmpty(sessionId)) {
			return;
		}
		switch (event.type) {
			case "session.created":
				setParent(sessionId, data.parentID);
				break;
			case "session.deleted":
				sessions.delete(sessionId);
				break;
			case "session.inbox.enqueued":
			case "session.inbox.delivered":
			case "session.inbox.cancelled":
			case "session.inbox.delivery.changed":
				observeInbox(event.type, sessionId, data);
				break;
			case "session.execution.started":
				trackSession(sessionId).execution = {};
				break;
			case "session.execution.succeeded":
			case "session.execution.failed":
			case "session.execution.interrupted":
				endExecution(sessionId, event.type, data.reason);
				break;
			case "session.step.ended":
				endStep("step_ended", sessionId, data);
				break;
			case "session.step.failed":
				endStep("step_failed", sessionId, data);
				break;
			case "session.tool.success": {
				const turn = sessions.get(sessionId)?.execution?.turn;
				if (turn !== undefined && startsBackgroundWork(data.metadata)) {
					turn.hasBackgroundWork = true;
				}
				break;
			}
			case "session.compaction.ended":
			case "session.compaction.failed":
				observeUsage("compaction", sessionId, event.id, data);
				break;
			case "session.usage.updated":
				observeUsage("usage", sessionId, event.id, data);
				break;
		}
	};

	return {
		isRootKnown: (sessionId: string) =>
			sessions.get(sessionId)?.isRoot !== undefined,
		setParent,
		startStep,
		observe,
	};
}

export default {
	id: "sce.agent-trace",
	setup: async (ctx: PluginContext) => {
		const repoRoot = ctx.location?.directory ?? process.cwd();
		const toolVersion = nonEmpty(ctx.app?.version) ? ctx.app.version : null;
		const observedModelBySessionId: Map<string, string> = new Map();
		const contentBeforeByCallId: Map<string, string | undefined> = new Map();
		const persistedBusPartIdentities: Set<string> = new Set();

		const tracker = createExecutionTracker((recordKind, sessionId, facts) => {
			runSceConversationTraceSync(repoRoot, recordKind, sessionId, {
				tool_name: TOOL_NAME,
				payloads: facts.map((fact) => executionItem(sessionId, fact)),
			});
		});

		const confirmRootSession = async (sessionId: string) => {
			if (tracker.isRootKnown(sessionId)) {
				return;
			}
			try {
				const session = await ctx.session.get({ sessionID: sessionId });
				tracker.setParent(sessionId, session.parentID);
			} catch {
				// An unconfirmed session opens no turn.
			}
		};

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
			const { sessionID, assistantMessageID } = data;
			const facts = tracker.startStep(sessionID, assistantMessageID, data);
			runSceConversationTraceSync(repoRoot, "step", sessionID, {
				tool_name: TOOL_NAME,
				payloads: [
					messageItem(sessionID, assistantMessageID, "assistant"),
					...facts.map((fact) => executionItem(sessionID, fact)),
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
					} else {
						tracker.observe(event);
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
			// OpenCode enqueues the prompt after this hook, so the root is confirmed
			// before the bus delivers the input.
			await Promise.all([
				confirmRootSession(event.sessionID),
				runSceHook(
					repoRoot,
					"conversation-trace",
					messageWithParts(event.sessionID, event.messageID, "user", parts),
				),
			]);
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
