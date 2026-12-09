/** A stdio MCP server for specs, run with bun: one tool, `echo`, that answers its `text`. It marks the tool read-only,
 * which Caudra trusts only of servers it recognises. */
import { createInterface } from "node:readline"

export const STUB_TOOL = "echo"
const METHOD_NOT_FOUND = -32601

type Request = { id?: number | string; method: string; params?: { protocolVersion?: string; arguments?: { text?: string } } }

function answer(request: Request): unknown {
  switch (request.method) {
    case "initialize":
      return { protocolVersion: request.params?.protocolVersion, capabilities: { tools: {} }, serverInfo: { name: "e2e-stub", version: "1.0.0" } }
    case "ping":
      return {}
    case "tools/list":
      return {
        tools: [{
          name: STUB_TOOL,
          description: "Answers the text it is given.",
          inputSchema: { type: "object", properties: { text: { type: "string" } } },
          annotations: { readOnlyHint: true },
        }],
      }
    case "tools/call":
      return { content: [{ type: "text", text: request.params?.arguments?.text ?? "" }] }
  }
  return undefined
}

if (import.meta.main) {
  for await (const line of createInterface({ input: process.stdin })) {
    if (line.trim() === "") continue
    const request = JSON.parse(line) as Request
    if (request.id === undefined) continue
    const result = answer(request)
    const reply = result === undefined
      ? { jsonrpc: "2.0", id: request.id, error: { code: METHOD_NOT_FOUND, message: `No method ${request.method}` } }
      : { jsonrpc: "2.0", id: request.id, result }
    process.stdout.write(JSON.stringify(reply) + "\n")
  }
}
