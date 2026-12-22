import { spawn } from "node:child_process";
import { readdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { StringDecoder } from "node:string_decoder";

const [cwd, agentDir, model, outPath] = process.argv.slice(2);
if (!cwd || !agentDir || !model || !outPath) {
	console.error(
		"usage: observation-driver.mjs <scratch-repo-cwd> <agent-dir> <model> <sessions-out>",
	);
	process.exit(1);
}

const LIMITATION_EXIT_CODE = 77;
const STEP_TIMEOUT_MS = 180_000;

const STEERED_PROMPT =
	"Use the bash tool to run exactly `sleep 5; echo sce-observation-smoke`, then reply with exactly: done";
const STEER = "Reply with exactly: steered";
const ABORTED_PROMPT =
	"Use the bash tool to run exactly `sleep 60; echo sce-observation-abort`, then reply with exactly: done";

class PiProcess {
	constructor(args) {
		this.waiters = new Set();
		this.child = spawn(
			"pi",
			["--approve", "--model", model, "--thinking", "low", ...args],
			{ cwd, stdio: ["pipe", "pipe", "inherit"] },
		);
		this.exited = new Promise((resolve, reject) => {
			this.child.on("error", reject);
			this.child.on("close", (code, signal) => resolve({ code, signal }));
		});
		// Pi frames records with LF only, and readline also splits on U+2028.
		const decoder = new StringDecoder("utf8");
		let buffer = "";
		this.child.stdout.on("data", (chunk) => {
			const lines = (buffer + decoder.write(chunk)).split("\n");
			buffer = lines.pop();
			for (const line of lines) {
				if (line.trim()) this.receive(JSON.parse(line));
			}
		});
	}

	receive(record) {
		if (
			record.type === "message_end" &&
			record.message.role === "assistant" &&
			record.message.stopReason === "error"
		) {
			console.error(
				`LIMITATION: provider request failed: ${record.message.errorMessage ?? "no message"}`,
			);
			this.child.kill("SIGKILL");
			process.exit(LIMITATION_EXIT_CODE);
		}
		for (const waiter of [...this.waiters]) waiter(record);
	}

	waitFor(description, matches) {
		let waiter;
		let timer;
		const matched = new Promise((resolve) => {
			waiter = (record) => matches(record) && resolve(record);
			this.waiters.add(waiter);
		});
		const timedOut = new Promise((_, reject) => {
			timer = setTimeout(
				() => reject(new Error(`timed out waiting for ${description}`)),
				STEP_TIMEOUT_MS,
			);
		});
		const ended = this.exited.then(({ code, signal }) => {
			throw new Error(
				`pi exited (${signal ?? code}) while waiting for ${description}`,
			);
		});
		const result = Promise.race([matched, timedOut, ended]).finally(() => {
			clearTimeout(timer);
			this.waiters.delete(waiter);
		});
		// Callers await some waits only after another step, which may fail first.
		result.catch(() => {});
		return result;
	}

	async request(command) {
		const response = this.waitFor(
			`the ${command.type} response`,
			(record) => record.type === "response" && record.command === command.type,
		);
		this.child.stdin.write(`${JSON.stringify(command)}\n`);
		const { success, data, error } = await response;
		if (!success) throw new Error(`${command.type} failed: ${error}`);
		return data;
	}

	async close() {
		this.child.stdin.end();
		const timer = setTimeout(() => this.child.kill("SIGKILL"), STEP_TIMEOUT_MS);
		const { code, signal } = await this.exited;
		clearTimeout(timer);
		if (code !== 0) throw new Error(`pi exited with ${signal ?? code}`);
	}
}

const isToolStart = (record) => record.type === "tool_execution_start";
const isSettled = (record) => record.type === "agent_settled";

async function interruptToolCall(pi, message, command) {
	const settled = pi.waitFor("agent_settled", isSettled);
	const toolStarted = pi.waitFor(
		"the model to call the bash tool",
		(record) => isToolStart(record) || isSettled(record),
	);
	await pi.request({ type: "prompt", message });
	if (!isToolStart(await toolStarted)) {
		throw new Error("the model settled without calling the bash tool");
	}
	await pi.request(command);
	await settled;
}

async function runRpcSession() {
	const pi = new PiProcess(["--mode", "rpc"]);
	await interruptToolCall(pi, STEERED_PROMPT, {
		type: "steer",
		message: STEER,
	});
	await interruptToolCall(pi, ABORTED_PROMPT, { type: "abort" });
	const { sessionId, sessionFile } = await pi.request({ type: "get_state" });
	await pi.close();
	return { id: sessionId, file: sessionFile };
}

async function runJsonSession(args) {
	const pi = new PiProcess(["--mode", "json", ...args]);
	const header = pi.waitFor("the session header", (r) => r.type === "session");
	await pi.close();
	const { id } = await header;
	const sessionsDir = join(agentDir, "sessions");
	const name = readdirSync(sessionsDir, { recursive: true }).find((path) =>
		path.endsWith(`_${id}.jsonl`),
	);
	if (!name) throw new Error(`no session file for ${id}`);
	return { id, file: join(sessionsDir, name) };
}

try {
	const rpc = await runRpcSession();
	const fork = await runJsonSession([
		"--fork",
		rpc.file,
		"Reply with exactly: forked",
	]);
	const json = await runJsonSession(["Reply with exactly: one"]);
	writeFileSync(
		outPath,
		JSON.stringify({
			rpc: {
				...rpc,
				steeredPrompt: STEERED_PROMPT,
				steer: STEER,
				abortedPrompt: ABORTED_PROMPT,
			},
			fork,
			json,
		}),
	);
	process.exit(0);
} catch (error) {
	console.error(`FAIL: ${error.message}`);
	process.exit(1);
}
