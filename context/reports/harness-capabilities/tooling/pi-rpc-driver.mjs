// Drives `pi --mode rpc` through a scripted list of steps and records every
// stdout record with a local receive timestamp.
// Usage: node pi-rpc-driver.mjs <steps.json> <out.jsonl> <pi> [pi args...]
// steps.json: [{ "send": {...rpc command...}, "wait": "settled" | "response" | <ms> }, ...]
// A step with "shell": "<cmd>" and "after": <ms> runs a local command (simulated human edit).
// A step with "signal": "SIGINT" | "SIGKILL" and "after": <ms> signals the process.
import { execSync, spawn } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { createInterface } from "node:readline";

const [stepsPath, outPath, piBin, ...piArgs] = process.argv.slice(2);
const steps = JSON.parse(readFileSync(stepsPath, "utf8"));
const child = spawn(piBin, ["--mode", "rpc", ...piArgs], { stdio: ["pipe", "pipe", "inherit"] });
const waiters = [];
const record = (dir, value) =>
	appendFileSync(outPath, `${JSON.stringify({ recv_ts: new Date().toISOString(), dir, value })}\n`);

createInterface({ input: child.stdout }).on("line", (line) => {
	let value;
	try {
		value = JSON.parse(line);
	} catch {
		value = { raw: line };
	}
	if (value.type === "message_update") value = { type: value.type, streamType: value.assistantMessageEvent?.type };
	record("out", value);
	for (const waiter of [...waiters]) if (waiter.match(value)) waiter.resolve();
});

const waitFor = (match) =>
	new Promise((resolve) => {
		const waiter = { match, resolve: () => { waiters.splice(waiters.indexOf(waiter), 1); resolve(); } };
		waiters.push(waiter);
	});
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const exited = new Promise((resolve) => child.on("exit", (code, signal) => { record("exit", { code, signal }); resolve(); }));

for (const step of steps) {
	if (step.signal) {
		await sleep(step.after ?? 0);
		record("signal", { signal: step.signal });
		child.kill(step.signal);
		continue;
	}
	if (step.shell) {
		await sleep(step.after ?? 0);
		record("shell", { command: step.shell });
		execSync(step.shell, { stdio: "ignore" });
		continue;
	}
	if (step.sleep) {
		await sleep(step.sleep);
		continue;
	}
	const settled = step.wait === "settled" ? waitFor((v) => v.type === "agent_settled") : null;
	const response = step.wait === "response" ? waitFor((v) => v.type === "response" && v.command === step.send.type) : null;
	record("in", step.send);
	child.stdin.write(`${JSON.stringify(step.send)}\n`);
	if (settled) await Promise.race([settled, exited, sleep(170000)]);
	if (response) await Promise.race([response, exited, sleep(170000)]);
	if (typeof step.wait === "number") await sleep(step.wait);
}
child.stdin.end();
await Promise.race([exited, sleep(5000)]);
if (child.exitCode === null && child.signalCode === null) child.kill("SIGTERM");
await Promise.race([exited, sleep(5000)]);
process.exit(0);
