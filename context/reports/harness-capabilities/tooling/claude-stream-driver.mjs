// Drives one persistent `claude -p --input-format stream-json` process through a
// scripted list of steps and records every stdout record with a local receive
// timestamp. Used for multi-prompt, interrupt and background-turn experiments.
// Usage: node claude-stream-driver.mjs <steps.json> <out.jsonl> <claude> [claude args...]
// steps.json: [
//   { "send": "<prompt text>", "wait": "result" | <ms> },
//   { "interrupt": true, "after": <ms> },          // SDK control_request interrupt
//   { "waitResults": <n>, "timeout": <ms> },       // wait until n results seen in total
//   { "sleep": <ms> }
// ]
import { spawn } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { createInterface } from "node:readline";

const [stepsPath, outPath, claudeBin, ...claudeArgs] = process.argv.slice(2);
const steps = JSON.parse(readFileSync(stepsPath, "utf8"));
const child = spawn(
	claudeBin,
	["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", ...claudeArgs],
	{ stdio: ["pipe", "pipe", "inherit"] },
);
const record = (dir, value) =>
	appendFileSync(outPath, `${JSON.stringify({ recv_ts: new Date().toISOString(), dir, value })}\n`);

let results = 0;
const waiters = [];
createInterface({ input: child.stdout }).on("line", (line) => {
	let value;
	try {
		value = JSON.parse(line);
	} catch {
		value = { raw: line };
	}
	record("out", value);
	if (value.type === "result") results += 1;
	for (const waiter of [...waiters]) if (waiter.match(value)) waiter.resolve();
});

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const exited = new Promise((resolve) => child.on("exit", (code, signal) => { record("exit", { code, signal }); resolve(); }));
const waitFor = (match) =>
	new Promise((resolve) => {
		const waiter = { match, resolve: () => { waiters.splice(waiters.indexOf(waiter), 1); resolve(); } };
		waiters.push(waiter);
	});
const send = (value) => {
	record("in", value);
	child.stdin.write(`${JSON.stringify(value)}\n`);
};

let controlSeq = 0;
for (const step of steps) {
	if (step.sleep) { await sleep(step.sleep); continue; }
	if (step.interrupt) {
		await sleep(step.after ?? 0);
		send({ type: "control_request", request_id: `lab-${++controlSeq}`, request: { subtype: "interrupt" } });
		continue;
	}
	if (step.waitResults) {
		const target = step.waitResults;
		if (results < target) {
			await Promise.race([waitFor(() => results >= target), exited, sleep(step.timeout ?? 120000)]);
		}
		continue;
	}
	const target = results + 1;
	const done = step.wait === "result" ? waitFor(() => results >= target) : null;
	send({ type: "user", message: { role: "user", content: step.send } });
	if (done) await Promise.race([done, exited, sleep(step.timeout ?? 120000)]);
	if (typeof step.wait === "number") await sleep(step.wait);
}
child.stdin.end();
await Promise.race([exited, sleep(15000)]);
if (child.exitCode === null && child.signalCode === null) child.kill("SIGTERM");
await Promise.race([exited, sleep(5000)]);
process.exit(0);
