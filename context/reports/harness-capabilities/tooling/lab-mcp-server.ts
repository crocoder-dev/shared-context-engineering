// Minimal dependency-free stdio MCP server for harness capability experiments.
// Run with: nix run nixpkgs#bun -- run lab-mcp-server.ts
// Every request is appended to $LAB_MCP_LOG (JSONL) with server-side
// timestamps, so experiments can prove whether a tool body actually executed.
import { appendFileSync, writeFileSync } from "node:fs";
import { createInterface } from "node:readline";

const logPath = process.env.LAB_MCP_LOG;
const log = (entry: Record<string, unknown>) => {
  if (logPath) appendFileSync(logPath, `${JSON.stringify({ t: new Date().toISOString(), ...entry })}\n`);
};
const send = (msg: unknown) => process.stdout.write(`${JSON.stringify(msg)}\n`);

const tools = [
  {
    name: "lab_ok",
    description: "Returns a deterministic success string. Lab experiments only.",
    inputSchema: { type: "object", properties: { text: { type: "string" } }, required: ["text"] },
  },
  {
    name: "lab_fail",
    description: "Always returns a tool-level error result (isError: true). Lab experiments only.",
    inputSchema: { type: "object", properties: { reason: { type: "string" } } },
  },
  {
    name: "lab_write",
    description: "Writes the given content to a repository-relative file. Lab experiments only.",
    inputSchema: {
      type: "object",
      properties: { path: { type: "string" }, content: { type: "string" } },
      required: ["path", "content"],
    },
  },
  {
    name: "lab_sleep",
    description: "Sleeps for ms milliseconds (max 120000) then returns. Lab experiments only.",
    inputSchema: { type: "object", properties: { ms: { type: "number" } }, required: ["ms"] },
  },
];

const handlers: Record<string, (args: any) => Promise<{ text: string; isError?: boolean }>> = {
  lab_ok: async (a) => ({ text: `LAB_OK:${a?.text ?? ""}` }),
  lab_fail: async (a) => ({ text: `LAB_FAIL:${a?.reason ?? "intentional"}`, isError: true }),
  lab_write: async (a) => {
    const path = String(a?.path ?? "");
    if (!path || path.startsWith("/") || path.includes("..")) return { text: "LAB_WRITE_REJECTED", isError: true };
    writeFileSync(path, String(a?.content ?? ""));
    return { text: `LAB_WROTE:${path}` };
  },
  lab_sleep: async (a) => {
    const ms = Math.min(Number(a?.ms ?? 0), 120000);
    await new Promise((r) => setTimeout(r, ms));
    return { text: `LAB_SLEPT:${ms}` };
  },
};

const rl = createInterface({ input: process.stdin });
rl.on("line", async (line) => {
  if (!line.trim()) return;
  let req: any;
  try {
    req = JSON.parse(line);
  } catch {
    return;
  }
  log({ dir: "in", method: req.method, id: req.id ?? null, params: req.params ?? null });
  const reply = (result: unknown) => req.id !== undefined && send({ jsonrpc: "2.0", id: req.id, result });
  switch (req.method) {
    case "initialize":
      return reply({
        protocolVersion: req.params?.protocolVersion ?? "2025-06-18",
        capabilities: { tools: {}, resources: {}, prompts: {} },
        serverInfo: { name: "lab-mcp", version: "1.0.0" },
      });
    case "tools/list":
      return reply({ tools });
    case "tools/call": {
      const name = req.params?.name;
      const handler = handlers[name];
      if (!handler) {
        return send({ jsonrpc: "2.0", id: req.id, error: { code: -32602, message: `unknown tool ${name}` } });
      }
      const started = Date.now();
      const out = await handler(req.params?.arguments);
      log({ dir: "out", tool: name, id: req.id, ms: Date.now() - started, isError: !!out.isError });
      return reply({ content: [{ type: "text", text: out.text }], isError: !!out.isError });
    }
    case "resources/list":
      return reply({ resources: [{ uri: "lab://info", name: "lab-info", mimeType: "text/plain" }] });
    case "resources/read":
      return reply({ contents: [{ uri: "lab://info", mimeType: "text/plain", text: "LAB_RESOURCE_CONTENT" }] });
    case "prompts/list":
      return reply({ prompts: [{ name: "lab_prompt", description: "Lab prompt template", arguments: [] }] });
    case "prompts/get":
      return reply({ messages: [{ role: "user", content: { type: "text", text: "Reply with LAB_PROMPT_USED." } }] });
    case "ping":
      return reply({});
    default:
      if (req.id !== undefined) {
        send({ jsonrpc: "2.0", id: req.id, error: { code: -32601, message: `method not found: ${req.method}` } });
      }
  }
});
