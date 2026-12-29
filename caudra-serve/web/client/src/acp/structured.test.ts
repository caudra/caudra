import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { codeCallSchema, deferredOutputSchema, structuredEventNotificationSchema, structuredTool, structuredToolSchema, toolOutputSchema, type BatchEntry, type CodeCall } from "./structured"

const fixtures = new URL("../../../src/chat/fixtures/structured/", import.meta.url)

describe("Rust structured ACP contract", () => {
  const files = readdirSync(fixtures).filter((file) => file.endsWith(".json"))
  test("covers every output variant and every preview field", () => {
    expect(files.filter((file) => /^[A-Z]/.test(file))).toHaveLength(toolOutputSchema.options.length)
    expect(files.filter((file) => file.startsWith("preview-"))).toHaveLength(8)
  })
  for (const file of files) {
    test(file, () => {
      const value = JSON.parse(readFileSync(new URL(file, fixtures), "utf8"))
      const schema = file === "events.json" ? structuredEventNotificationSchema.array() : structuredToolSchema
      expect(schema.parse(value)).toEqual(value)
    })
  }
  test("a finished call states its result's token estimate", () => {
    const settled = JSON.parse(readFileSync(new URL("settled.json", fixtures), "utf8"))
    expect(structuredTool(settled._meta)?.resultTokens).toBe(settled._meta.caudra.resultTokens)
  })
  test("notice kinds are open, but the tone and fields are checked", () => {
    const event = { type: "notice", kind: "future_notice", tone: "success", text: "Ready", observation: false, slot: "goal" } as const
    const frame = { sessionId: "s", runId: null, eventId: "history:42", event }
    expect(structuredEventNotificationSchema.parse(frame)).toEqual(frame)
    for (const invalid of [{ tone: "loud" }, { observation: "true" }, { slot: 1 }, { extra: true }, { type: "goal_evaluation" }]) {
      expect(structuredEventNotificationSchema.safeParse({ ...frame, event: { ...event, ...invalid } }).success).toBe(false)
    }
  })
  test("a call refused for a reason this client does not know stays readable", () => {
    const refusal = { refusal: "future_reason" }
    const [call] = JSON.parse(readFileSync(new URL("code-refused.json", fixtures), "utf8")).output.Code.calls
    expect(codeCallSchema.parse({ ...call, refusal })).toEqual({ ...call, refusal: undefined })
    const { output } = JSON.parse(readFileSync(new URL("deferred-refused.json", fixtures), "utf8"))
    expect(deferredOutputSchema.parse({ ...output, refusals: [{ path: [], refusal }] })).toEqual({ ...output, refusals: undefined })
  })
  test("rejects an unknown variant", () => {
    expect(toolOutputSchema.safeParse({ NewVariant: {} }).success).toBe(false)
  })
  test("a nested call whose output this client cannot read keeps its status", () => {
    const output = { Plain: { text: 12 } }
    const entry: BatchEntry = { tool: "file_read", effect: "read_only", summary: "a.rs", status: "Success" }
    expect(toolOutputSchema.parse({ Batch: { text: "", entries: [{ ...entry, output }] } })).toEqual({ Batch: { text: "", entries: [entry] } })
    const call: CodeCall = { server: "caudra", tool: "file_read", input: {}, status: "success", hosted: { tool: "file_read", effect: "read_only" } }
    expect(codeCallSchema.parse({ ...call, hosted: { ...call.hosted, output } })).toEqual(call)
  })
})
