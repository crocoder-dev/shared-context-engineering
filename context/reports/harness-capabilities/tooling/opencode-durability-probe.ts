// OpenCode 2.x research plugin for E33 (observation durability at process exit).
// Observe-only. Every delivered bus event of interest is appended synchronously to
// $OC_DUR_DIR/delivered.jsonl. OC_DUR_MODE selects how a "persistence" of the same
// event is attempted, emulating a consumer that needs ~OC_DUR_DELAY_MS per record:
//   async-child  await a spawned `sh -c 'sleep; append'` per event, in order (the SCE
//                agent-trace plugin's pattern: async spawn, awaited inside the for-await loop)
//   sync-child   execFileSync of the same command (blocks the plugin's event loop)
//   timer        await setTimeout(delay) then appendFileSync
//   idle-hook    async session.hook("experimental.idle") that sleeps, then appends
//   shutdown     on location.shutdown, sleep then append (tests whether exit waits)
//   idle-flush   buffer records in memory on delivery; the awaited experimental.idle hook
//                persists the buffer through one async child
//   exit-flush   buffer records in memory; a synchronous process "exit" listener writes them
// Independently of mode, a process "exit" listener appends synchronously, to test
// whether exit handlers run in the standalone process.
import { execFileSync, spawn } from "node:child_process"
import fs from "node:fs"

const DIR = process.env.OC_DUR_DIR || "/tmp/oc-dur"
const MODE = process.env.OC_DUR_MODE || "async-child"
const DELAY = Number(process.env.OC_DUR_DELAY_MS || "300")
const TRACKED = new Set([
  "session.step.started", "session.step.ended", "session.text.ended", "session.reasoning.ended",
  "session.usage.updated", "session.execution.started", "session.execution.succeeded",
  "session.execution.interrupted", "session.execution.failed", "location.shutdown",
])
fs.mkdirSync(DIR, { recursive: true })
const now = () => new Date().toISOString()
const append = (file: string, value: unknown) => fs.appendFileSync(`${DIR}/${file}`, JSON.stringify(value) + "\n")
const key = (ev: any) => ({ id: ev?.id, type: ev?.type, sessionID: ev?.data?.sessionID ?? ev?.properties?.sessionID })
const content = (ev: any) => ({ messageID: ev?.data?.assistantMessageID, agent: ev?.data?.agent, text: ev?.data?.text })
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms))
const shellAppend = (line: string) => `sleep ${DELAY / 1000}; printf '%s\\n' '${line.replace(/'/g, "")}' >> '${DIR}/persisted.jsonl'`

async function persist(ev: any) {
  const line = JSON.stringify({ ...key(ev), mode: MODE })
  if (MODE === "async-child") {
    await new Promise<void>((resolve) => {
      const child = spawn("sh", ["-c", shellAppend(line)], { stdio: "ignore" })
      child.on("close", () => resolve())
      child.on("error", () => resolve())
    })
  } else if (MODE === "sync-child") {
    execFileSync("sh", ["-c", shellAppend(line)], { stdio: "ignore" })
  } else if (MODE === "timer") {
    await sleep(DELAY)
    append("persisted.jsonl", JSON.parse(line))
  }
}

export default {
  id: "lab.durability-probe",
  setup: async (ctx: any) => {
    append("lifecycle.jsonl", { ts: now(), what: "setup", mode: MODE, delay: DELAY, pid: process.pid })
    process.on("exit", (code: number) => append("lifecycle.jsonl", { ts: now(), what: "process.exit", code }))
    const buffer: unknown[] = []
    if (MODE === "exit-flush") {
      process.on("exit", () => { for (const r of buffer.splice(0)) append("persisted.jsonl", r) })
    }
    if (MODE === "idle-flush") {
      await ctx.session.hook("experimental.idle", async () => {
        const lines = buffer.splice(0).map((r) => JSON.stringify(r).replace(/'/g, "")).join("\n")
        await new Promise<void>((resolve) => {
          const child = spawn("sh", ["-c", `sleep ${DELAY / 1000}; printf '%s\\n' '${lines}' >> '${DIR}/persisted.jsonl'`], { stdio: "ignore" })
          child.on("close", () => resolve())
          child.on("error", () => resolve())
        })
      })
    }
    if (MODE === "idle-hook") {
      await ctx.session.hook("experimental.idle", async (input: any) => {
        append("lifecycle.jsonl", { ts: now(), what: "idle.start", sessionID: input?.sessionID })
        await sleep(DELAY)
        append("persisted.jsonl", { type: "experimental.idle", sessionID: input?.sessionID, mode: MODE })
        append("lifecycle.jsonl", { ts: now(), what: "idle.done" })
      })
    }
    ;(async () => {
      for await (const ev of ctx.event.subscribe()) {
        if (!TRACKED.has(ev?.type)) continue
        append("delivered.jsonl", { ts: now(), ...key(ev), ...content(ev) })
        if (MODE === "shutdown" && ev.type === "location.shutdown") {
          await sleep(DELAY)
          append("persisted.jsonl", { ...key(ev), mode: MODE })
          continue
        }
        if (MODE === "idle-flush" || MODE === "exit-flush") buffer.push({ ...key(ev), mode: MODE })
        if (["async-child", "sync-child", "timer"].includes(MODE)) await persist(ev)
      }
    })().catch((e) => append("lifecycle.jsonl", { ts: now(), what: "subscribe.error", error: String(e) }))
  },
}
