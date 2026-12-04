import { expect, test } from "bun:test"

import type { McpServer } from "@/mcp-servers/api"
import { CONSENT_NEEDED, COMMAND_EMPTY, DEFAULT_TIMEOUT_MS, draftOf, ENTRY_VALUE_EMPTY, fieldsOf, NAME_INVALID, NAME_TAKEN, NEW_ENTRY, problemsOf, VALUE_FOR_NEW_DESTINATION, type ServerTarget } from "@/mcp-servers/form"
import { liveText, NOT_RUNNING, reachText, unlendableText, UNLENDABLE_FALLBACK } from "@/mcp-servers/text"

const SUMMARY = ["npx", "-y", "…"]
const STDIO: McpServer = { name: "docs", enabled: true, timeout: DEFAULT_TIMEOUT_MS, transport: "stdio", command: SUMMARY, environment: [{ name: "TOKEN" }], headers: [], live: {} }
const HTTP: McpServer = {
  name: "remote", enabled: true, timeout: 60_000, transport: "http", url: "https://mcp.example.com/mcp", environment: [], headers: [{ name: "X-Team" }],
  oauth: { client_id: "caudra", client_secret: {}, callback_port: 8123 }, live: {},
}
const edit = (server: McpServer): ServerTarget => ({ kind: "edit", server })

test("an edit that leaves the program empty keeps the saved command and never sends the summary back", () => {
  const draft = draftOf(fieldsOf(edit(STDIO)), edit(STDIO))

  expect(draft).toEqual({ command: null, environment: { TOKEN: null } })
  expect(JSON.stringify(draft)).not.toContain("…")
})

test("a new command asks for every saved value again", () => {
  const fields = { ...fieldsOf(edit(STDIO)), program: "uvx" }

  expect(problemsOf(fields, edit(STDIO), []).environment).toBe(VALUE_FOR_NEW_DESTINATION)
  expect(draftOf({ ...fields, args: "server\n\n--stdio", environment: [{ ...fields.environment[0]!, value: "secret" }] }, edit(STDIO))).toEqual({ command: ["uvx", "server", "--stdio"], environment: { TOKEN: "secret" } })
})

test("an edit keeps saved headers, the client secret and the callback, and resets a cleared timeout", () => {
  const fields = { ...fieldsOf(edit(HTTP)), timeout: "" }

  expect(draftOf(fields, edit(HTTP))).toEqual({
    timeout: DEFAULT_TIMEOUT_MS,
    url: HTTP.url,
    headers: { "X-Team": null },
    oauth: { client_id: "caudra", client_secret: null, callback_port: 8123 },
  })
})

test("an address that hides a query starts empty, so the page never sends the redacted one back", () => {
  expect(fieldsOf(edit({ ...HTTP, url: "https://mcp.example.com/mcp?key=REDACTED" })).url).toBe("")
  expect(fieldsOf(edit({ ...HTTP, url: "{env:DOCS_URL}" })).url).toBe("{env:DOCS_URL}")
})

test.each([
  [{ name: "docs" }, "name", NAME_TAKEN],
  [{ name: "my server" }, "name", NAME_INVALID],
  [{ transport: "stdio" as const }, "program", COMMAND_EMPTY],
  [{ url: "http://mcp.lan/mcp" }, "allowHttp", CONSENT_NEEDED],
  [{ url: "https://mcp.example.com/mcp", headers: [{ ...NEW_ENTRY, name: "X-Key" }] }, "headers", ENTRY_VALUE_EMPTY],
])("a new server with %p is refused at %s", (changed, field, problem) => {
  const target: ServerTarget = { kind: "new" }

  expect(problemsOf({ ...fieldsOf(target), name: "fresh", ...changed }, target, ["docs"])).toMatchObject({ [field]: problem })
})

test("plain HTTP to loopback needs no consent", () => {
  const target: ServerTarget = { kind: "new" }

  expect(problemsOf({ ...fieldsOf(target), name: "local", url: "http://127.0.0.1:9000/mcp" }, target, [])).toEqual({})
})

test("the reach of a change reads in plain words", () => {
  expect(reachText({ sessions: 0, server_sets: 0 })).toBe("No session runs on the node now, so sessions use it as they start.")
  expect(reachText({ sessions: 1, server_sets: 1 })).toBe("1 running session picked it up.")
  expect(reachText({ sessions: 3, server_sets: 1 })).toBe("3 running sessions picked it up. They share 1 set of server connections.")
})

test("where sessions stand with a server lists the worst first", () => {
  expect(liveText({})).toBe(NOT_RUNNING)
  expect(liveText({ connected: 2, failed: 1 })).toBe("Failed in 1 session, connected in 2 sessions")
})

test("an unknown unlendable code falls back to what the hub said, then to a general reason", () => {
  expect(unlendableText("stdio", "the hub's words")).toContain("runs as a command")
  expect(unlendableText("unsupported_version", "the hub's words")).toBe("the hub's words")
  expect(unlendableText(undefined, undefined)).toBe(UNLENDABLE_FALLBACK)
})
