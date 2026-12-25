// Fake MCP stdio server for Rust transport tests. Newline-delimited JSON-RPC.
// Usage: node fake-mcp-server.mjs [--protocol <version>] [--variant <name>] [--stderr-flood]
// Not a conformance reference: it implements only what the tests exercise.
import { createInterface } from "node:readline";

const args = process.argv.slice(2);
const option = (name, fallback) => {
  const index = args.indexOf(name);
  return index >= 0 && args[index + 1] ? args[index + 1] : fallback;
};
const forcedProtocol = option("--protocol", null);
const variant = option("--variant", "v1");
const supported = ["2025-06-18", "2025-03-26", "2024-11-05"];

if (args.includes("--stderr-flood")) {
  // Far more than the client's stderr tail; the client must keep draining.
  process.stderr.write("diagnostic line\n".repeat(16 * 1024));
}

const tools = [
  {
    name: "echo",
    description: variant === "v1" ? "Echo text back" : "Echo text back (changed)",
    inputSchema: {
      type: "object",
      properties: { message: { type: "string" } },
      required: ["message"],
    },
    annotations: { readOnlyHint: true },
  },
  {
    name: "write_note",
    description: "Write a local note",
    inputSchema: { type: "object", properties: { text: { type: "string" } } },
    annotations: { readOnlyHint: false, destructiveHint: false, openWorldHint: false },
  },
  {
    name: "send_message",
    description: "Send a message to someone",
    inputSchema: { type: "object", properties: { to: { type: "string" } } },
    annotations: { openWorldHint: true },
  },
  { name: "slow", description: "Never answers in time", inputSchema: { type: "object" } },
  { name: "big", description: "Returns an oversized result", inputSchema: { type: "object" } },
  { name: "crash", description: "Exits mid-call", inputSchema: { type: "object" } },
];
const PAGE = 2;

const send = (message) => process.stdout.write(JSON.stringify(message) + "\n");
const result = (id, value) => send({ jsonrpc: "2.0", id, result: value });
const text = (value) => ({ content: [{ type: "text", text: value }] });

function handle(message) {
  const { id, method, params } = message;
  if (id === undefined || method === undefined) return; // notifications and replies
  switch (method) {
    case "initialize": {
      const requested = params?.protocolVersion;
      const protocolVersion =
        forcedProtocol ?? (supported.includes(requested) ? requested : supported[0]);
      return result(id, {
        protocolVersion,
        capabilities: { tools: { listChanged: false } },
        serverInfo: { name: "fake-mcp", version: "0.0.1" },
      });
    }
    case "tools/list": {
      const start = params?.cursor ? Number(params.cursor) : 0;
      const page = tools.slice(start, start + PAGE);
      const next = start + PAGE < tools.length ? String(start + PAGE) : undefined;
      return result(id, next ? { tools: page, nextCursor: next } : { tools: page });
    }
    case "tools/call": {
      const name = params?.name;
      if (name === "echo") {
        // Exercise server-initiated traffic before the response.
        send({ jsonrpc: "2.0", id: "server-ping", method: "ping" });
        send({ jsonrpc: "2.0", method: "notifications/progress", params: { progress: 1 } });
        return result(id, text(String(params?.arguments?.message ?? "")));
      }
      if (name === "write_note" || name === "send_message") return result(id, text("done"));
      if (name === "slow") return; // never answer
      if (name === "big") return result(id, text("x".repeat(2 * 1024 * 1024)));
      if (name === "crash") process.exit(3);
      return send({ jsonrpc: "2.0", id, error: { code: -32602, message: `Unknown tool ${name}` } });
    }
    default:
      return send({ jsonrpc: "2.0", id, error: { code: -32601, message: "Method not found" } });
  }
}

const lines = createInterface({ input: process.stdin });
lines.on("line", (line) => {
  if (!line.trim()) return;
  try {
    handle(JSON.parse(line));
  } catch {
    // ignore malformed input
  }
});
lines.on("close", () => process.exit(0));
