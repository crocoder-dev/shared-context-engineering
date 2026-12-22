// Compares the stored Pi rows with Pi's own session files, which SCE never reads.
import { readFileSync } from "node:fs";
import { isDeepStrictEqual } from "node:util";

const [sessionsPath, observationsPath, partsPath] = process.argv.slice(2);
if (!sessionsPath || !observationsPath || !partsPath) {
	console.error(
		"usage: observation-check.mjs <sessions> <observations> <tool-parts>",
	);
	process.exit(1);
}

const readJsonLines = (path) =>
	readFileSync(path, "utf8")
		.split("\n")
		.filter((line) => line.trim())
		.map((line) => JSON.parse(line));

const sessions = JSON.parse(readFileSync(sessionsPath, "utf8"));
const observations = readJsonLines(observationsPath);
const parts = readJsonLines(partsPath);
let failed = false;

function check(description, actual, expected) {
	if (isDeepStrictEqual(actual, expected)) {
		console.log(`OK: ${description} = ${actual.length}`);
		return;
	}
	failed = true;
	console.error(
		`FAIL: ${description}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`,
	);
}

function requireScenario(description, holds) {
	if (!holds) {
		console.error(`FAIL: the Pi session does not contain ${description}`);
		process.exit(1);
	}
}

const readMessages = (file) =>
	readJsonLines(file).filter((entry) => entry.type === "message");
const withRole = (messages, role) =>
	messages.filter((entry) => entry.message.role === role);
const ids = (entries) => entries.map((entry) => entry.id).sort();
const textOf = ({ message }) =>
	typeof message.content === "string"
		? message.content
		: message.content.map((block) => block.text ?? "").join("");

function storedFacts(sessionId) {
	const payloads = observations
		.filter((row) => row.session_id === `pi_${sessionId}`)
		.map((row) => row.payload);
	const rowsOf = (type, toRow) =>
		payloads
			.filter((payload) => payload.type === type)
			.map(toRow)
			.sort();
	return {
		turns: rowsOf("turn_started", ({ turn }) => turn.entry_id),
		terminals: rowsOf("turn_ended", ({ turn, outcome }) => [
			turn.entry_id,
			outcome,
		]),
		inputs: rowsOf("input_observed", ({ turn, entry_id, delivery }) => [
			entry_id,
			turn.entry_id,
			delivery ?? null,
		]),
		requests: rowsOf("request_ended", ({ request, outcome, usage }) => [
			request.entry_id,
			outcome,
			usage.state,
		]),
		links: rowsOf("request_turn_linked", ({ request, turn }) => [
			request.entry_id,
			turn.entry_id,
		]),
	};
}

function checkSingleRequestSession(label, session, messages) {
	const users = ids(withRole(messages, "user"));
	const requests = ids(withRole(messages, "assistant"));
	requireScenario(
		`one new user entry and one new request (${label})`,
		users.length === 1 && requests.length === 1,
	);
	const [turn] = users;
	const [request] = requests;
	const stored = storedFacts(session.id);
	check(`${label} turns`, stored.turns, [turn]);
	check(`${label} inputs`, stored.inputs, [[turn, turn, null]]);
	check(`${label} requests`, stored.requests, [
		[request, "completed", "final"],
	]);
	check(`${label} request links`, stored.links, [[request, turn]]);
	check(`${label} completed turns`, stored.terminals, [[turn, "completed"]]);
}

const rpcMessages = readMessages(sessions.rpc.file);
const userEntryId = (text) =>
	withRole(rpcMessages, "user").find((entry) => textOf(entry) === text)?.id;
const steeredTurn = userEntryId(sessions.rpc.steeredPrompt);
const steer = userEntryId(sessions.rpc.steer);
const abortedTurn = userEntryId(sessions.rpc.abortedPrompt);
requireScenario(
	"the prompt, steer, and aborted prompt entries",
	steeredTurn && steer && abortedTurn,
);

const abortedTurnStart = rpcMessages.findIndex(
	(entry) => entry.id === abortedTurn,
);
const steeredRequests = ids(
	withRole(rpcMessages.slice(0, abortedTurnStart), "assistant"),
);
const abortedTurnMessages = withRole(
	rpcMessages.slice(abortedTurnStart),
	"assistant",
);
const cancelledRequests = ids(
	abortedTurnMessages.filter((entry) => entry.message.stopReason === "aborted"),
);
requireScenario(
	"at least two requests in the steered prompt",
	steeredRequests.length >= 2,
);
requireScenario("one aborted request", cancelledRequests.length === 1);

const rpc = storedFacts(sessions.rpc.id);
check("rpc turns", rpc.turns, [steeredTurn, abortedTurn].sort());
check(
	"rpc steering inputs",
	rpc.inputs.filter(([, , delivery]) => delivery !== null),
	[[steer, steeredTurn, "steer"]],
);
check(
	"rpc prompt inputs",
	rpc.inputs.filter(([, , delivery]) => delivery === null),
	[
		[steeredTurn, steeredTurn, null],
		[abortedTurn, abortedTurn, null],
	].sort(),
);
check(
	"steered turn requests",
	rpc.links.filter(([, turn]) => turn === steeredTurn),
	steeredRequests.map((request) => [request, steeredTurn]),
);
check(
	"aborted turn requests",
	rpc.links.filter(([, turn]) => turn === abortedTurn),
	ids(abortedTurnMessages).map((request) => [request, abortedTurn]),
);
check(
	"rpc completed requests with final usage",
	rpc.requests.filter(([, outcome]) => outcome === "completed"),
	ids(withRole(rpcMessages, "assistant"))
		.filter((request) => !cancelledRequests.includes(request))
		.map((request) => [request, "completed", "final"]),
);
check(
	"rpc cancelled requests with provisional usage",
	rpc.requests.filter(([, outcome]) => outcome !== "completed"),
	cancelledRequests.map((request) => [request, "cancelled", "provisional"]),
);
check(
	"rpc turn outcomes",
	rpc.terminals,
	[
		[steeredTurn, "completed"],
		[abortedTurn, "interrupted"],
	].sort(),
);

const toolResults = withRole(rpcMessages, "toolResult").map(
	(entry) => entry.message,
);
requireScenario("a finished and an aborted tool call", toolResults.length >= 2);
check(
	"rpc tool parts",
	parts
		.filter((part) => part.session_id === `pi_${sessions.rpc.id}`)
		.map(({ tool_call_id, type, status, agent_id, agent_type }) => [
			tool_call_id,
			type,
			status,
			agent_id,
			agent_type,
		])
		.sort(),
	toolResults
		.flatMap(({ toolCallId, isError }) => [
			[toolCallId, "tool_call", "requested", null, null],
			isError
				? [toolCallId, "tool_failure", "error", null, null]
				: [toolCallId, "tool_result", "success", null, null],
		])
		.sort(),
);

const copiedIds = new Set(ids(rpcMessages));
const forkMessages = readMessages(sessions.fork.file);
requireScenario(
	"copied history in the fork",
	forkMessages.some((entry) => copiedIds.has(entry.id)),
);
checkSingleRequestSession(
	"fork",
	sessions.fork,
	forkMessages.filter((entry) => !copiedIds.has(entry.id)),
);
checkSingleRequestSession(
	"json",
	sessions.json,
	readMessages(sessions.json.file),
);

check(
	"observed Pi sessions",
	[...new Set(observations.map((row) => row.session_id))].sort(),
	[sessions.rpc, sessions.fork, sessions.json]
		.map(({ id }) => `pi_${id}`)
		.sort(),
);

process.exit(failed ? 1 : 0);
