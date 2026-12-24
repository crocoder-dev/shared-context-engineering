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
			input_id?: string;
			reason?: string;
			model?: NativeModel;
			tokens: unknown;
			error?: NativeError;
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
	item?: { type?: string; delivery?: string; payload?: unknown };
};

type ToolCallData = {
	assistantMessageID?: string;
	id?: string;
	name?: string;
	metadata?: unknown;
};

type CompactionData = {
	inputID?: unknown;
	reason?: string;
	model?: NativeModel;
	tokens?: unknown;
	error?: NativeError;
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

type TurnOutcome = "completed" | "interrupted";

type TrackedTurn = {
	key: TurnKey;
	openWork: Set<string>;
	outcomes: Set<TurnOutcome | "unknown">;
};

// The turn of an item is final only when the item is settled. Delegated input
// waits for the end of its call, and a report waits for the inputs it covers.
type InboxItem = {
	type?: string;
	delivery?: string;
	workId: string;
	isSettled: boolean;
	turn?: TrackedTurn;
	onSettled: Array<() => void>;
	pendingCalls: number;
	coveredWork?: string[];
	isOriginLost?: boolean;
	isPassive?: boolean;
};

type TrackedExecution = {
	origin?: "observed" | "unknown";
	// The items that decide the turn of the next request. The report of a child
	// covers the same items.
	turnSources: InboxItem[];
	openStep?: TrackedStep;
};

type TrackedSession = {
	isRoot?: boolean;
	pendingInbox: Map<string, InboxItem>;
	unreportedInputs: InboxItem[];
	execution?: TrackedExecution;
	compactionInputId?: string;
};

type TrackedCall = {
	workId: string;
	turnSources: InboxItem[];
	childSessionId?: string;
	childInputs: InboxItem[];
};

function setBounded<Value>(
	map: Map<string, Value>,
	key: string,
	value: Value,
): Value | undefined {
	map.set(key, value);
	if (map.size <= MAX_TRACKED_ENTRIES) {
		return undefined;
	}
	const [[oldestKey, evicted]] = map;
	map.delete(oldestKey);
	return evicted;
}

function executionItem(
	sessionId: string,
	fact: ExecutionFact,
): ConversationTraceExecutionItem {
	return { type: "execution", session_id: sessionId, ...fact };
}

function inboxItem(
	inboxId: string,
	type?: string,
	delivery?: string,
): InboxItem {
	return {
		type,
		delivery,
		workId: `inbox:${inboxId}`,
		isSettled: true,
		onSettled: [],
		pendingCalls: 0,
	};
}

function lostInput(): InboxItem {
	return { ...inboxItem(""), isOriginLost: true };
}

function sharedTurn(items: InboxItem[]): TrackedTurn | undefined {
	const turn = items[0]?.turn;
	return items.every((item) => item.turn === turn) ? turn : undefined;
}

function whenSettled(
	items: InboxItem[],
	apply: (turn: TrackedTurn | undefined) => void,
): void {
	const waiting = items.find((item) => !item.isSettled);
	if (waiting === undefined) {
		apply(sharedTurn(items));
	} else {
		waiting.onSettled.push(() => whenSettled(items, apply));
		if (waiting.onSettled.length > MAX_TRACKED_ENTRIES) {
			waiting.isOriginLost = true;
			settle(waiting, undefined);
		}
	}
}

function settle(item: InboxItem, turn: TrackedTurn | undefined): void {
	// An item that lost its callbacks is settled before its proof arrives.
	if (item.isSettled) {
		return;
	}
	item.isSettled = true;
	item.turn = turn;
	for (const apply of item.onSettled.splice(0)) {
		apply();
	}
}

function openWork(turn: TrackedTurn | undefined, workId: string): void {
	if (turn === undefined) {
		return;
	}
	turn.openWork.add(workId);
	if (turn.openWork.size > MAX_TRACKED_ENTRIES) {
		turn.outcomes.add("unknown");
		turn.openWork.clear();
	}
}

function closeWork(turn: TrackedTurn | undefined, workIds: string[]): void {
	for (const workId of workIds) {
		turn?.openWork.delete(workId);
	}
}

function currentTurnSources(session: TrackedSession | undefined): InboxItem[] {
	const execution = session?.execution;
	// A child execution of unknown origin can do work of several turns. A root
	// opens or carries no turn after its origin is unknown.
	return execution === undefined ||
		(session?.isRoot !== true && execution.origin === "unknown")
		? []
		: execution.turnSources;
}

function turnOutcome(
	terminalType: string,
	reason: unknown,
): TurnOutcome | undefined {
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
	const calls: Map<string, TrackedCall> = new Map();
	let hasEvictedSession = false;

	const trackSession = (
		sessionId: string,
		isCreated = false,
	): TrackedSession => {
		const known = sessions.get(sessionId);
		if (known !== undefined) {
			return known;
		}
		const session: TrackedSession = {
			pendingInbox: new Map(),
			// An evicted session can have unreported inputs that are now unknown.
			unreportedInputs: hasEvictedSession && !isCreated ? [lostInput()] : [],
		};
		const evicted = setBounded(sessions, sessionId, session);
		if (evicted !== undefined) {
			hasEvictedSession = true;
			// The outcome of the running execution will not be observed.
			sharedTurn(evicted.execution?.turnSources ?? [])?.outcomes.add("unknown");
		}
		return session;
	};

	const setParent = (sessionId: string, parentId: unknown) => {
		trackSession(sessionId).isRoot = !nonEmpty(parentId);
	};

	const trackReport = (
		session: TrackedSession,
		item: InboxItem,
		inputs: InboxItem[],
	) => {
		item.coveredWork = inputs.map((input) => input.workId);
		item.isOriginLost =
			inputs.length === 0 || inputs.some((input) => input.isOriginLost);
		item.isSettled = false;
		whenSettled(inputs, (turn) => {
			// An input can lose its origin while the report waits for it.
			item.isOriginLost ||= inputs.some((input) => input.isOriginLost);
			// A child reports this continuation again, so it is open work itself.
			if (session.isRoot !== true) {
				openWork(turn, item.workId);
			}
			settle(item, turn);
		});
	};

	const enqueueInput = (
		sessionId: string,
		inboxId: string,
		data: InboxData["item"],
	) => {
		const session = trackSession(sessionId);
		const item = inboxItem(inboxId, data?.type, data?.delivery);
		if (item.type === "user") {
			for (const [callKey, call] of calls) {
				if (call.childSessionId === sessionId) {
					call.childInputs.push(item);
					item.pendingCalls += 1;
					item.isSettled = false;
					if (call.childInputs.length > MAX_TRACKED_ENTRIES) {
						calls.delete(callKey);
						abandonDelegation(call);
					}
				}
			}
		} else if (item.type === "synthetic") {
			const metadata = asRecord(asRecord(data?.payload)?.metadata);
			if (metadata?.source === "subagent" && nonEmpty(metadata.childID)) {
				const child = sessions.get(metadata.childID);
				trackReport(session, item, child?.unreportedInputs.splice(0) ?? []);
			} else if (metadata?.source === "shell") {
				// A background shell notice names no turn, so its continuation has no known
				// origin. A user-run shell notice has no job ID and starts no execution.
				item.isOriginLost = nonEmpty(metadata.jobID);
				item.isPassive = !item.isOriginLost;
			}
		}
		setBounded(session.pendingInbox, inboxId, item);
	};

	const cancelInput = (sessionId: string, inboxId: string) => {
		const session = sessions.get(sessionId);
		const item = session?.pendingInbox.get(inboxId);
		session?.pendingInbox.delete(inboxId);
		const coveredWork = item?.coveredWork;
		if (item !== undefined && coveredWork !== undefined) {
			whenSettled([item], (turn) =>
				closeWork(turn, [...coveredWork, item.workId]),
			);
		}
	};

	const deliverInput = (sessionId: string, inboxId: string) => {
		const session = sessions.get(sessionId);
		const item = session?.pendingInbox.get(inboxId);
		session?.pendingInbox.delete(inboxId);
		const execution = session?.execution;
		if (session === undefined || execution === undefined || item?.isPassive) {
			return;
		}
		if (
			item?.type === undefined ||
			item.isOriginLost ||
			(item.type === "user" && session.isRoot === undefined) ||
			(session.isRoot === true && !item.isSettled)
		) {
			execution.origin = "unknown";
		} else {
			execution.origin ??= "observed";
		}
		if (item === undefined) {
			return;
		}
		const { coveredWork } = item;
		if (item.type !== "user" && coveredWork === undefined) {
			return;
		}
		if (session.isRoot !== true) {
			execution.turnSources.push(item);
			if (execution.turnSources.length > MAX_TRACKED_ENTRIES) {
				execution.origin = "unknown";
				execution.turnSources = [];
			}
		}
		if (coveredWork !== undefined) {
			if (
				session.isRoot === true &&
				execution.turnSources.length === 0 &&
				execution.origin === "observed" &&
				item.turn !== undefined
			) {
				execution.turnSources.push(item);
			}
			const sources = currentTurnSources(session);
			if (sources.length > 0) {
				whenSettled(
					sources.includes(item) ? [...sources] : [...sources, item],
					(turn) => closeWork(turn, coveredWork),
				);
			}
			return;
		}
		if (session.isRoot !== true) {
			return;
		}
		const facts: ExecutionFact[] = [];
		if (execution.turnSources.length === 0) {
			if (execution.origin === "unknown") {
				return;
			}
			const key = { session_id: sessionId, first_user_message_id: inboxId };
			item.turn = { key, openWork: new Set(), outcomes: new Set() };
			execution.turnSources.push(item);
			facts.push({ kind: "turn_started", turn: key });
		}
		const turn = sharedTurn(execution.turnSources);
		if (turn !== undefined) {
			facts.push({
				kind: "input",
				turn: turn.key,
				entry_id: inboxId,
				delivery: item.delivery,
			});
			persist("turn", sessionId, facts);
		}
	};

	const startCall = (
		sessionId: string,
		callKey: string,
		tool: string | undefined,
	) => {
		if (tool !== SUBAGENT_TOOL) {
			return;
		}
		const call: TrackedCall = {
			workId: `call:${callKey}`,
			turnSources: [...currentTurnSources(sessions.get(sessionId))],
			childInputs: [],
		};
		const evicted = setBounded(calls, callKey, call);
		if (evicted !== undefined) {
			abandonDelegation(evicted);
		}
		whenSettled(call.turnSources, (turn) => openWork(turn, call.workId));
	};

	const delegateCall = (callKey: string, metadata: unknown) => {
		const call = calls.get(callKey);
		const childId = asRecord(metadata)?.sessionID;
		if (call !== undefined && nonEmpty(childId)) {
			call.childSessionId ??= childId;
			trackSession(childId).isRoot ??= false;
		}
	};

	const settleDelegation = (call: TrackedCall, isSuccess: boolean) => {
		const [delegated, ...others] = call.childInputs;
		// OpenCode enqueues the delegated input before the call succeeds, so the
		// only input of the call interval is the delegated one.
		if (isSuccess && delegated !== undefined && others.length === 0) {
			whenSettled(call.turnSources, (turn) => {
				if (!delegated.isSettled) {
					closeWork(turn, [call.workId]);
					openWork(turn, delegated.workId);
					settle(delegated, turn);
				}
			});
			return;
		}
		for (const input of call.childInputs) {
			input.pendingCalls -= 1;
			if (input.pendingCalls === 0 && !input.isSettled) {
				settle(input, undefined);
			}
		}
	};

	// The call stays open work of its turn, because its child work is unknown.
	const abandonDelegation = (call: TrackedCall) => {
		for (const input of call.childInputs) {
			if (!input.isSettled) {
				input.isOriginLost = true;
			}
		}
		settleDelegation(call, false);
	};

	const endCall = (callKey: string, isSuccess: boolean) => {
		const call = calls.get(callKey);
		if (call === undefined) {
			return;
		}
		calls.delete(callKey);
		settleDelegation(call, isSuccess);
		// Only a failed call without child inputs is known to have started no
		// child work.
		if (!isSuccess && call.childInputs.length === 0) {
			whenSettled(call.turnSources, (turn) => closeWork(turn, [call.workId]));
		}
	};

	const observeCall = (type: string, sessionId: string, data: ToolCallData) => {
		if (!nonEmpty(data.assistantMessageID) || !nonEmpty(data.id)) {
			return;
		}
		const callKey = JSON.stringify([
			sessionId,
			data.assistantMessageID,
			data.id,
		]);
		if (type === "session.tool.input.started") {
			startCall(sessionId, callKey, data.name);
		} else if (type === "session.tool.progress") {
			delegateCall(callKey, data.metadata);
		} else {
			endCall(callKey, type === "session.tool.success");
		}
	};

	const startStep = (
		sessionId: string,
		assistantMessageId: string,
		data: StepStartedData,
	): ExecutionFact[] => {
		const session = sessions.get(sessionId);
		const execution = session?.execution;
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
		let isStored = false;
		whenSettled([...currentTurnSources(session)], (turn) => {
			if (turn === undefined) {
				return;
			}
			const link: ExecutionFact = {
				kind: "step_linked",
				assistant_message_id: assistantMessageId,
				turn: turn.key,
			};
			if (isStored) {
				persist("request", sessionId, [link]);
			} else {
				facts.push(link);
			}
		});
		isStored = true;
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

	const recordUnreportedInputs = (
		session: TrackedSession,
		sessionId: string,
		execution: TrackedExecution | undefined,
	) => {
		const inputs = session.unreportedInputs;
		if (execution === undefined || execution.origin === "unknown") {
			inputs.push(lostInput());
		} else if (execution.turnSources.length === 0) {
			inputs.push(inboxItem(sessionId));
		}
		inputs.push(...(execution?.turnSources ?? []));
		if (inputs.length > MAX_TRACKED_ENTRIES) {
			session.unreportedInputs = [lostInput()];
		}
	};

	const endExecution = (
		sessionId: string,
		terminalType: string,
		reason: unknown,
	) => {
		const session = sessions.get(sessionId);
		if (session === undefined) {
			return;
		}
		const { execution } = session;
		session.execution = undefined;
		if (session.isRoot !== true) {
			recordUnreportedInputs(session, sessionId, execution);
			return;
		}
		const turn = sharedTurn(execution?.turnSources ?? []);
		if (turn === undefined) {
			return;
		}
		turn.outcomes.add(turnOutcome(terminalType, reason) ?? "unknown");
		const [outcome, ...others] = turn.outcomes;
		if (
			turn.openWork.size === 0 &&
			others.length === 0 &&
			outcome !== "unknown"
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
			enqueueInput(sessionId, data.inboxID, data.item);
		} else if (type === "session.inbox.delivered") {
			deliverInput(sessionId, data.inboxID);
		} else if (type === "session.inbox.cancelled") {
			cancelInput(sessionId, data.inboxID);
		} else if (type === "session.inbox.delivery.changed") {
			const item = sessions.get(sessionId)?.pendingInbox.get(data.inboxID);
			if (item !== undefined) {
				item.delivery = data.delivery;
			}
		}
	};

	const takeCompactionInputId = (sessionId: string): string | undefined => {
		const session = sessions.get(sessionId);
		const inputId = session?.compactionInputId;
		if (session !== undefined) {
			session.compactionInputId = undefined;
		}
		return inputId;
	};

	const startCompaction = (sessionId: string, inputId: unknown) => {
		if (nonEmpty(inputId)) {
			trackSession(sessionId).compactionInputId = inputId;
		} else {
			takeCompactionInputId(sessionId);
		}
	};

	const endCompaction = (
		isFailed: boolean,
		sessionId: string,
		eventId: unknown,
		{ inputID, reason, model, tokens, error }: CompactionData,
	) => {
		const startedInputId = takeCompactionInputId(sessionId);
		if (!nonEmpty(eventId) || asRecord(tokens) === undefined) {
			return;
		}
		// Only a failed compaction names its input. An ended one relies on its start,
		// which can belong to an earlier compaction when the reason is not manual.
		const endedInputId = reason === "manual" ? startedInputId : undefined;
		const inputId = isFailed ? inputID : endedInputId;
		persist("compaction", sessionId, [
			{
				kind: "compaction",
				event_id: eventId,
				input_id: nonEmpty(inputId) ? inputId : undefined,
				reason,
				model,
				tokens,
				error: isFailed
					? { type: error?.type, message: error?.message }
					: undefined,
			},
		]);
	};

	const observeUsage = (
		sessionId: string,
		eventId: unknown,
		tokens: unknown,
	) => {
		if (!nonEmpty(eventId) || asRecord(tokens) === undefined) {
			return;
		}
		persist("usage", sessionId, [
			{ kind: "usage_snapshot", event_id: eventId, tokens },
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
				trackSession(sessionId, true);
				setParent(sessionId, data.parentID);
				break;
			case "session.deleted":
				sessions.delete(sessionId);
				break;
			case "session.moved": {
				const known = sessions.get(sessionId);
				sessions.delete(sessionId);
				// A later report can still cover the inputs that the move discards.
				if (
					known !== undefined &&
					(known.execution !== undefined || known.unreportedInputs.length > 0)
				) {
					trackSession(sessionId).unreportedInputs = [lostInput()];
				}
				break;
			}
			case "session.inbox.enqueued":
			case "session.inbox.delivered":
			case "session.inbox.cancelled":
			case "session.inbox.delivery.changed":
				observeInbox(event.type, sessionId, data);
				break;
			case "session.execution.started":
				trackSession(sessionId).execution = { turnSources: [] };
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
			case "session.tool.input.started":
			case "session.tool.progress":
			case "session.tool.success":
			case "session.tool.failed":
				observeCall(event.type, sessionId, data);
				break;
			case "session.compaction.started":
				startCompaction(sessionId, data.inputID);
				break;
			case "session.compaction.ended":
				endCompaction(false, sessionId, event.id, data);
				break;
			case "session.compaction.failed":
				endCompaction(true, sessionId, event.id, data);
				break;
			case "session.usage.updated":
				observeUsage(sessionId, event.id, data.tokens);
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
