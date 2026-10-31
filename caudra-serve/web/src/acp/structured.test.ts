import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { structuredEventNotificationSchema, structuredToolSchema, toolOutputSchema } from "./structured"

const fixtures = new URL("../chat/fixtures/structured/", import.meta.url)

describe("Rust structured ACP contract", () => {
  const files = readdirSync(fixtures).filter((file) => file.endsWith(".json"))
  test("covers every output variant and every preview field", () => {
    expect(files.filter((file) => /^[A-Z]/.test(file))).toHaveLength(25)
    expect(files.filter((file) => file.startsWith("preview-"))).toHaveLength(8)
  })
  for (const file of files) {
    test(file, () => {
      const value = JSON.parse(readFileSync(new URL(file, fixtures), "utf8"))
      const schema = file === "events.json" ? structuredEventNotificationSchema.array() : structuredToolSchema
      expect(schema.parse(value)).toEqual(value)
    })
  }
  test("rejects an unknown variant or malformed nested output", () => {
    expect(toolOutputSchema.safeParse({ NewVariant: {} }).success).toBe(false)
    expect(toolOutputSchema.safeParse({ Batch: { text: "", entries: [{
      tool: "file_read", effect: "read_only", summary: "a.rs", status: "Success", output: { Plain: { text: 12 } },
    }] } }).success).toBe(false)
  })
})
