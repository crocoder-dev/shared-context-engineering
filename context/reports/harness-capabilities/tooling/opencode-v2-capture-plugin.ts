// OpenCode 2.x capture plugin for harness capability experiments (observe-only unless OC_CAP_DENY set).
import fs from "node:fs"
const LOG = process.env.OC_PROBE_LOG || "/tmp/oc-v2-capture.jsonl"
const DENY = process.env.OC_CAP_DENY || ""
let seq = 0
const clip = (v: unknown) => {
  try {
    return JSON.parse(JSON.stringify(v, (_k, x) => (typeof x === "bigint" ? String(x) : typeof x === "string" && x.length > 4000 ? x.slice(0, 4000) + "…[cut]" : typeof x === "function" ? "[fn]" : x)))
  } catch (e) { return `[unserializable: ${String(e)}]` }
}
const rec = (source: string, event: string, payload: unknown) =>
  fs.appendFileSync(LOG, JSON.stringify({ seq: ++seq, recv_ts: new Date().toISOString(), source, event, payload: clip(payload) }) + "\n")

export default {
  id: "lab.capture",
  setup: async (ctx: any) => {
    rec("plugin", "setup", { app: ctx.app, location: ctx.location })
    ;(async () => {
      try {
        for await (const ev of ctx.event.subscribe()) {
          if (ev?.type === "message.part.delta" || ev?.type === "session.text.delta" || ev?.type === "session.reasoning.delta" || ev?.type === "session.tool.input.delta") { rec("event", ev.type, { ...ev, data: undefined, properties: undefined, _delta: "omitted" }); continue }
          rec("event", ev?.type ?? "?", ev)
        }
      } catch (e: any) { rec("plugin", "subscribe.error", String(e?.message ?? e)) }
    })()
    await ctx.tool.hook("execute.before", (i: any) => {
      rec("hook", "tool.execute.before", i)
      if (DENY && JSON.stringify(i?.input ?? "").includes(DENY)) { rec("hook", "tool.execute.before.deny", { tool: i?.tool }); throw new Error(`LAB_DENY: command contains ${DENY}`) }
    })
    await ctx.tool.hook("execute.after", (i: any) => rec("hook", "tool.execute.after", i))
    await ctx.shell.hook("create.before", (i: any) => rec("hook", "shell.create.before", { ...i, env: Object.keys(i?.env ?? {}).length + " keys" }))
    await ctx.permission.hook("evaluate", (i: any) => rec("hook", "permission.evaluate", i))
    for (const h of ["prompt", "context", "compaction", "title", "fork", "retry", "generate", "model.request", "experimental.idle"]) {
      await ctx.session.hook(h, (i: any) => rec("hook", `session.${h}`, h === "context" || h === "model.request" || h === "generate" ? { keys: Object.keys(i ?? {}), sessionID: i?.sessionID, model: i?.model, agent: i?.agent } : i))
    }
  },
}
