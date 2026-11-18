import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { structuredEventNotificationSchema, structuredTool, structuredToolSchema, toolOutputSchema } from "./structured"

const fixtures = new URL("../../../src/chat/fixtures/structured/", import.meta.url)

describe("Rust structured ACP contract", () => {
  const files = readdirSync(fixtures).filter((file) => file.endsWith(".json"))
  test("covers every output variant and every preview field", () => {
    expect(files.filter((file) => /^[A-Z]/.test(file))).toHaveLength(26)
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
  test("rejects an unknown variant or malformed nested output", () => {
    expect(toolOutputSchema.safeParse({ NewVariant: {} }).success).toBe(false)
    expect(toolOutputSchema.safeParse({ Batch: { text: "", entries: [{
      tool: "file_read", effect: "read_only", summary: "a.rs", status: "Success", output: { Plain: { text: 12 } },
    }] } }).success).toBe(false)
  })
})
