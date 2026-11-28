import { describe, expect, test } from "bun:test"
import { readdirSync, readFileSync } from "node:fs"
import { z, type ZodType } from "zod"

import {
  btwAskedSchema,
  btwAskSchema,
  btwEndedSchema,
  btwNotificationSchema,
  btwStartedSchema,
  btwUpdateSchema
} from "@/acp/btw"
import { changeDiffSchema, changesPageSchema, changesRequestSchema } from "@/acp/changes"
import { refusedRequestSchema } from "@/acp/connection"
import { mcpReadSchema, mcpResourcesSchema } from "@/acp/mcp"

const fixtures = new URL("../chat/fixtures/acp/", import.meta.url)
const REFUSED_PERMISSION = "Saving a permission rule needs a higher link cap"
const SCHEMAS: Record<string, ZodType> = {
  "available-commands-custom.json": z.looseObject({
    sessionUpdate: z.literal("available_commands_update"),
    availableCommands: z.array(z.looseObject({ name: z.string(), description: z.string() }))
  }),
  "btw-ask.json": btwAskSchema,
  "btw-catchup.json": btwAskSchema,
  "btw-asked.json": btwAskedSchema,
  "btw-clarify.json": btwAskSchema,
  "btw-summarize.json": btwAskSchema,
  "btw-refine.json": btwAskSchema,
  "btw-suggest.json": btwAskSchema,
  "btw-update.json": btwUpdateSchema.array(),
  "btw-session.json": btwUpdateSchema.array(),
  "btw-ended.json": btwEndedSchema.array(),
  "btw-started.json": btwStartedSchema,
  "btw-shared.json": btwNotificationSchema.array(),
  "session-changes-request.json": changesRequestSchema,
  "session-changes.json": changesPageSchema,
  "session-changes-diff.json": changeDiffSchema,
  "mcp-resources.json": mcpResourcesSchema,
  "mcp-resource-read.json": mcpReadSchema
}

describe("Rust ACP extension contract", () => {
  test.each(["paused", "policy_denied"])("a %s answer refusal preserves its kind and message", (kind) => {
    const notice = { sessionId: "session", requestId: 1000, kind, message: REFUSED_PERMISSION }
    expect(refusedRequestSchema.parse(notice)).toEqual(notice)
  })
  test("every fixture has a schema", () => {
    expect(
      readdirSync(fixtures)
        .filter((file) => file.endsWith(".json"))
        .toSorted()
    ).toEqual(Object.keys(SCHEMAS).toSorted())
  })
  test.each(Object.entries(SCHEMAS))("%s parses without losing a field", (file, schema) => {
    const value = JSON.parse(readFileSync(new URL(file, fixtures), "utf8"))
    expect(schema.parse(value)).toEqual(value)
  })
  test("a tool step with an unknown status is rejected", () => {
    expect(
      btwUpdateSchema.safeParse({
        sessionId: "s",
        asideId: "a",
        type: "tool",
        toolCallId: "t",
        tool: "x",
        status: "paused"
      }).success
    ).toBe(false)
  })
})
