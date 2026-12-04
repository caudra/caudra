import { expect, test } from "bun:test"

import { Refused } from "@/lib/api"
import type { McpServer } from "@/mcp-servers/api"
import {
  asksConsent,
  CONSENT_NEEDED,
  COMMAND_EMPTY,
  DEFAULT_TIMEOUT_MS,
  draftOf,
  endsSignIn,
  ENTRY_VALUE_EMPTY,
  fieldsOf,
  NAME_INVALID,
  NAME_TAKEN,
  NEW_ENTRY,
  problemsOf,
  SECRET_FOR_NEW_DESTINATION,
  TIMEOUT_INVALID,
  VALUE_FOR_NEW_DESTINATION,
  withUrl,
  type ServerTarget,
} from "@/mcp-servers/form"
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

test("an edit keeps the saved address as written, saved headers, the client secret and the callback, and resets a cleared timeout", () => {
  const fields = { ...fieldsOf(edit(HTTP)), timeout: "" }

  expect(draftOf(fields, edit(HTTP))).toEqual({
    timeout: DEFAULT_TIMEOUT_MS,
    url: null,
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

test("an unchanged plain HTTP address asks for consent again and sends it", () => {
  const lan = edit({ ...HTTP, url: "http://mcp.lan/mcp", oauth: undefined })
  const fields = { ...fieldsOf(lan), timeout: "90" }

  expect(problemsOf(fields, lan, []).allowHttp).toBe(CONSENT_NEEDED)
  expect(draftOf({ ...fields, allowHttp: true }, lan)).toMatchObject({ url: null, allow_http: true })
})

test("an address typed anew goes as typed", () => {
  const fields = withUrl(fieldsOf(edit(HTTP)), "https://elsewhere.example.com/mcp")

  expect(draftOf(fields, edit(HTTP)).url).toBe("https://elsewhere.example.com/mcp")
})

test("an address the node refused for plain HTTP asks for consent until the address changes, which drops it", () => {
  const reference = edit({ ...HTTP, url: "{env:DOCS_URL}", oauth: undefined })
  const asked = { ...fieldsOf(reference), consentAskedFor: "{env:DOCS_URL}" }

  expect(asksConsent(asked)).toBe(true)
  expect(draftOf({ ...asked, allowHttp: true }, reference)).toMatchObject({ allow_http: true })
  const moved = withUrl({ ...asked, allowHttp: true }, "http://other.lan/mcp")
  expect(moved.allowHttp).toBe(false)
  expect(asksConsent(withUrl(asked, "https://mcp.example.com/mcp"))).toBe(false)
})

test("a saved value held by a reference is entered again or removed at a new address", () => {
  const referenced = edit({ ...HTTP, headers: [{ name: "Authorization", reference: "{env:TOKEN}" }], oauth: undefined })
  const fields = withUrl(fieldsOf(referenced), "https://other.example.com/mcp")

  expect(problemsOf(fields, referenced, []).headers).toBe(VALUE_FOR_NEW_DESTINATION)
  expect(problemsOf({ ...fields, headers: [] }, referenced, []).headers).toBeUndefined()
})

test("at a new address the saved client secret is entered again or removed, and a removed one is left out", () => {
  const fields = withUrl(fieldsOf(edit(HTTP)), "https://other.example.com/mcp")

  expect(problemsOf(fields, edit(HTTP), []).clientSecret).toBe(SECRET_FOR_NEW_DESTINATION)
  const removed = { ...fields, removeClientSecret: true, headers: [] }
  expect(problemsOf(removed, edit(HTTP), []).clientSecret).toBeUndefined()
  expect(draftOf(removed, edit(HTTP)).oauth).toEqual({ client_id: "caudra", callback_port: 8123 })
  expect(draftOf({ ...fields, clientSecret: "new", headers: [] }, edit(HTTP)).oauth).toMatchObject({ client_secret: "new" })
})

test.each([
  ["a saved timeout below a second, left as it is", 1_500, "1.5", undefined],
  ["a timeout to the millisecond", DEFAULT_TIMEOUT_MS, "2.25", 2_250],
])("%s saves", (_, saved, typed, sent) => {
  const target = edit({ ...STDIO, timeout: saved })
  const fields = { ...fieldsOf(target), timeout: typed }

  expect(problemsOf(fields, target, []).timeout).toBeUndefined()
  expect(draftOf(fields, target).timeout).toBe(sent)
})

test.each(["0", "0.0001", "301", "ten"])("a timeout of %s is refused", (typed) => {
  expect(problemsOf({ ...fieldsOf(edit(STDIO)), timeout: typed }, edit(STDIO), []).timeout).toBe(TIMEOUT_INVALID)
})

test.each([
  ["a pasted address the node could not read", new Refused("bad", 422, { kind: "redirect" }), false],
  ["an expired sign-in", new Refused("expired", 410, { kind: "expired" }), true],
  ["a server that changed", new Refused("changed", 409, { kind: "server_changed" }), true],
  ["a request that got no answer", new Error("offline"), false],
])("whether %s ends the sign-in", (_, error, ends) => {
  expect(endsSignIn(error)).toBe(ends)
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
